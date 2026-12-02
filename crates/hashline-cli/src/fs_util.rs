use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use tempfile::NamedTempFile;

use crate::anchor_table::MAX_HASH_LINES;
use crate::error::{ErrorCode, HashlineError, HashlineResult};
use crate::hasher::content_checksum;

pub const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024; // 100 MB

#[derive(Debug, Clone)]
pub struct HostContext {
    pub cwd: PathBuf,
    pub root: Option<PathBuf>,
}

impl HostContext {
    pub fn new(cwd: PathBuf, root: Option<PathBuf>) -> HashlineResult<Self> {
        let abs_cwd = if cwd.is_absolute() {
            cwd
        } else {
            std::env::current_dir()
                .map_err(|e| {
                    HashlineError::new(ErrorCode::Access, format!("Cannot resolve cwd: {e}"))
                })?
                .join(cwd)
        };
        let norm_cwd = canonicalize_or_lexical(&abs_cwd);
        let norm_root = root.map(|r| {
            let abs = if r.is_absolute() { r } else { norm_cwd.join(r) };
            canonicalize_or_lexical(&abs)
        });
        Ok(Self {
            cwd: norm_cwd,
            root: norm_root,
        })
    }

    pub fn resolve_path(&self, raw: &str) -> HashlineResult<PathBuf> {
        if raw.trim().is_empty() {
            return Err(HashlineError::new(
                ErrorCode::BadShape,
                "Path must not be empty.",
            ));
        }
        let candidate = Path::new(raw);
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.cwd.join(candidate)
        };
        let resolved = canonicalize_or_lexical(&joined);
        if let Some(root) = &self.root
            && !path_starts_with_normalized(&resolved, root)
        {
            return Err(HashlineError::new(
                ErrorCode::Access,
                format!(
                    "Path `{}` escapes workspace root `{}`.",
                    resolved.display(),
                    root.display()
                ),
            ));
        }
        Ok(resolved)
    }

    pub fn display_path(&self, path: &Path) -> String {
        if let Ok(rel) = path.strip_prefix(&self.cwd) {
            return rel.to_string_lossy().replace('\\', "/");
        }
        path.to_string_lossy().replace('\\', "/")
    }
}

pub fn canonicalize_or_lexical(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return strip_verbatim_prefix(canon);
    }
    // Canonicalize deepest existing ancestor so symlinks in parent directories are resolved.
    let mut existing = path.to_path_buf();
    let mut suffix = Vec::new();
    while !existing.exists() {
        if let Some(name) = existing.file_name() {
            suffix.push(name.to_os_string());
        } else {
            break;
        }
        if !existing.pop() {
            break;
        }
    }
    let mut base = if existing.exists() {
        fs::canonicalize(&existing)
            .map(strip_verbatim_prefix)
            .unwrap_or(existing)
    } else {
        existing
    };
    for part in suffix.into_iter().rev() {
        base.push(part);
    }
    lexical_normalize(&base)
}

fn strip_verbatim_prefix(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{stripped}"));
        }
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    p
}

