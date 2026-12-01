use std::path::PathBuf;

use serde_json::json;

use crate::HashlineEngine;
use crate::edit::{
    check_optional_path, commit_single_file_edit, resolve_owned_anchor, splice_lines,
    verify_served_range,
};
use crate::error::{ErrorCode, HashlineError, HashlineResult, ToolOutput};
use crate::fidelity::sanitize_anchor;
use crate::fs_util::{TextFile, atomic_write_file, load_text_file, reconstruct_bytes};
use crate::hasher::content_checksum;
use crate::store::{UndoRecord, now_unix_secs, path_key};

#[derive(Debug, Clone)]
pub struct CopyMoveRequest {
    pub source_from: String,
    pub source_to: String,
    pub anchor: String,
    pub direction: String,
    pub path: Option<String>,
}

pub fn execute_copy(engine: &HashlineEngine, req: &CopyMoveRequest) -> HashlineResult<ToolOutput> {
    execute_transfer(engine, req, false)
}

pub fn execute_move(engine: &HashlineEngine, req: &CopyMoveRequest) -> HashlineResult<ToolOutput> {
    execute_transfer(engine, req, true)
}

fn execute_transfer(
    engine: &HashlineEngine,
    req: &CopyMoveRequest,
    is_move: bool,
) -> HashlineResult<ToolOutput> {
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
    let s_from = sanitize_anchor(&req.source_from, "source_from", strict_input)?;
    let s_to = sanitize_anchor(&req.source_to, "source_to", strict_input)?;
    let s_anchor = sanitize_anchor(&req.anchor, "anchor", strict_input)?;

    let mut warnings = Vec::new();
    warnings.extend(s_from.warnings);
    warnings.extend(s_to.warnings);
    warnings.extend(s_anchor.warnings);

    let (src_path_from, idx_from) = resolve_owned_anchor(engine, &s_from.anchor, None)?;
    let (src_path_to, idx_to) =
        resolve_owned_anchor(engine, &s_to.anchor, Some(src_path_from.as_path()))?;
    if path_key(&src_path_from) != path_key(&src_path_to) {
        return Err(HashlineError::new(
            ErrorCode::BadRef,
            "`source_from` and `source_to` belong to different files.",
        ));
    }
    let (dst_path, dst_idx) = resolve_owned_anchor(engine, &s_anchor.anchor, None)?;

    if let Some(exp) = expected_path.as_deref() {
        let ek = path_key(exp);
        if ek != path_key(&src_path_from) && ek != path_key(&dst_path) {
            return Err(HashlineError::new(
                ErrorCode::StaleAnchor,
                format!(
                    "`path` `{}` matches neither source `{}` nor destination `{}`.",
                    engine.host.display_path(exp),
                    engine.host.display_path(&src_path_from),
                    engine.host.display_path(&dst_path),
                ),
            ));
        }
    }

    let mut hints = Vec::new();
    let (src_start, src_end) = if idx_from <= idx_to {
        (idx_from, idx_to)
    } else {
        hints.push(format!(
            "[H_RANGE_REVERSED] `source_from` (line {}) was after `source_to` (line {}); applied in document order.",
            idx_from + 1,
            idx_to + 1
        ));
        (idx_to, idx_from)
    };

    let same_file = path_key(&src_path_from) == path_key(&dst_path);
    let src_tf = load_text_file(&src_path_from)?;
    // Source boundary anchors verified; interior transferred verbatim.
    verify_served_range(engine, &src_tf, src_start, src_end, true)?;

    let block_lines: Vec<String> = src_tf.lines[src_start..=src_end].to_vec();
    let block_eols: Vec<Option<String>> = src_tf.line_endings[src_start..=src_end]
        .iter()
        .map(|e| if e.is_empty() { None } else { Some(e.clone()) })
        .collect();

    if same_file {
        verify_served_range(engine, &src_tf, dst_idx, dst_idx, true)?;
        let insert_pos = if direction == "before" {
            dst_idx
        } else {
            dst_idx + 1
        };

        if !is_move {
            // Within one file, copy insertion point must fall at or before src_start or at/after src_end + 1.
            if insert_pos > src_start && insert_pos <= src_end {
                return Err(HashlineError::new(
                    ErrorCode::BadShape,
                    "Destination anchor falls strictly inside the copied source range.",
                ));
            }
            let (new_lines, new_endings) =
                splice_lines(&src_tf, insert_pos, insert_pos, &block_lines, &block_eols);
            return commit_single_file_edit(
                engine,
                "copied",
                &src_tf,
                new_lines,
                new_endings,
                &[(insert_pos, insert_pos, block_lines.len())],
                warnings,
                hints,
            );
        } else {
            // Within one file, move destination must sit outside the source range.
            if dst_idx >= src_start && dst_idx <= src_end {
                return Err(HashlineError::new(
                    ErrorCode::BadShape,
                    "Destination anchor falls inside the moved source range.",
                ));
            }
            // Moving a range directly adjacent to its own current position is a no-op.
            if insert_pos == src_start || insert_pos == src_end + 1 {
                return commit_single_file_edit(
                    engine,
                    "moved",
                    &src_tf,
                    src_tf.lines.clone(),
                    src_tf.line_endings.clone(),
                    &[],
                    warnings,
                    hints,
                );
            }

            let (new_lines, new_endings, spans) = build_same_file_move(
                &src_tf,
                src_start,
                src_end,
                insert_pos,
                &block_lines,
                &block_eols,
            );
            return commit_single_file_edit(
                engine,
                "moved",
                &src_tf,
                new_lines,
                new_endings,
                &spans,
                warnings,
                hints,
            );
        }
    }

    // Cross-file copy or move.
    let dst_tf = load_text_file(&dst_path)?;
    verify_served_range(engine, &dst_tf, dst_idx, dst_idx, true)?;

    let (dst_splice_start, dst_splice_end) = if dst_tf.is_empty_file() && dst_idx == 0 {
        (0, 1)
    } else if direction == "before" {
        (dst_idx, dst_idx)
    } else {
        (dst_idx + 1, dst_idx + 1)
    };

    let (mut dst_new_lines, mut dst_new_endings) = splice_lines(
        &dst_tf,
        dst_splice_start,
        dst_splice_end,
        &block_lines,
        &block_eols,
    );
    // Preserve destination EOF newline state when destination was non-empty.
    if !dst_tf.is_empty_file() {
        let had_eof = dst_tf.ends_with_newline();
        if let Some(last) = dst_new_endings.last_mut() {
            if !had_eof {
                last.clear();
            } else if last.is_empty() {
                *last = dst_tf.default_eol.clone();
            }
        }
    }

    if !is_move {
        return commit_single_file_edit(
            engine,
            "copied",
            &dst_tf,
            dst_new_lines,
            dst_new_endings,
            &[(dst_splice_start, dst_splice_end, block_lines.len())],
            warnings,
            hints,
        );
    }

    // Cross-file move: remove range from source AND write destination, recording one undo entry per file.
    let (src_new_lines, src_new_endings) = splice_lines(&src_tf, src_start, src_end + 1, &[], &[]);
    let src_new_bytes = if src_start == 0 && src_end + 1 == src_tf.lines.len() {
        // Removing every line leaves source file empty (preserving BOM if present).
        if src_tf.bom {
            vec![0xEF, 0xBB, 0xBF]
        } else {
            Vec::new()
        }
    } else {
        reconstruct_bytes(&src_new_lines, &src_new_endings, src_tf.bom)
    };

    let (src_old_anchors, src_old_checksums) = {
        let reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        let st = reg.file_state(&src_tf.path).ok_or_else(|| {
            HashlineError::new(ErrorCode::Registry, "Source anchor state missing.")
        })?;
        (st.anchors.clone(), st.checksums.clone())
    };
    let src_new_hash = content_checksum(&src_new_bytes);
    let prev_src_undo = {
        let store = engine
            .store
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
        let prev = store.get_undo(&src_tf.path)?;
        store.save_undo(&UndoRecord {
            path: path_key(&src_tf.path),
            pre_bytes: src_tf.raw_bytes.clone(),
            post_bytes: src_new_bytes.clone(),
            pre_anchors: src_old_anchors,
            pre_checksums: src_old_checksums,
            post_hash: src_new_hash,
            updated_at: now_unix_secs(),
        })?;
        prev
    };

    // Commit destination first via commit_single_file_edit.
    if dst_new_lines.is_empty() {
        dst_new_lines.push(String::new());
        dst_new_endings.push(String::new());
    }
    let dst_res = commit_single_file_edit(
        engine,
        "moved",
        &dst_tf,
        dst_new_lines,
        dst_new_endings,
        &[(dst_splice_start, dst_splice_end, block_lines.len())],
        warnings,
        hints,
    );

    let mut dst_out = match dst_res {
        Ok(o) => o,
        Err(err) => {
            if let Ok(store) = engine.store.lock() {
                match prev_src_undo {
                    Some(prev) => {
                        let _ = store.save_undo(&prev);
                    }
                    None => {
                        let _ = store.clear_undo(&src_tf.path);
                    }
                }
            }
            return Err(err);
        }
    };

    if let Err(src_err) = atomic_write_file(&src_tf.path, &src_new_bytes, Some(&src_tf.fingerprint))
    {
        if let Ok(store) = engine.store.lock() {
            match prev_src_undo {
                Some(prev) => {
                    let _ = store.save_undo(&prev);
                }
                None => {
                    let _ = store.clear_undo(&src_tf.path);
                }
            }
        }
        return Err(src_err);
    }

    // Update source anchors in registry.
    {
        let store = engine
            .store
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
        let mut reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        let _ = reg.commit_edited_spans(
            &store,
            &src_tf.path,
            &src_new_lines,
            src_new_hash,
            &[(src_start, src_end + 1, 0)],
        )?;
    }

    let src_disp = engine.host.display_path(&src_tf.path);
    if let Some(obj) = dst_out.structured_content.as_object_mut() {
        obj.insert("sourcePath".to_string(), json!(src_disp));
    }

    Ok(dst_out)
}

