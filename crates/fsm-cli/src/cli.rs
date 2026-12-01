use std::collections::BTreeSet;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::{FsmError, Result};

/// Default chunk size (500 MiB).
pub const DEFAULT_CHUNK_SIZE: u64 = 500 * 1024 * 1024;

#[derive(Debug, Parser)]
#[command(
    name = "fsm-cli",
    version,
    about = "High-throughput large file split, verify, and fault-tolerant merge CLI"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Split a large file into raw or self-describing embedded chunks
    Split(SplitArgs),
    /// Verify chunk integrity and print actionable repair commands on failure
    Verify(VerifyArgs),
    /// Merge chunks back into the original file with optional sparse, resume, or in-place patch
    Merge(MergeArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SplitFormat {
    /// Bare payload chunks with external `<filename>.meta.json`
    Raw,
    /// Self-describing `FSM1` chunks with embedded Protobuf headers
    Embedded,
}

#[derive(Debug, Clone, Args)]
pub struct SplitArgs {
    /// Path to the input file to split
    pub input: PathBuf,

    /// Output directory for generated chunks (and meta.json in raw mode)
    #[arg(short = 'o', long = "output", default_value = ".")]
    pub output: PathBuf,

    /// Chunk size (default: 500M; supports B, K, M, G, T and decimals, e.g. 1.5M)
    #[arg(short = 's', long = "chunk-size")]
    pub chunk_size: Option<String>,

    /// Chunk output format (default: raw; with --chunks, may inherit from existing output)
    #[arg(long = "format", value_enum)]
    pub format: Option<SplitFormat>,

    /// Number of concurrent worker threads (default: min(4, logical CPUs))
    #[arg(short = 'w', long = "workers")]
    pub workers: Option<usize>,

    /// Force re-splitting all selected chunks instead of skipping valid existing chunks
    #[arg(long = "force")]
    pub force: bool,

    /// Re-split only specific 1-based chunk indices or ranges (e.g. 10 or 2,5,10-12)
    #[arg(long = "chunks")]
    pub chunks: Option<String>,

    /// Compute whole-file SHA-256 and embed it into every embedded chunk header
    #[arg(long = "with-file-hash")]
    pub with_file_hash: bool,
}

#[derive(Debug, Clone, Args)]
pub struct VerifyArgs {
    /// Path to `<filename>.meta.json` (raw mode) or chunk directory (embedded mode)
    pub target: PathBuf,

    /// Number of concurrent worker threads (default: min(4, logical CPUs))
    #[arg(short = 'w', long = "workers")]
    pub workers: Option<usize>,

    /// Filter by original filename when an embedded directory contains multiple source files
    #[arg(long = "filter")]
    pub filter: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct MergeArgs {
    /// Path to `<filename>.meta.json` (raw mode) or chunk directory (embedded mode)
    pub target: PathBuf,

    /// Output file path (default: ./<original_filename>)
    #[arg(short = 'o', long = "output")]
    pub output: Option<PathBuf>,

    /// Abort immediately on any missing, corrupt, or mismatched chunk
    #[arg(long = "strict")]
    pub strict: bool,

    /// Use sparse holes instead of writing physical zeros for missing/corrupt chunks
    #[arg(long = "sparse")]
    pub sparse: bool,

    /// Resume an interrupted full merge using `<output>.merging.state.json`
    #[arg(long = "resume", conflicts_with = "patch")]
    pub resume: bool,

    /// Patch only specific 1-based chunks in place in an existing output file (e.g. 10 or 2,5,10-12)
    #[arg(long = "patch", value_name = "CHUNKS", conflicts_with = "resume")]
    pub patch: Option<String>,

    /// Verify whole-file SHA-256 of the output file against original_sha256
    #[arg(long = "verify-output")]
    pub verify_output: bool,

    /// Filter by original filename when an embedded directory contains multiple source files
    #[arg(long = "filter")]
    pub filter: Option<String>,
}

/// Default worker count: `min(4, logical CPUs)` with a floor of 1.
pub fn default_workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().min(4))
        .unwrap_or(1)
        .max(1)
}

/// Resolve user-specified worker count, validating it is at least 1.
pub fn resolve_workers(workers: Option<usize>) -> Result<usize> {
    match workers {
        Some(0) => Err(FsmError::InvalidInput(
            "worker count must be at least 1".to_string(),
        )),
        Some(n) => Ok(n),
        None => Ok(default_workers()),
    }
}

