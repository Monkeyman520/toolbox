use std::fs;

use serde_json::json;

use crate::HashlineEngine;
use crate::diff::render_post_edit_diff;
use crate::error::{ErrorCode, HashlineError, HashlineResult, ToolOutput};
use crate::fs_util::{atomic_write_file, split_lines_preserving_eol};
use crate::hasher::content_checksum;

#[derive(Debug, Clone)]
pub struct UndoRequest {
    pub path: String,
}

pub fn execute_undo(engine: &HashlineEngine, req: &UndoRequest) -> HashlineResult<ToolOutput> {
    let resolved = engine.host.resolve_path(&req.path)?;
    let display = engine.host.display_path(&resolved);

    // Look up undo record FIRST so deleted files can still be restored.
    let undo_rec = {
        let store = engine
            .store
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
        store.get_undo(&resolved)?
    };

    let Some(record) = undo_rec else {
        if !resolved.exists() {
            return Err(HashlineError::new(
                ErrorCode::NotFound,
                format!("Path `{display}` does not exist and has no undo record."),
            ));
        }
        return Err(HashlineError::new(
            ErrorCode::UndoNone,
            format!("No recorded edit to undo for `{display}`."),
        ));
    };

    // If the file still exists on disk, verify it has not been modified externally since the edit.
    let (current_lines, current_anchors) = if resolved.exists() {
        let current_bytes = fs::read(&resolved).map_err(|err| {
            HashlineError::new(
                ErrorCode::Access,
                format!("Failed to read `{display}` for undo check: {err}"),
            )
        })?;
        if content_checksum(&current_bytes) != record.post_hash
            || current_bytes != record.post_bytes
        {
            return Err(HashlineError::new(
                ErrorCode::UndoStale,
                format!(
                    "Cannot undo `{display}`: file was modified after the last hashline edit. Undo record retained until the file matches the edited state again."
                ),
            ));
        }
        let body = if current_bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            &current_bytes[3..]
        } else {
            current_bytes.as_slice()
        };
        let (lines, _, _) = split_lines_preserving_eol(&String::from_utf8_lossy(body));
        let anchors = engine
            .registry
            .lock()
            .ok()
            .and_then(|r| r.file_state(&resolved).map(|s| s.anchors.clone()))
            .unwrap_or_default();
        (lines, anchors)
    } else {
        (Vec::new(), Vec::new())
    };

    atomic_write_file(&resolved, &record.pre_bytes, None)?;

    let pre_body = if record.pre_bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        &record.pre_bytes[3..]
    } else {
        record.pre_bytes.as_slice()
    };
    let (pre_lines, _, _) = split_lines_preserving_eol(&String::from_utf8_lossy(pre_body));
    let pre_hash = content_checksum(&record.pre_bytes);

    let restored_anchors = {
        let store = engine
            .store
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
        let mut reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        let (anchors, _) =
            reg.restore_anchors(&store, &resolved, &pre_lines, pre_hash, &record.pre_anchors)?;
        let _ = store.clear_undo(&resolved);
        anchors
    };

    let (show_diff, diff_ctx) = engine
        .config
        .lock()
        .map(|c| (c.auto_read, c.diff_context_lines))
        .unwrap_or((true, 1));

    let rendered = render_post_edit_diff(
        &display,
        &current_lines,
        &current_anchors,
        &pre_lines,
        &restored_anchors,
        diff_ctx,
        show_diff,
    );

    if !rendered.served_new_indices.is_empty() {
        let mut reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        reg.mark_served(&resolved, &rendered.served_new_indices);
    }

    let text = if rendered.diff_text.is_empty() {
        format!("Reverted `{display}` to pre-edit state.")
    } else {
        format!("Reverted `{display}`:\n{}", rendered.diff_text)
    };

    Ok(ToolOutput::ok_text(
        text.clone(),
        json!({
            "kind": "edit",
            "verb": "undone",
            "classification": "applied",
            "path": display,
            "text": text,
            "diff": rendered.diff_text,
            "patch": rendered.patch_text,
            "patchTruncated": rendered.patch_truncated,
            "warnings": [],
            "hints": [],
            "firstChangedLine": rendered.first_changed_line,
            "anchors": rendered.live_anchors,
            "anchorsOmitted": rendered.anchors_omitted,
            "metrics": {
                "edits_attempted": 1,
                "edits_noop": 0,
                "warnings": 0,
                "classification": "applied",
                "added_lines": rendered.added_lines,
                "removed_lines": rendered.removed_lines
            }
        }),
    ))
}