fn lexical_normalize(path: &Path) -> PathBuf {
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

fn path_starts_with_normalized(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let p = path.to_string_lossy().to_ascii_lowercase();
        let r = root.to_string_lossy().to_ascii_lowercase();
        if p == r {
            return true;
        }
        let r_slash = if r.ends_with('\\') || r.ends_with('/') {
            r
        } else {
            format!("{r}\\")
        };
        p.starts_with(&r_slash)
    }
    #[cfg(not(windows))]
    {
        path.starts_with(root)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFingerprint {
    pub id: String,
    pub len: u64,
    pub mtime_ns: u128,
    pub content_hash: u64,
}

pub fn fingerprint_from_meta(
    path: &Path,
    meta: &fs::Metadata,
    raw_bytes: &[u8],
) -> FileFingerprint {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0u64;

    let hash = content_checksum(raw_bytes);
    let id = format!(
        "v2|{}|{ino}|{mtime_ns}|{}",
        path.to_string_lossy(),
        meta.len()
    );
    FileFingerprint {
        id,
        len: meta.len(),
        mtime_ns,
        content_hash: hash,
    }
}

#[derive(Debug, Clone)]
pub struct TextFile {
    pub path: PathBuf,
    pub bom: bool,
    pub lines: Vec<String>,
    pub line_endings: Vec<String>,
    pub default_eol: String,
    pub had_utf8_errors: bool,
    pub raw_bytes: Vec<u8>,
    pub fingerprint: FileFingerprint,
}

impl TextFile {
    pub fn is_empty_file(&self) -> bool {
        self.raw_bytes.is_empty() || (self.bom && self.raw_bytes.len() == 3)
    }

    pub fn ends_with_newline(&self) -> bool {
        self.line_endings
            .last()
            .map(|e| !e.is_empty())
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone)]
pub enum LoadedFile {
    Text(TextFile),
    Image {
        path: PathBuf,
        mime_type: String,
        bytes: Vec<u8>,
    },
}

pub fn detect_supported_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        // Only treat BM as BMP if it is not valid NUL-free UTF-8 text.
        let sample = &bytes[..bytes.len().min(8192)];
        if sample.contains(&0) || std::str::from_utf8(sample).is_err() {
            return Some("image/bmp");
        }
    }
    None
}

fn has_utf16_or_utf32_bom(bytes: &[u8]) -> bool {
    if bytes.len() >= 4
        && (bytes.starts_with(&[0xFF, 0xFE, 0x00, 0x00])
            || bytes.starts_with(&[0x00, 0x00, 0xFE, 0xFF]))
    {
        return true;
    }
    if bytes.len() >= 2 && (bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF])) {
        return true;
    }
    false
}

/// Split text content into `(lines, line_endings, default_eol)` such that
/// concatenating `lines[i] + line_endings[i]` reproduces the exact text.
/// An empty string yields 1 empty line `("", "")`.
pub fn split_lines_preserving_eol(text: &str) -> (Vec<String>, Vec<String>, String) {
    if text.is_empty() {
        return (vec![String::new()], vec![String::new()], "\n".to_string());
    }

    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut endings = Vec::new();
    let mut lf_count = 0usize;
    let mut crlf_count = 0usize;
    let mut cr_count = 0usize;

    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    lines.push(text[start..i].to_string());
                    endings.push("\r\n".to_string());
                    crlf_count += 1;
                    i += 2;
                    start = i;
                } else {
                    lines.push(text[start..i].to_string());
                    endings.push("\r".to_string());
                    cr_count += 1;
                    i += 1;
                    start = i;
                }
            }
            b'\n' => {
                lines.push(text[start..i].to_string());
                endings.push("\n".to_string());
                lf_count += 1;
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    if start < bytes.len() {
        lines.push(text[start..].to_string());
        endings.push(String::new());
    }

    let default_eol = if crlf_count > lf_count && crlf_count >= cr_count {
        "\r\n".to_string()
    } else if cr_count > lf_count && cr_count > crlf_count {
        "\r".to_string()
    } else {
        "\n".to_string()
    };

    (lines, endings, default_eol)
}

