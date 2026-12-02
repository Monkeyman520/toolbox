use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use thiserror::Error;

pub const DEFAULT_BASH_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_MAX_BASH_OUTPUT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Error)]
pub enum HostToolError {
    #[error("path escapes restricted workspace root `{root}`: `{path}`")]
    PathOutsideRoot { root: String, path: String },

    #[error("invalid argument `{field}`: {message}")]
    InvalidArgument {
        field: &'static str,
        message: String,
    },

    #[error("file not found: `{0}`")]
    NotFound(String),

    #[error("file `{0}` is not valid UTF-8 text")]
    InvalidUtf8(String),

    #[error("oldText not found in `{path}`")]
    EditMatchNotFound { path: String },

    #[error("oldText matched {count} times in `{path}`; oldText must match uniquely")]
    EditMatchAmbiguous { path: String, count: usize },

    #[error("command timed out after {timeout_ms}ms")]
    CommandTimeout { timeout_ms: u64 },

    #[error("command aborted")]
    CommandAborted,

    #[error("I/O error on `{path}`: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone)]
pub struct HostContext {
    pub cwd: PathBuf,
    pub root: Option<PathBuf>,
    pub default_bash_timeout_ms: u64,
    pub max_bash_output_bytes: usize,
}

impl HostContext {
    pub fn new(cwd: PathBuf, root: Option<PathBuf>) -> Result<Self, HostToolError> {
        let resolved_cwd = if cwd.is_absolute() {
            cwd
        } else {
            std::env::current_dir()
                .map_err(|source| HostToolError::Io {
                    path: ".".to_string(),
                    source,
                })?
                .join(cwd)
        };
        let canonical_root = match root {
            Some(r) => {
                let abs = if r.is_absolute() {
                    r
                } else {
                    resolved_cwd.join(r)
                };
                let canon = fs::canonicalize(&abs).map_err(|source| HostToolError::Io {
                    path: abs.display().to_string(),
                    source,
                })?;
                Some(canon)
            }
            None => None,
        };

        Ok(Self {
            cwd: resolved_cwd,
            root: canonical_root,
            default_bash_timeout_ms: DEFAULT_BASH_TIMEOUT_MS,
            max_bash_output_bytes: DEFAULT_MAX_BASH_OUTPUT_BYTES,
        })
    }

    pub fn resolve_path(&self, raw_path: &str) -> Result<PathBuf, HostToolError> {
        if raw_path.trim().is_empty() {
            return Err(HostToolError::InvalidArgument {
                field: "path",
                message: "path must not be empty".to_string(),
            });
        }
        let candidate = Path::new(raw_path);
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.cwd.join(candidate)
        };

        let Some(root) = &self.root else {
            return Ok(joined);
        };

        let resolved =
            canonicalize_with_missing_tail(&joined).map_err(|source| HostToolError::Io {
                path: joined.display().to_string(),
                source,
            })?;

        if !resolved.starts_with(root) {
            return Err(HostToolError::PathOutsideRoot {
                root: root.display().to_string(),
                path: raw_path.to_string(),
            });
        }

        Ok(resolved)
    }
}

