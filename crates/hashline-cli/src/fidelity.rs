use std::sync::OnceLock;

use std::collections::HashMap;

use crate::anchor_table::{is_ascii_letter_anchor, is_valid_anchor};
use crate::error::{ErrorCode, HashlineError, HashlineResult};
use regex::Regex;
use serde_json::{Map, Value};
use similar::{ChangeTag, DiffOp, TextDiff};

#[derive(Debug, Clone)]
pub struct SanitizedAnchor {
    pub anchor: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SanitizedText {
    pub text: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeAliasTool {
    Replace,
    ReplaceMatch,
}

#[derive(Debug, Clone)]
pub struct NormalizedRangePair {
    pub from: String,
    pub to: String,
    pub warnings: Vec<String>,
}

/// Normalize swapped anchor-range parameter pairs (`remove_from`/`remove_to` ↔
/// `replace_from`/`replace_to`) on `replace` and `replace_match` JSON objects,
/// reject canonical+alias conflicts and `strictInput=true` aliases with `[E_BAD_SHAPE]`,
/// and guide misdirected `replace` calls carrying `match`/`replacement`/`old_string`/`new_string`
/// toward `replace_match`.
pub fn normalize_range_pair_args(
    obj: &Map<String, Value>,
    tool: RangeAliasTool,
    strict_input: bool,
    context_prefix: &str,
) -> HashlineResult<NormalizedRangePair> {
    if tool == RangeAliasTool::Replace {
        let misdirected: Vec<&str> = ["match", "replacement", "old_string", "new_string"]
            .into_iter()
            .filter(|k| obj.get(*k).is_some_and(|v| !v.is_null()))
            .collect();
        if !misdirected.is_empty() {
            let keys = misdirected
                .iter()
                .map(|k| format!("`{k}`"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(HashlineError::new(
                ErrorCode::BadShape,
                format!(
                    "{context_prefix}`replace` does not accept substring-replacement parameter(s) ({keys}). Call `replace_match` with `replace_from`, `replace_to`, `match`, and `replacement` for substring replacement, or call `replace` with `remove_from`, `remove_to`, and `text` for full-line replacement."
                ),
            ));
        }
    }

    let (canon_from, alias_from, canon_to, alias_to) = match tool {
        RangeAliasTool::Replace => ("remove_from", "replace_from", "remove_to", "replace_to"),
        RangeAliasTool::ReplaceMatch => ("replace_from", "remove_from", "replace_to", "remove_to"),
    };

    let mut warnings = Vec::new();
    let resolve_one = |canon: &str,
                       alias: &str,
                       warnings: &mut Vec<String>|
     -> HashlineResult<String> {
        let canon_val = obj.get(canon).filter(|v| !v.is_null());
        let alias_val = obj.get(alias).filter(|v| !v.is_null());
        match (canon_val, alias_val) {
            (Some(_), Some(_)) => Err(HashlineError::new(
                ErrorCode::BadShape,
                format!(
                    "{context_prefix}Conflicting parameters: both `{canon}` and `{alias}` were provided; pass only `{canon}`."
                ),
            )),
            (Some(v), None) => v.as_str().map(String::from).ok_or_else(|| {
                HashlineError::new(
                    ErrorCode::BadShape,
                    format!("{context_prefix}Missing or non-string required field `{canon}`."),
                )
            }),
            (None, Some(v)) => {
                if strict_input {
                    return Err(HashlineError::new(
                        ErrorCode::BadShape,
                        format!(
                            "{context_prefix}Strict input rejected aliased parameter `{alias}`; use `{canon}`."
                        ),
                    ));
                }
                let s = v.as_str().map(String::from).ok_or_else(|| {
                    HashlineError::new(
                        ErrorCode::BadShape,
                        format!("{context_prefix}Non-string aliased field `{alias}` (canonical `{canon}`)."),
                    )
                })?;
                warnings.push(format!(
                    "[W_BAD_SHAPE] {context_prefix}Normalized aliased parameter `{alias}` to `{canon}`."
                ));
                Ok(s)
            }
            (None, None) => Err(HashlineError::new(
                ErrorCode::BadShape,
                format!("{context_prefix}Missing or non-string required field `{canon}`."),
            )),
        }
    };

    let from = resolve_one(canon_from, alias_from, &mut warnings)?;
    let to = resolve_one(canon_to, alias_to, &mut warnings)?;
    Ok(NormalizedRangePair { from, to, warnings })
}

fn pasted_grep_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*\d+[:\-]│\s*([A-Za-z]{5})│").unwrap())
}

fn pasted_diff_or_bare_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*[+\-\s]?([A-Za-z]{5})│").unwrap())
}

fn pasted_line_suffix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*([A-Za-z]{5})\s*\(line\s+\d+\)\s*$").unwrap())
}

fn diff_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:\+[A-Za-z]{5}│|-(?:[A-Za-z]{5}│| {5}│))").unwrap())
}

