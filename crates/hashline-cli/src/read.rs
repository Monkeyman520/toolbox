use base64::Engine as _;
use serde_json::json;

use crate::HashlineEngine;
use crate::anchor_table::is_ascii_letter_anchor;
use crate::error::{
    AnchorRow, ContentBlock, ErrorCode, HashlineError, HashlineResult, ToolOutput,
    format_anchor_row,
};
use crate::fs_util::{LoadedFile, load_file};

pub const MAX_READ_LINES: usize = 2_000;
pub const MAX_READ_BYTES: usize = 50 * 1024;

#[derive(Debug, Clone)]
pub struct ReadRequest {
    pub path: String,
    pub offset: Option<String>,
    pub limit: Option<usize>,
}

pub fn execute_read(engine: &HashlineEngine, req: &ReadRequest) -> HashlineResult<ToolOutput> {
    let resolved = engine.host.resolve_path(&req.path)?;
    let display = engine.host.display_path(&resolved);

    match load_file(&resolved, true)? {
        LoadedFile::Image {
            mime_type, bytes, ..
        } => {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let note = format!(
                "Image file `{display}` ({mime_type}, {} bytes).",
                bytes.len()
            );
            let structured = json!({
                "kind": "read",
                "type": "image",
                "path": display,
                "mimeType": mime_type,
                "data": b64,
                "note": note,
            });
            Ok(ToolOutput::ok_blocks(
                vec![
                    ContentBlock::Image {
                        data: b64,
                        mime_type,
                    },
                    ContentBlock::Text { text: note },
                ],
                structured,
            ))
        }
        LoadedFile::Text(tf) => {
            let outline_enabled = engine
                .config
                .lock()
                .map(|c| c.outline_enabled)
                .unwrap_or(true);

            let (anchors, reclaimed) = {
                let store = engine
                    .store
                    .lock()
                    .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
                let mut reg = engine.registry.lock().map_err(|_| {
                    HashlineError::new(ErrorCode::Registry, "Registry lock poisoned")
                })?;
                reg.ensure_file_anchors(&store, &resolved, &tf.lines, tf.fingerprint.content_hash)?
            };

            let start_idx = resolve_read_offset(engine, &resolved, req.offset.as_deref())?;
            let total_lines = tf.lines.len();
            if start_idx >= total_lines {
                return Err(HashlineError::new(
                    ErrorCode::BadShape,
                    format!(
                        "Offset {} is past end of file `{display}` ({total_lines} lines).",
                        start_idx + 1
                    ),
                ));
            }

            let max_lines = req.limit.unwrap_or(MAX_READ_LINES).min(MAX_READ_LINES);
            let mut rows = Vec::new();
            let mut raw_window_lines = Vec::new();
            let mut rendered_lines = Vec::new();
            let mut served_indices = Vec::new();
            let mut bytes_used = 0usize;
            let mut truncated = false;
            let mut blocked_by_long_line = false;

            let end_bound = (start_idx + max_lines).min(total_lines);
            let mut idx = start_idx;
            while idx < end_bound {
                let anchor = &anchors[idx];
                let raw_line = &tf.lines[idx];
                let candidate = format_anchor_row(anchor, raw_line);
                let (shown_text, rendered) = if candidate.len() > MAX_READ_BYTES {
                    blocked_by_long_line = true;
                    let marker = format!(
                        "[Line {} is {:.1}KB, exceeds 50.0KB; content not shown. Use bash: sed -n '{}p' {} | head -c 51200]",
                        idx + 1,
                        raw_line.len() as f64 / 1024.0,
                        idx + 1,
                        display
                    );
                    let r = format_anchor_row(anchor, &marker);
                    (marker, r)
                } else {
                    (raw_line.clone(), candidate)
                };

                if !rendered_lines.is_empty() && bytes_used + rendered.len() + 1 > MAX_READ_BYTES {
                    truncated = true;
                    break;
                }

                bytes_used += rendered.len() + 1;
                rendered_lines.push(rendered.clone());
                raw_window_lines.push(raw_line.clone());
                served_indices.push(idx);
                rows.push(AnchorRow {
                    line: idx + 1,
                    text: shown_text,
                    anchor: anchor.clone(),
                    rendered,
                });
                idx += 1;
            }

            if idx < total_lines {
                truncated = true;
            }

            {
                let mut reg = engine.registry.lock().map_err(|_| {
                    HashlineError::new(ErrorCode::Registry, "Registry lock poisoned")
                })?;
                reg.mark_served(&resolved, &served_indices);
            }

            let next_offset = if idx < total_lines {
                Some(anchors[idx].clone())
            } else {
                None
            };

            let mut notices = Vec::new();
            if tf.had_utf8_errors {
                notices.push(
                    "Note: file contained invalid UTF-8 bytes shown as U+FFFD; editing will rewrite it as UTF-8."
                        .to_string(),
                );
            }
            if !reclaimed.is_empty() {
                let names: Vec<String> = reclaimed
                    .iter()
                    .map(|p| engine.host.display_path(p))
                    .collect();
                notices.push(format!(
                    "[W_ANCHOR_RECLAIMED] Anchor quota reclaimed from: {}. Read those files again before editing.",
                    names.join(", ")
                ));
            }
            if let Some(ref next) = next_offset {
                let last_shown = start_idx + rows.len();
                let mut hint = format!(
                    "[Showing lines {}-{last_shown} of {total_lines}. Use offset={next} to continue.]",
                    start_idx + 1
                );
                if outline_enabled {
                    hint.push_str(" Use `outline` for a structural overview.");
                }
                notices.push(hint);
            }

            let mut display_text = rendered_lines.join("\n");
            if !notices.is_empty() {
                if !display_text.is_empty() {
                    display_text.push('\n');
                }
                display_text.push_str(&notices.join("\n"));
            }

            let raw_text = raw_window_lines.join("\n");
            let structured = json!({
                "kind": "read",
                "path": display,
                "text": raw_text,
                "lines": rows,
                "totalLines": total_lines,
                "startLine": start_idx + 1,
                "nextOffset": next_offset,
                "truncated": truncated,
                "blockedByLongLine": blocked_by_long_line,
                "hadUtf8DecodeErrors": tf.had_utf8_errors,
                "snapshotId": tf.fingerprint.id,
                "notices": notices,
            });

            Ok(ToolOutput::ok_text(display_text, structured))
        }
    }
}

