use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use globset::{GlobBuilder, GlobMatcher};
use grep_matcher::Matcher;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, SearcherBuilder, Sink, SinkContext, SinkMatch};
use ignore::WalkBuilder;
use serde_json::json;

use crate::HashlineEngine;
use crate::anchor_table::MAX_HASH_LINES;
use crate::error::{
    AnchorRow, ErrorCode, HashlineError, HashlineResult, ToolOutput, format_anchor_row,
};
use crate::fs_util::{MAX_FILE_BYTES, load_text_file};

pub const MAX_GREP_ROWS: usize = 2_000;
pub const MAX_GREP_BYTES: usize = 50 * 1024;
pub const MAX_GREP_FRAGMENT_BYTES: usize = 500;
pub use crate::config::DEFAULT_GREP_TIMEOUT_MS;

#[derive(Debug, Clone)]
pub struct GrepRequest {
    pub pattern: String,
    pub path: Option<String>,
    pub glob: Option<String>,
    pub ignore_case: bool,
    pub literal: bool,
    pub context: usize,
    pub limit: usize,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AbortReason {
    Timeout,
    Cancelled,
}

fn check_abort(deadline: Instant, cancel: Option<&AtomicBool>) -> Option<AbortReason> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Some(AbortReason::Cancelled);
    }
    if Instant::now() > deadline {
        return Some(AbortReason::Timeout);
    }
    None
}

fn format_timeout(timeout: Duration) -> String {
    let ms = timeout.as_millis();
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms.is_multiple_of(1_000) {
        format!("{}s", ms / 1_000)
    } else {
        format!("{:.1}s", timeout.as_secs_f64())
    }
}

fn abort_error(reason: AbortReason, timeout: Duration) -> HashlineError {
    match reason {
        AbortReason::Timeout => HashlineError::new(
            ErrorCode::GrepTimeout,
            format!(
                "grep timed out after {}; narrow `path` or simplify `pattern` and retry.",
                format_timeout(timeout)
            ),
        ),
        AbortReason::Cancelled => {
            HashlineError::new(ErrorCode::OpAborted, "grep was cancelled by the client.")
        }
    }
}

struct HitCollector<'a> {
    hit_lines: Vec<usize>, // 1-based line numbers
    deadline: Instant,
    cancel: Option<&'a AtomicBool>,
    abort_reason: Option<AbortReason>,
    checks: usize,
}

impl<'a> HitCollector<'a> {
    fn new(deadline: Instant, cancel: Option<&'a AtomicBool>) -> Self {
        Self {
            hit_lines: Vec::new(),
            deadline,
            cancel,
            abort_reason: None,
            checks: 0,
        }
    }

    fn should_abort(&mut self) -> bool {
        if self.cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            self.abort_reason = Some(AbortReason::Cancelled);
            return true;
        }
        let n = self.checks;
        self.checks = n.wrapping_add(1);
        if (n == 0 || (n & 31) == 0) && Instant::now() > self.deadline {
            self.abort_reason = Some(AbortReason::Timeout);
            return true;
        }
        false
    }
}

impl Sink for HitCollector<'_> {
    type Error = std::io::Error;

    fn matched(
        &mut self,
        _searcher: &grep_searcher::Searcher,
        mat: &SinkMatch<'_>,
    ) -> Result<bool, Self::Error> {
        if self.should_abort() {
            return Ok(false);
        }
        if let Some(ln) = mat.line_number() {
            self.hit_lines.push(ln as usize);
        }
        Ok(true)
    }

    fn context(
        &mut self,
        _searcher: &grep_searcher::Searcher,
        _ctx: &SinkContext<'_>,
    ) -> Result<bool, Self::Error> {
        if self.should_abort() {
            return Ok(false);
        }
        Ok(true)
    }
}

pub fn execute_grep(engine: &HashlineEngine, req: &GrepRequest) -> HashlineResult<ToolOutput> {
    execute_grep_with_cancel(engine, req, None)
}