fn bare_hash_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*[A-Za-z]{5}│").unwrap())
}

/// Sanitize an edit anchor field (`remove_from`, `remove_to`, `anchor`, etc.).
/// Strips pasted served rows (`[W_BAD_REF]`) and lowercases uppercase anchors (`[W_ANCHOR_CASE]`),
/// or rejects with `[E_BAD_SHAPE]` when `strict_input` is true.
pub fn sanitize_anchor(
    raw: &str,
    field: &str,
    strict_input: bool,
) -> HashlineResult<SanitizedAnchor> {
    let trimmed = raw.trim();
    if is_valid_anchor(trimmed) {
        return Ok(SanitizedAnchor {
            anchor: trimmed.to_string(),
            warnings: Vec::new(),
        });
    }

    let mut warnings = Vec::new();
    let mut candidate = trimmed.to_string();
    let mut stripped_row = false;

    if let Some(caps) = pasted_grep_re().captures(trimmed) {
        candidate = caps[1].to_string();
        stripped_row = true;
    } else if let Some(caps) = pasted_diff_or_bare_re().captures(trimmed) {
        candidate = caps[1].to_string();
        stripped_row = true;
    } else if let Some(caps) = pasted_line_suffix_re().captures(trimmed) {
        candidate = caps[1].to_string();
        stripped_row = true;
    }

    if stripped_row {
        let msg = format!(
            "[W_BAD_REF] Stripped served-row formatting from `{field}` to bare anchor `{}`.",
            candidate.to_ascii_lowercase()
        );
        if strict_input {
            return Err(HashlineError::new(
                ErrorCode::BadShape,
                format!("Strict input rejected `{field}`: {msg}"),
            ));
        }
        warnings.push(msg);
    }

    if !is_ascii_letter_anchor(&candidate) {
        return Err(HashlineError::new(
            ErrorCode::BadRef,
            format!("`{field}` value `{raw}` is not a valid 5-character lowercase anchor."),
        ));
    }

    let lower = candidate.to_ascii_lowercase();
    if lower != candidate {
        let msg = format!(
            "[W_ANCHOR_CASE] Normalized uppercase/mixed-case anchor `{candidate}` in `{field}` to `{lower}`."
        );
        if strict_input {
            return Err(HashlineError::new(
                ErrorCode::BadShape,
                format!("Strict input rejected `{field}`: {msg}"),
            ));
        }
        warnings.push(msg);
    }

    Ok(SanitizedAnchor {
        anchor: lower,
        warnings,
    })
}

/// Sanitize `text` for `replace` / `insert`. Rejects NUL bytes (`[E_BAD_SHAPE]`),
/// strips pasted diff markers (`[W_INVALID_PATCH]`) and bare `anchor│` prefixes (`[W_BARE_HASH_PREFIX]`).
pub fn sanitize_edit_text(raw: &str, strict_input: bool) -> HashlineResult<SanitizedText> {
    if raw.contains('\0') {
        return Err(HashlineError::new(
            ErrorCode::BadShape,
            "Replacement/inserted text contains a NUL byte (U+0000); refusing to create a binary file.",
        ));
    }

    if raw.is_empty() {
        return Ok(SanitizedText {
            text: String::new(),
            warnings: Vec::new(),
        });
    }

    let mut warnings = Vec::new();
    let mut stripped_patch = false;
    let mut stripped_bare = false;

    let mut out = String::with_capacity(raw.len());
    for piece in raw.split_inclusive('\n') {
        let (body, eol) = if let Some(b) = piece.strip_suffix("\r\n") {
            (b, "\r\n")
        } else if let Some(b) = piece.strip_suffix('\n') {
            (b, "\n")
        } else {
            (piece, "")
        };

        if let Some(m) = diff_prefix_re().find(body) {
            stripped_patch = true;
            out.push_str(&body[m.end()..]);
        } else if let Some(m) = bare_hash_prefix_re().find(body) {
            stripped_bare = true;
            out.push_str(&body[m.end()..]);
        } else {
            out.push_str(body);
        }
        out.push_str(eol);
    }

    if stripped_patch {
        let msg = "[W_INVALID_PATCH] Stripped pasted diff-preview prefix (+anchor│ / -anchor│) from text."
            .to_string();
        if strict_input {
            return Err(HashlineError::new(
                ErrorCode::BadShape,
                format!("Strict input rejected text: {msg}"),
            ));
        }
        warnings.push(msg);
    }
    if stripped_bare {
        let msg = "[W_BARE_HASH_PREFIX] Stripped pasted `anchor│` prefix from text.".to_string();
        if strict_input {
            return Err(HashlineError::new(
                ErrorCode::BadShape,
                format!("Strict input rejected text: {msg}"),
            ));
        }
        warnings.push(msg);
    }

    Ok(SanitizedText {
        text: out,
        warnings,
    })
}

