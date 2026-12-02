use serde_json::json;
use unicode_ident::is_xid_continue;

use crate::HashlineEngine;
use crate::edit::{
    check_optional_path, commit_single_file_edit, resolve_owned_anchor, verify_served_range,
};
use crate::error::{ErrorCode, HashlineError, HashlineResult, ToolOutput, format_anchor_row};
use crate::fidelity::sanitize_anchor;
use crate::fs_util::load_text_file;
use crate::store::path_key;

#[derive(Debug, Clone)]
pub struct ReplaceMatchRequest {
    pub replace_from: String,
    pub replace_to: String,
    pub needle: String,
    pub replacement: String,
    pub allow_embedded_match: bool,
    pub path: Option<String>,
}

/// Treat Han, Hiragana, Katakana, and Hangul as prose characters rather than identifier boundaries
/// so unspaced CJK text stays editable (per pi-hashline-edit-pro v7.2.1 contract).
fn is_cjk_prose_char(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x3040..=0x309F // Hiragana
            | 0x30A0..=0x30FF // Katakana
            | 0x31F0..=0x31FF // Katakana Phonetic Extensions
            | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xAC00..=0xD7AF // Hangul Syllables
            | 0x1100..=0x11FF // Hangul Jamo
            | 0x3130..=0x318F // Hangul Compatibility Jamo
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0x20000..=0x2CEAF // CJK Extensions B-F
    )
}

pub fn is_ident_boundary_char(c: char) -> bool {
    if is_cjk_prose_char(c) {
        return false;
    }
    c == '$' || c == '_' || c.is_ascii_alphanumeric() || is_xid_continue(c)
}

fn enclosing_identifier(line: &str, match_start: usize, match_end: usize) -> String {
    let prefix = &line[..match_start];
    let suffix = &line[match_end..];

    let start_byte = prefix
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_ident_boundary_char(c))
        .last()
        .map(|(idx, _)| idx)
        .unwrap_or(match_start);

    let end_rel = suffix
        .char_indices()
        .take_while(|&(_, c)| is_ident_boundary_char(c))
        .last()
        .map(|(idx, c)| idx + c.len_utf8())
        .unwrap_or(0);

    line[start_byte..match_end + end_rel].to_string()
}

pub fn find_embedded_violation(line: &str, needle: &str) -> Option<(usize, String)> {
    let first_ch = needle.chars().next()?;
    let last_ch = needle.chars().last()?;
    let left_is_ident = is_ident_boundary_char(first_ch);
    let right_is_ident = is_ident_boundary_char(last_ch);
    if !left_is_ident && !right_is_ident {
        return None;
    }

    let mut search_from = 0usize;
    while let Some(rel) = line[search_from..].find(needle) {
        let start = search_from + rel;
        let end = start + needle.len();

        let left_touch = if left_is_ident {
            line[..start]
                .chars()
                .next_back()
                .map(is_ident_boundary_char)
                .unwrap_or(false)
        } else {
            false
        };
        let right_touch = if right_is_ident {
            line[end..]
                .chars()
                .next()
                .map(is_ident_boundary_char)
                .unwrap_or(false)
        } else {
            false
        };

        if left_touch || right_touch {
            let col = line[..start].chars().count() + 1;
            let ident = enclosing_identifier(line, start, end);
            return Some((col, ident));
        }

        search_from = end;
    }
    None
}

pub fn normalize_match_needle(raw: &str) -> HashlineResult<String> {
    if raw.contains('\0') {
        return Err(HashlineError::new(
            ErrorCode::BadShape,
            "`match` contains a NUL byte.",
        ));
    }
    let stripped = raw
        .strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .or_else(|| raw.strip_suffix('\r'))
        .unwrap_or(raw);
    if stripped.is_empty() {
        return Err(HashlineError::new(
            ErrorCode::BadShape,
            "`match` must be a non-empty single-line substring.",
        ));
    }
    if stripped.contains('\n') || stripped.contains('\r') {
        return Err(HashlineError::new(
            ErrorCode::BadShape,
            "`match` must stay within one line (embedded line breaks are not allowed).",
        ));
    }
    Ok(stripped.to_string())
}

