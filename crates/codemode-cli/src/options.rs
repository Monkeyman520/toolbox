use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use thiserror::Error;

pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_MAX_TIMEOUT_MS: u64 = 120_000;
pub const DEFAULT_MAX_OUTPUT_TOKENS: usize = 10_000;
pub const DEFAULT_MAX_OUTPUT_TOKENS_CEILING: usize = 32_000;
pub const DEFAULT_MEMORY_LIMIT_BYTES: usize = 256 * 1024 * 1024;
const CHARS_PER_TOKEN: usize = 4;

static SPILL_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Error)]
pub enum OptionsError {
    #[error("invalid `@options` pragma JSON on line {line}: {source}")]
    InvalidPragmaJson {
        line: usize,
        #[source]
        source: serde_json::Error,
    },

    #[error("`// @options:` pragma must appear on line 1 (found on line {line})")]
    MisplacedPragma { line: usize },

    #[error(
        "unknown `@options` pragma field `{field}` on line {line} (allowed fields: `timeout_ms`, `max_output_tokens`)"
    )]
    UnknownPragmaField { line: usize, field: String },

    #[error("invalid `@options` pragma on line {line}: {message}")]
    InvalidPragmaValue { line: usize, message: String },

    #[error("script body is empty")]
    EmptyScript,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct ScriptOptions {
    pub timeout_ms: Option<u64>,
    pub max_output_tokens: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedScriptOptions {
    pub options: ScriptOptions,
    pub preprocessed_code: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionBudgets {
    pub timeout_ms: u64,
    pub max_output_tokens: usize,
    pub memory_limit_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetCeilings {
    pub default_timeout_ms: u64,
    pub max_timeout_ms: u64,
    pub default_max_output_tokens: usize,
    pub max_output_tokens_ceiling: usize,
    pub memory_limit_bytes: usize,
}

impl Default for BudgetCeilings {
    fn default() -> Self {
        let default_timeout_ms = env_u64("CODEMODE_TIMEOUT_MS").unwrap_or(DEFAULT_TIMEOUT_MS);
        let max_timeout_ms = env_u64("CODEMODE_MAX_TIMEOUT_MS")
            .unwrap_or(DEFAULT_MAX_TIMEOUT_MS)
            .max(default_timeout_ms);
        let default_max_output_tokens =
            env_usize("CODEMODE_MAX_OUTPUT_TOKENS").unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS);
        let max_output_tokens_ceiling = env_usize("CODEMODE_MAX_OUTPUT_TOKENS_CEILING")
            .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS_CEILING)
            .max(default_max_output_tokens);
        let memory_limit_bytes = env_usize("CODEMODE_MEMORY_LIMIT_MB")
            .map(|mb| mb.saturating_mul(1024 * 1024))
            .unwrap_or(DEFAULT_MEMORY_LIMIT_BYTES);

        Self {
            default_timeout_ms,
            max_timeout_ms,
            default_max_output_tokens,
            max_output_tokens_ceiling,
            memory_limit_bytes,
        }
    }
}

impl BudgetCeilings {
    pub fn resolve(
        &self,
        pragma: &ScriptOptions,
        explicit_timeout_ms: Option<u64>,
        explicit_max_output_tokens: Option<usize>,
    ) -> ExecutionBudgets {
        let timeout_ms = explicit_timeout_ms
            .or(pragma.timeout_ms)
            .unwrap_or(self.default_timeout_ms)
            .clamp(1, self.max_timeout_ms);
        let max_output_tokens = explicit_max_output_tokens
            .or(pragma.max_output_tokens)
            .unwrap_or(self.default_max_output_tokens)
            .min(self.max_output_tokens_ceiling);

        ExecutionBudgets {
            timeout_ms,
            max_output_tokens,
            memory_limit_bytes: self.memory_limit_bytes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpillOutcome {
    pub text: String,
    pub truncated: bool,
    pub full_output_path: Option<String>,
    pub full_output_error: Option<String>,
}

/// Strictly parses an optional Pi-style line-1 `// @options:` pragma, blanks line 1 when present
/// (preserving exact line count and line endings), rejects misplaced `// @options:` pragmas on
/// lines 2+, validates field names and integer ranges, and rejects empty script bodies.
pub fn parse_script_options(code: &str) -> Result<ParsedScriptOptions, OptionsError> {
    let (first_line, eol, rest) = split_first_line(code);

    let (options, preprocessed_code) =
        if let Some(json_part) = extract_options_directive(first_line) {
            let options = parse_strict_options_json(json_part.trim(), 1)?;
            let mut preprocessed = String::with_capacity(eol.len() + rest.len());
            preprocessed.push_str(eol);
            preprocessed.push_str(rest);
            (options, preprocessed)
        } else {
            (ScriptOptions::default(), code.to_string())
        };

    if !eol.is_empty() {
        for (idx, raw_line) in rest.split('\n').enumerate() {
            let line_no_cr = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if extract_options_directive(line_no_cr).is_some() {
                return Err(OptionsError::MisplacedPragma { line: idx + 2 });
            }
        }
    }

    if preprocessed_code.trim().is_empty() {
        return Err(OptionsError::EmptyScript);
    }

    Ok(ParsedScriptOptions {
        options,
        preprocessed_code,
    })
}

/// Parses an optional Pi-style first-line pragma:
/// `// @options: {"timeout_ms": 2000, "max_output_tokens": 500}`
pub fn parse_options_pragma(code: &str) -> Result<ScriptOptions, OptionsError> {
    parse_script_options(code).map(|parsed| parsed.options)
}

/// Applies UTF-8-safe Head + Tail truncation to `text` under `max_tokens` (using 4 chars/token)
/// and spills the complete untruncated output to a unique file in the OS temp directory when
/// truncation occurs.
pub fn truncate_head_tail_and_spill(text: &str, max_tokens: usize) -> SpillOutcome {
    truncate_head_tail_and_spill_in(text, max_tokens, &std::env::temp_dir())
}

/// Testable variant of [`truncate_head_tail_and_spill`] accepting an explicit `temp_dir`.
pub fn truncate_head_tail_and_spill_in(
    text: &str,
    max_tokens: usize,
    temp_dir: &Path,
) -> SpillOutcome {
    let total_chars = text.chars().count();
    let max_chars = max_tokens.saturating_mul(CHARS_PER_TOKEN);

    if total_chars <= max_chars {
        return SpillOutcome {
            text: text.to_string(),
            truncated: false,
            full_output_path: None,
            full_output_error: None,
        };
    }

    let mut body = if max_tokens == 0 {
        let truncated_tokens = total_chars.div_ceil(CHARS_PER_TOKEN);
        format!("…{truncated_tokens} tokens truncated…")
    } else {
        let head_chars = max_chars / 2;
        let tail_chars = max_chars - head_chars;
        let omitted_chars = total_chars.saturating_sub(head_chars + tail_chars);
        let truncated_tokens = omitted_chars.div_ceil(CHARS_PER_TOKEN);
        let head = take_prefix_chars(text, head_chars);
        let tail = take_suffix_chars(text, tail_chars);
        format!("{head}\n…{truncated_tokens} tokens truncated…\n{tail}")
    };

    match write_spill_file(temp_dir, text) {
        Ok(path_str) => {
            body.push_str(&format!(
                "\n[Full output: {path_str} (read with offset/limit)]"
            ));
            SpillOutcome {
                text: body,
                truncated: true,
                full_output_path: Some(path_str),
                full_output_error: None,
            }
        }
        Err(err_msg) => {
            body.push_str(&format!("\n[Full output spill failed: {err_msg}]"));
            SpillOutcome {
                text: body,
                truncated: true,
                full_output_path: None,
                full_output_error: Some(err_msg),
            }
        }
    }
}

pub fn truncate_to_token_budget(text: &str, max_tokens: usize) -> (String, bool) {
    let max_chars = max_tokens.saturating_mul(CHARS_PER_TOKEN);
    if text.chars().count() <= max_chars {
        return (text.to_string(), false);
    }

    let mut cut_byte = 0usize;
    for (seen, (byte_idx, _)) in text.char_indices().enumerate() {
        if seen == max_chars {
            cut_byte = byte_idx;
            break;
        }
    }
    if cut_byte == 0 && max_chars > 0 {
        cut_byte = text.len();
    }

    let mut truncated = text[..cut_byte].to_string();
    truncated.push_str(&format!(
        "\n...[output truncated to max_output_tokens={max_tokens}]"
    ));
    (truncated, true)
}

fn split_first_line(code: &str) -> (&str, &str, &str) {
    if let Some(lf_pos) = code.find('\n') {
        if lf_pos > 0 && code.as_bytes()[lf_pos - 1] == b'\r' {
            (&code[..lf_pos - 1], "\r\n", &code[lf_pos + 1..])
        } else {
            (&code[..lf_pos], "\n", &code[lf_pos + 1..])
        }
    } else if let Some(stripped) = code.strip_suffix('\r') {
        (stripped, "\r", "")
    } else {
        (code, "", "")
    }
}

fn extract_options_directive(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let after_slashes = trimmed.strip_prefix("//")?;
    let after_slashes = after_slashes.trim_start_matches([' ', '\t']);
    after_slashes.strip_prefix("@options:")
}

fn parse_strict_options_json(json_str: &str, line: usize) -> Result<ScriptOptions, OptionsError> {
    let value: serde_json::Value = serde_json::from_str(json_str)
        .map_err(|source| OptionsError::InvalidPragmaJson { line, source })?;

    let Some(map) = value.as_object() else {
        return Err(OptionsError::InvalidPragmaValue {
            line,
            message: "expected a JSON object".to_string(),
        });
    };

    let mut options = ScriptOptions::default();

    for (key, val) in map {
        match key.as_str() {
            "timeout_ms" => match val.as_u64() {
                Some(n) if n >= 1 => options.timeout_ms = Some(n),
                _ => {
                    return Err(OptionsError::InvalidPragmaValue {
                        line,
                        message: "field `timeout_ms` must be a positive integer (>= 1)".to_string(),
                    });
                }
            },
            "max_output_tokens" => match val.as_u64().and_then(|n| usize::try_from(n).ok()) {
                Some(n) => options.max_output_tokens = Some(n),
                None => {
                    return Err(OptionsError::InvalidPragmaValue {
                        line,
                        message: "field `max_output_tokens` must be a non-negative integer (>= 0)"
                            .to_string(),
                    });
                }
            },
            unknown => {
                return Err(OptionsError::UnknownPragmaField {
                    line,
                    field: unknown.to_string(),
                });
            }
        }
    }

    Ok(options)
}

fn take_prefix_chars(s: &str, count: usize) -> &str {
    if count == 0 {
        return "";
    }
    match s.char_indices().nth(count) {
        Some((byte_idx, _)) => &s[..byte_idx],
        None => s,
    }
}

fn take_suffix_chars(s: &str, count: usize) -> &str {
    if count == 0 {
        return "";
    }
    match s.char_indices().rev().nth(count - 1) {
        Some((byte_idx, _)) => &s[byte_idx..],
        None => s,
    }
}

fn next_spill_id() -> String {
    let pid = std::process::id();
    let seq = SPILL_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{pid}-{nanos}-{seq}")
}

fn write_spill_file(temp_dir: &Path, content: &str) -> Result<String, String> {
    for _ in 0..8 {
        let filename = format!("codemode-output-{}.txt", next_spill_id());
        let path = temp_dir.join(filename);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(content.as_bytes())
                    .map_err(|e| format!("failed to write spill file {}: {e}", path.display()))?;
                file.flush()
                    .map_err(|e| format!("failed to flush spill file {}: {e}", path.display()))?;
                return Ok(path.to_string_lossy().into_owned());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "failed to create spill file in {}: {e}",
                    temp_dir.display()
                ));
            }
        }
    }

    Err(format!(
        "failed to allocate unique spill filename in {}",
        temp_dir.display()
    ))
}

