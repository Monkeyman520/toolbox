use std::fs::File;
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub mod cli;
pub mod frame;
pub mod merge;
pub mod meta;
pub mod platform;
pub mod split;
pub mod verify;

/// Fixed 8 MiB heap buffer size for streaming I/O, hashing, and zero-fill loops.
pub const IO_BUFFER_SIZE: usize = 8 * 1024 * 1024;

/// Structured errors returned by core `fsm-cli` library operations.
#[derive(Debug, Error)]
pub enum FsmError {
    #[error("{0}")]
    InvalidInput(String),

    #[error("verification failed: {0}")]
    VerificationFailed(String),

    #[error("strict mode violation: {0}")]
    StrictViolation(String),

    #[error("ambiguous embedded directory: {0}")]
    AmbiguousDirectory(String),

    #[error("metadata inconsistency: {0}")]
    MetadataInconsistent(String),

    #[error("duplicate conflicting chunk {index}: {details}")]
    ConflictingDuplicate { index: u32, details: String },

    #[error("frame error in {path}: {source}")]
    Frame {
        path: PathBuf,
        #[source]
        source: frame::FrameError,
    },

    #[error(transparent)]
    Io(#[from] io::Error),

    #[error(transparent)]
    Json(#[from] serde_json::Error),

    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

pub type Result<T> = std::result::Result<T, FsmError>;

/// Create a TTY-aware byte progress bar that degrades silently when stderr is not a terminal.
pub fn make_progress_bar(total_bytes: u64, message: &str) -> ProgressBar {
    if !io::stderr().is_terminal() {
        return ProgressBar::with_draw_target(Some(total_bytes), ProgressDrawTarget::hidden());
    }

    let pb = ProgressBar::with_draw_target(Some(total_bytes), ProgressDrawTarget::stderr());
    let style = ProgressStyle::with_template(
        "{msg} [{elapsed_precise}] [{wide_bar:.cyan/blue}] {bytes}/{total_bytes} ({bytes_per_sec}, {eta})",
    )
    .unwrap_or_else(|_| ProgressStyle::default_bar())
    .progress_chars("#>-");
    pb.set_style(style);
    pb.set_message(message.to_string());
    pb
}

/// Stream-hash an entire file using a heap buffer capped at 8 MiB.
pub fn hash_file(path: &Path, pb: Option<&ProgressBar>) -> Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len == 0 {
        let digest: [u8; 32] = Sha256::new().finalize().into();
        return Ok(digest);
    }

    let mut hasher = Sha256::new();
    let buf_len = (file_len.min(IO_BUFFER_SIZE as u64) as usize).max(1);
    let mut buf = vec![0u8; buf_len];

    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        if let Some(bar) = pb {
            bar.inc(n as u64);
        }
    }

    let digest: [u8; 32] = hasher.finalize().into();
    Ok(digest)
}

/// Stream-hash `len` bytes from `path` starting at `offset` using a heap buffer capped at 8 MiB.
pub fn hash_file_range(
    path: &Path,
    offset: u64,
    len: u64,
    pb: Option<&ProgressBar>,
) -> Result<[u8; 32]> {
    if len == 0 {
        let digest: [u8; 32] = Sha256::new().finalize().into();
        return Ok(digest);
    }

    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut hasher = Sha256::new();
    let buf_len = len.min(IO_BUFFER_SIZE as u64) as usize;
    let mut buf = vec![0u8; buf_len];
    let mut remaining = len;

    while remaining > 0 {
        let to_read = remaining.min(buf.len() as u64) as usize;
        let n = file.read(&mut buf[..to_read])?;
        if n == 0 {
            return Err(FsmError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "unexpected EOF while hashing '{}' (remaining {remaining} bytes)",
                    path.display()
                ),
            )));
        }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
        if let Some(bar) = pb {
            bar.inc(n as u64);
        }
    }

    let digest: [u8; 32] = hasher.finalize().into();
    Ok(digest)
}

/// Stream exactly `len` bytes from `reader` into `writer` using a heap buffer capped at 8 MiB,
/// returning the SHA-256 digest of the transferred bytes.
pub fn copy_exact_and_hash<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    len: u64,
    pb: Option<&ProgressBar>,
) -> Result<[u8; 32]> {
    if len == 0 {
        let digest: [u8; 32] = Sha256::new().finalize().into();
        return Ok(digest);
    }

    let mut hasher = Sha256::new();
    let buf_len = len.min(IO_BUFFER_SIZE as u64) as usize;
    let mut buf = vec![0u8; buf_len];
    let mut remaining = len;

    while remaining > 0 {
        let to_read = remaining.min(buf.len() as u64) as usize;
        let n = reader.read(&mut buf[..to_read])?;
        if n == 0 {
            return Err(FsmError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("unexpected EOF during stream copy (remaining {remaining} bytes)"),
            )));
        }
        writer.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        remaining -= n as u64;
        if let Some(bar) = pb {
            bar.inc(n as u64);
        }
    }

    let digest: [u8; 32] = hasher.finalize().into();
    Ok(digest)
}

/// Write exactly `len` zero bytes into `writer` using a heap buffer capped at 8 MiB.
pub fn write_zeros_exact<W: Write>(
    writer: &mut W,
    len: u64,
    pb: Option<&ProgressBar>,
) -> Result<()> {
    if len == 0 {
        return Ok(());
    }

    let buf_len = len.min(IO_BUFFER_SIZE as u64) as usize;
    let buf = vec![0u8; buf_len];
    let mut remaining = len;

    while remaining > 0 {
        let to_write = remaining.min(buf.len() as u64) as usize;
        writer.write_all(&buf[..to_write])?;
        remaining -= to_write as u64;
        if let Some(bar) = pb {
            bar.inc(to_write as u64);
        }
    }

    Ok(())
}

/// Compute expected `(offset, payload_size)` for a 1-based chunk index.
pub fn chunk_bounds(original_size: u64, chunk_size: u64, index: u32) -> (u64, u64) {
    if original_size == 0 {
        return (0, 0);
    }
    let offset = u64::from(index - 1) * chunk_size;
    let size = original_size.saturating_sub(offset).min(chunk_size);
    (offset, size)
}