pub fn reconstruct_bytes(lines: &[String], endings: &[String], bom: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if bom {
        out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    for (line, eol) in lines.iter().zip(endings.iter()) {
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(eol.as_bytes());
    }
    out
}

pub fn load_file(path: &Path, allow_images: bool) -> HashlineResult<LoadedFile> {
    let meta = fs::metadata(path).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => HashlineError::new(
            ErrorCode::NotFound,
            format!("Path does not exist: `{}`.", path.display()),
        ),
        std::io::ErrorKind::PermissionDenied => HashlineError::new(
            ErrorCode::Access,
            format!("Permission denied reading `{}`.", path.display()),
        ),
        _ => HashlineError::new(
            ErrorCode::Access,
            format!("Failed to stat `{}`: {err}", path.display()),
        ),
    })?;

    if meta.is_dir() {
        return Err(HashlineError::new(
            ErrorCode::NotText,
            format!("Path `{}` is a directory, not a text file.", path.display()),
        ));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(HashlineError::new(
            ErrorCode::FileTooLarge,
            format!(
                "File `{}` is {} bytes, exceeding the 100MB limit; use write for very large files.",
                path.display(),
                meta.len()
            ),
        ));
    }

    let raw_bytes = fs::read(path).map_err(|err| {
        HashlineError::new(
            ErrorCode::Access,
            format!("Failed to read `{}`: {err}", path.display()),
        )
    })?;

    if let Some(mime) = detect_supported_image_mime(&raw_bytes) {
        if allow_images {
            return Ok(LoadedFile::Image {
                path: path.to_path_buf(),
                mime_type: mime.to_string(),
                bytes: raw_bytes,
            });
        }
        return Err(HashlineError::new(
            ErrorCode::NotText,
            format!(
                "File `{}` is an image ({mime}); hashline editing only supports text files.",
                path.display()
            ),
        ));
    }

    if has_utf16_or_utf32_bom(&raw_bytes) {
        return Err(HashlineError::new(
            ErrorCode::NotText,
            format!(
                "File `{}` is UTF-16/UTF-32 encoded; hashline editing only supports UTF-8 text files.",
                path.display()
            ),
        ));
    }

    if raw_bytes.contains(&0) {
        return Err(HashlineError::new(
            ErrorCode::NotText,
            format!(
                "File `{}` appears to be binary (contains NUL byte); hashline editing only supports text files.",
                path.display()
            ),
        ));
    }

    let (bom, content_slice) = if raw_bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        (true, &raw_bytes[3..])
    } else {
        (false, raw_bytes.as_slice())
    };

    let (decoded, had_utf8_errors) = match std::str::from_utf8(content_slice) {
        Ok(s) => (s.to_string(), false),
        Err(_) => (String::from_utf8_lossy(content_slice).into_owned(), true),
    };

    let (lines, line_endings, default_eol) = split_lines_preserving_eol(&decoded);
    if lines.len() > MAX_HASH_LINES {
        return Err(HashlineError::new(
            ErrorCode::FileTooLarge,
            format!(
                "File `{}` has {} lines, exceeding the {MAX_HASH_LINES}-line hashline limit; use write for very large files.",
                path.display(),
                lines.len()
            ),
        ));
    }

    let fingerprint = fingerprint_from_meta(path, &meta, &raw_bytes);
    Ok(LoadedFile::Text(TextFile {
        path: path.to_path_buf(),
        bom,
        lines,
        line_endings,
        default_eol,
        had_utf8_errors,
        raw_bytes,
        fingerprint,
    }))
}

pub fn load_text_file(path: &Path) -> HashlineResult<TextFile> {
    match load_file(path, false)? {
        LoadedFile::Text(tf) => Ok(tf),
        LoadedFile::Image { .. } => Err(HashlineError::new(
            ErrorCode::NotText,
            format!("File `{}` is an image, not a text file.", path.display()),
        )),
    }
}