fn env_u64(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.trim().parse().ok()
}

fn env_usize(key: &str) -> Option<usize> {
    std::env::var(key).ok()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn defaults_match_p0_spec() {
        assert_eq!(DEFAULT_MAX_OUTPUT_TOKENS, 10_000);
        assert_eq!(DEFAULT_MAX_OUTPUT_TOKENS_CEILING, 32_000);
        assert_eq!(DEFAULT_MEMORY_LIMIT_BYTES, 256 * 1024 * 1024);
    }

    #[test]
    fn parses_first_line_options_pragma_and_blanks_line_one() {
        let code = "// @options: {\"timeout_ms\": 250, \"max_output_tokens\": 128}\nreturn 1;";
        let parsed = parse_script_options(code).unwrap();
        assert_eq!(parsed.options.timeout_ms, Some(250));
        assert_eq!(parsed.options.max_output_tokens, Some(128));
        assert_eq!(parsed.preprocessed_code, "\nreturn 1;");
        assert_eq!(
            parsed.preprocessed_code.lines().count(),
            code.lines().count()
        );

        // Leading spaces/tabs on line 1 and CRLF preservation.
        let crlf_code =
            "  \t // @options: {\"timeout_ms\": 1, \"max_output_tokens\": 0}\r\nreturn 2;\r\n";
        let crlf_parsed = parse_script_options(crlf_code).unwrap();
        assert_eq!(crlf_parsed.options.timeout_ms, Some(1));
        assert_eq!(crlf_parsed.options.max_output_tokens, Some(0));
        assert_eq!(crlf_parsed.preprocessed_code, "\r\nreturn 2;\r\n");

        // Backward-compatible wrapper still works.
        let opts = parse_options_pragma(code).unwrap();
        assert_eq!(opts, parsed.options);
    }

    #[test]
    fn ignores_regular_comments_and_missing_pragma() {
        let code = "// hello\nreturn 42;";
        let parsed = parse_script_options(code).unwrap();
        assert_eq!(parsed.options, ScriptOptions::default());
        assert_eq!(parsed.preprocessed_code, code);
        assert_eq!(
            parse_options_pragma(code).unwrap(),
            ScriptOptions::default()
        );
    }

    #[test]
    fn rejects_misplaced_pragma_on_line_two_or_later() {
        let on_line_2 = "\n// @options: {\"timeout_ms\": 100}\nreturn 1;";
        let err2 = parse_script_options(on_line_2).unwrap_err();
        assert!(matches!(err2, OptionsError::MisplacedPragma { line: 2 }));
        let msg2 = err2.to_string();
        assert!(
            msg2.contains("line 1") && msg2.contains("line 2"),
            "got: {msg2}"
        );

        let on_line_3 =
            "const a = 1;\nconst b = 2;\n  // @options: {\"timeout_ms\": 100}\nreturn a;";
        let err3 = parse_script_options(on_line_3).unwrap_err();
        assert!(matches!(err3, OptionsError::MisplacedPragma { line: 3 }));
        let msg3 = err3.to_string();
        assert!(
            msg3.contains("line 1") && msg3.contains("line 3"),
            "got: {msg3}"
        );

        let duplicate = "// @options: {\"timeout_ms\": 100}\nconst x = 1;\n// @options: {\"timeout_ms\": 200}\nreturn x;";
        let err_dup = parse_script_options(duplicate).unwrap_err();
        assert!(matches!(err_dup, OptionsError::MisplacedPragma { line: 3 }));
    }

    #[test]
    fn rejects_invalid_options_json_and_unknown_or_bad_fields() {
        let broken = "// @options: {broken}\nreturn 1;";
        assert!(matches!(
            parse_script_options(broken),
            Err(OptionsError::InvalidPragmaJson { line: 1, .. })
        ));

        for non_obj in [
            "// @options: []\nreturn 1;",
            "// @options: 123\nreturn 1;",
            "// @options: \"abc\"\nreturn 1;",
            "// @options: null\nreturn 1;",
            "// @options: true\nreturn 1;",
        ] {
            assert!(
                matches!(
                    parse_script_options(non_obj),
                    Err(OptionsError::InvalidPragmaValue { line: 1, .. })
                ),
                "expected InvalidPragmaValue for `{non_obj}`"
            );
        }

        let unknown = "// @options: {\"foo\": 1}\nreturn 1;";
        assert!(matches!(
            parse_script_options(unknown),
            Err(OptionsError::UnknownPragmaField { line: 1, ref field }) if field == "foo"
        ));

        for bad_timeout in [
            "// @options: {\"timeout_ms\": 0}\nreturn 1;",
            "// @options: {\"timeout_ms\": -5}\nreturn 1;",
            "// @options: {\"timeout_ms\": 1.5}\nreturn 1;",
            "// @options: {\"timeout_ms\": 1.0}\nreturn 1;",
            "// @options: {\"timeout_ms\": \"100\"}\nreturn 1;",
            "// @options: {\"timeout_ms\": null}\nreturn 1;",
            "// @options: {\"timeout_ms\": true}\nreturn 1;",
        ] {
            assert!(
                matches!(
                    parse_script_options(bad_timeout),
                    Err(OptionsError::InvalidPragmaValue { line: 1, .. })
                ),
                "expected InvalidPragmaValue for `{bad_timeout}`"
            );
        }

        for bad_tokens in [
            "// @options: {\"max_output_tokens\": -1}\nreturn 1;",
            "// @options: {\"max_output_tokens\": 1.5}\nreturn 1;",
            "// @options: {\"max_output_tokens\": 0.0}\nreturn 1;",
            "// @options: {\"max_output_tokens\": \"100\"}\nreturn 1;",
            "// @options: {\"max_output_tokens\": null}\nreturn 1;",
            "// @options: {\"max_output_tokens\": false}\nreturn 1;",
        ] {
            assert!(
                matches!(
                    parse_script_options(bad_tokens),
                    Err(OptionsError::InvalidPragmaValue { line: 1, .. })
                ),
                "expected InvalidPragmaValue for `{bad_tokens}`"
            );
        }
    }

    #[test]
    fn rejects_empty_scripts() {
        for empty in [
            "",
            "   \n\t\r\n  ",
            "// @options: {\"timeout_ms\": 500}",
            "// @options: {\"timeout_ms\": 500}\n   \n\t ",
        ] {
            assert!(
                matches!(parse_script_options(empty), Err(OptionsError::EmptyScript)),
                "expected EmptyScript for `{empty:?}`"
            );
        }
    }

    #[test]
    fn clamps_budgets_to_ceilings_and_allows_zero_output_tokens() {
        let ceilings = BudgetCeilings {
            default_timeout_ms: 5_000,
            max_timeout_ms: 10_000,
            default_max_output_tokens: 1_000,
            max_output_tokens_ceiling: 2_000,
            memory_limit_bytes: 32 * 1024 * 1024,
        };
        let pragma = ScriptOptions {
            timeout_ms: Some(999_999),
            max_output_tokens: Some(99_999),
        };
        let resolved = ceilings.resolve(&pragma, None, None);
        assert_eq!(resolved.timeout_ms, 10_000);
        assert_eq!(resolved.max_output_tokens, 2_000);

        let zero_pragma = ScriptOptions {
            timeout_ms: None,
            max_output_tokens: Some(0),
        };
        let resolved_zero = ceilings.resolve(&zero_pragma, None, None);
        assert_eq!(resolved_zero.max_output_tokens, 0);

        let resolved_explicit_zero = ceilings.resolve(&pragma, None, Some(0));
        assert_eq!(resolved_explicit_zero.max_output_tokens, 0);
    }

    #[test]
    fn head_tail_spill_returns_unchanged_within_budget() {
        let dir = TempDir::new().unwrap();
        let text = "hello world";
        let outcome = truncate_head_tail_and_spill_in(text, 10, dir.path());
        assert!(!outcome.truncated);
        assert_eq!(outcome.text, text);
        assert_eq!(outcome.full_output_path, None);
        assert_eq!(outcome.full_output_error, None);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn head_tail_spill_preserves_utf8_head_and_tail_and_writes_full_file() {
        let dir = TempDir::new().unwrap();
        let full = format!("HEAD_你好🚀_{}_TAIL_世界🎉", "中".repeat(2_000));
        let outcome = truncate_head_tail_and_spill_in(&full, 20, dir.path());
        assert!(outcome.truncated);
        assert!(outcome.text.starts_with("HEAD_你好🚀_"));
        assert!(outcome.text.contains("tokens truncated…"));
        assert!(outcome.text.contains("_TAIL_世界🎉"));
        let path = outcome.full_output_path.as_deref().expect("spill path");
        assert!(
            outcome
                .text
                .ends_with(&format!("[Full output: {path} (read with offset/limit)]")),
            "unexpected text: {}",
            outcome.text
        );
        assert_eq!(outcome.full_output_error, None);
        assert!(
            Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("codemode-output-")
        );
        let spilled = fs::read_to_string(path).unwrap();
        assert_eq!(spilled, full);
    }

    #[test]
    fn head_tail_spill_with_zero_tokens_omits_body_and_spills() {
        let dir = TempDir::new().unwrap();
        let full = "alpha beta gamma delta epsilon";
        let outcome = truncate_head_tail_and_spill_in(full, 0, dir.path());
        assert!(outcome.truncated);
        assert!(!outcome.text.contains("alpha"));
        assert!(!outcome.text.contains("epsilon"));
        assert!(outcome.text.starts_with("…"));
        assert!(outcome.text.contains("tokens truncated…"));
        let path = outcome.full_output_path.as_deref().expect("spill path");
        assert!(
            outcome
                .text
                .contains(&format!("[Full output: {path} (read with offset/limit)]"))
        );
        assert_eq!(fs::read_to_string(path).unwrap(), full);
    }

    #[test]
    fn head_tail_spill_degrades_gracefully_on_write_error() {
        let dir = TempDir::new().unwrap();
        let missing_dir = dir.path().join("does-not-exist-subdir");
        let full = format!("HEAD_{}_TAIL", "X".repeat(500));
        let outcome = truncate_head_tail_and_spill_in(&full, 10, &missing_dir);
        assert!(outcome.truncated);
        assert!(outcome.text.starts_with("HEAD_"));
        assert!(outcome.text.contains("_TAIL"));
        assert!(outcome.text.contains("tokens truncated…"));
        assert!(outcome.text.contains("Full output spill failed"));
        assert_eq!(outcome.full_output_path, None);
        assert!(outcome.full_output_error.is_some());
    }

    #[test]
    fn truncates_oversized_output_on_utf8_boundary() {
        let sample = "你好世界".repeat(100);
        let (out, truncated) = truncate_to_token_budget(&sample, 10);
        assert!(truncated);
        assert!(out.contains("output truncated to max_output_tokens=10"));
    }

    #[test]
    fn parses_empty_json_object_pragma_and_handles_zero_token_empty_text() {
        let parsed = parse_script_options("// @options: {}\nreturn 7;").unwrap();
        assert_eq!(parsed.options, ScriptOptions::default());
        assert_eq!(parsed.preprocessed_code, "\nreturn 7;");

        let dir = TempDir::new().unwrap();
        let outcome = truncate_head_tail_and_spill_in("", 0, dir.path());
        assert!(!outcome.truncated);
        assert_eq!(outcome.text, "");
        assert_eq!(outcome.full_output_path, None);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        // Verify default OS temp-dir wrapper works and clean up afterward.
        let os_outcome = truncate_head_tail_and_spill("abcdef", 1);
        assert!(os_outcome.truncated);
        assert!(os_outcome.text.starts_with("ab\n…1 tokens truncated…\nef"));
        let os_path = os_outcome.full_output_path.expect("os spill path");
        assert_eq!(fs::read_to_string(&os_path).unwrap(), "abcdef");
        let _ = fs::remove_file(&os_path);
    }
}