/// Detect whether `content` passed to `write` echoes any served anchor/diff/grep row.
pub fn detect_write_hash_echo(content: &str) -> Option<(usize, String)> {
    let grep_re = pasted_grep_re();
    let diff_re = diff_prefix_re();
    let bare_re = bare_hash_prefix_re();

    for (idx, line) in content.lines().enumerate() {
        if grep_re.is_match(line) || diff_re.is_match(line) || bare_re.is_match(line) {
            let preview: String = line.chars().take(80).collect();
            return Some((idx + 1, preview));
        }
    }
    None
}

/// Split replacement/insert payload into lines and whether it had an explicit trailing newline.
/// Follows upstream semantics:
/// - `""` for replace = delete (`Vec::new()`).
/// - `""` or lone `"\n"` for insert = one blank line (`vec![""]`).
/// - A single trailing newline sets the newline of the last line rather than adding an extra blank line.
pub fn parse_edit_payload_lines(text: &str, is_insert: bool) -> (Vec<String>, Vec<Option<String>>) {
    if text.is_empty() {
        return if is_insert {
            (vec![String::new()], vec![None])
        } else {
            (Vec::new(), Vec::new())
        };
    }

    // Lone newline writes one blank line with that newline.
    if text == "\n" || text == "\r\n" || text == "\r" {
        return (vec![String::new()], vec![Some(text.to_string())]);
    }

    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut explicit_eols: Vec<Option<String>> = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    lines.push(text[start..i].to_string());
                    explicit_eols.push(Some("\r\n".to_string()));
                    i += 2;
                    start = i;
                } else {
                    lines.push(text[start..i].to_string());
                    explicit_eols.push(Some("\r".to_string()));
                    i += 1;
                    start = i;
                }
            }
            b'\n' => {
                lines.push(text[start..i].to_string());
                explicit_eols.push(Some("\n".to_string()));
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    if start < bytes.len() {
        lines.push(text[start..].to_string());
        explicit_eols.push(None);
    }

    (lines, explicit_eols)
}

fn literal_escape_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\\(?:u[0-9a-fA-F]{4}|n|t|r|")"#).unwrap())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpecialUnicodeKind {
    Invisible,
    Space,
    DashOrMinus,
    ConfusablePunct,
}

fn classify_special_unicode(c: char) -> Option<SpecialUnicodeKind> {
    match c {
        // Invisible, zero-width, and bidi format control characters
        '\u{00AD}'
        | '\u{034F}'
        | '\u{061C}'
        | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}'
        | '\u{FEFF}' => Some(SpecialUnicodeKind::Invisible),

        // Fullwidth & typographic/thin spaces
        '\u{00A0}'
        | '\u{1680}'
        | '\u{2000}'..='\u{200A}'
        | '\u{202F}'
        | '\u{205F}'
        | '\u{3000}' => Some(SpecialUnicodeKind::Space),

        // Math minus & non-ASCII hyphens/dashes
        '\u{2010}'..='\u{2015}' | '\u{2212}' => Some(SpecialUnicodeKind::DashOrMinus),

        // Typographic quotes, primes, ellipsis, and confusable punctuation
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201C}' | '\u{201D}' | '\u{201E}'
        | '\u{2026}' | '\u{2032}' | '\u{2033}' | '\u{3002}' => {
            Some(SpecialUnicodeKind::ConfusablePunct)
        }

        _ => None,
    }
}

fn is_special_unicode(c: char) -> bool {
    classify_special_unicode(c).is_some()
}

fn canonical_ascii_fallback(c: char) -> &'static str {
    match c {
        '\u{00AD}'
        | '\u{034F}'
        | '\u{061C}'
        | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}'
        | '\u{FEFF}' => "",
        '\u{00A0}'
        | '\u{1680}'
        | '\u{2000}'..='\u{200A}'
        | '\u{202F}'
        | '\u{205F}'
        | '\u{3000}' => " ",
        '\u{2010}'..='\u{2015}' | '\u{2212}' => "-",
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{2032}' => "'",
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{2033}' => "\"",
        '\u{2026}' => "...",
        '\u{3002}' => ".",
        _ => "",
    }
}