fn resolve_read_offset(
    engine: &HashlineEngine,
    target_path: &std::path::Path,
    offset: Option<&str>,
) -> HashlineResult<usize> {
    let Some(raw) = offset else {
        return Ok(0);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    if let Ok(line_num) = trimmed.parse::<usize>() {
        if line_num == 0 {
            return Err(HashlineError::new(
                ErrorCode::BadShape,
                "Line `offset` is 1-indexed and must be >= 1.",
            ));
        }
        return Ok(line_num - 1);
    }
    if is_ascii_letter_anchor(trimmed) {
        // `read` lowercases case-only anchor offsets silently (per upstream spec).
        let lower = trimmed.to_ascii_lowercase();
        let reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        let Some(owner) = reg.resolve_anchor(&lower) else {
            return Err(HashlineError::new(
                ErrorCode::StaleAnchor,
                format!(
                    "Anchor `{lower}` is stale or was never served in this session; call read with a line number."
                ),
            ));
        };
        if crate::store::path_key(&owner.path) != crate::store::path_key(target_path) {
            return Err(HashlineError::new(
                ErrorCode::StaleAnchor,
                format!(
                    "Anchor `{lower}` belongs to `{}` rather than `{}`.",
                    engine.host.display_path(&owner.path),
                    engine.host.display_path(target_path)
                ),
            ));
        }
        return Ok(owner.line_idx);
    }
    Err(HashlineError::new(
        ErrorCode::BadRef,
        format!("Invalid `offset` `{raw}`: expected a 1-based line number or a 5-char anchor."),
    ))
}