type MoveComposition = (Vec<String>, Vec<String>, Vec<(usize, usize, usize)>);

fn build_same_file_move(
    tf: &TextFile,
    src_start: usize,
    src_end: usize,
    insert_pos: usize,
    block_lines: &[String],
    block_eols: &[Option<String>],
) -> MoveComposition {
    let block_len = block_lines.len();
    let had_eof = tf.ends_with_newline();
    let mut new_lines = Vec::with_capacity(tf.lines.len());
    let mut new_endings = Vec::with_capacity(tf.lines.len());

    let push_block = |nl: &mut Vec<String>, ne: &mut Vec<String>| {
        for (i, l) in block_lines.iter().enumerate() {
            nl.push(l.clone());
            ne.push(
                block_eols
                    .get(i)
                    .and_then(|e| e.clone())
                    .unwrap_or_else(|| tf.default_eol.clone()),
            );
        }
    };

    let spans = if insert_pos < src_start {
        for i in 0..insert_pos {
            new_lines.push(tf.lines[i].clone());
            new_endings.push(tf.line_endings[i].clone());
        }
        push_block(&mut new_lines, &mut new_endings);
        for i in insert_pos..src_start {
            new_lines.push(tf.lines[i].clone());
            new_endings.push(tf.line_endings[i].clone());
        }
        for i in (src_end + 1)..tf.lines.len() {
            new_lines.push(tf.lines[i].clone());
            new_endings.push(tf.line_endings[i].clone());
        }
        vec![
            (insert_pos, insert_pos, block_len),
            (src_start, src_end + 1, 0),
        ]
    } else {
        for i in 0..src_start {
            new_lines.push(tf.lines[i].clone());
            new_endings.push(tf.line_endings[i].clone());
        }
        for i in (src_end + 1)..insert_pos {
            new_lines.push(tf.lines[i].clone());
            new_endings.push(tf.line_endings[i].clone());
        }
        push_block(&mut new_lines, &mut new_endings);
        for i in insert_pos..tf.lines.len() {
            new_lines.push(tf.lines[i].clone());
            new_endings.push(tf.line_endings[i].clone());
        }
        vec![
            (src_start, src_end + 1, 0),
            (insert_pos, insert_pos, block_len),
        ]
    };

    // Ensure non-last lines have EOL and EOF newline matches original file.
    let total = new_endings.len();
    for (i, eol) in new_endings.iter_mut().enumerate() {
        if i + 1 < total && eol.is_empty() {
            *eol = tf.default_eol.clone();
        }
    }
    if let Some(last) = new_endings.last_mut() {
        if !had_eof {
            last.clear();
        } else if last.is_empty() {
            *last = tf.default_eol.clone();
        }
    }

    (new_lines, new_endings, spans)
}

#[allow(dead_code)]
fn _unused_pathbuf_marker(_: PathBuf) {}