/// Parse a human-readable byte size string such as `500M`, `1.5G`, `1024`, `512K`, `2T`.
/// Binary multiples (`K = 1024`, `M = 1024^2`, `G = 1024^3`, `T = 1024^4`) are used.
pub fn parse_size(raw: &str) -> Result<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FsmError::InvalidInput("chunk size cannot be empty".into()));
    }

    let split_idx = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(trimmed.len());

    let num_part = trimmed[..split_idx].trim();
    let unit_part = trimmed[split_idx..].trim().to_ascii_uppercase();

    if num_part.is_empty() {
        return Err(FsmError::InvalidInput(format!(
            "invalid chunk size '{raw}': missing numeric value"
        )));
    }

    let multiplier: f64 = match unit_part.as_str() {
        "" | "B" => 1.0,
        "K" | "KB" | "KIB" => 1024.0,
        "M" | "MB" | "MIB" => 1024.0 * 1024.0,
        "G" | "GB" | "GIB" => 1024.0 * 1024.0 * 1024.0,
        "T" | "TB" | "TIB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => {
            return Err(FsmError::InvalidInput(format!(
                "invalid chunk size unit '{unit_part}' in '{raw}' (expected B, K, M, G, or T)"
            )));
        }
    };

    // Prefer exact integer arithmetic when there is no decimal point.
    if !num_part.contains('.') {
        let base: u64 = num_part
            .parse()
            .map_err(|_| FsmError::InvalidInput(format!("invalid chunk size number '{raw}'")))?;
        let mult_u64 = multiplier as u64;
        let bytes = base
            .checked_mul(mult_u64)
            .ok_or_else(|| FsmError::InvalidInput(format!("chunk size overflow: '{raw}'")))?;
        if bytes == 0 {
            return Err(FsmError::InvalidInput(
                "chunk size must be greater than 0".into(),
            ));
        }
        return Ok(bytes);
    }

    let value: f64 = num_part
        .parse()
        .map_err(|_| FsmError::InvalidInput(format!("invalid chunk size number '{raw}'")))?;
    if !value.is_finite() || value <= 0.0 {
        return Err(FsmError::InvalidInput(format!(
            "chunk size must be a positive finite number: '{raw}'"
        )));
    }

    let bytes_f = (value * multiplier).floor();
    if !bytes_f.is_finite() || bytes_f < 1.0 || bytes_f > (u64::MAX as f64) {
        return Err(FsmError::InvalidInput(format!(
            "chunk size out of range: '{raw}'"
        )));
    }

    Ok(bytes_f as u64)
}

/// Parse a 1-based chunk index specification like `"10"` or `"2,5,10-12"`.
/// Returns sorted, deduplicated 1-based indices.
pub fn parse_chunk_spec(spec: &str) -> Result<Vec<u32>> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(FsmError::InvalidInput(
            "chunk specification cannot be empty".into(),
        ));
    }

    let mut set = BTreeSet::new();
    for token in trimmed.split(',') {
        let part = token.trim();
        if part.is_empty() {
            return Err(FsmError::InvalidInput(format!(
                "empty element in chunk specification '{spec}'"
            )));
        }

        if let Some((start_s, end_s)) = part.split_once('-') {
            if end_s.contains('-') {
                return Err(FsmError::InvalidInput(format!(
                    "invalid range '{part}' in chunk specification '{spec}'"
                )));
            }
            let start: u32 = start_s.trim().parse().map_err(|_| {
                FsmError::InvalidInput(format!("invalid chunk index '{start_s}' in '{spec}'"))
            })?;
            let end: u32 = end_s.trim().parse().map_err(|_| {
                FsmError::InvalidInput(format!("invalid chunk index '{end_s}' in '{spec}'"))
            })?;
            if start == 0 || end == 0 {
                return Err(FsmError::InvalidInput(format!(
                    "chunk indices are 1-based (got 0 in '{spec}')"
                )));
            }
            if start > end {
                return Err(FsmError::InvalidInput(format!(
                    "reversed chunk range '{start}-{end}' in '{spec}'"
                )));
            }
            for idx in start..=end {
                set.insert(idx);
            }
        } else {
            let idx: u32 = part.parse().map_err(|_| {
                FsmError::InvalidInput(format!("invalid chunk index '{part}' in '{spec}'"))
            })?;
            if idx == 0 {
                return Err(FsmError::InvalidInput(format!(
                    "chunk indices are 1-based (got 0 in '{spec}')"
                )));
            }
            set.insert(idx);
        }
    }

    Ok(set.into_iter().collect())
}

