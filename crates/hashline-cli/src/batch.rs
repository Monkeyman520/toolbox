use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::HashlineEngine;
use crate::edit::{
    check_optional_path, commit_single_file_edit, resolve_owned_anchor, verify_served_range,
};
use crate::error::{ErrorCode, HashlineError, HashlineResult, ToolOutput};
use crate::fidelity::{
    RangeAliasTool, normalize_range_pair_args, parse_edit_payload_lines, sanitize_anchor,
    sanitize_edit_text,
};
use crate::fs_util::{TextFile, atomic_write_file, load_text_file, reconstruct_bytes};
use crate::hasher::content_checksum;
use crate::replace_match::{
    find_embedded_violation, normalize_match_needle, normalize_replacement_lines,
};
use crate::store::{UndoRecord, now_unix_secs, path_key};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BatchOp {
    Replace {
        remove_from: String,
        remove_to: String,
        text: String,
        #[serde(default)]
        path: Option<String>,
    },
    ReplaceMatch {
        replace_from: String,
        replace_to: String,
        #[serde(rename = "match")]
        needle: String,
        replacement: String,
        #[serde(default, rename = "allowEmbeddedMatch")]
        allow_embedded_match: bool,
        #[serde(default)]
        path: Option<String>,
    },
    Insert {
        anchor: String,
        direction: String,
        text: String,
        #[serde(default)]
        path: Option<String>,
    },
    Copy {
        source_from: String,
        source_to: String,
        anchor: String,
        direction: String,
        #[serde(default)]
        path: Option<String>,
    },
    Move {
        source_from: String,
        source_to: String,
        anchor: String,
        direction: String,
        #[serde(default)]
        path: Option<String>,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct BatchRequest {
    pub operations: Vec<BatchOp>,
}

#[derive(Debug, Clone)]
enum PlannedEditKind {
    /// Replaces `[start..end_excl)` with `(lines, eols)`.
    ReplaceRange {
        start: usize,
        end_excl: usize,
        lines: Vec<String>,
        eols: Vec<Option<String>>,
    },
    /// Inserts before or after `anchor_idx` (multiple ops sharing `(anchor_idx, is_before)` coalesce in order).
    InsertEdge {
        anchor_idx: usize,
        is_before: bool,
        lines: Vec<String>,
        eols: Vec<Option<String>>,
    },
}

#[derive(Debug, Clone)]
struct PlannedEdit {
    op_index: usize,
    dst_path: PathBuf,
    kind: PlannedEditKind,
    warnings: Vec<String>,
    hints: Vec<String>,
    cross_file_move_source: Option<(PathBuf, usize, usize)>,
}

/// Parse a JSON batch payload (`{ "operations": [...] }`, or optionally a bare `[...]` array)
/// while applying the same parameter-alias normalization, conflict checks, and `replace`→`replace_match`
/// misdirected-call guidance used by top-level MCP tools.
pub fn parse_batch_value(
    raw: &Value,
    strict_input: bool,
    allow_bare_array: bool,
) -> HashlineResult<(BatchRequest, Vec<Vec<String>>)> {
    let ops_arr = if let Some(arr) = raw.get("operations").and_then(Value::as_array) {
        arr
    } else if allow_bare_array {
        raw.as_array().ok_or_else(|| {
            HashlineError::new(
                ErrorCode::BadShape,
                "Batch input must be JSON `{ \"operations\": [...] }` or a JSON array of operations.",
            )
        })?
    } else {
        return Err(HashlineError::new(
            ErrorCode::BadShape,
            "Missing or invalid `operations` array in `batch`.",
        ));
    };

    let mut operations = Vec::with_capacity(ops_arr.len());
    let mut op_warnings = Vec::with_capacity(ops_arr.len());

    for (idx, op_val) in ops_arr.iter().enumerate() {
        let prefix = format!("Batch op #{}: ", idx + 1);
        let obj = op_val.as_object().ok_or_else(|| {
            HashlineError::new(
                ErrorCode::BadShape,
                format!("{prefix}operation must be a JSON object."),
            )
        })?;
        let op_name = obj.get("op").and_then(Value::as_str).ok_or_else(|| {
            HashlineError::new(
                ErrorCode::BadShape,
                format!("{prefix}missing or non-string required field `op`."),
            )
        })?;

        match op_name {
            "replace" => {
                let norm =
                    normalize_range_pair_args(obj, RangeAliasTool::Replace, strict_input, &prefix)?;
                let text = match obj.get("text") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Array(arr)) => arr
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => {
                        return Err(HashlineError::new(
                            ErrorCode::BadShape,
                            format!("{prefix}missing or invalid `text` field (expected string)."),
                        ));
                    }
                };
                let path = obj.get("path").and_then(Value::as_str).map(String::from);
                operations.push(BatchOp::Replace {
                    remove_from: norm.from,
                    remove_to: norm.to,
                    text,
                    path,
                });
                op_warnings.push(norm.warnings);
            }
            "replace_match" => {
                let norm = normalize_range_pair_args(
                    obj,
                    RangeAliasTool::ReplaceMatch,
                    strict_input,
                    &prefix,
                )?;
                let needle = obj
                    .get("match")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .ok_or_else(|| {
                        HashlineError::new(
                            ErrorCode::BadShape,
                            format!("{prefix}missing or non-string required field `match`."),
                        )
                    })?;
                let replacement = obj
                    .get("replacement")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .ok_or_else(|| {
                        HashlineError::new(
                            ErrorCode::BadShape,
                            format!("{prefix}missing or non-string required field `replacement`."),
                        )
                    })?;
                let allow_embedded_match = obj
                    .get("allowEmbeddedMatch")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let path = obj.get("path").and_then(Value::as_str).map(String::from);
                operations.push(BatchOp::ReplaceMatch {
                    replace_from: norm.from,
                    replace_to: norm.to,
                    needle,
                    replacement,
                    allow_embedded_match,
                    path,
                });
                op_warnings.push(norm.warnings);
            }
            _ => {
                let parsed: BatchOp = serde_json::from_value(op_val.clone()).map_err(|err| {
                    HashlineError::new(
                        ErrorCode::BadShape,
                        format!("Invalid `batch.operations` payload ({prefix}{err})"),
                    )
                })?;
                operations.push(parsed);
                op_warnings.push(Vec::new());
            }
        }
    }

    Ok((BatchRequest { operations }, op_warnings))
}