fn normalize_for_similarity(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.trim().chars() {
        if is_special_unicode(c) {
            out.push_str(canonical_ascii_fallback(c));
        } else {
            out.push(c);
        }
    }
    out
}

fn line_similarity(old: &str, new: &str) -> f32 {
    let a = normalize_for_similarity(old);
    let b = normalize_for_similarity(new);
    if a == b {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    // Guard against quadratic cost on very long lines.
    if a.len() > 2_000 || b.len() > 2_000 {
        let a_slice: String = a.chars().take(500).collect();
        let b_slice: String = b.chars().take(500).collect();
        return TextDiff::from_chars(&a_slice, &b_slice).ratio();
    }
    TextDiff::from_chars(&a, &b).ratio()
}

/// Align modified old/new lines via diff hunks and within-hunk similarity pairing.
/// Unchanged lines, pure insertions, and pure deletions are excluded.
fn pair_changed_lines(old_lines: &[String], new_lines: &[String]) -> Vec<(usize, usize)> {
    const SIMILARITY_THRESHOLD: f32 = 0.55;
    if old_lines.is_empty() || new_lines.is_empty() {
        return Vec::new();
    }
    let old_refs: Vec<&str> = old_lines.iter().map(String::as_str).collect();
    let new_refs: Vec<&str> = new_lines.iter().map(String::as_str).collect();
    let diff = TextDiff::from_slices(&old_refs, &new_refs);

    let mut pairs = Vec::new();
    for op in diff.ops() {
        if let DiffOp::Replace {
            old_index,
            old_len,
            new_index,
            new_len,
        } = *op
        {
            if old_len == 0 || new_len == 0 {
                continue;
            }
            let mut candidates: Vec<(f32, usize, usize)> = Vec::new();
            let bounded_window = old_len * new_len > 400;
            for ro in 0..old_len {
                let oi = old_index + ro;
                let rn_start = if bounded_window {
                    ro.saturating_sub(4)
                } else {
                    0
                };
                let rn_end = if bounded_window {
                    (ro + 5).min(new_len)
                } else {
                    new_len
                };
                for rn in rn_start..rn_end {
                    let ni = new_index + rn;
                    let sim = line_similarity(&old_lines[oi], &new_lines[ni]);
                    if sim >= SIMILARITY_THRESHOLD {
                        candidates.push((sim, oi, ni));
                    }
                }
            }
            // Prefer highest similarity; break ties by smaller index distance and earlier position.
            candidates.sort_by(|a, b| {
                b.0.partial_cmp(&a.0)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.1.abs_diff(a.2).cmp(&b.1.abs_diff(b.2)))
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
            });

            let mut used_old = vec![false; old_len];
            let mut used_new = vec![false; new_len];
            for (_sim, oi, ni) in candidates {
                let ro = oi - old_index;
                let rn = ni - new_index;
                if !used_old[ro] && !used_new[rn] {
                    used_old[ro] = true;
                    used_new[rn] = true;
                    pairs.push((oi, ni));
                }
            }
        }
    }
    pairs.sort_by_key(|&(_, ni)| ni);
    pairs
}

fn is_pure_special_unicode_fix(deleted: &str, inserted: &str) -> bool {
    if deleted.is_empty() || !deleted.chars().all(is_special_unicode) {
        return false;
    }
    if inserted.is_empty() {
        return true;
    }
    let expected: String = deleted.chars().map(canonical_ascii_fallback).collect();
    if inserted == expected {
        return true;
    }
    // Also accept common multi-char ASCII replacements for dashes (e.g. `—` -> `--` or ` - `).
    if deleted.chars().count() == 1 {
        let ch = deleted.chars().next().unwrap();
        if matches!(
            classify_special_unicode(ch),
            Some(SpecialUnicodeKind::DashOrMinus)
        ) && matches!(inserted, "--" | " - " | " -- ")
        {
            return true;
        }
    }
    false
}

fn is_confusable_replacement(orig: char, sub: char) -> bool {
    if sub == '\u{FFFD}' || is_special_unicode(sub) {
        return true;
    }
    match classify_special_unicode(orig) {
        Some(SpecialUnicodeKind::Space) => sub == ' ' || sub == '\t',
        Some(SpecialUnicodeKind::DashOrMinus) => sub == '-',
        Some(SpecialUnicodeKind::ConfusablePunct) => {
            matches!(sub, '\'' | '"' | '.' | ',' | '`')
        }
        Some(SpecialUnicodeKind::Invisible) => sub == ' ',
        None => false,
    }
}