/// Format a list of 1-based chunk indices into compact ascending range notation (e.g. `1-3,5,10-11`).
pub fn format_chunk_ranges(indices: &[u32]) -> String {
    if indices.is_empty() {
        return String::new();
    }
    let sorted: Vec<u32> = indices
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let mut parts = Vec::new();
    let mut start = sorted[0];
    let mut prev = sorted[0];

    for &idx in &sorted[1..] {
        if idx == prev + 1 {
            prev = idx;
        } else {
            if start == prev {
                parts.push(start.to_string());
            } else {
                parts.push(format!("{start}-{prev}"));
            }
            start = idx;
            prev = idx;
        }
    }

    if start == prev {
        parts.push(start.to_string());
    } else {
        parts.push(format!("{start}-{prev}"));
    }

    parts.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_size_units_and_decimals() {
        assert_eq!(parse_size("1024").unwrap(), 1024);
        assert_eq!(parse_size("512B").unwrap(), 512);
        assert_eq!(parse_size("1K").unwrap(), 1024);
        assert_eq!(parse_size("1M").unwrap(), 1_048_576);
        assert_eq!(parse_size("500m").unwrap(), 500 * 1_048_576);
        assert_eq!(parse_size("1.5M").unwrap(), 1_572_864);
        assert_eq!(parse_size("2G").unwrap(), 2 * 1024 * 1024 * 1024);
        assert_eq!(parse_size("1T").unwrap(), 1024u64.pow(4));
    }

    #[test]
    fn parse_size_rejects_invalid() {
        assert!(parse_size("").is_err());
        assert!(parse_size("0").is_err());
        assert!(parse_size("0M").is_err());
        assert!(parse_size("-10M").is_err());
        assert!(parse_size("10X").is_err());
        assert!(parse_size("MB").is_err());
    }

    #[test]
    fn parse_chunk_spec_valid_and_invalid() {
        assert_eq!(parse_chunk_spec("10").unwrap(), vec![10]);
        assert_eq!(
            parse_chunk_spec("2,5,10-12").unwrap(),
            vec![2, 5, 10, 11, 12]
        );
        assert_eq!(parse_chunk_spec("5, 2, 3-5").unwrap(), vec![2, 3, 4, 5]);

        assert!(parse_chunk_spec("").is_err());
        assert!(parse_chunk_spec("0").is_err());
        assert!(parse_chunk_spec("0-3").is_err());
        assert!(parse_chunk_spec("12-10").is_err());
        assert!(parse_chunk_spec("1-2-3").is_err());
        assert!(parse_chunk_spec("1,,2").is_err());
        assert!(parse_chunk_spec("abc").is_err());
    }

    #[test]
    fn format_chunk_ranges_compacts() {
        assert_eq!(format_chunk_ranges(&[]), "");
        assert_eq!(format_chunk_ranges(&[10]), "10");
        assert_eq!(format_chunk_ranges(&[12, 10, 11, 2, 5]), "2,5,10-12");
    }

    #[test]
    fn cli_rejects_patch_with_resume() {
        let res = Cli::try_parse_from([
            "fsm-cli",
            "merge",
            "backup.meta.json",
            "--resume",
            "--patch",
            "10",
        ]);
        assert!(res.is_err());
    }

    #[test]
    fn cli_accepts_patch_range_and_strict() {
        let cli = Cli::try_parse_from([
            "fsm-cli",
            "merge",
            "chunks_dir",
            "--patch",
            "2,5,10-12",
            "--strict",
            "--verify-output",
            "--filter",
            "backup.tar.gz",
        ])
        .unwrap();
        match cli.command {
            Commands::Merge(args) => {
                assert_eq!(args.patch.as_deref(), Some("2,5,10-12"));
                assert!(args.strict);
                assert!(args.verify_output);
                assert_eq!(args.filter.as_deref(), Some("backup.tar.gz"));
            }
            _ => panic!("expected Merge subcommand"),
        }
    }
}
