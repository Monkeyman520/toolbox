use serde_json::json;

use crate::HashlineEngine;
use crate::config::AutoReadWriteMode;
use crate::error::{
    AnchorRow, ErrorCode, HashlineError, HashlineResult, ToolOutput, format_anchor_row,
};
use crate::fidelity::detect_write_hash_echo;
use crate::fs_util::{atomic_write_file, split_lines_preserving_eol};
use crate::hasher::content_checksum;
use crate::read::{MAX_READ_BYTES, MAX_READ_LINES};

#[derive(Debug, Clone)]
pub struct WriteRequest {
    pub path: String,
    pub content: String,
}

pub fn execute_write(engine: &HashlineEngine, req: &WriteRequest) -> HashlineResult<ToolOutput> {
    if req.content.contains('\0') {
        return Err(HashlineError::new(
            ErrorCode::BadShape,
            "Write `content` contains a NUL byte (U+0000); refusing to write binary data via hashline write.",
        ));
    }

    if let Some((line_no, preview)) = detect_write_hash_echo(&req.content) {
        return Err(HashlineError::with_details(
            ErrorCode::WriteHashEcho,
            format!(
                "Write refused: line {line_no} echoes a served anchor/diff/grep row (`{preview}`). Remove copied anchors and retry; file left untouched."
            ),
            json!({ "line": line_no, "preview": preview }),
        ));
    }

    let resolved = engine.host.resolve_path(&req.path)?;
    let display = engine.host.display_path(&resolved);
    let bytes = req.content.as_bytes();

    atomic_write_file(&resolved, bytes, None)?;

    // A successful write clears per-file undo history and old anchor claims.
    {
        let store = engine
            .store
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
        let _ = store.clear_undo(&resolved);
        let _ = store.delete_snapshot(&resolved);
    }
    {
        let mut reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        reg.free_path(&resolved);
    }

    let mode = engine
        .config
        .lock()
        .map(|c| c.auto_read_write)
        .unwrap_or(AutoReadWriteMode::Full);

    let (lines, _, _) = split_lines_preserving_eol(&req.content);
    let total_lines = lines.len();

    match mode {
        AutoReadWriteMode::Off => {
            let msg = format!("Wrote `{display}` ({} bytes).", bytes.len());
            Ok(ToolOutput::ok_text(
                msg.clone(),
                json!({
                    "kind": "write",
                    "path": display,
                    "bytesWritten": bytes.len(),
                    "totalLines": total_lines,
                    "autoReadWrite": "off",
                    "lines": [],
                    "text": msg,
                }),
            ))
        }
        AutoReadWriteMode::Summary => {
            let msg = format!(
                "Wrote `{display}` ({total_lines} lines, {} bytes). Call `read` to obtain anchors before editing.",
                bytes.len()
            );
            Ok(ToolOutput::ok_text(
                msg.clone(),
                json!({
                    "kind": "write",
                    "path": display,
                    "bytesWritten": bytes.len(),
                    "totalLines": total_lines,
                    "autoReadWrite": "summary",
                    "lines": [],
                    "text": msg,
                }),
            ))
        }
        AutoReadWriteMode::Full => {
            let content_hash = content_checksum(bytes);
            let (anchors, reclaimed) = {
                let store = engine
                    .store
                    .lock()
                    .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
                let mut reg = engine.registry.lock().map_err(|_| {
                    HashlineError::new(ErrorCode::Registry, "Registry lock poisoned")
                })?;
                reg.ensure_file_anchors(&store, &resolved, &lines, content_hash)?
            };

            let mut rendered_lines = Vec::new();
            let mut rows = Vec::new();
            let mut served_indices = Vec::new();
            let mut used_bytes = 0usize;
            let mut truncated = false;

            for (idx, line) in lines.iter().enumerate().take(MAX_READ_LINES) {
                let anchor = &anchors[idx];
                let candidate = format_anchor_row(anchor, line);
                let (shown_text, rendered) = if candidate.len() > MAX_READ_BYTES {
                    let marker = format!(
                        "[Line {} is {:.1}KB, exceeds 50.0KB; content not shown]",
                        idx + 1,
                        line.len() as f64 / 1024.0
                    );
                    let r = format_anchor_row(anchor, &marker);
                    (marker, r)
                } else {
                    (line.clone(), candidate)
                };

                if !rendered_lines.is_empty() && used_bytes + rendered.len() + 1 > MAX_READ_BYTES {
                    truncated = true;
                    break;
                }
                used_bytes += rendered.len() + 1;
                rendered_lines.push(rendered.clone());
                served_indices.push(idx);
                rows.push(AnchorRow {
                    line: idx + 1,
                    text: shown_text,
                    anchor: anchor.clone(),
                    rendered,
                });
            }
            if rows.len() < total_lines {
                truncated = true;
            }

            {
                let mut reg = engine.registry.lock().map_err(|_| {
                    HashlineError::new(ErrorCode::Registry, "Registry lock poisoned")
                })?;
                reg.mark_served(&resolved, &served_indices);
            }

            let mut out_text = format!(
                "Wrote `{display}` ({total_lines} lines, {} bytes):\n{}",
                bytes.len(),
                rendered_lines.join("\n")
            );
            if truncated && let Some(next_anchor) = anchors.get(rows.len()) {
                out_text.push_str(&format!(
                        "\n[Showing lines 1-{} of {total_lines}. Use offset={next_anchor} to continue.]",
                        rows.len()
                    ));
            }
            if !reclaimed.is_empty() {
                let names: Vec<String> = reclaimed
                    .iter()
                    .map(|p| engine.host.display_path(p))
                    .collect();
                out_text.push_str(&format!(
                    "\n[W_ANCHOR_RECLAIMED] Anchor quota reclaimed from: {}.",
                    names.join(", ")
                ));
            }

            Ok(ToolOutput::ok_text(
                out_text,
                json!({
                    "kind": "write",
                    "path": display,
                    "bytesWritten": bytes.len(),
                    "totalLines": total_lines,
                    "autoReadWrite": "full",
                    "truncated": truncated,
                    "lines": rows,
                }),
            ))
        }
    }
}