/// Inspect a paired `(old, new)` line at character granularity for collateral Unicode loss/swap.
/// Returns `None` when the line's sole edit is an intentional cleanup/normalization of special
/// Unicode characters, or when no special Unicode characters were lost/swapped.
fn detect_unicode_hint(old: &str, new: &str, anchor: &str) -> Option<String> {
    if !old.chars().any(is_special_unicode) {
        return None;
    }

    struct CharHunk {
        old_col_1based: usize,
        new_col_1based: usize,
        deleted: String,
        inserted: String,
    }

    let diff = TextDiff::from_chars(old, new);
    let mut hunks: Vec<CharHunk> = Vec::new();
    let mut cur: Option<CharHunk> = None;
    let mut old_col = 0usize;
    let mut new_col = 0usize;

    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Equal => {
                if let Some(h) = cur.take() {
                    hunks.push(h);
                }
                let n = change.value().chars().count();
                old_col += n;
                new_col += n;
            }
            ChangeTag::Delete => {
                let h = cur.get_or_insert_with(|| CharHunk {
                    old_col_1based: old_col + 1,
                    new_col_1based: new_col + 1,
                    deleted: String::new(),
                    inserted: String::new(),
                });
                h.deleted.push_str(change.value());
                old_col += change.value().chars().count();
            }
            ChangeTag::Insert => {
                let h = cur.get_or_insert_with(|| CharHunk {
                    old_col_1based: old_col + 1,
                    new_col_1based: new_col + 1,
                    deleted: String::new(),
                    inserted: String::new(),
                });
                h.inserted.push_str(change.value());
                new_col += change.value().chars().count();
            }
        }
    }
    if let Some(h) = cur.take() {
        hunks.push(h);
    }

    if hunks.is_empty() {
        return None;
    }

    // If every single change hunk on this line is a pure special-Unicode cleanup/normalization,
    // treat the edit as an intentional fix rather than collateral loss.
    let has_other_semantic_edit = hunks
        .iter()
        .any(|h| !is_pure_special_unicode_fix(&h.deleted, &h.inserted));
    if !has_other_semantic_edit {
        return None;
    }

    for h in &hunks {
        for (offset, ch) in h.deleted.chars().enumerate() {
            if !is_special_unicode(ch) {
                continue;
            }
            if let Some(sub) = h.inserted.chars().nth(offset) {
                if sub != ch && is_confusable_replacement(ch, sub) {
                    return Some(format!(
                        "[H_UNICODE_SWAPPED] {anchor}│ has \"\\u{:04x}\" at col {}; expected \"\\u{:04x}\".",
                        sub as u32,
                        h.new_col_1based + offset,
                        ch as u32
                    ));
                }
            } else if let Some(first_sub) = h.inserted.chars().next()
                && first_sub != ch
                && is_confusable_replacement(ch, first_sub)
            {
                return Some(format!(
                    "[H_UNICODE_SWAPPED] {anchor}│ has \"\\u{:04x}\" at col {}; expected \"\\u{:04x}\".",
                    first_sub as u32, h.new_col_1based, ch as u32
                ));
            }
            return Some(format!(
                "[H_UNICODE_LOST] {anchor}│ missing \"\\u{:04x}\"; replaced row had it at col {}.",
                ch as u32,
                h.old_col_1based + offset
            ));
        }
    }
    None
}

/// Check whether `byte_offset` lies inside a balanced single-line string literal
/// (`"..."`, `'...'`, or `` `...` ``), avoiding false triggers on Rust lifetime `'a` syntax.
fn is_inside_string_literal(line: &str, byte_offset: usize) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && i <= byte_offset {
        let b = bytes[i];
        // Skip backslash-escaped characters outside quotes (e.g. double-escaped `\"`)
        // so an escaped quote does not falsely open a string literal.
        if b == b'\\' {
            i += 2;
            continue;
        }
        if b == b'"' || b == b'\'' || b == b'`' {
            // Skip Rust lifetime tokens like `&'a`, `<'a`, `+'static` so they don't open `'...'`.
            if b == b'\'' && i > 0 && matches!(bytes[i - 1], b'&' | b'<' | b'+') {
                i += 1;
                continue;
            }
            let quote = b;
            let start = i;
            i += 1;
            let mut closed_at = None;
            while i < bytes.len() {
                if bytes[i] == b'\\' && quote != b'`' {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    closed_at = Some(i);
                    i += 1;
                    break;
                }
                i += 1;
            }
            if let Some(end) = closed_at {
                if byte_offset > start && byte_offset < end {
                    return true;
                }
            } else {
                // Unclosed quote (e.g. apostrophe in comment `// don't`): resume right after it
                // instead of skipping subsequent valid string literals on the same line.
                i = start + 1;
            }
        } else {
            i += 1;
        }
    }
    false
}

