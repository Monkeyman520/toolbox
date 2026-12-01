use std::sync::OnceLock;

use regex::Regex;

use crate::anchor_table::{is_ascii_letter_anchor, is_valid_anchor};
use crate::error::{ErrorCode, HashlineError, HashlineResult};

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

fn is_special_unicode(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'
            | '\u{200C}'
            | '\u{200D}'
            | '\u{2060}'
            | '\u{00A0}'
            | '\u{FEFF}'
            | '\u{2018}'
            | '\u{2019}'
            | '\u{201C}'
            | '\u{201D}'
            | '\u{2013}'
            | '\u{2014}'
            | '\u{3002}'
    )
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

    // [H_LITERAL_ESCAPE]: literal \uXXXX, \n, \t, \r, \"
    let literal_re = Regex::new(r#"\\(?:u[0-9a-fA-F]{4}|n|t|r|")"#).unwrap();
    let mut found_escapes = Vec::new();
    for (i, line) in new_lines.iter().enumerate() {
        for m in literal_re.find_iter(line) {
            let esc = m.as_str().to_string();
            if !found_escapes
                .iter()
                .any(|(e, _, _): &(String, usize, usize)| e == &esc)
            {
                found_escapes.push((esc, i, m.start() + 1));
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

    // [H_TRAILING_WHITESPACE] & [H_UNICODE_LOST] / [H_UNICODE_SWAPPED]
    for (i, (old, new)) in old_lines.iter().zip(new_lines.iter()).enumerate() {
        if old != new && old.trim_end() == new.trim_end() {
            let old_tw = old.len() - old.trim_end().len();
            let new_tw = new.len() - new.trim_end().len();
            let col = new.trim_end().chars().count() + 1;
            let anchor = new_anchors.get(i).map(String::as_str).unwrap_or("?????");
            hints.push(format!(
                "[H_TRAILING_WHITESPACE] {new_tw} trailing whitespace character(s) at col {col}; {anchor}│ had {old_tw}."
            ));
        }

        for (col_idx, ch) in old.chars().enumerate() {
            if is_special_unicode(ch) && !new.contains(ch) {
                let anchor = new_anchors.get(i).map(String::as_str).unwrap_or("?????");
                if let Some(sub) = new.chars().nth(col_idx) {
                    if sub != ch
                        && (sub == '\u{FFFD}'
                            || is_special_unicode(sub)
                            || sub == ' '
                            || sub == '.'
                            || sub == '\''
                            || sub == '"')
                    {
                        hints.push(format!(
                            "[H_UNICODE_SWAPPED] {anchor}│ has \"\\u{:04x}\" at col {}; expected \"\\u{:04x}\".",
                            sub as u32,
                            col_idx + 1,
                            ch as u32
                        ));
                    } else {
                        hints.push(format!(
                            "[H_UNICODE_LOST] {anchor}│ missing \"\\u{:04x}\"; replaced row had it at col {}.",
                            ch as u32,
                            col_idx + 1
                        ));
                    }
                } else {
                    hints.push(format!(
                        "[H_UNICODE_LOST] {anchor}│ missing \"\\u{:04x}\"; replaced row had it at col {}.",
                        ch as u32,
                        col_idx + 1
                    ));
                }
                break;
            }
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
}