/// Atomically persist `bytes` to `path`, verifying path identity if `expected_before` is provided.
pub fn atomic_write_file(
    path: &Path,
    bytes: &[u8],
    expected_before: Option<&FileFingerprint>,
) -> HashlineResult<()> {
    let parent = path.parent().ok_or_else(|| {
        HashlineError::new(
            ErrorCode::Access,
            format!(
                "Cannot determine parent directory for `{}`.",
                path.display()
            ),
        )
    })?;
    fs::create_dir_all(parent).map_err(|err| {
        HashlineError::new(
            ErrorCode::Access,
            format!(
                "Failed to create parent directory `{}`: {err}",
                parent.display()
            ),
        )
    })?;

    let mut existing_mode: Option<fs::Permissions> = None;
    if let Some(expected) = expected_before {
        let sym_meta = fs::symlink_metadata(path).map_err(|_| {
            HashlineError::new(
                ErrorCode::PathChanged,
                format!(
                    "Target file `{}` disappeared before commit.",
                    path.display()
                ),
            )
        })?;
        if sym_meta.file_type().is_symlink() {
            return Err(HashlineError::new(
                ErrorCode::PathChanged,
                format!(
                    "Target path `{}` changed to a symlink before write; write refused.",
                    path.display()
                ),
            ));
        }
        let current_bytes = fs::read(path).map_err(|err| {
            HashlineError::new(
                ErrorCode::Access,
                format!(
                    "Failed to re-verify `{}` before write: {err}",
                    path.display()
                ),
            )
        })?;
        let current_fp = fingerprint_from_meta(path, &sym_meta, &current_bytes);
        if current_fp.content_hash != expected.content_hash || current_fp.len != expected.len {
            return Err(HashlineError::new(
                ErrorCode::OpAborted,
                format!(
                    "File `{}` changed on disk after it was read; edit aborted unwritten.",
                    path.display()
                ),
            ));
        }
        existing_mode = Some(sym_meta.permissions());
    } else if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(HashlineError::new(
                ErrorCode::PathChanged,
                format!("Refusing to overwrite symlink target `{}`.", path.display()),
            ));
        }
        existing_mode = Some(meta.permissions());
    }

    let mut tmp = NamedTempFile::new_in(parent).map_err(|err| {
        HashlineError::new(
            ErrorCode::Access,
            format!(
                "Failed to create temp file in `{}`: {err}",
                parent.display()
            ),
        )
    })?;
    tmp.write_all(bytes).map_err(|err| {
        HashlineError::new(
            ErrorCode::Access,
            format!("Failed to write temp file for `{}`: {err}", path.display()),
        )
    })?;
    tmp.flush().map_err(|err| {
        HashlineError::new(
            ErrorCode::Access,
            format!("Failed to flush temp file for `{}`: {err}", path.display()),
        )
    })?;

    if let Some(perms) = existing_mode {
        // Best-effort mode preservation (WSL/Windows mounts may return EPERM).
        let _ = fs::set_permissions(tmp.path(), perms);
    }

    tmp.persist(path).map_err(|err| {
        HashlineError::new(
            ErrorCode::Access,
            format!("Failed to persist `{}`: {}", path.display(), err.error),
        )
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn roundtrips_bom_and_mixed_line_endings() {
        let raw = "\u{FEFF}first\r\nsecond\nthird\rfourth";
        let (bom, body) = (raw.as_bytes().starts_with(&[0xEF, 0xBB, 0xBF]), &raw[3..]);
        assert!(bom);
        let (lines, endings, _) = split_lines_preserving_eol(body);
        assert_eq!(lines, vec!["first", "second", "third", "fourth"]);
        assert_eq!(endings, vec!["\r\n", "\n", "\r", ""]);
        assert_eq!(reconstruct_bytes(&lines, &endings, bom), raw.as_bytes());
    }

    #[test]
    fn rejects_binary_utf16_and_root_escape() {
        let dir = TempDir::new().unwrap();
        let bin_path = dir.path().join("bin.dat");
        fs::write(&bin_path, b"abc\0def").unwrap();
        assert_eq!(
            load_text_file(&bin_path).unwrap_err().code,
            ErrorCode::NotText
        );

        let u16_path = dir.path().join("u16.txt");
        fs::write(&u16_path, [0xFF, 0xFE, b'a', 0]).unwrap();
        assert_eq!(
            load_text_file(&u16_path).unwrap_err().code,
            ErrorCode::NotText
        );

        let ctx =
            HostContext::new(dir.path().to_path_buf(), Some(dir.path().to_path_buf())).unwrap();
        assert_eq!(
            ctx.resolve_path("../outside.txt").unwrap_err().code,
            ErrorCode::Access
        );
    }

    #[test]
    fn text_starting_with_bm_is_still_text() {
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("bm.txt");
        fs::write(&p, b"BM is a benchmark header\n").unwrap();
        let loaded = load_file(&p, true).unwrap();
        assert!(matches!(loaded, LoadedFile::Text(_)));
    }
}
