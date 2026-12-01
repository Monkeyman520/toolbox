use std::path::{Path, PathBuf};

use serde_json::json;

use crate::HashlineEngine;
use crate::diff::render_post_edit_diff;
use crate::error::{ErrorCode, HashlineError, HashlineResult, ToolOutput, format_anchor_row};
use crate::fidelity::{
    collect_edit_hints, parse_edit_payload_lines, sanitize_anchor, sanitize_edit_text,
};
use crate::fs_util::{TextFile, atomic_write_file, load_text_file, reconstruct_bytes};
use crate::hasher::{content_checksum, line_checksum};
use crate::store::{UndoRecord, now_unix_secs, path_key};

pub const MAX_STALE_FEEDBACK_LINES: usize = 100;

#[derive(Debug, Clone)]
pub struct ReplaceRequest {
    pub remove_from: String,
    pub remove_to: String,
    pub text: String,
    pub path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct InsertRequest {
    pub anchor: String,
    pub direction: String,
    pub text: String,
    pub path: Option<String>,
}

pub fn resolve_owned_anchor(
    engine: &HashlineEngine,
    anchor: &str,
    expected_path: Option<&Path>,
) -> HashlineResult<(PathBuf, usize)> {
    let reg = engine
        .registry
        .lock()
        .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
    let Some(owner) = reg.resolve_anchor(anchor) else {
        return Err(HashlineError::new(
            ErrorCode::StaleAnchor,
            format!(
                "Anchor `{anchor}` is stale: never served in this session, edited, rewritten, or reclaimed. Call `read` for fresh anchors."
            ),
        ));
    };
    if let Some(exp) = expected_path
        && path_key(&owner.path) != path_key(exp)
    {
        return Err(HashlineError::new(
            ErrorCode::StaleAnchor,
            format!(
                "Anchor `{anchor}` belongs to `{}` rather than requested path `{}`.",
                engine.host.display_path(&owner.path),
                engine.host.display_path(exp)
            ),
        ));
    }
    Ok((owner.path.clone(), owner.line_idx))
}

pub fn check_optional_path(
    engine: &HashlineEngine,
    raw_path: Option<&str>,
    require_path: bool,
) -> HashlineResult<Option<PathBuf>> {
    match raw_path {
        Some(p) if !p.trim().is_empty() => Ok(Some(engine.host.resolve_path(p)?)),
        _ if require_path => Err(HashlineError::new(
            ErrorCode::BadShape,
            "`path` is required while `requirePath` is enabled.",
        )),
        _ => Ok(None),
    }
}

/// Verify that the lines in `[start..=end]` match what was last served in this session.
/// On mismatch (disk drift or unserved line), refreshes anchors and returns `[E_RANGE_STALE]`
/// carrying up to 100 fresh `anchor│content` rows so the agent can retry without `read`.
pub fn verify_served_range(
    engine: &HashlineEngine,
    tf: &TextFile,
    start: usize,
    end: usize,
    boundaries_only: bool,
) -> HashlineResult<()> {
    let mut stale = false;
    {
        let reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        if end >= tf.lines.len() {
            stale = true;
        } else if boundaries_only {
            for idx in [start, end] {
                let cs = line_checksum(&tf.lines[idx]);
                if !reg.is_line_served_with_checksum(&tf.path, idx, cs) {
                    stale = true;
                    break;
                }
            }
        } else {
            for idx in start..=end {
                let cs = line_checksum(&tf.lines[idx]);
                if !reg.is_line_served_with_checksum(&tf.path, idx, cs) {
                    stale = true;
                    break;
                }
            }
        }
    }

    if !stale {
        return Ok(());
    }

    // Refresh anchors and serve up to MAX_STALE_FEEDBACK_LINES around the requested range.
    let (fresh_anchors, _) = {
        let store = engine
            .store
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
        let mut reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        reg.ensure_file_anchors(&store, &tf.path, &tf.lines, tf.fingerprint.content_hash)?
    };

    let lo = start.min(tf.lines.len().saturating_sub(1));
    let hi = end
        .min(tf.lines.len().saturating_sub(1))
        .min(lo + MAX_STALE_FEEDBACK_LINES - 1);
    let mut served_idxs = Vec::new();
    let mut rows = Vec::new();
    for (idx, anchor) in fresh_anchors.iter().enumerate().take(hi + 1).skip(lo) {
        served_idxs.push(idx);
        rows.push(format_anchor_row(anchor, &tf.lines[idx]));
    }
    {
        let mut reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        reg.mark_served(&tf.path, &served_idxs);
    }

    let display = engine.host.display_path(&tf.path);
    Err(HashlineError::with_details(
        ErrorCode::RangeStale,
        format!(
            "Target range in `{display}` changed on disk or contained unserved lines; edit refused. Current rows with fresh anchors:\n{}",
            rows.join("\n")
        ),
        json!({
            "path": display,
            "currentRows": rows,
        }),
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn commit_single_file_edit(
    engine: &HashlineEngine,
    verb: &str,
    tf: &TextFile,
    new_lines: Vec<String>,
    new_endings: Vec<String>,
    spans: &[(usize, usize, usize)],
    warnings: Vec<String>,
    hints: Vec<String>,
) -> HashlineResult<ToolOutput> {
    let display = engine.host.display_path(&tf.path);
    let new_bytes = reconstruct_bytes(&new_lines, &new_endings, tf.bom);

    if new_bytes == tf.raw_bytes {
        let mut text = format!("No changes made to `{display}`.");
        if !warnings.is_empty() {
            text.push('\n');
            text.push_str(&warnings.join("\n"));
        }
        if !hints.is_empty() {
            text.push('\n');
            text.push_str(&hints.join("\n"));
        }
        return Ok(ToolOutput::ok_text(
            text,
            json!({
                "kind": "edit",
                "verb": verb,
                "classification": "noop",
                "path": display,
                "text": "",
                "diff": "",
                "patch": "",
                "patchTruncated": false,
                "warnings": warnings,
                "hints": hints,
                "firstChangedLine": null,
                "snapshotId": tf.fingerprint.id,
                "anchors": [],
                "anchorsOmitted": false,
                "metrics": {
                    "edits_attempted": 1,
                    "edits_noop": 1,
                    "warnings": warnings.len(),
                    "classification": "noop",
                    "added_lines": 0,
                    "removed_lines": 0
                }
            }),
        ));
    }

    let (old_anchors, old_checksums) = {
        let reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        let st = reg.file_state(&tf.path).ok_or_else(|| {
            HashlineError::new(
                ErrorCode::Registry,
                format!("No anchor state tracked for `{display}`."),
            )
        })?;
        (st.anchors.clone(), st.checksums.clone())
    };

    let new_hash = content_checksum(&new_bytes);
    let prev_undo = {
        let store = engine
            .store
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
        let existing = store.get_undo(&tf.path)?;
        store.save_undo(&UndoRecord {
            path: path_key(&tf.path),
            pre_bytes: tf.raw_bytes.clone(),
            post_bytes: new_bytes.clone(),
            pre_anchors: old_anchors.clone(),
            pre_checksums: old_checksums,
            post_hash: new_hash,
            updated_at: now_unix_secs(),
        })?;
        existing
    };

    if let Err(write_err) = atomic_write_file(&tf.path, &new_bytes, Some(&tf.fingerprint)) {
        // Restore previous undo record on write failure.
        if let Ok(store) = engine.store.lock() {
            match prev_undo {
                Some(prev) => {
                    let _ = store.save_undo(&prev);
                }
                None => {
                    let _ = store.clear_undo(&tf.path);
                }
            }
        }
        return Err(write_err);
    }

    let (new_anchors, reclaimed) = {
        let store = engine
            .store
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
        let mut reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        reg.commit_edited_spans(&store, &tf.path, &new_lines, new_hash, spans)?
    };

    let (show_diff, diff_ctx) = engine
        .config
        .lock()
        .map(|c| (c.auto_read, c.diff_context_lines))
        .unwrap_or((true, 1));

    let rendered = render_post_edit_diff(
        &display,
        &tf.lines,
        &old_anchors,
        &new_lines,
        &new_anchors,
        diff_ctx,
        show_diff,
    );

    if !rendered.served_new_indices.is_empty() {
        let mut reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        reg.mark_served(&tf.path, &rendered.served_new_indices);
    }

    let mut all_warnings = warnings;
    if !reclaimed.is_empty() {
        let names: Vec<String> = reclaimed
            .iter()
            .map(|p| engine.host.display_path(p))
            .collect();
        all_warnings.push(format!(
            "[W_ANCHOR_RECLAIMED] Anchor quota reclaimed from: {}.",
            names.join(", ")
        ));
    }

    let mut out_parts = Vec::new();
    if !rendered.diff_text.is_empty() {
        out_parts.push(rendered.diff_text.clone());
    } else if new_bytes.is_empty() {
        let empty_anchor = new_anchors.first().map(String::as_str).unwrap_or("?????");
        out_parts.push(format!(
            "Applied ({verb}) `{display}` (file is now empty; seed via anchor `{empty_anchor}│`)."
        ));
    } else {
        out_parts.push(format!("Applied ({verb}) to `{display}`."));
    }
    if !all_warnings.is_empty() {
        out_parts.push(all_warnings.join("\n"));
    }
    if !hints.is_empty() {
        out_parts.push(hints.join("\n"));
    }

    let final_meta = std::fs::metadata(&tf.path).ok();
    let snapshot_id = final_meta
        .as_ref()
        .map(|m| crate::fs_util::fingerprint_from_meta(&tf.path, m, &new_bytes).id)
        .unwrap_or_else(|| tf.fingerprint.id.clone());

    let structured = json!({
        "kind": "edit",
        "verb": verb,
        "classification": "applied",
        "path": display,
        "text": out_parts.join("\n"),
        "diff": rendered.diff_text,
        "patch": rendered.patch_text,
        "patchTruncated": rendered.patch_truncated,
        "warnings": all_warnings,
        "hints": hints,
        "firstChangedLine": rendered.first_changed_line,
        "snapshotId": snapshot_id,
        "anchors": rendered.live_anchors,
        "anchorsOmitted": rendered.anchors_omitted,
        "metrics": {
            "edits_attempted": 1,
            "edits_noop": 0,
            "warnings": all_warnings.len(),
            "classification": "applied",
            "changed_lines": {
                "first": rendered.first_changed_line,
                "last": rendered.last_changed_line
            },
            "added_lines": rendered.added_lines,
            "removed_lines": rendered.removed_lines
        }
    });

    Ok(ToolOutput::ok_text(out_parts.join("\n"), structured))
}

pub fn execute_replace(
    engine: &HashlineEngine,
    req: &ReplaceRequest,
) -> HashlineResult<ToolOutput> {
    execute_replace_with_warnings(engine, req, Vec::new())
}

pub fn execute_replace_with_warnings(
    engine: &HashlineEngine,
    req: &ReplaceRequest,
    extra_warnings: Vec<String>,
) -> HashlineResult<ToolOutput> {
    let (strict_input, require_path) = engine
        .config
        .lock()
        .map(|c| (c.strict_input, c.require_path))
        .unwrap_or((false, false));

    let expected_path = check_optional_path(engine, req.path.as_deref(), require_path)?;
    let s_from = sanitize_anchor(&req.remove_from, "remove_from", strict_input)?;
    let s_to = sanitize_anchor(&req.remove_to, "remove_to", strict_input)?;
    let s_text = sanitize_edit_text(&req.text, strict_input)?;

    let mut warnings = extra_warnings;
    warnings.extend(s_from.warnings);
    warnings.extend(s_to.warnings);
    warnings.extend(s_text.warnings);

    let (path_from, idx_from) =
        resolve_owned_anchor(engine, &s_from.anchor, expected_path.as_deref())?;
    let (path_to, idx_to) = resolve_owned_anchor(engine, &s_to.anchor, Some(path_from.as_path()))?;
    if path_key(&path_from) != path_key(&path_to) {
        return Err(HashlineError::new(
            ErrorCode::BadRef,
            "`remove_from` and `remove_to` belong to different files.",
        ));
    }

    let mut hints = Vec::new();
    let (start_idx, end_idx) = if idx_from <= idx_to {
        (idx_from, idx_to)
    } else {
        hints.push(format!(
            "[H_RANGE_REVERSED] `remove_from` (line {}) was after `remove_to` (line {}); applied in document order ({}-{}).",
            idx_from + 1,
            idx_to + 1,
            idx_to + 1,
            idx_from + 1
        ));
        (idx_to, idx_from)
    };

    let tf = load_text_file(&path_from)?;
    let is_pure_deletion = s_text.text.is_empty();
    verify_served_range(engine, &tf, start_idx, end_idx, is_pure_deletion)?;

    let (mut eff_start, mut eff_end) = (start_idx, end_idx);
    // Pure deletion preserves edge blank lines unless targeting a single blank line on its own.
    if is_pure_deletion && eff_start < eff_end {
        if tf.lines[eff_start].trim().is_empty() {
            eff_start += 1;
        }
        if eff_end > eff_start && tf.lines[eff_end].trim().is_empty() {
            eff_end -= 1;
        }
    }

    // Detect [H_SEPARATOR_LOST] when a pure deletion removes blank lines between two content lines.
    if is_pure_deletion && eff_start > 0 && eff_end + 1 < tf.lines.len() {
        let all_blank = (eff_start..=eff_end).all(|i| tf.lines[i].trim().is_empty());
        if all_blank
            && !tf.lines[eff_start - 1].trim().is_empty()
            && !tf.lines[eff_end + 1].trim().is_empty()
        {
            let count = eff_end - eff_start + 1;
            hints.push(format!(
                "[H_SEPARATOR_LOST] deletion removed {count} blank line(s) between line {} and line {}.",
                eff_start,
                eff_end + 2
            ));
        }
    }

    let (rep_lines, rep_eols) = parse_edit_payload_lines(&s_text.text, false);
    let (new_lines, new_endings) = splice_lines(&tf, eff_start, eff_end + 1, &rep_lines, &rep_eols);

    let replaced_old = tf.lines[eff_start..=eff_end].to_vec();
    let placeholder_anchors: Vec<String> = vec!["new".to_string(); rep_lines.len()];
    hints.extend(collect_edit_hints(
        "text",
        &replaced_old,
        &rep_lines,
        &placeholder_anchors,
        None,
    ));

    commit_single_file_edit(
        engine,
        "replaced",
        &tf,
        new_lines,
        new_endings,
        &[(eff_start, eff_end + 1, rep_lines.len())],
        warnings,
        hints,
    )
}

pub fn execute_insert(engine: &HashlineEngine, req: &InsertRequest) -> HashlineResult<ToolOutput> {
    let (strict_input, require_path) = engine
        .config
        .lock()
        .map(|c| (c.strict_input, c.require_path))
        .unwrap_or((false, false));

    let direction = match req.direction.trim().to_ascii_lowercase().as_str() {
        "before" => "before",
        "after" => "after",
        other => {
            return Err(HashlineError::new(
                ErrorCode::BadShape,
                format!("Invalid `direction` `{other}`: expected `before` or `after`."),
            ));
        }
    };

    let expected_path = check_optional_path(engine, req.path.as_deref(), require_path)?;
    let s_anchor = sanitize_anchor(&req.anchor, "anchor", strict_input)?;
    let s_text = sanitize_edit_text(&req.text, strict_input)?;

    let mut warnings = Vec::new();
    warnings.extend(s_anchor.warnings);
    warnings.extend(s_text.warnings);

    let (path, idx) = resolve_owned_anchor(engine, &s_anchor.anchor, expected_path.as_deref())?;
    let tf = load_text_file(&path)?;
    verify_served_range(engine, &tf, idx, idx, true)?;

    let (ins_lines, ins_eols) = parse_edit_payload_lines(&s_text.text, true);
    let mut hints = Vec::new();

    // Seeding an empty file replaces the synthetic empty row.
    let (splice_start, splice_end) = if tf.is_empty_file() && idx == 0 {
        (0, 1)
    } else if direction == "before" {
        if idx > 0
            && tf.lines[idx - 1].trim().is_empty()
            && ins_lines
                .first()
                .map(|l| !l.trim().is_empty())
                .unwrap_or(false)
        {
            hints.push(format!(
                "[H_SEPARATOR_MOVED] blank separator above {}│ was displaced; add a blank line before {}│ if unintended.",
                s_anchor.anchor, s_anchor.anchor
            ));
        }
        (idx, idx)
    } else {
        if idx + 1 < tf.lines.len()
            && tf.lines[idx + 1].trim().is_empty()
            && ins_lines
                .last()
                .map(|l| !l.trim().is_empty())
                .unwrap_or(false)
        {
            hints.push(format!(
                "[H_SEPARATOR_MOVED] blank separator below {}│ was displaced; add a blank line after {}│ if unintended.",
                s_anchor.anchor, s_anchor.anchor
            ));
        }
        (idx + 1, idx + 1)
    };

    let (new_lines, new_endings) =
        splice_lines(&tf, splice_start, splice_end, &ins_lines, &ins_eols);
    let placeholder_anchors: Vec<String> = vec!["new".to_string(); ins_lines.len()];
    hints.extend(collect_edit_hints(
        "text",
        &[],
        &ins_lines,
        &placeholder_anchors,
        Some((&s_anchor.anchor, &tf.lines[idx])),
    ));

    commit_single_file_edit(
        engine,
        "inserted",
        &tf,
        new_lines,
        new_endings,
        &[(splice_start, splice_end, ins_lines.len())],
        warnings,
        hints,
    )
}

pub fn splice_lines(
    tf: &TextFile,
    start: usize,
    end_excl: usize,
    insert_lines: &[String],
    insert_explicit_eols: &[Option<String>],
) -> (Vec<String>, Vec<String>) {
    let mut new_lines =
        Vec::with_capacity(tf.lines.len().saturating_sub(end_excl - start) + insert_lines.len());
    let mut new_endings = Vec::with_capacity(new_lines.capacity());

    for i in 0..start {
        new_lines.push(tf.lines[i].clone());
        new_endings.push(tf.line_endings[i].clone());
    }

    // If appending after a last line that lacked a trailing newline, give that preceding line default_eol.
    if !insert_lines.is_empty()
        && start > 0
        && start == tf.lines.len()
        && let Some(last_eol) = new_endings.last_mut()
        && last_eol.is_empty()
    {
        *last_eol = tf.default_eol.clone();
    }

    let replacing_to_eof = end_excl >= tf.lines.len();
    let had_eof_newline = tf.ends_with_newline();

    for (j, line) in insert_lines.iter().enumerate() {
        new_lines.push(line.clone());
        let is_last_inserted = j + 1 == insert_lines.len();
        let eol = match insert_explicit_eols.get(j).and_then(|e| e.clone()) {
            Some(explicit) => explicit,
            None => {
                if !is_last_inserted {
                    tf.default_eol.clone()
                } else if replacing_to_eof {
                    if had_eof_newline {
                        tf.default_eol.clone()
                    } else {
                        String::new()
                    }
                } else {
                    tf.default_eol.clone()
                }
            }
        };
        new_endings.push(eol);
    }

    for i in end_excl..tf.lines.len() {
        new_lines.push(tf.lines[i].clone());
        new_endings.push(tf.line_endings[i].clone());
    }

    if new_lines.is_empty() {
        new_lines.push(String::new());
        new_endings.push(String::new());
    }

    (new_lines, new_endings)
}
