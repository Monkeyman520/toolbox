use serde::Deserialize;
use thiserror::Error;

pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_MAX_TIMEOUT_MS: u64 = 120_000;
pub const DEFAULT_MAX_OUTPUT_TOKENS: usize = 4_000;
pub const DEFAULT_MAX_OUTPUT_TOKENS_CEILING: usize = 32_000;
pub const DEFAULT_MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
const CHARS_PER_TOKEN: usize = 4;

#[derive(Debug, Error)]
pub enum OptionsError {
    #[error("invalid `@options` pragma JSON on line {line}: {source}")]
    InvalidPragmaJson {
        line: usize,
        #[source]
        source: serde_json::Error,
    },
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct ScriptOptions {
    pub timeout_ms: Option<u64>,
    pub max_output_tokens: Option<usize>,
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
            .clamp(1, self.max_output_tokens_ceiling);

        ExecutionBudgets {
            timeout_ms,
            max_output_tokens,
            memory_limit_bytes: self.memory_limit_bytes,
        }
    }
}

/// Parses an optional Pi-style first-line pragma:
/// `// @options: {"timeout_ms": 2000, "max_output_tokens": 500}`
pub fn parse_options_pragma(code: &str) -> Result<ScriptOptions, OptionsError> {
    for (idx, raw_line) in code.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(after_slashes) = trimmed.strip_prefix("//") {
            let after_slashes = after_slashes.trim_start();
            if let Some(json_part) = after_slashes.strip_prefix("@options:") {
                let parsed: ScriptOptions =
                    serde_json::from_str(json_part.trim()).map_err(|source| {
                        OptionsError::InvalidPragmaJson {
                            line: idx + 1,
                            source,
                        }
                    })?;
                return Ok(parsed);
            }
        }
        break;
    }
    Ok(ScriptOptions::default())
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

fn env_u64(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.trim().parse().ok()
}

fn env_usize(key: &str) -> Option<usize> {
    std::env::var(key).ok()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_first_line_options_pragma() {
        let code = "// @options: {\"timeout_ms\": 250, \"max_output_tokens\": 128}\nreturn 1;";
        let opts = parse_options_pragma(code).unwrap();
        assert_eq!(opts.timeout_ms, Some(250));
        assert_eq!(opts.max_output_tokens, Some(128));
    }

    #[test]
    fn ignores_regular_comments_and_missing_pragma() {
        let code = "// hello\nreturn 42;";
        assert_eq!(
            parse_options_pragma(code).unwrap(),
            ScriptOptions::default()
        );
    }

    #[test]
    fn rejects_invalid_options_json() {
        let code = "// @options: {broken}\nreturn 1;";
        assert!(matches!(
            parse_options_pragma(code),
            Err(OptionsError::InvalidPragmaJson { line: 1, .. })
        ));
    }

    #[test]
    fn clamps_budgets_to_ceilings() {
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
    }

    #[test]
    fn truncates_oversized_output_on_utf8_boundary() {
        let sample = "你好世界".repeat(100);
        let (out, truncated) = truncate_to_token_budget(&sample, 10);
        assert!(truncated);
        assert!(out.contains("output truncated to max_output_tokens=10"));
    }
}
