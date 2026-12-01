use similar::{ChangeTag, TextDiff};

use crate::error::{AnchorRow, HASH_SEP, format_anchor_row};

pub const MAX_DIFF_LINES: usize = 2_000;
pub const MAX_DIFF_BYTES: usize = 50 * 1024;
pub const MAX_PATCH_SOURCE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct RenderedDiff {
    pub diff_text: String,
    pub patch_text: String,
    pub patch_truncated: bool,
    pub diff_truncated: bool,
    pub first_changed_line: Option<usize>,
    pub last_changed_line: Option<usize>,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub live_anchors: Vec<AnchorRow>,
    pub served_new_indices: Vec<usize>,
    pub anchors_omitted: bool,
}

#[allow(clippy::too_many_arguments)]
pub fn render_post_edit_diff(
    display_path: &str,
    old_lines: &[String],
    old_anchors: &[String],
    new_lines: &[String],
    new_anchors: &[String],
    context_lines: usize,
    show_diff: bool,
) -> RenderedDiff {
    let old_refs: Vec<&str> = old_lines.iter().map(String::as_str).collect();
    let new_refs: Vec<&str> = new_lines.iter().map(String::as_str).collect();
    let diff = TextDiff::from_slices(&old_refs, &new_refs);

    let mut ops_rows: Vec<(ChangeTag, Option<usize>, Option<usize>)> = Vec::new();
    let mut added_lines = 0usize;
    let mut removed_lines = 0usize;
    let mut first_changed_line: Option<usize> = None;
    let mut last_changed_line: Option<usize> = None;

    for change in diff.iter_all_changes() {
        let tag = change.tag();
        if tag == ChangeTag::Insert {
            added_lines += 1;
            if let Some(ni) = change.new_index() {
                let ln = ni + 1;
                first_changed_line = Some(first_changed_line.map_or(ln, |f| f.min(ln)));
                last_changed_line = Some(last_changed_line.map_or(ln, |l| l.max(ln)));
            }
        } else if tag == ChangeTag::Delete {
            removed_lines += 1;
            if let Some(oi) = change.old_index() {
                let ln = (oi + 1).min(new_lines.len().max(1));
                first_changed_line = Some(first_changed_line.map_or(ln, |f| f.min(ln)));
                last_changed_line = Some(last_changed_line.map_or(ln, |l| l.max(ln)));
            }
        }
        ops_rows.push((tag, change.old_index(), change.new_index()));
    }

    // Build unified patch (with 1 MB source guard + 50 KB output cap).
    let old_total_bytes: usize = old_lines.iter().map(|l| l.len() + 1).sum();
    let new_total_bytes: usize = new_lines.iter().map(|l| l.len() + 1).sum();
    let (patch_text, patch_truncated) =
        if old_total_bytes + new_total_bytes > MAX_PATCH_SOURCE_BYTES {
            (String::new(), true)
        } else {
            let old_joined = old_lines.join("\n");
            let new_joined = new_lines.join("\n");
            let udiff = TextDiff::from_lines(&old_joined, &new_joined)
                .unified_diff()
                .context_radius(context_lines.max(1))
                .header(&format!("a/{display_path}"), &format!("b/{display_path}"))
                .to_string();
            if udiff.len() > MAX_DIFF_BYTES {
                let mut end = MAX_DIFF_BYTES;
                while end > 0 && !udiff.is_char_boundary(end) {
                    end -= 1;
                }
                (udiff[..end].to_string(), true)
            } else {
                (udiff, false)
            }
        };

    if !show_diff {
        return RenderedDiff {
            diff_text: String::new(),
            patch_text,
            patch_truncated,
            diff_truncated: false,
            first_changed_line,
            last_changed_line,
            added_lines,
            removed_lines,
            live_anchors: Vec::new(),
            served_new_indices: Vec::new(),
            anchors_omitted: true,
        };
    }

    // Determine which ops_rows are included based on context_lines + blank-context expansion.
    let n = ops_rows.len();
    let mut keep = vec![false; n];
    for (idx, &(tag, _, _)) in ops_rows.iter().enumerate() {
        if tag != ChangeTag::Equal {
            keep[idx] = true;
            let lo = idx.saturating_sub(context_lines);
            let hi = (idx + context_lines).min(n.saturating_sub(1));
            for k in keep.iter_mut().take(hi + 1).skip(lo) {
                *k = true;
            }
            // Blank-context expansion: if edge context line is blank, include 1 extra line.
            if context_lines > 0
                && lo > 0
                && let Some(ni) = ops_rows[lo].2
                && new_lines
                    .get(ni)
                    .map(|s| s.trim().is_empty())
                    .unwrap_or(false)
            {
                keep[lo - 1] = true;
            }
            if context_lines > 0
                && hi + 1 < n
                && let Some(ni) = ops_rows[hi].2
                && new_lines
                    .get(ni)
                    .map(|s| s.trim().is_empty())
                    .unwrap_or(false)
            {
                keep[hi + 1] = true;
            }
        }
    }

    let mut out_lines = Vec::new();
    let mut total_bytes = 0usize;
    let mut diff_truncated = false;
    let mut live_anchors = Vec::new();
    let mut served_new_indices = Vec::new();
    let mut prev_kept = true;

    for (idx, &(tag, old_i, new_i)) in ops_rows.iter().enumerate() {
        if !keep[idx] {
            prev_kept = false;
            continue;
        }
        if !prev_kept && !out_lines.is_empty() {
            out_lines.push("...".to_string());
            total_bytes += 4;
        }
        prev_kept = true;

        let (prefix, anchor, line_text, new_idx_opt) = match tag {
            ChangeTag::Delete => {
                let oi = old_i.unwrap_or(0);
                let a = old_anchors.get(oi).map(String::as_str).unwrap_or("     ");
                let t = old_lines.get(oi).map(String::as_str).unwrap_or("");
                ('-', a, t, None)
            }
            ChangeTag::Insert => {
                let ni = new_i.unwrap_or(0);
                let a = new_anchors.get(ni).map(String::as_str).unwrap_or("?????");
                let t = new_lines.get(ni).map(String::as_str).unwrap_or("");
                ('+', a, t, Some(ni))
            }
            ChangeTag::Equal => {
                let ni = new_i.unwrap_or(0);
                let a = new_anchors.get(ni).map(String::as_str).unwrap_or("?????");
                let t = new_lines.get(ni).map(String::as_str).unwrap_or("");
                (' ', a, t, Some(ni))
            }
        };

        let rendered_body = if line_text.len() > MAX_DIFF_BYTES {
            format!(
                "[Line {} is {:.1}KB, exceeds 50.0KB; content not shown]",
                new_idx_opt
                    .map(|i| i + 1)
                    .unwrap_or_else(|| old_i.unwrap_or(0) + 1),
                line_text.len() as f64 / 1024.0
            )
        } else {
            line_text.to_string()
        };

        let row_str = format!("{prefix}{anchor}{HASH_SEP}{rendered_body}");
        if out_lines.len() >= MAX_DIFF_LINES || total_bytes + row_str.len() + 1 > MAX_DIFF_BYTES {
            diff_truncated = true;
            break;
        }
        total_bytes += row_str.len() + 1;
        out_lines.push(row_str);

        if let Some(ni) = new_idx_opt {
            served_new_indices.push(ni);
            live_anchors.push(AnchorRow {
                line: ni + 1,
                text: rendered_body.clone(),
                anchor: anchor.to_string(),
                rendered: format_anchor_row(anchor, &rendered_body),
            });
        }
    }

    if diff_truncated {
        out_lines.push(
            "... [diff truncated at output cap; call read for remaining anchors]".to_string(),
        );
    }

    let anchors_omitted = diff_truncated || live_anchors.is_empty();

    RenderedDiff {
        diff_text: out_lines.join("\n"),
        patch_text,
        patch_truncated,
        diff_truncated,
        first_changed_line,
        last_changed_line,
        added_lines,
        removed_lines,
        live_anchors,
        served_new_indices,
        anchors_omitted,
    }
}