/// Generate non-blocking diagnostic `[H_*]` hints for `replace` / `insert`.
pub fn collect_edit_hints(
    field_name: &str,
    old_lines: &[String],
    new_lines: &[String],
    new_anchors: &[String],
    reference_line: Option<(&str, &str)>,
) -> Vec<String> {
    let mut hints = Vec::new();

    // Diff + similarity line pairing for modified rows.
    let pairs = pair_changed_lines(old_lines, new_lines);
    let paired_old_by_new: HashMap<usize, &str> = pairs
        .iter()
        .map(|&(oi, ni)| (ni, old_lines[oi].as_str()))
        .collect();

    // [H_LITERAL_ESCAPE]: literal \uXXXX, \n, \t, \r, \"
    // Filter out escapes already present in the paired old line or reference line,
    // and escapes occurring inside balanced source-code string literals.
    let literal_re = literal_escape_re();
    let mut found_escapes = Vec::new();
    for (i, line) in new_lines.iter().enumerate() {
        let paired_old = paired_old_by_new.get(&i).copied();
        let ref_text = reference_line.map(|(_, l)| l);
        for m in literal_re.find_iter(line) {
            let esc = m.as_str();
            if paired_old.is_some_and(|o| o.contains(esc))
                || ref_text.is_some_and(|r| r.contains(esc))
                || is_inside_string_literal(line, m.start())
            {
                continue;
            }
            let esc_str = esc.to_string();
            if !found_escapes
                .iter()
                .any(|(e, _, _): &(String, usize, usize)| e == &esc_str)
            {
                let col = line[..m.start()].chars().count() + 1;
                found_escapes.push((esc_str, i, col));
            }
        }
    }
    for (esc, row_idx, col) in found_escapes.into_iter().take(3) {
        let anchor = new_anchors
            .get(row_idx)
            .map(String::as_str)
            .unwrap_or("?????");
        hints.push(format!(
            "[H_LITERAL_ESCAPE] {field_name}: \"{esc}\" written as literal text ({anchor}│ col {col})."
        ));
    }

    // [H_TRAILING_WHITESPACE] & [H_UNICODE_LOST] / [H_UNICODE_SWAPPED] on diff-paired rows.
    for &(oi, ni) in &pairs {
        let old = &old_lines[oi];
        let new = &new_lines[ni];
        let anchor = new_anchors.get(ni).map(String::as_str).unwrap_or("?????");

        let old_tw = old.len() - old.trim_end().len();
        let new_tw = new.len() - new.trim_end().len();
        if new_tw > 0 && new_tw != old_tw {
            let col = new.trim_end().chars().count() + 1;
            hints.push(format!(
                "[H_TRAILING_WHITESPACE] {new_tw} trailing whitespace character(s) at col {col}; {anchor}│ had {old_tw}."
            ));
        }

        if let Some(u_hint) = detect_unicode_hint(old, new, anchor) {
            hints.push(u_hint);
        }
    }

    // [H_INDENT_MISMATCH]
    let ref_indent = reference_line
        .map(|(a, l)| (a, l.chars().take_while(|c| *c == ' ' || *c == '\t').count()))
        .or_else(|| {
            old_lines.first().filter(|l| !l.trim().is_empty()).map(|l| {
                (
                    "replaced",
                    l.chars().take_while(|c| *c == ' ' || *c == '\t').count(),
                )
            })
        });
    if let (Some((ref_label, ref_ws)), Some(first_new)) = (ref_indent, new_lines.first())
        && !first_new.trim().is_empty()
        && ref_ws > 0
    {
        let new_ws = first_new
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .count();
        if new_ws < ref_ws {
            hints.push(format!(
                "[H_INDENT_MISMATCH] new line has {new_ws} leading whitespace character(s); {ref_label} has {ref_ws}."
            ));
        }
    }

    hints
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_pasted_rows_and_respects_strict_input() {
        let s = sanitize_anchor("12:│ EmNox│hello", "remove_from", false).unwrap();
        assert_eq!(s.anchor, "emnox");
        assert_eq!(s.warnings.len(), 2);

        let err = sanitize_anchor("EmNox", "remove_from", true).unwrap_err();
        assert_eq!(err.code, ErrorCode::BadShape);

        let bad = sanitize_anchor("12345", "remove_from", false).unwrap_err();
        assert_eq!(bad.code, ErrorCode::BadRef);
    }

    #[test]
    fn detects_write_hash_echo_and_nul_bytes() {
        assert!(detect_write_hash_echo("dafox│const x = 1;").is_some());
        assert!(detect_write_hash_echo("+dafox│const x = 1;").is_some());
        assert!(detect_write_hash_echo("12:│ dafox│const x = 1;").is_some());
        assert!(detect_write_hash_echo("const x = 1;").is_none());

        assert_eq!(
            sanitize_edit_text("abc\0def", false).unwrap_err().code,
            ErrorCode::BadShape
        );
    }

    #[test]
    fn normalizes_range_aliases_and_rejects_conflicts_strict_and_misdirected_calls() {
        let obj = serde_json::json!({
            "replace_from": "aaaaa",
            "replace_to": "bbbbb",
            "text": "hello"
        });
        let res =
            normalize_range_pair_args(obj.as_object().unwrap(), RangeAliasTool::Replace, false, "")
                .unwrap();
        assert_eq!(res.from, "aaaaa");
        assert_eq!(res.to, "bbbbb");
        assert_eq!(res.warnings.len(), 2);
        assert!(res.warnings.iter().all(|w| w.starts_with("[W_BAD_SHAPE]")));

        // Strict mode rejects alias.
        let strict =
            normalize_range_pair_args(obj.as_object().unwrap(), RangeAliasTool::Replace, true, "")
                .unwrap_err();
        assert_eq!(strict.code, ErrorCode::BadShape);

        // Mirror alias on replace_match.
        let rm_obj = serde_json::json!({
            "remove_from": "ccccc",
            "replace_to": "ddddd",
            "match": "a",
            "replacement": "b"
        });
        let rm_res = normalize_range_pair_args(
            rm_obj.as_object().unwrap(),
            RangeAliasTool::ReplaceMatch,
            false,
            "",
        )
        .unwrap();
        assert_eq!(rm_res.from, "ccccc");
        assert_eq!(rm_res.to, "ddddd");
        assert_eq!(rm_res.warnings.len(), 1);

        // Conflict when both canonical and alias exist.
        let conflict = serde_json::json!({
            "remove_from": "aaaaa",
            "replace_from": "aaaaa",
            "remove_to": "bbbbb",
            "text": "x"
        });
        let cerr = normalize_range_pair_args(
            conflict.as_object().unwrap(),
            RangeAliasTool::Replace,
            false,
            "",
        )
        .unwrap_err();
        assert_eq!(cerr.code, ErrorCode::BadShape);

        // Misdirected replace keys guide to replace_match (with or without `text`).
        for payload in [
            serde_json::json!({ "remove_from": "aaaaa", "remove_to": "bbbbb", "match": "x", "replacement": "y" }),
            serde_json::json!({ "remove_from": "aaaaa", "remove_to": "bbbbb", "text": "z", "old_string": "x", "new_string": "y" }),
        ] {
            let err = normalize_range_pair_args(
                payload.as_object().unwrap(),
                RangeAliasTool::Replace,
                false,
                "",
            )
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::BadShape);
            assert!(err.message.contains("replace_match"));
            assert!(err.message.contains("replace_from"));
        }
    }

    #[test]
    fn diff_aligned_hints_avoid_false_positives_on_shifted_lines_and_intentional_fixes() {
        // Expanding 2 lines into 5 lines must NOT misalign unchanged Unicode/trailing-space lines.
        let old = vec![
            "const a = \"hello\u{3000}world\";".to_string(),
            "const b = 2;  ".to_string(),
        ];
        let new = vec![
            "// inserted header".to_string(),
            "let pre = 0;".to_string(),
            "const a = \"hello\u{3000}world\";".to_string(),
            "let mid = 1;".to_string(),
            "const b = 2;  ".to_string(),
        ];
        let anchors: Vec<String> = (0..new.len()).map(|i| format!("anc0{i}")).collect();
        let hints = collect_edit_hints("text", &old, &new, &anchors, None);
        assert!(hints.is_empty(), "unexpected hints: {hints:?}");

        // Sole-change intentional Unicode fixes and trailing-whitespace cleanup emit zero hints.
        let fix_cases = [
            ("let x\u{200B} = 1;", "let x = 1;"),
            ("const s = \"a\u{00A0}b\";", "const s = \"a b\";"),
            ("const s = \"a\u{3000}b\";", "const s = \"a b\";"),
            ("let y = a \u{2212} b;", "let y = a - b;"),
            ("const q = 'don\u{2019}t';", "const q = 'don't';"),
            ("let trailing = 1;   ", "let trailing = 1;"),
        ];
        for (o, n) in fix_cases {
            let h = collect_edit_hints(
                "text",
                &[o.to_string()],
                &[n.to_string()],
                &["aaaaa".to_string()],
                None,
            );
            assert!(
                h.is_empty(),
                "expected intentional fix `{o}` -> `{n}` to emit no hints, got {h:?}"
            );
        }
    }

    #[test]
    fn detects_collateral_unicode_loss_swap_and_added_trailing_whitespace() {
        // Collateral swap of fullwidth space, thin space, math minus alongside another edit.
        for (o, n, expected_tag) in [
            (
                "let a = \"x\u{3000}y\";",
                "let b = \"x y\";",
                "[H_UNICODE_SWAPPED]",
            ),
            (
                "let a = \"x\u{2009}y\";",
                "let b = \"x y\";",
                "[H_UNICODE_SWAPPED]",
            ),
            (
                "let a = x \u{2212} y;",
                "let b = x - y;",
                "[H_UNICODE_SWAPPED]",
            ),
            (
                "let a = \"x\u{200B}y\";",
                "let b = \"xy\";",
                "[H_UNICODE_LOST]",
            ),
            (
                "let a = \"x\u{202E}y\";",
                "let b = \"xy\";",
                "[H_UNICODE_LOST]",
            ),
        ] {
            let h = collect_edit_hints(
                "text",
                &[o.to_string()],
                &[n.to_string()],
                &["aaaaa".to_string()],
                None,
            );
            assert!(
                h.iter().any(|m| m.starts_with(expected_tag)),
                "expected {expected_tag} for `{o}` -> `{n}`, got {h:?}"
            );
        }

        // Introducing trailing whitespace emits [H_TRAILING_WHITESPACE].
        let tw = collect_edit_hints(
            "text",
            &["let x = 1;".to_string()],
            &["let x = 2;  ".to_string()],
            &["aaaaa".to_string()],
            None,
        );
        assert!(tw.iter().any(|m| m.starts_with("[H_TRAILING_WHITESPACE]")));
    }

    #[test]
    fn literal_escape_filters_normal_code_and_catches_double_escaped_payloads() {
        // Normal quoted strings and escapes already present in old/reference line are suppressed.
        let clean = collect_edit_hints(
            "text",
            &["let s = \"old\";".to_string()],
            &[
                "let s = \"hello\\nworld\";".to_string(),
                "let q = \"say \\\"hi\\\"\";".to_string(),
                "let c = '\\t';".to_string(),
            ],
            &["a1".into(), "a2".into(), "a3".into()],
            None,
        );
        assert!(
            !clean.iter().any(|m| m.starts_with("[H_LITERAL_ESCAPE]")),
            "unexpected escape hints: {clean:?}"
        );

        // Escape already present in reference line (for insert) is suppressed even outside quotes.
        let ref_same = collect_edit_hints(
            "text",
            &[],
            &["raw\\nline2".to_string()],
            &["a1".into()],
            Some(("ref00", "raw\\nline1")),
        );
        assert!(!ref_same.iter().any(|m| m.starts_with("[H_LITERAL_ESCAPE]")));

        // Unquoted double-escaped tool argument IS caught (even with Rust lifetimes earlier on line).
        let bad = collect_edit_hints(
            "text",
            &["fn f<'a>(x: &'a str) {}".to_string()],
            &["fn f<'a>(x: &'a str) {}\\nlet y = 1;".to_string()],
            &["a1".into()],
            None,
        );
        assert!(
            bad.iter().any(|m| m.starts_with("[H_LITERAL_ESCAPE]")),
            "expected [H_LITERAL_ESCAPE], got {bad:?}"
        );

        // Unclosed apostrophe in a comment must not hide a later quoted string literal,
        // and double-escaped `\"hello\nworld\"` outside real quotes must still be flagged.
        let comment_then_str = collect_edit_hints(
            "text",
            &[],
            &[
                "let s = \"a\\nb\"; // don't break".to_string(),
                "// don't hide \"a\\nb\"".to_string(),
            ],
            &["a1".into(), "a2".into()],
            None,
        );
        assert!(
            !comment_then_str
                .iter()
                .any(|m| m.starts_with("[H_LITERAL_ESCAPE]")),
            "unexpected escape hints: {comment_then_str:?}"
        );

        let double_escaped_quotes = collect_edit_hints(
            "text",
            &[],
            &["const s = \\\"hello\\nworld\\\";".to_string()],
            &["a1".into()],
            None,
        );
        assert!(
            double_escaped_quotes
                .iter()
                .any(|m| m.contains("\\n") && m.starts_with("[H_LITERAL_ESCAPE]")),
            "expected \\n inside double-escaped quotes to be flagged, got {double_escaped_quotes:?}"
        );
    }
}