pub fn execute_batch(engine: &HashlineEngine, req: &BatchRequest) -> HashlineResult<ToolOutput> {
    execute_batch_with_warnings(engine, req, &[])
}

pub fn execute_batch_with_warnings(
    engine: &HashlineEngine,
    req: &BatchRequest,
    op_pre_warnings: &[Vec<String>],
) -> HashlineResult<ToolOutput> {
    if req.operations.is_empty() {
        return Err(HashlineError::new(
            ErrorCode::BadShape,
            "`operations` must contain at least one edit operation.",
        ));
    }

    let (strict_input, require_path) = engine
        .config
        .lock()
        .map(|c| (c.strict_input, c.require_path))
        .unwrap_or((false, false));

    // Step 1: Load pre-batch snapshots of every touched file & validate every op against pre-batch state.
    let mut loaded_files: HashMap<String, TextFile> = HashMap::new();
    let mut planned: Vec<PlannedEdit> = Vec::with_capacity(req.operations.len());

    let mut load_cached = |p: &PathBuf| -> HashlineResult<TextFile> {
        let k = path_key(p);
        if let Some(tf) = loaded_files.get(&k) {
            return Ok(tf.clone());
        }
        let tf = load_text_file(p)?;
        loaded_files.insert(k, tf.clone());
        Ok(tf)
    };

    for (op_idx, op) in req.operations.iter().enumerate() {
        match op {
            BatchOp::Replace {
                remove_from,
                remove_to,
                text,
                path,
            } => {
                let exp = check_optional_path(engine, path.as_deref(), require_path)?;
                let sf = sanitize_anchor(remove_from, "remove_from", strict_input)?;
                let st = sanitize_anchor(remove_to, "remove_to", strict_input)?;
                let stext = sanitize_edit_text(text, strict_input)?;
                let mut warnings = op_pre_warnings.get(op_idx).cloned().unwrap_or_default();
                warnings.extend(sf.warnings);
                warnings.extend(st.warnings);
                warnings.extend(stext.warnings);

                let (pf, idx_f) = resolve_owned_anchor(engine, &sf.anchor, exp.as_deref())?;
                let (pt, idx_t) = resolve_owned_anchor(engine, &st.anchor, Some(&pf))?;
                if path_key(&pf) != path_key(&pt) {
                    return Err(HashlineError::new(
                        ErrorCode::BadRef,
                        format!(
                            "Batch op #{}: `remove_from` and `remove_to` belong to different files.",
                            op_idx + 1
                        ),
                    ));
                }
                let mut hints = Vec::new();
                let (start, end) = if idx_f <= idx_t {
                    (idx_f, idx_t)
                } else {
                    hints.push(format!(
                        "[H_RANGE_REVERSED] Batch op #{}: applied range in document order.",
                        op_idx + 1
                    ));
                    (idx_t, idx_f)
                };
                let tf = load_cached(&pf)?;
                let is_del = stext.text.is_empty();
                verify_served_range(engine, &tf, start, end, is_del)?;

                let (mut eff_start, mut eff_end) = (start, end);
                if is_del && eff_start < eff_end {
                    if tf.lines[eff_start].trim().is_empty() {
                        eff_start += 1;
                    }
                    if eff_end > eff_start && tf.lines[eff_end].trim().is_empty() {
                        eff_end -= 1;
                    }
                }
                let (rep_lines, rep_eols) = parse_edit_payload_lines(&stext.text, false);
                planned.push(PlannedEdit {
                    op_index: op_idx,
                    dst_path: pf,
                    kind: PlannedEditKind::ReplaceRange {
                        start: eff_start,
                        end_excl: eff_end + 1,
                        lines: rep_lines,
                        eols: rep_eols,
                    },
                    warnings,
                    hints,
                    cross_file_move_source: None,
                });
            }
            BatchOp::ReplaceMatch {
                replace_from,
                replace_to,
                needle,
                replacement,
                allow_embedded_match,
                path,
            } => {
                let exp = check_optional_path(engine, path.as_deref(), require_path)?;
                let sf = sanitize_anchor(replace_from, "replace_from", strict_input)?;
                let st = sanitize_anchor(replace_to, "replace_to", strict_input)?;
                let norm_needle = normalize_match_needle(needle)?;
                let rep_lines = normalize_replacement_lines(replacement)?;

                let mut warnings = op_pre_warnings.get(op_idx).cloned().unwrap_or_default();
                warnings.extend(sf.warnings);
                warnings.extend(st.warnings);

                let (pf, idx_f) = resolve_owned_anchor(engine, &sf.anchor, exp.as_deref())?;
                let (pt, idx_t) = resolve_owned_anchor(engine, &st.anchor, Some(&pf))?;
                if path_key(&pf) != path_key(&pt) {
                    return Err(HashlineError::new(
                        ErrorCode::BadRef,
                        format!(
                            "Batch op #{}: `replace_from` and `replace_to` belong to different files.",
                            op_idx + 1
                        ),
                    ));
                }
                let (start, end) = if idx_f <= idx_t {
                    (idx_f, idx_t)
                } else {
                    (idx_t, idx_f)
                };
                let tf = load_cached(&pf)?;
                verify_served_range(engine, &tf, start, end, true)?;

                if !allow_embedded_match {
                    for (offset, line) in tf.lines[start..=end].iter().enumerate() {
                        let idx = start + offset;
                        if let Some((col, ident)) = find_embedded_violation(line, &norm_needle) {
                            return Err(HashlineError::new(
                                ErrorCode::MatchNotIsolated,
                                format!(
                                    "Batch op #{}: match `{norm_needle}` is embedded inside `{ident}` at line {}, col {}.",
                                    op_idx + 1,
                                    idx + 1,
                                    col
                                ),
                            ));
                        }
                    }
                }

                let mut hits = 0usize;
                let mut out_lines = Vec::new();
                let mut out_eols = Vec::new();
                for idx in start..=end {
                    let line = &tf.lines[idx];
                    let orig_eol = &tf.line_endings[idx];
                    if !line.contains(&norm_needle) {
                        out_lines.push(line.clone());
                        out_eols.push(if orig_eol.is_empty() {
                            None
                        } else {
                            Some(orig_eol.clone())
                        });
                        continue;
                    }
                    let mut expanded = vec![String::new()];
                    let mut rest = line.as_str();
                    while let Some(pos) = rest.find(&norm_needle) {
                        hits += 1;
                        expanded.last_mut().unwrap().push_str(&rest[..pos]);
                        expanded.last_mut().unwrap().push_str(&rep_lines[0]);
                        for mid in &rep_lines[1..] {
                            expanded.push(mid.clone());
                        }
                        rest = &rest[pos + norm_needle.len()..];
                    }
                    expanded.last_mut().unwrap().push_str(rest);
                    let len = expanded.len();
                    for (j, l) in expanded.into_iter().enumerate() {
                        out_lines.push(l);
                        if j + 1 < len {
                            out_eols.push(Some(tf.default_eol.clone()));
                        } else {
                            out_eols.push(if orig_eol.is_empty() {
                                None
                            } else {
                                Some(orig_eol.clone())
                            });
                        }
                    }
                }
                if hits == 0 {
                    return Err(HashlineError::new(
                        ErrorCode::SubstringNotFound,
                        format!(
                            "Batch op #{}: substring `{norm_needle}` not found in selected range.",
                            op_idx + 1
                        ),
                    ));
                }
                planned.push(PlannedEdit {
                    op_index: op_idx,
                    dst_path: pf,
                    kind: PlannedEditKind::ReplaceRange {
                        start,
                        end_excl: end + 1,
                        lines: out_lines,
                        eols: out_eols,
                    },
                    warnings,
                    hints: Vec::new(),
                    cross_file_move_source: None,
                });
            }
            BatchOp::Insert {
                anchor,
                direction,
                text,
                path,
            } => {
                let is_before = match direction.trim().to_ascii_lowercase().as_str() {
                    "before" => true,
                    "after" => false,
                    other => {
                        return Err(HashlineError::new(
                            ErrorCode::BadShape,
                            format!("Batch op #{}: invalid direction `{other}`.", op_idx + 1),
                        ));
                    }
                };
                let exp = check_optional_path(engine, path.as_deref(), require_path)?;
                let sa = sanitize_anchor(anchor, "anchor", strict_input)?;
                let stext = sanitize_edit_text(text, strict_input)?;
                let mut warnings = Vec::new();
                warnings.extend(sa.warnings);
                warnings.extend(stext.warnings);

                let (p, idx) = resolve_owned_anchor(engine, &sa.anchor, exp.as_deref())?;
                let tf = load_cached(&p)?;
                verify_served_range(engine, &tf, idx, idx, true)?;

                let (ins_lines, ins_eols) = parse_edit_payload_lines(&stext.text, true);
                planned.push(PlannedEdit {
                    op_index: op_idx,
                    dst_path: p,
                    kind: PlannedEditKind::InsertEdge {
                        anchor_idx: idx,
                        is_before,
                        lines: ins_lines,
                        eols: ins_eols,
                    },
                    warnings,
                    hints: Vec::new(),
                    cross_file_move_source: None,
                });
            }
            BatchOp::Copy {
                source_from,
                source_to,
                anchor,
                direction,
                path,
            }
            | BatchOp::Move {
                source_from,
                source_to,
                anchor,
                direction,
                path,
            } => {
                let is_move = matches!(op, BatchOp::Move { .. });
                let is_before = match direction.trim().to_ascii_lowercase().as_str() {
                    "before" => true,
                    "after" => false,
                    other => {
                        return Err(HashlineError::new(
                            ErrorCode::BadShape,
                            format!("Batch op #{}: invalid direction `{other}`.", op_idx + 1),
                        ));
                    }
                };
                let exp = check_optional_path(engine, path.as_deref(), require_path)?;
                let sf = sanitize_anchor(source_from, "source_from", strict_input)?;
                let st = sanitize_anchor(source_to, "source_to", strict_input)?;
                let sa = sanitize_anchor(anchor, "anchor", strict_input)?;
                let mut warnings = Vec::new();
                warnings.extend(sf.warnings);
                warnings.extend(st.warnings);
                warnings.extend(sa.warnings);

                let (sp_f, idx_f) = resolve_owned_anchor(engine, &sf.anchor, None)?;
                let (sp_t, idx_t) = resolve_owned_anchor(engine, &st.anchor, Some(&sp_f))?;
                if path_key(&sp_f) != path_key(&sp_t) {
                    return Err(HashlineError::new(
                        ErrorCode::BadRef,
                        format!(
                            "Batch op #{}: `source_from` and `source_to` belong to different files.",
                            op_idx + 1
                        ),
                    ));
                }
                let (dp, dst_idx) = resolve_owned_anchor(engine, &sa.anchor, None)?;
                if let Some(e) = exp.as_deref() {
                    let ek = path_key(e);
                    if ek != path_key(&sp_f) && ek != path_key(&dp) {
                        return Err(HashlineError::new(
                            ErrorCode::StaleAnchor,
                            format!(
                                "Batch op #{}: `path` matches neither source nor destination.",
                                op_idx + 1
                            ),
                        ));
                    }
                }
                let (src_start, src_end) = if idx_f <= idx_t {
                    (idx_f, idx_t)
                } else {
                    (idx_t, idx_f)
                };
                let src_tf = load_cached(&sp_f)?;
                verify_served_range(engine, &src_tf, src_start, src_end, true)?;
                let dst_tf = load_cached(&dp)?;
                verify_served_range(engine, &dst_tf, dst_idx, dst_idx, true)?;

                let block_lines = src_tf.lines[src_start..=src_end].to_vec();
                let block_eols: Vec<Option<String>> = src_tf.line_endings[src_start..=src_end]
                    .iter()
                    .map(|e| if e.is_empty() { None } else { Some(e.clone()) })
                    .collect();

                let same_file = path_key(&sp_f) == path_key(&dp);
                if same_file && dst_idx >= src_start && dst_idx <= src_end {
                    return Err(HashlineError::new(
                        ErrorCode::BadShape,
                        format!(
                            "Batch op #{}: destination anchor sits inside source range.",
                            op_idx + 1
                        ),
                    ));
                }

                if is_move && same_file {
                    // Add source deletion + destination insert on the same file.
                    planned.push(PlannedEdit {
                        op_index: op_idx,
                        dst_path: dp.clone(),
                        kind: PlannedEditKind::ReplaceRange {
                            start: src_start,
                            end_excl: src_end + 1,
                            lines: Vec::new(),
                            eols: Vec::new(),
                        },
                        warnings: Vec::new(),
                        hints: Vec::new(),
                        cross_file_move_source: None,
                    });
                }

                planned.push(PlannedEdit {
                    op_index: op_idx,
                    dst_path: dp,
                    kind: PlannedEditKind::InsertEdge {
                        anchor_idx: dst_idx,
                        is_before,
                        lines: block_lines,
                        eols: block_eols,
                    },
                    warnings,
                    hints: Vec::new(),
                    cross_file_move_source: if is_move && !same_file {
                        Some((sp_f, src_start, src_end))
                    } else {
                        None
                    },
                });
            }
        }
    }

    // Step 2: Group by destination file and validate disjointness BEFORE any write.
    let mut by_file: BTreeMap<String, Vec<PlannedEdit>> = BTreeMap::new();
    let mut cross_file_moves: Vec<(PathBuf, usize, usize)> = Vec::new();
    for pe in planned {
        if let Some(cfm) = pe.cross_file_move_source.clone() {
            cross_file_moves.push(cfm);
        }
        by_file.entry(path_key(&pe.dst_path)).or_default().push(pe);
    }

    // Reject cross-file move whose source file also has destination edits in the same batch.
    for (src_p, _, _) in &cross_file_moves {
        if by_file.contains_key(&path_key(src_p)) {
            return Err(HashlineError::new(
                ErrorCode::BatchOverlap,
                format!(
                    "Cross-file move source `{}` also has batched edits in the same batch; run in separate calls.",
                    engine.host.display_path(src_p)
                ),
            ));
        }
    }

    // Validate disjoint ranges per file; allow multiple `before`/`after` inserts on the same anchor
    // (coalesced in operations order), provided no ReplaceRange covers that anchor line.
    for (fk, edits) in &by_file {
        let mut occupied_ranges: Vec<(usize, usize, usize)> = Vec::new();
        let mut insert_anchors: Vec<(usize, usize)> = Vec::new();

        for pe in edits {
            match &pe.kind {
                PlannedEditKind::ReplaceRange {
                    start, end_excl, ..
                } => {
                    for &(os, oe, oi) in &occupied_ranges {
                        if *start < oe && os < *end_excl {
                            return Err(HashlineError::new(
                                ErrorCode::BatchOverlap,
                                format!(
                                    "Batch operations #{} and #{} target overlapping ranges in `{fk}`; whole batch aborted unwritten.",
                                    oi + 1,
                                    pe.op_index + 1
                                ),
                            ));
                        }
                    }
                    occupied_ranges.push((*start, *end_excl, pe.op_index));
                }
                PlannedEditKind::InsertEdge { anchor_idx, .. } => {
                    insert_anchors.push((*anchor_idx, pe.op_index));
                }
            }
        }

        for (anchor_idx, op_i) in insert_anchors {
            for &(os, oe, rep_op) in &occupied_ranges {
                if anchor_idx >= os && anchor_idx < oe {
                    return Err(HashlineError::new(
                        ErrorCode::BatchOverlap,
                        format!(
                            "Batch op #{} (insert/copy/move at line {}) overlaps replaced range from op #{} in `{fk}`; whole batch aborted unwritten.",
                            op_i + 1,
                            anchor_idx + 1,
                            rep_op + 1
                        ),
                    ));
                }
            }
        }
    }

    // Step 3: Compose edits per file into sorted non-overlapping spans and commit atomically.
    let mut results = Vec::new();
    let mut text_blocks = Vec::new();

    for (fk, edits) in by_file {
        let tf = loaded_files.get(&fk).unwrap().clone();
        let mut all_warnings = Vec::new();
        let mut all_hints = Vec::new();

        // Build unified list of `(old_start, old_end_excl, lines, eols)` sorted ascending.
        // Multiple InsertEdge ops on the same `(anchor_idx, is_before)` coalesce in `operations` order.
        struct Segment {
            start: usize,
            end_excl: usize,
            /// Disambiguates segments sharing `(start, end_excl)`:
            /// 0 = `after` line `start - 1`, 1 = `before` line `start`, 2 = `ReplaceRange`.
            sub_order: u8,
            lines: Vec<String>,
            eols: Vec<Option<String>>,
        }
        let mut segments = Vec::new();
        #[derive(Default)]
        struct EdgePayload {
            lines: Vec<String>,
            eols: Vec<Option<String>>,
        }
        let mut merged_edges: BTreeMap<(usize, bool), EdgePayload> = BTreeMap::new();
        let mut empty_before_lines = Vec::new();
        let mut empty_before_eols = Vec::new();
        let mut empty_after_lines = Vec::new();
        let mut empty_after_eols = Vec::new();

        for pe in edits {
            all_warnings.extend(pe.warnings);
            all_hints.extend(pe.hints);
            match pe.kind {
                PlannedEditKind::ReplaceRange {
                    start,
                    end_excl,
                    lines,
                    eols,
                } => segments.push(Segment {
                    start,
                    end_excl,
                    sub_order: 2,
                    lines,
                    eols,
                }),
                PlannedEditKind::InsertEdge {
                    anchor_idx,
                    is_before,
                    lines,
                    eols,
                } => {
                    if tf.is_empty_file() && anchor_idx == 0 {
                        if is_before {
                            empty_before_lines.extend(lines);
                            empty_before_eols.extend(eols);
                        } else {
                            empty_after_lines.extend(lines);
                            empty_after_eols.extend(eols);
                        }
                    } else {
                        let entry = merged_edges.entry((anchor_idx, is_before)).or_default();
                        entry.lines.extend(lines);
                        entry.eols.extend(eols);
                    }
                }
            }
        }
        if !empty_before_lines.is_empty() || !empty_after_lines.is_empty() {
            let mut lines = empty_before_lines;
            let mut eols = empty_before_eols;
            lines.extend(empty_after_lines);
            eols.extend(empty_after_eols);
            segments.push(Segment {
                start: 0,
                end_excl: 1,
                sub_order: 2,
                lines,
                eols,
            });
        }
        for ((anchor_idx, is_before), payload) in merged_edges {
            let (s, e, sub_order) = if is_before {
                (anchor_idx, anchor_idx, 1)
            } else {
                (anchor_idx + 1, anchor_idx + 1, 0)
            };
            segments.push(Segment {
                start: s,
                end_excl: e,
                sub_order,
                lines: payload.lines,
                eols: payload.eols,
            });
        }
        segments.sort_by_key(|s| (s.start, s.end_excl, s.sub_order));

        let mut new_lines = Vec::new();
        let mut new_endings = Vec::new();
        let mut spans = Vec::new();
        let mut cursor = 0usize;

        for seg in segments {
            for i in cursor..seg.start {
                new_lines.push(tf.lines[i].clone());
                new_endings.push(tf.line_endings[i].clone());
            }
            if !seg.lines.is_empty()
                && seg.start == tf.lines.len()
                && !new_endings.is_empty()
                && let Some(last) = new_endings.last_mut()
                && last.is_empty()
            {
                *last = tf.default_eol.clone();
            }
            let replacing_to_eof = seg.end_excl >= tf.lines.len();
            let had_eof = tf.ends_with_newline();
            let ins_len = seg.lines.len();
            for (j, line) in seg.lines.into_iter().enumerate() {
                new_lines.push(line);
                let is_last = j + 1 == ins_len;
                let eol = match seg.eols.get(j).and_then(|e| e.clone()) {
                    Some(ex) => ex,
                    None => {
                        if !is_last || !replacing_to_eof || had_eof {
                            tf.default_eol.clone()
                        } else {
                            String::new()
                        }
                    }
                };
                new_endings.push(eol);
            }
            spans.push((seg.start, seg.end_excl, ins_len));
            cursor = seg.end_excl;
        }
        for i in cursor..tf.lines.len() {
            new_lines.push(tf.lines[i].clone());
            new_endings.push(tf.line_endings[i].clone());
        }
        if new_lines.is_empty() {
            new_lines.push(String::new());
            new_endings.push(String::new());
        }

        let res = commit_single_file_edit(
            engine,
            "batched",
            &tf,
            new_lines,
            new_endings,
            &spans,
            all_warnings,
            all_hints,
        )?;
        if let Some(crate::error::ContentBlock::Text { text }) = res.content.first() {
            text_blocks.push(format!(
                "batch ({}):\n{text}",
                engine.host.display_path(&tf.path)
            ));
        }
        results.push(res.structured_content);
    }

    // Step 4: Commit cross-file move source removals with their own undo records.
    for (src_path, src_start, src_end) in cross_file_moves {
        let src_tf = loaded_files.get(&path_key(&src_path)).unwrap();
        let (src_new_lines, src_new_endings) =
            crate::edit::splice_lines(src_tf, src_start, src_end + 1, &[], &[]);
        let src_new_bytes = if src_start == 0 && src_end + 1 == src_tf.lines.len() {
            if src_tf.bom {
                vec![0xEF, 0xBB, 0xBF]
            } else {
                Vec::new()
            }
        } else {
            reconstruct_bytes(&src_new_lines, &src_new_endings, src_tf.bom)
        };
        let src_hash = content_checksum(&src_new_bytes);
        let (old_a, old_c) = {
            let reg = engine
                .registry
                .lock()
                .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
            let st = reg.file_state(&src_tf.path).ok_or_else(|| {
                HashlineError::new(ErrorCode::Registry, "Source anchor state missing.")
            })?;
            (st.anchors.clone(), st.checksums.clone())
        };
        {
            let store = engine
                .store
                .lock()
                .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
            store.save_undo(&UndoRecord {
                path: path_key(&src_tf.path),
                pre_bytes: src_tf.raw_bytes.clone(),
                post_bytes: src_new_bytes.clone(),
                pre_anchors: old_a,
                pre_checksums: old_c,
                post_hash: src_hash,
                updated_at: now_unix_secs(),
            })?;
        }
        atomic_write_file(&src_tf.path, &src_new_bytes, Some(&src_tf.fingerprint))?;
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
            src_hash,
            &[(src_start, src_end + 1, 0)],
        )?;
    }

    let combined_text = text_blocks.join("\n\n");
    Ok(ToolOutput::ok_text(
        combined_text.clone(),
        json!({
            "kind": "batch",
            "operationsCount": req.operations.len(),
            "files": results,
            "text": combined_text,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    use crate::read::{ReadRequest, execute_read};
    use crate::undo::{UndoRequest, execute_undo};

    fn test_engine(ws: &TempDir, state: &TempDir) -> HashlineEngine {
        HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            Some(ws.path().to_path_buf()),
            true,
            Some(state.path()),
            "batch-unit",
        )
        .unwrap()
    }

    fn read_anchors(eng: &HashlineEngine, path: &str) -> Vec<String> {
        let out = execute_read(
            eng,
            &ReadRequest {
                path: path.into(),
                offset: None,
                limit: None,
                anchors: None,
            },
        )
        .unwrap();
        out.structured_content["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["anchor"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn coalesces_multiple_same_anchor_same_direction_inserts_copies_and_moves_in_order() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let file = ws.path().join("imports.rs");
        fs::write(&file, "use std::io;\nfn main() {}\nfn helper() {}\n").unwrap();
        let eng = test_engine(&ws, &state);
        let a = read_anchors(&eng, "imports.rs");

        // Multiple `before` + multiple `after` (including insert, copy, and move) on same anchor.
        let out = execute_batch(
            &eng,
            &BatchRequest {
                operations: vec![
                    BatchOp::Insert {
                        anchor: a[0].clone(),
                        direction: "before".into(),
                        text: "// header 1".into(),
                        path: None,
                    },
                    BatchOp::Insert {
                        anchor: a[0].clone(),
                        direction: "before".into(),
                        text: "// header 2".into(),
                        path: None,
                    },
                    BatchOp::Insert {
                        anchor: a[0].clone(),
                        direction: "after".into(),
                        text: "use std::fs;".into(),
                        path: None,
                    },
                    BatchOp::Copy {
                        source_from: a[1].clone(),
                        source_to: a[1].clone(),
                        anchor: a[0].clone(),
                        direction: "after".into(),
                        path: None,
                    },
                    BatchOp::Move {
                        source_from: a[2].clone(),
                        source_to: a[2].clone(),
                        anchor: a[0].clone(),
                        direction: "after".into(),
                        path: None,
                    },
                ],
            },
        )
        .unwrap();
        assert!(!out.is_error);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "// header 1\n// header 2\nuse std::io;\nuse std::fs;\nfn main() {}\nfn helper() {}\nfn main() {}\n"
        );

        // Single undo reverts all coalesced operations atomically.
        execute_undo(
            &eng,
            &UndoRequest {
                path: "imports.rs".into(),
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "use std::io;\nfn main() {}\nfn helper() {}\n"
        );
    }

    #[test]
    fn coalesces_empty_file_and_no_trailing_newline_inserts_while_preserving_replace_overlap() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let empty_file = ws.path().join("empty.txt");
        let no_eof_file = ws.path().join("no_eof.txt");
        fs::write(&empty_file, "").unwrap();
        fs::write(&no_eof_file, "first").unwrap();
        let eng = test_engine(&ws, &state);

        // Multiple inserts seeding an empty file coalesce into a single (0, 1) replacement.
        let ea = read_anchors(&eng, "empty.txt");
        execute_batch(
            &eng,
            &BatchRequest {
                operations: vec![
                    BatchOp::Insert {
                        anchor: ea[0].clone(),
                        direction: "after".into(),
                        text: "line1".into(),
                        path: None,
                    },
                    BatchOp::Insert {
                        anchor: ea[0].clone(),
                        direction: "after".into(),
                        text: "line2".into(),
                        path: None,
                    },
                ],
            },
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&empty_file).unwrap(), "line1\nline2");

        // Multiple inserts after last line of a file without trailing newline keep internal newline
        // while preserving no trailing newline at EOF.
        let na = read_anchors(&eng, "no_eof.txt");
        execute_batch(
            &eng,
            &BatchRequest {
                operations: vec![
                    BatchOp::Insert {
                        anchor: na[0].clone(),
                        direction: "after".into(),
                        text: "second".into(),
                        path: None,
                    },
                    BatchOp::Insert {
                        anchor: na[0].clone(),
                        direction: "after".into(),
                        text: "third".into(),
                        path: None,
                    },
                ],
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&no_eof_file).unwrap(),
            "first\nsecond\nthird"
        );

        // Insert on a line covered by ReplaceRange still fails with [E_BATCH_OVERLAP].
        let na2 = read_anchors(&eng, "no_eof.txt");
        let err = execute_batch(
            &eng,
            &BatchRequest {
                operations: vec![
                    BatchOp::Replace {
                        remove_from: na2[0].clone(),
                        remove_to: na2[1].clone(),
                        text: "replaced".into(),
                        path: None,
                    },
                    BatchOp::Insert {
                        anchor: na2[1].clone(),
                        direction: "after".into(),
                        text: "conflict".into(),
                        path: None,
                    },
                ],
            },
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::BatchOverlap);
        assert_eq!(
            fs::read_to_string(&no_eof_file).unwrap(),
            "first\nsecond\nthird"
        );
    }

    #[test]
    fn parse_batch_value_handles_aliases_conflicts_strict_and_misdirected_replace() {
        let aliased = json!({
            "operations": [
                { "op": "replace", "replace_from": "aaaaa", "replace_to": "bbbbb", "text": "x" },
                { "op": "replace_match", "remove_from": "ccccc", "remove_to": "ddddd", "match": "foo", "replacement": "bar" }
            ]
        });
        let (req, warns) = parse_batch_value(&aliased, false, false).unwrap();
        assert_eq!(req.operations.len(), 2);
        assert_eq!(warns[0].len(), 2);
        assert!(warns[0][0].contains("[W_BAD_SHAPE]"));
        assert_eq!(warns[1].len(), 2);
        assert!(warns[1][0].contains("[W_BAD_SHAPE]"));

        // Strict input rejects aliases.
        let strict_err = parse_batch_value(&aliased, true, false).unwrap_err();
        assert_eq!(strict_err.code, ErrorCode::BadShape);

        // Canonical + alias conflict rejected even when strict_input=false.
        let conflict = json!({
            "operations": [
                { "op": "replace", "remove_from": "aaaaa", "replace_from": "aaaaa", "remove_to": "bbbbb", "text": "x" }
            ]
        });
        assert_eq!(
            parse_batch_value(&conflict, false, false).unwrap_err().code,
            ErrorCode::BadShape
        );

        // Misdirected replace with match/replacement or old_string/new_string guides to replace_match.
        let misdirected = json!({
            "operations": [
                { "op": "replace", "remove_from": "aaaaa", "remove_to": "bbbbb", "text": "x", "old_string": "foo", "new_string": "bar" }
            ]
        });
        let err = parse_batch_value(&misdirected, false, false).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadShape);
        assert!(err.message.contains("replace_match"));
    }
}