/// Canonicalize the deepest existing ancestor and lexically normalize remaining segments.
fn canonicalize_with_missing_tail(path: &Path) -> std::io::Result<PathBuf> {
    if path.exists() {
        return fs::canonicalize(path);
    }

    let mut missing_segments: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path.to_path_buf();

    loop {
        if current.exists() {
            let mut base = fs::canonicalize(&current)?;
            for seg in missing_segments.into_iter().rev() {
                base.push(seg);
                base = normalize_lexical(&base);
                if base.exists() {
                    base = fs::canonicalize(&base)?;
                }
            }
            return Ok(base);
        }

        match current.file_name() {
            Some(name) => {
                missing_segments.push(name.to_os_string());
                if !current.pop() {
                    return Ok(normalize_lexical(path));
                }
            }
            None => {
                // Handles trailing `..` or `.` segments before reaching an existing ancestor.
                let normalized = normalize_lexical(&current);
                if normalized == current {
                    return Ok(normalize_lexical(path));
                }
                current = normalized;
            }
        }
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReadArgs {
    pub path: String,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReadOutput {
    Text {
        path: String,
        content: String,
        total_lines: usize,
        start_line: usize,
        end_line: usize,
        truncated: bool,
    },
    Image {
        path: String,
        mime_type: String,
        data_base64: String,
        byte_length: usize,
    },
}

pub fn detect_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return Some("image/jpeg");
    }
    if bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

pub fn read_file(ctx: &HostContext, args: ReadArgs) -> Result<ReadOutput, HostToolError> {
    if let Some(0) = args.offset {
        return Err(HostToolError::InvalidArgument {
            field: "offset",
            message: "offset is 1-based and must be >= 1".to_string(),
        });
    }

    let resolved = ctx.resolve_path(&args.path)?;
    let bytes = fs::read(&resolved).map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            HostToolError::NotFound(args.path.clone())
        } else {
            HostToolError::Io {
                path: args.path.clone(),
                source,
            }
        }
    })?;

    if let Some(mime) = detect_image_mime(&bytes) {
        return Ok(ReadOutput::Image {
            path: args.path,
            mime_type: mime.to_string(),
            data_base64: BASE64_STANDARD.encode(&bytes),
            byte_length: bytes.len(),
        });
    }

    let text =
        String::from_utf8(bytes).map_err(|_| HostToolError::InvalidUtf8(args.path.clone()))?;
    let lines: Vec<&str> = text.lines().collect();
    let total_lines = lines.len();

    if total_lines == 0 {
        return Ok(ReadOutput::Text {
            path: args.path,
            content: String::new(),
            total_lines: 0,
            start_line: 0,
            end_line: 0,
            truncated: false,
        });
    }

    let start_1based = args.offset.unwrap_or(1);
    if start_1based > total_lines {
        return Ok(ReadOutput::Text {
            path: args.path,
            content: String::new(),
            total_lines,
            start_line: start_1based,
            end_line: total_lines,
            truncated: false,
        });
    }

    let start_idx = start_1based - 1;
    let end_idx = match args.limit {
        Some(limit) => start_idx.saturating_add(limit).min(total_lines),
        None => total_lines,
    };

    let sliced = if args.offset.is_none() && args.limit.is_none() {
        text
    } else {
        lines[start_idx..end_idx].join("\n")
    };
    let truncated = end_idx < total_lines;

    Ok(ReadOutput::Text {
        path: args.path,
        content: sliced,
        total_lines,
        start_line: start_1based,
        end_line: end_idx,
        truncated,
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct WriteArgs {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WriteOutput {
    pub path: String,
    pub bytes_written: usize,
}

pub fn write_file(ctx: &HostContext, args: WriteArgs) -> Result<WriteOutput, HostToolError> {
    let resolved = ctx.resolve_path(&args.path)?;
    if let Some(parent) = resolved.parent() {
        fs::create_dir_all(parent).map_err(|source| HostToolError::Io {
            path: parent.display().to_string(),
            source,
        })?;
    }

    let bytes = args.content.as_bytes();
    atomic_write(&resolved, bytes).map_err(|source| HostToolError::Io {
        path: args.path.clone(),
        source,
    })?;

    Ok(WriteOutput {
        path: args.path,
        bytes_written: bytes.len(),
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct EditArgs {
    pub path: String,
    #[serde(rename = "oldText")]
    pub old_text: String,
    #[serde(rename = "newText")]
    pub new_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EditOutput {
    pub path: String,
    pub replaced: bool,
    pub bytes_written: usize,
}

pub fn edit_file(ctx: &HostContext, args: EditArgs) -> Result<EditOutput, HostToolError> {
    if args.old_text.is_empty() {
        return Err(HostToolError::InvalidArgument {
            field: "oldText",
            message: "oldText must not be empty".to_string(),
        });
    }

    let resolved = ctx.resolve_path(&args.path)?;
    let raw = fs::read(&resolved).map_err(|source| {
        if source.kind() == std::io::ErrorKind::NotFound {
            HostToolError::NotFound(args.path.clone())
        } else {
            HostToolError::Io {
                path: args.path.clone(),
                source,
            }
        }
    })?;
    let content =
        String::from_utf8(raw).map_err(|_| HostToolError::InvalidUtf8(args.path.clone()))?;

    let match_count = content.matches(&args.old_text).count();
    if match_count == 0 {
        return Err(HostToolError::EditMatchNotFound { path: args.path });
    }
    if match_count > 1 {
        return Err(HostToolError::EditMatchAmbiguous {
            path: args.path,
            count: match_count,
        });
    }

    let updated = content.replacen(&args.old_text, &args.new_text, 1);
    let bytes = updated.as_bytes();
    atomic_write(&resolved, bytes).map_err(|source| HostToolError::Io {
        path: args.path.clone(),
        source,
    })?;

    Ok(EditOutput {
        path: args.path,
        replaced: true,
        bytes_written: bytes.len(),
    })
}

fn atomic_write(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(target).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn read_text_with_offset_and_limit() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("sample.txt");
        fs::write(&file, "line1\nline2\nline3\nline4\n").unwrap();

        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res = read_file(
            &ctx,
            ReadArgs {
                path: "sample.txt".to_string(),
                offset: Some(2),
                limit: Some(2),
            },
        )
        .unwrap();

        assert_eq!(
            res,
            ReadOutput::Text {
                path: "sample.txt".to_string(),
                content: "line2\nline3".to_string(),
                total_lines: 4,
                start_line: 2,
                end_line: 3,
                truncated: true,
            }
        );
    }

    #[test]
    fn read_detects_png_image() {
        let dir = TempDir::new().unwrap();
        let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR";
        fs::write(dir.path().join("icon.png"), png_bytes).unwrap();

        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res = read_file(
            &ctx,
            ReadArgs {
                path: "icon.png".to_string(),
                offset: None,
                limit: None,
            },
        )
        .unwrap();

        match res {
            ReadOutput::Image {
                mime_type,
                data_base64,
                byte_length,
                ..
            } => {
                assert_eq!(mime_type, "image/png");
                assert_eq!(byte_length, png_bytes.len());
                assert_eq!(BASE64_STANDARD.decode(data_base64).unwrap(), png_bytes);
            }
            other => panic!("expected Image output, got {other:?}"),
        }
    }

    #[test]
    fn write_creates_parents_and_overwrites_atomically() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();

        let out = write_file(
            &ctx,
            WriteArgs {
                path: "nested/dir/hello.txt".to_string(),
                content: "first".to_string(),
            },
        )
        .unwrap();
        assert_eq!(out.bytes_written, 5);
        assert_eq!(
            fs::read_to_string(dir.path().join("nested/dir/hello.txt")).unwrap(),
            "first"
        );

        write_file(
            &ctx,
            WriteArgs {
                path: "nested/dir/hello.txt".to_string(),
                content: "second".to_string(),
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("nested/dir/hello.txt")).unwrap(),
            "second"
        );
    }

    #[test]
    fn edit_replaces_unique_and_rejects_zero_or_multiple_matches() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("code.ts");
        fs::write(&path, "const a = foo;\nconst b = bar;\nconst c = foo;\n").unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();

        // 0 matches
        let err = edit_file(
            &ctx,
            EditArgs {
                path: "code.ts".to_string(),
                old_text: "baz".to_string(),
                new_text: "qux".to_string(),
            },
        )
        .unwrap_err();
        assert!(matches!(err, HostToolError::EditMatchNotFound { .. }));

        // 2 matches
        let err = edit_file(
            &ctx,
            EditArgs {
                path: "code.ts".to_string(),
                old_text: "foo".to_string(),
                new_text: "qux".to_string(),
            },
        )
        .unwrap_err();
        assert!(matches!(
            err,
            HostToolError::EditMatchAmbiguous { count: 2, .. }
        ));
        // File must be untouched after failed edits
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "const a = foo;\nconst b = bar;\nconst c = foo;\n"
        );

        // Unique match succeeds
        let ok = edit_file(
            &ctx,
            EditArgs {
                path: "code.ts".to_string(),
                old_text: "const b = bar;".to_string(),
                new_text: "const b = baz;".to_string(),
            },
        )
        .unwrap();
        assert!(ok.replaced);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "const a = foo;\nconst b = baz;\nconst c = foo;\n"
        );
    }

    #[test]
    fn restrict_root_blocks_parent_traversal() {
        let outer = TempDir::new().unwrap();
        let workspace = outer.path().join("ws");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(outer.path().join("secret.txt"), "top-secret").unwrap();

        let ctx = HostContext::new(workspace.clone(), Some(workspace)).unwrap();
        let err = read_file(
            &ctx,
            ReadArgs {
                path: "../secret.txt".to_string(),
                offset: None,
                limit: None,
            },
        )
        .unwrap_err();
        assert!(matches!(err, HostToolError::PathOutsideRoot { .. }));

        let err = write_file(
            &ctx,
            WriteArgs {
                path: "../escape/new.txt".to_string(),
                content: "nope".to_string(),
            },
        )
        .unwrap_err();
        assert!(matches!(err, HostToolError::PathOutsideRoot { .. }));
    }

    #[test]
    fn bash_defaults_use_1_mib_and_aborted_error_formats_cleanly() {
        assert_eq!(DEFAULT_MAX_BASH_OUTPUT_BYTES, 1_048_576);
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        assert_eq!(ctx.max_bash_output_bytes, 1_048_576);
        assert_eq!(HostToolError::CommandAborted.to_string(), "command aborted");
    }
}