pub fn execute_grep_with_cancel(
    engine: &HashlineEngine,
    req: &GrepRequest,
    cancel: Option<&AtomicBool>,
) -> HashlineResult<ToolOutput> {
    if req.pattern.is_empty() {
        return Err(HashlineError::new(
            ErrorCode::GrepFailed,
            "Search `pattern` must not be empty.",
        ));
    }

    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(req.ignore_case)
        .fixed_strings(req.literal)
        .crlf(true)
        .build(&req.pattern)
        .map_err(|err| {
            HashlineError::new(
                ErrorCode::GrepFailed,
                format!(
                    "Invalid grep pattern (ripgrep Rust regex engine): {err}. Retry with `literal: true` or simplify the pattern."
                ),
            )
        })?;

    let glob_matcher = match req.glob.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(compile_grep_glob(raw)?),
        _ => None,
    };

    let search_root = match req.path.as_deref() {
        Some(p) if !p.trim().is_empty() => engine.host.resolve_path(p)?,
        _ => engine.host.cwd.clone(),
    };

    if !search_root.exists() {
        return Err(HashlineError::new(
            ErrorCode::NotFound,
            format!("Search path does not exist: `{}`.", search_root.display()),
        ));
    }

    let limit = if req.limit == 0 { 100 } else { req.limit };
    let default_timeout_ms = engine
        .config
        .lock()
        .map(|c| c.grep_timeout_ms)
        .unwrap_or(DEFAULT_GREP_TIMEOUT_MS);
    let timeout = Duration::from_millis(req.timeout_ms.unwrap_or(default_timeout_ms));
    let deadline = Instant::now() + timeout;
    if let Some(reason) = check_abort(deadline, cancel) {
        return Err(abort_error(reason, timeout));
    }

    let mut candidate_files: Vec<PathBuf> = Vec::new();
    let mut partial_errors: Vec<String> = Vec::new();

    if search_root.is_file() {
        candidate_files.push(search_root.clone());
    } else {
        let mut builder = WalkBuilder::new(&search_root);
        builder
            .hidden(false) // hidden files are searched (per upstream spec), while .git is always skipped
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .parents(true)
            .sort_by_file_path(|a, b| a.cmp(b))
            .filter_entry(|entry| entry.file_name() != ".git");

        for entry_res in builder.build() {
            if let Some(reason) = check_abort(deadline, cancel) {
                return Err(abort_error(reason, timeout));
            }
            match entry_res {
                Ok(entry) => {
                    if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                        continue;
                    }
                    let path = entry.into_path();
                    if let Some(ref gm) = glob_matcher
                        && !matches_grep_glob(gm, &path, &search_root, &engine.host.cwd)
                    {
                        continue;
                    }
                    candidate_files.push(path);
                }
                Err(err) => {
                    partial_errors.push(err.to_string());
                }
            }
        }
    }

    let mut searcher = SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .line_terminator(grep_matcher::LineTerminator::crlf())
        .line_number(true)
        .build();

    let mut out_sections: Vec<String> = Vec::new();
    let mut structured_results: Vec<serde_json::Value> = Vec::new();
    let mut total_matches = 0usize;
    let mut total_rows = 0usize;
    let mut total_bytes = 0usize;
    let mut truncated = false;
    let mut truncation_reasons: Vec<&'static str> = Vec::new();
    let mut lines_truncated = false;

    for file_path in candidate_files {
        if let Some(reason) = check_abort(deadline, cancel) {
            return Err(abort_error(reason, timeout));
        }
        if total_matches >= limit || total_rows >= MAX_GREP_ROWS || total_bytes >= MAX_GREP_BYTES {
            truncated = true;
            break;
        }

        let meta = match fs::metadata(&file_path) {
            Ok(m) => m,
            Err(err) => {
                partial_errors.push(format!("{}: {err}", engine.host.display_path(&file_path)));
                continue;
            }
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            continue;
        }

        let mut collector = HitCollector::new(deadline, cancel);
        let search_res = searcher.search_path(&matcher, &file_path, &mut collector);
        if let Some(reason) = collector.abort_reason {
            return Err(abort_error(reason, timeout));
        }
        if let Err(err) = search_res {
            partial_errors.push(format!("{}: {err}", engine.host.display_path(&file_path)));
            continue;
        }
        if collector.hit_lines.is_empty() {
            continue;
        }

        let tf = match load_text_file(&file_path) {
            Ok(t) => t,
            Err(err) => {
                // Skip binary, image, UTF-16, or oversized files silently (per spec).
                if matches!(err.code, ErrorCode::NotText | ErrorCode::FileTooLarge) {
                    continue;
                }
                partial_errors.push(format!(
                    "{}: {}",
                    engine.host.display_path(&file_path),
                    err.message
                ));
                continue;
            }
        };
        if tf.lines.len() > MAX_HASH_LINES {
            continue;
        }

        // Re-verify hits against `tf.lines` so BOM/CR/CRLF line indices align 1:1 with `read`.
        let mut hit_indices: Vec<usize> = Vec::new();
        for (idx, line) in tf.lines.iter().enumerate() {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(abort_error(AbortReason::Cancelled, timeout));
            }
            if (idx & 63) == 0 && Instant::now() > deadline {
                return Err(abort_error(AbortReason::Timeout, timeout));
            }
            if matcher.find(line.as_bytes()).ok().flatten().is_some() {
                hit_indices.push(idx);
            }
        }
        if hit_indices.is_empty() {
            continue;
        }

        let (anchors, _) = {
            let store = engine
                .store
                .lock()
                .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
            let mut reg = engine
                .registry
                .lock()
                .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
            reg.ensure_file_anchors(&store, &file_path, &tf.lines, tf.fingerprint.content_hash)?
        };

        let display = engine.host.display_path(&file_path);
        let header = format!("=== {display} ===");
        if !out_sections.is_empty() && total_bytes + header.len() + 2 > MAX_GREP_BYTES {
            truncated = true;
            if !truncation_reasons.contains(&"bytes") {
                truncation_reasons.push("bytes");
            }
            break;
        }

        // Collect hits within remaining `limit`, plus requested context rows.
        let mut selected_hits: BTreeSet<usize> = BTreeSet::new();
        let mut selected_rows: BTreeSet<usize> = BTreeSet::new();
        for &hi in &hit_indices {
            if total_matches + selected_hits.len() >= limit {
                truncated = true;
                if !truncation_reasons.contains(&"limit") {
                    truncation_reasons.push("limit");
                }
                break;
            }
            selected_hits.insert(hi);
            let lo = hi.saturating_sub(req.context);
            let upper = (hi + req.context).min(tf.lines.len().saturating_sub(1));
            for idx in lo..=upper {
                selected_rows.insert(idx);
            }
        }

        let mut file_rendered = vec![header.clone()];
        total_bytes += header.len() + 1;
        let mut file_anchor_rows: Vec<AnchorRow> = Vec::new();
        let mut file_match_lines: Vec<usize> = Vec::new();
        let mut served_indices: Vec<usize> = Vec::new();

        for idx in selected_rows {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(abort_error(AbortReason::Cancelled, timeout));
            }
            if (total_rows & 63) == 0 && Instant::now() > deadline {
                return Err(abort_error(AbortReason::Timeout, timeout));
            }
            if total_rows >= MAX_GREP_ROWS {
                truncated = true;
                if !truncation_reasons.contains(&"rows") {
                    truncation_reasons.push("rows");
                }
                break;
            }
            let is_hit = selected_hits.contains(&idx);
            let anchor = &anchors[idx];
            let raw_line = &tf.lines[idx];
            let (shown_line, was_frag) = if is_hit {
                let match_span = matcher
                    .find(raw_line.as_bytes())
                    .ok()
                    .flatten()
                    .map(|m| (m.start(), m.end()));
                fragment_match_line(raw_line, match_span)
            } else {
                fragment_context_line(raw_line)
            };
            if was_frag {
                lines_truncated = true;
            }

            let gutter = if is_hit { ':' } else { '-' };
            let anchor_part = format_anchor_row(anchor, &shown_line);
            let row_str = format!("{}{gutter}│ {anchor_part}", idx + 1);

            if total_rows > 0 && total_bytes + row_str.len() + 1 > MAX_GREP_BYTES {
                truncated = true;
                if !truncation_reasons.contains(&"bytes") {
                    truncation_reasons.push("bytes");
                }
                break;
            }

            total_rows += 1;
            total_bytes += row_str.len() + 1;
            if is_hit {
                total_matches += 1;
                file_match_lines.push(idx + 1);
            }
            file_rendered.push(row_str);
            served_indices.push(idx);
            file_anchor_rows.push(AnchorRow {
                line: idx + 1,
                text: shown_line,
                anchor: anchor.clone(),
                rendered: anchor_part,
            });
        }

        if !served_indices.is_empty() {
            let mut reg = engine
                .registry
                .lock()
                .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
            reg.mark_served(&file_path, &served_indices);
        }

        if !file_anchor_rows.is_empty() {
            out_sections.push(file_rendered.join("\n"));
            structured_results.push(json!({
                "path": display,
                "matchLines": file_match_lines,
                "lines": file_anchor_rows,
                "hadUtf8DecodeErrors": tf.had_utf8_errors,
            }));
        }
    }

    if total_matches == 0 && !partial_errors.is_empty() {
        return Err(HashlineError::new(
            ErrorCode::GrepFailed,
            format!("grep failed with no matches: {}", partial_errors.join("; ")),
        ));
    }

    let mut text = if out_sections.is_empty() {
        "No matches found.".to_string()
    } else {
        out_sections.join("\n\n")
    };

    if truncated {
        let reasons = if truncation_reasons.is_empty() {
            "limit".to_string()
        } else {
            truncation_reasons.join(", ")
        };
        text.push_str(&format!(
            "\n[grep truncated ({reasons}); showing {total_matches} match(es) across {} file(s). Narrow `path`, `glob`, or `pattern`.]",
            structured_results.len()
        ));
    }
    if !partial_errors.is_empty() {
        text.push_str(&format!(
            "\n[grep: some paths could not be searched, so these results are partial: {}]",
            partial_errors
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }

    let file_count = structured_results.len();
    let structured = json!({
        "kind": "grep",
        "text": text,
        "matches": total_matches,
        "files": file_count,
        "truncated": truncated,
        "linesTruncated": lines_truncated,
        "truncation": if truncated { json!({ "reasons": truncation_reasons }) } else { serde_json::Value::Null },
        "results": structured_results,
        "metrics": {
            "matches": total_matches,
            "files": file_count,
            "truncated": truncated
        }
    });

    Ok(ToolOutput::ok_text(text, structured))
}

fn compile_grep_glob(raw: &str) -> HashlineResult<GlobMatcher> {
    let trimmed = raw.trim().trim_start_matches('/');
    // In pi-hashline-edit-pro grep, `*` matches across directories (`literal_separator(false)`).
    let glob = GlobBuilder::new(trimmed)
        .literal_separator(false)
        .build()
        .map_err(|err| {
            HashlineError::new(
                ErrorCode::BadShape,
                format!("Invalid grep `glob` `{raw}`: {err}"),
            )
        })?;
    Ok(glob.compile_matcher())
}

fn matches_grep_glob(gm: &GlobMatcher, file: &Path, search_root: &Path, cwd: &Path) -> bool {
    if let Ok(rel) = file.strip_prefix(search_root)
        && gm.is_match(rel)
    {
        return true;
    }
    if let Ok(rel) = file.strip_prefix(cwd)
        && gm.is_match(rel)
    {
        return true;
    }
    if let Some(name) = file.file_name()
        && gm.is_match(name)
    {
        return true;
    }
    false
}

fn fragment_match_line(line: &str, span: Option<(usize, usize)>) -> (String, bool) {
    if line.len() <= MAX_GREP_FRAGMENT_BYTES {
        return (line.to_string(), false);
    }
    let (m_start, m_end) = span.unwrap_or((0, 0));
    let budget = MAX_GREP_FRAGMENT_BYTES.saturating_sub(6);
    let m_len = m_end.saturating_sub(m_start);
    let context_each = budget.saturating_sub(m_len) / 2;

    let mut lo = m_start.saturating_sub(context_each);
    while lo > 0 && !line.is_char_boundary(lo) {
        lo -= 1;
    }
    let mut hi = (m_end + context_each).min(line.len());
    if hi - lo > budget {
        hi = (lo + budget).min(line.len());
    }
    while hi > lo && !line.is_char_boundary(hi) {
        hi -= 1;
    }

    let mut out = String::new();
    if lo > 0 {
        out.push_str("...");
    }
    out.push_str(&line[lo..hi]);
    if hi < line.len() {
        out.push_str("...");
    }
    (out, true)
}

fn fragment_context_line(line: &str) -> (String, bool) {
    if line.len() <= MAX_GREP_FRAGMENT_BYTES {
        return (line.to_string(), false);
    }
    let mut hi = MAX_GREP_FRAGMENT_BYTES.saturating_sub(3);
    while hi > 0 && !line.is_char_boundary(hi) {
        hi -= 1;
    }
    (format!("{}...", &line[..hi]), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{ReplaceRequest, execute_replace};
    use tempfile::TempDir;

    #[test]
    fn grep_skips_gitignored_and_returns_directly_editable_anchors() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::create_dir(ws.path().join(".git")).unwrap();
        fs::write(ws.path().join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(ws.path().join("ignored.txt"), "needle_token\n").unwrap();
        fs::write(
            ws.path().join("main.rs"),
            "fn a() {}\nlet v = needle_token;\nfn b() {}\n",
        )
        .unwrap();
        fs::write(ws.path().join("bin.dat"), b"needle_token\0binary").unwrap();

        let eng = HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            Some(ws.path().to_path_buf()),
            true,
            Some(state.path()),
            "grep-sess",
        )
        .unwrap();

        let out = execute_grep(
            &eng,
            &GrepRequest {
                pattern: "needle_token".into(),
                path: None,
                glob: Some("*.rs".into()),
                ignore_case: false,
                literal: false,
                context: 1,
                limit: 100,
                timeout_ms: None,
            },
        )
        .unwrap();

        assert_eq!(out.structured_content["matches"], 1);
        assert_eq!(out.structured_content["files"], 1);
        let lines = out.structured_content["results"][0]["lines"]
            .as_array()
            .unwrap();
        assert_eq!(lines.len(), 3); // 1 context before + hit + 1 context after
        let hit_anchor = lines[1]["anchor"].as_str().unwrap().to_string();

        // Edit directly using grep's anchor WITHOUT calling read!
        let rep = execute_replace(
            &eng,
            &ReplaceRequest {
                remove_from: hit_anchor.clone(),
                remove_to: hit_anchor,
                text: "let v = replaced_token;".into(),
                path: None,
            },
        )
        .unwrap();
        assert_eq!(rep.structured_content["classification"], "applied");
        assert!(
            fs::read_to_string(ws.path().join("main.rs"))
                .unwrap()
                .contains("replaced_token")
        );
    }

    #[test]
    fn grep_rejects_lookaround_and_fragments_long_lines() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let long = format!("{}TARGET_WORD{}", "x".repeat(400), "y".repeat(400));
        fs::write(ws.path().join("long.txt"), format!("{long}\n")).unwrap();

        let eng = HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            None,
            false,
            Some(state.path()),
            "grep-long",
        )
        .unwrap();

        let bad = execute_grep(
            &eng,
            &GrepRequest {
                pattern: "(?=foo)bar".into(),
                path: None,
                glob: None,
                ignore_case: false,
                literal: false,
                context: 0,
                limit: 10,
                timeout_ms: None,
            },
        )
        .unwrap_err();
        assert_eq!(bad.code, ErrorCode::GrepFailed);

        let res = execute_grep(
            &eng,
            &GrepRequest {
                pattern: "TARGET_WORD".into(),
                path: None,
                glob: None,
                ignore_case: false,
                literal: true,
                context: 0,
                limit: 10,
                timeout_ms: None,
            },
        )
        .unwrap();
        assert_eq!(res.structured_content["linesTruncated"], true);
        let row_text = res.structured_content["results"][0]["lines"][0]["text"]
            .as_str()
            .unwrap();
        assert!(row_text.contains("TARGET_WORD"));
        assert!(row_text.starts_with("..."));
    }

    #[test]
    fn grep_aborts_on_timeout_and_cooperative_cancel_without_serving_partial_anchors() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let big = ws.path().join("big.txt");
        let content = "alpha beta gamma delta epsilon\n".repeat(4_000);
        fs::write(&big, content).unwrap();

        let eng = HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            None,
            false,
            Some(state.path()),
            "grep-abort",
        )
        .unwrap();

        // 1. Pre-set cancellation aborts immediately with E_OP_ABORTED and leaves anchors unserved.
        let cancel = AtomicBool::new(true);
        let cancel_err = execute_grep_with_cancel(
            &eng,
            &GrepRequest {
                pattern: "alpha".into(),
                path: None,
                glob: None,
                ignore_case: false,
                literal: true,
                context: 0,
                limit: 100,
                timeout_ms: Some(10_000),
            },
            Some(&cancel),
        )
        .unwrap_err();
        assert_eq!(cancel_err.code, ErrorCode::OpAborted);
        assert!(eng.registry.lock().unwrap().file_state(&big).is_none());

        // 2. Zero-ms deadline triggers E_GREP_TIMEOUT with non-"0 seconds" ms formatting.
        let timeout_err = execute_grep_with_cancel(
            &eng,
            &GrepRequest {
                pattern: "alpha".into(),
                path: None,
                glob: None,
                ignore_case: false,
                literal: true,
                context: 0,
                limit: 100,
                timeout_ms: Some(0),
            },
            None,
        )
        .unwrap_err();
        assert_eq!(timeout_err.code, ErrorCode::GrepTimeout);
        assert!(timeout_err.message.contains("0ms"));
        assert!(!timeout_err.message.contains("0 seconds"));

        // 3. Direct HitCollector sink abort returns Ok(false) on cancel and timeout.
        let cancel_sink = AtomicBool::new(false);
        let mut collector =
            HitCollector::new(Instant::now() + Duration::from_secs(10), Some(&cancel_sink));
        assert!(!collector.should_abort());
        cancel_sink.store(true, Ordering::Relaxed);
        assert!(collector.should_abort());
        assert_eq!(collector.abort_reason, Some(AbortReason::Cancelled));

        let mut expired = HitCollector::new(Instant::now() - Duration::from_millis(1), None);
        assert!(expired.should_abort());
        assert_eq!(expired.abort_reason, Some(AbortReason::Timeout));
    }
}