pub fn normalize_replacement_lines(raw: &str) -> HashlineResult<Vec<String>> {
    if raw.contains('\0') {
        return Err(HashlineError::new(
            ErrorCode::BadShape,
            "`replacement` contains a NUL byte.",
        ));
    }
    if raw == "\n" || raw == "\r\n" || raw == "\r" || raw.is_empty() {
        return Ok(vec![String::new()]);
    }
    let stripped = raw
        .strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .or_else(|| raw.strip_suffix('\r'))
        .unwrap_or(raw);
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");
    Ok(normalized.split('\n').map(String::from).collect())
}

pub fn execute_replace_match(
    engine: &HashlineEngine,
    req: &ReplaceMatchRequest,
) -> HashlineResult<ToolOutput> {
    execute_replace_match_with_warnings(engine, req, Vec::new())
}

pub fn execute_replace_match_with_warnings(
    engine: &HashlineEngine,
    req: &ReplaceMatchRequest,
    extra_warnings: Vec<String>,
) -> HashlineResult<ToolOutput> {
    let (strict_input, require_path) = engine
        .config
        .lock()
        .map(|c| (c.strict_input, c.require_path))
        .unwrap_or((false, false));

    let expected_path = check_optional_path(engine, req.path.as_deref(), require_path)?;
    let s_from = sanitize_anchor(&req.replace_from, "replace_from", strict_input)?;
    let s_to = sanitize_anchor(&req.replace_to, "replace_to", strict_input)?;

    let needle = normalize_match_needle(&req.needle)?;
    let rep_lines = normalize_replacement_lines(&req.replacement)?;

    let mut warnings = extra_warnings;
    warnings.extend(s_from.warnings);
    warnings.extend(s_to.warnings);

    let (path_from, idx_from) =
        resolve_owned_anchor(engine, &s_from.anchor, expected_path.as_deref())?;
    let (path_to, idx_to) = resolve_owned_anchor(engine, &s_to.anchor, Some(path_from.as_path()))?;
    if path_key(&path_from) != path_key(&path_to) {
        return Err(HashlineError::new(
            ErrorCode::BadRef,
            "`replace_from` and `replace_to` belong to different files.",
        ));
    }

    let mut hints = Vec::new();
    let (start_idx, end_idx) = if idx_from <= idx_to {
        (idx_from, idx_to)
    } else {
        hints.push(format!(
            "[H_RANGE_REVERSED] `replace_from` (line {}) was after `replace_to` (line {}); applied in document order.",
            idx_from + 1,
            idx_to + 1
        ));
        (idx_to, idx_from)
    };

    let tf = load_text_file(&path_from)?;
    // Boundary anchors are verified against served state; interior lines searched as currently on disk.
    verify_served_range(engine, &tf, start_idx, end_idx, true)?;

    let anchors = engine
        .registry
        .lock()
        .ok()
        .and_then(|r| r.file_state(&tf.path).map(|s| s.anchors.clone()))
        .unwrap_or_default();

    // Pre-check identifier isolation across the entire range before touching anything.
    if !req.allow_embedded_match {
        let mut offending = Vec::new();
        let mut first_detail: Option<(usize, usize, String)> = None;
        for (offset, line) in tf.lines[start_idx..=end_idx].iter().enumerate() {
            let idx = start_idx + offset;
            if let Some((col, ident)) = find_embedded_violation(line, &needle) {
                if first_detail.is_none() {
                    first_detail = Some((idx + 1, col, ident.clone()));
                }
                if offending.len() < 3 {
                    let a = anchors.get(idx).map(String::as_str).unwrap_or("?????");
                    offending.push(format!(
                        "{} (embedded in `{ident}`)",
                        format_anchor_row(a, line)
                    ));
                }
            }
        }
        if let Some((line, col, ident)) = first_detail {
            return Err(HashlineError::with_details(
                ErrorCode::MatchNotIsolated,
                format!(
                    "Match `{needle}` is embedded inside larger identifier `{ident}` at line {line}, col {col}; nothing written. Pass `allowEmbeddedMatch: true` if deliberate, or include the full identifier:\n{}",
                    offending.join("\n")
                ),
                json!({
                    "line": line,
                    "column": col,
                    "identifier": ident,
                    "offendingRows": offending,
                }),
            ));
        }
    }

    let mut total_matches = 0usize;
    let mut replaced_chunk_lines = Vec::new();
    let mut replaced_chunk_eols = Vec::new();

    for idx in start_idx..=end_idx {
        let line = &tf.lines[idx];
        let orig_eol = &tf.line_endings[idx];
        if !line.contains(&needle) {
            replaced_chunk_lines.push(line.clone());
            replaced_chunk_eols.push(orig_eol.clone());
            continue;
        }

        let mut expanded: Vec<String> = vec![String::new()];
        let mut rest = line.as_str();
        while let Some(pos) = rest.find(&needle) {
            total_matches += 1;
            let before = &rest[..pos];
            expanded.last_mut().unwrap().push_str(before);
            if rep_lines.len() == 1 {
                expanded.last_mut().unwrap().push_str(&rep_lines[0]);
            } else {
                expanded.last_mut().unwrap().push_str(&rep_lines[0]);
                for mid in &rep_lines[1..] {
                    expanded.push(mid.clone());
                }
            }
            rest = &rest[pos + needle.len()..];
        }
        expanded.last_mut().unwrap().push_str(rest);

        let exp_len = expanded.len();
        for (j, l) in expanded.into_iter().enumerate() {
            replaced_chunk_lines.push(l);
            if j + 1 < exp_len {
                replaced_chunk_eols.push(tf.default_eol.clone());
            } else {
                replaced_chunk_eols.push(orig_eol.clone());
            }
        }
    }

    if total_matches == 0 {
        let mut current_rows = Vec::new();
        let limit_end = end_idx.min(start_idx + 99);
        for (offset, line) in tf.lines[start_idx..=limit_end].iter().enumerate() {
            let idx = start_idx + offset;
            let a = anchors.get(idx).map(String::as_str).unwrap_or("?????");
            current_rows.push(format_anchor_row(a, line));
        }
        let mut mismatch_hint = String::new();
        if start_idx == end_idx {
            let actual = &tf.lines[start_idx];
            if let Some(col) = first_mismatch_col(actual, &needle) {
                mismatch_hint =
                    format!(" First mismatch vs line {} is at col {col}.", start_idx + 1);
            }
        }
        return Err(HashlineError::with_details(
            ErrorCode::SubstringNotFound,
            format!(
                "Substring `{needle}` not found in selected range.{mismatch_hint} Current rows:\n{}",
                current_rows.join("\n")
            ),
            json!({ "currentRows": current_rows }),
        ));
    }

    let mut new_lines = Vec::new();
    let mut new_endings = Vec::new();
    for i in 0..start_idx {
        new_lines.push(tf.lines[i].clone());
        new_endings.push(tf.line_endings[i].clone());
    }
    let chunk_len = replaced_chunk_lines.len();
    new_lines.extend(replaced_chunk_lines);
    new_endings.extend(replaced_chunk_eols);
    for i in (end_idx + 1)..tf.lines.len() {
        new_lines.push(tf.lines[i].clone());
        new_endings.push(tf.line_endings[i].clone());
    }

    commit_single_file_edit(
        engine,
        "replaced",
        &tf,
        new_lines,
        new_endings,
        &[(start_idx, end_idx + 1, chunk_len)],
        warnings,
        hints,
    )
}

fn first_mismatch_col(actual: &str, needle: &str) -> Option<usize> {
    let mut a = actual.chars();
    let mut b = needle.chars();
    let mut col = 1usize;
    loop {
        match (a.next(), b.next()) {
            (Some(ca), Some(cb)) if ca == cb => col += 1,
            (None, None) => return None,
            _ => return Some(col),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifier_isolation_blocks_embedded_ascii_and_allows_cjk_prose() {
        assert!(find_embedded_violation("const x = createContext(null);", "Context").is_some());
        assert!(find_embedded_violation("const x = $themeContext;", "Context").is_some());
        assert!(find_embedded_violation("const x = Context.Provider;", "Context").is_none());
        // Unspaced CJK prose remains editable.
        assert!(find_embedded_violation("中文世界测试", "世界").is_none());
    }
}
