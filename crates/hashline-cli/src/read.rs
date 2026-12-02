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
    pub anchors: Option<bool>,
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
            let (outline_enabled, default_anchors) = engine
                .config
                .lock()
                .map(|c| (c.outline_enabled, c.default_anchors))
                .unwrap_or((true, true));
            let with_anchors = req.anchors.unwrap_or(default_anchors);

            let (anchors, reclaimed) = if with_anchors {
                let store = engine
                    .store
                    .lock()
                    .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
                let mut reg = engine.registry.lock().map_err(|_| {
                    HashlineError::new(ErrorCode::Registry, "Registry lock poisoned")
                })?;
                reg.ensure_file_anchors(&store, &resolved, &tf.lines, tf.fingerprint.content_hash)?
            } else {
                (Vec::new(), Vec::new())
            };

            let start_idx = resolve_read_offset(engine, &resolved, req.offset.as_deref())?;
            let total_lines = tf.lines.len();
            if start_idx >= total_lines {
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
                let line_word = if total_lines == 1 { "line" } else { "lines" };
                let suggestion = if total_lines <= 1 {
                    "Use offset=1 to read from the start.".to_string()
                } else {
                    format!(
                        "Use offset=1 to read from the start or offset={total_lines} for the last line."
                    )
                };
                notices.push(format!(
                    "[Offset {} is past end of file `{display}` ({total_lines} {line_word}). {suggestion}]",
                    start_idx + 1
                ));
                let display_text = notices.join("\n");
                let structured = json!({
                    "kind": "read",
                    "path": display,
                    "anchors": with_anchors,
                    "text": "",
                    "lines": Vec::<AnchorRow>::new(),
                    "totalLines": total_lines,
                    "startLine": start_idx + 1,
                    "nextOffset": None::<String>,
                    "truncated": false,
                    "blockedByLongLine": false,
                    "hadUtf8DecodeErrors": tf.had_utf8_errors,
                    "snapshotId": tf.fingerprint.id,
                    "notices": notices,
                });
                return Ok(ToolOutput::ok_text(display_text, structured));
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
                let raw_line = &tf.lines[idx];
                let anchor_opt = with_anchors.then(|| anchors[idx].as_str());
                let candidate = match anchor_opt {
                    Some(anchor) => format_anchor_row(anchor, raw_line),
                    None => raw_line.clone(),
                };
                let (shown_text, rendered) = if candidate.len() > MAX_READ_BYTES {
                    blocked_by_long_line = true;
                    let marker = format!(
                        "[Line {} is {:.1}KB, exceeds 50.0KB; content not shown. Use bash: sed -n '{}p' {} | head -c 51200]",
                        idx + 1,
                        raw_line.len() as f64 / 1024.0,
                        idx + 1,
                        display
                    );
                    let r = match anchor_opt {
                        Some(anchor) => format_anchor_row(anchor, &marker),
                        None => marker.clone(),
                    };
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
                if with_anchors {
                    served_indices.push(idx);
                }
                rows.push(AnchorRow {
                    line: idx + 1,
                    text: shown_text,
                    anchor: anchor_opt.unwrap_or_default().to_string(),
                    rendered,
                });
                idx += 1;
            }

            if idx < total_lines {
                truncated = true;
            }

            if with_anchors && !served_indices.is_empty() {
                let mut reg = engine.registry.lock().map_err(|_| {
                    HashlineError::new(ErrorCode::Registry, "Registry lock poisoned")
                })?;
                reg.mark_served(&resolved, &served_indices);
            }

            let next_offset = if idx < total_lines {
                Some(if with_anchors {
                    anchors[idx].clone()
                } else {
                    (idx + 1).to_string()
                })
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
                "anchors": with_anchors,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn test_engine(ws: &TempDir, state: &TempDir) -> HashlineEngine {
        HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            Some(ws.path().to_path_buf()),
            true,
            Some(state.path()),
            "read-unit",
        )
        .unwrap()
    }

    #[test]
    fn past_eof_offset_returns_friendly_non_error_notice() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::write(ws.path().join("multi.txt"), "a\nb\nc\n").unwrap();
        fs::write(ws.path().join("single.txt"), "only\n").unwrap();
        let eng = test_engine(&ws, &state);

        let multi = execute_read(
            &eng,
            &ReadRequest {
                path: "multi.txt".into(),
                offset: Some("10".into()),
                limit: None,
                anchors: None,
            },
        )
        .unwrap();
        assert!(!multi.is_error);
        assert_eq!(multi.structured_content["ok"], true);
        assert_eq!(multi.structured_content["kind"], "read");
        assert_eq!(multi.structured_content["totalLines"], 3);
        assert_eq!(multi.structured_content["startLine"], 10);
        assert_eq!(multi.structured_content["truncated"], false);
        assert!(multi.structured_content["nextOffset"].is_null());
        assert_eq!(
            multi.structured_content["lines"].as_array().unwrap().len(),
            0
        );
        let ContentBlock::Text { text } = &multi.content[0] else {
            panic!("expected text block");
        };
        assert!(text.contains("3 lines"));
        assert!(text.contains("offset=1"));
        assert!(text.contains("offset=3"));

        let single = execute_read(
            &eng,
            &ReadRequest {
                path: "single.txt".into(),
                offset: Some("2".into()),
                limit: None,
                anchors: None,
            },
        )
        .unwrap();
        assert!(!single.is_error);
        let ContentBlock::Text { text: stext } = &single.content[0] else {
            panic!("expected text block");
        };
        assert!(stext.contains("1 line)"));
        assert!(stext.contains("offset=1"));
        assert!(!stext.contains("for the last line"));

        // Invalid offsets remain strict errors.
        let zero_err = execute_read(
            &eng,
            &ReadRequest {
                path: "multi.txt".into(),
                offset: Some("0".into()),
                limit: None,
                anchors: None,
            },
        )
        .unwrap_err();
        assert_eq!(zero_err.code, ErrorCode::BadShape);

        let bad_ref = execute_read(
            &eng,
            &ReadRequest {
                path: "multi.txt".into(),
                offset: Some("not-an-anchor".into()),
                limit: None,
                anchors: None,
            },
        )
        .unwrap_err();
        assert_eq!(bad_ref.code, ErrorCode::BadRef);

        let stale = execute_read(
            &eng,
            &ReadRequest {
                path: "multi.txt".into(),
                offset: Some("zzzzz".into()),
                limit: None,
                anchors: None,
            },
        )
        .unwrap_err();
        assert_eq!(stale.code, ErrorCode::StaleAnchor);
    }

    #[test]
    fn unanchored_read_skips_allocations_paginates_by_line_and_honors_precedence() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let mut content = String::new();
        for i in 1..=25 {
            content.push_str(&format!("line-{i}\n"));
        }
        fs::write(ws.path().join("big.txt"), &content).unwrap();
        fs::write(
            ws.path().join("long.txt"),
            format!("{}\n", "x".repeat(60_000)),
        )
        .unwrap();
        let eng = test_engine(&ws, &state);

        // 1. Default config (defaultAnchors=true) overridden by per-call anchors=false.
        let p1 = execute_read(
            &eng,
            &ReadRequest {
                path: "big.txt".into(),
                offset: None,
                limit: Some(10),
                anchors: Some(false),
            },
        )
        .unwrap();
        assert_eq!(p1.structured_content["anchors"], false);
        assert_eq!(p1.structured_content["nextOffset"], "11");
        assert_eq!(p1.structured_content["truncated"], true);
        let ContentBlock::Text { text: p1_text } = &p1.content[0] else {
            panic!("expected text block");
        };
        assert!(
            !p1_text.contains('│'),
            "unexpected anchor prefix:\n{p1_text}"
        );
        assert!(p1_text.starts_with("line-1\nline-2\n"));
        assert!(p1_text.contains("Use offset=11 to continue."));

        // Page 2 using returned numeric nextOffset.
        let p2 = execute_read(
            &eng,
            &ReadRequest {
                path: "big.txt".into(),
                offset: Some("11".into()),
                limit: Some(10),
                anchors: Some(false),
            },
        )
        .unwrap();
        let ContentBlock::Text { text: p2_text } = &p2.content[0] else {
            panic!("expected text block");
        };
        assert!(!p2_text.contains('│'));
        assert!(p2_text.starts_with("line-11\nline-12\n"));
        assert_eq!(p2.structured_content["nextOffset"], "21");

        // Zero anchors should have been allocated in session registry!
        {
            let reg = eng.registry.lock().unwrap();
            assert!(reg.resolve_anchor("aaaaa").is_none());
            assert_eq!(reg.allocated_count(), 0);
        }

        // Long-line >50KB marker in unanchored mode has no anchor prefix.
        let long_out = execute_read(
            &eng,
            &ReadRequest {
                path: "long.txt".into(),
                offset: None,
                limit: None,
                anchors: Some(false),
            },
        )
        .unwrap();
        assert_eq!(long_out.structured_content["blockedByLongLine"], true);
        let ContentBlock::Text { text: long_text } = &long_out.content[0] else {
            panic!("expected text block");
        };
        assert!(!long_text.contains('│'));
        assert!(long_text.starts_with("[Line 1 is "));

        // Out-of-range offset in unanchored mode preserves friendly notice and anchors=false.
        let oor = execute_read(
            &eng,
            &ReadRequest {
                path: "big.txt".into(),
                offset: Some("99".into()),
                limit: None,
                anchors: Some(false),
            },
        )
        .unwrap();
        assert_eq!(oor.structured_content["anchors"], false);
        assert_eq!(eng.registry.lock().unwrap().allocated_count(), 0);

        // 2. Persistent config defaultAnchors=false governs omitted anchors,
        //    while explicit anchors=true overrides it and allocates live anchors.
        eng.update_config_kv(&["defaultAnchors=false".into()], false)
            .unwrap();
        let cfg_off = execute_read(
            &eng,
            &ReadRequest {
                path: "big.txt".into(),
                offset: None,
                limit: Some(3),
                anchors: None,
            },
        )
        .unwrap();
        assert_eq!(cfg_off.structured_content["anchors"], false);
        assert_eq!(eng.registry.lock().unwrap().allocated_count(), 0);

        let override_on = execute_read(
            &eng,
            &ReadRequest {
                path: "big.txt".into(),
                offset: None,
                limit: Some(3),
                anchors: Some(true),
            },
        )
        .unwrap();
        assert_eq!(override_on.structured_content["anchors"], true);
        let ContentBlock::Text { text: on_text } = &override_on.content[0] else {
            panic!("expected text block");
        };
        assert!(on_text.contains('│'));
        assert!(eng.registry.lock().unwrap().allocated_count() > 0);
    }
}
