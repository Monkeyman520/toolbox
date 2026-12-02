use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::NamedTempFile;
use thiserror::Error;

/// Maximum serialized JSON length (in UTF-16 code units, matching JS `.length`) for a single key's value.
pub const MAX_STORE_VALUE_CHARS: usize = 262_144;

/// Maximum aggregate length (`sum(key.len + value_json.len)` in UTF-16 code units) across the entire store.
pub const MAX_STORE_TOTAL_CHARS: usize = 1_048_576;

/// Environment variable specifying an optional JSON file path for persisting `store()` / `load()` state.
pub const STORE_FILE_ENV: &str = "CODEMODE_STORE_FILE";

const STORE_FILE_VERSION: u32 = 1;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error(
        "store({key:?}) value size ({len} chars) exceeds the {max} char (256 KiB) single-value limit; avoid storing large payloads or images in store() — write them to a file or emit via image() instead"
    )]
    ValueTooLarge { key: String, len: usize, max: usize },

    #[error(
        "store() total size ({total} chars) exceeds the {max} char (1 MiB) store limit; avoid storing large payloads or images in store() — delete unused keys with store(key, undefined) or write large data to files"
    )]
    TotalTooLarge { total: usize, max: usize },

    #[error("corrupted store file `{}`: {reason}", path.display())]
    CorruptFile { path: PathBuf, reason: String },

    #[error("store I/O error on `{}`: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl StoreError {
    pub fn is_range_error(&self) -> bool {
        matches!(
            self,
            Self::ValueTooLarge { .. } | Self::TotalTooLarge { .. }
        )
    }
}

/// Resolve the effective store file path (`--store-file` takes precedence over `CODEMODE_STORE_FILE`).
pub fn resolve_store_file(cli_path: Option<PathBuf>) -> Option<PathBuf> {
    if cli_path.is_some() {
        return cli_path;
    }
    std::env::var_os(STORE_FILE_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StoreWrites {
    pub set: BTreeMap<String, String>,
    pub delete: BTreeSet<String>,
}

impl StoreWrites {
    pub fn is_empty(&self) -> bool {
        self.set.is_empty() && self.delete.is_empty()
    }
}

/// Execution-scoped KV snapshot + staged `{ set, delete }` delta.
///
/// Mutations are immediately observable by subsequent `load()` calls within the same script
/// (read-your-own-writes) but are only applied to [`StoreBackend`] when the script finishes
/// with `ok == true`.
#[derive(Debug, Clone)]
pub struct StoreSession {
    entries: BTreeMap<String, String>,
    total_chars: usize,
    writes: StoreWrites,
}

impl StoreSession {
    pub fn empty() -> Self {
        Self {
            entries: BTreeMap::new(),
            total_chars: 0,
            writes: StoreWrites::default(),
        }
    }

    pub fn from_snapshot(entries: BTreeMap<String, String>) -> Self {
        let total_chars = compute_total_chars(&entries);
        Self {
            entries,
            total_chars,
            writes: StoreWrites::default(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(String::as_str)
    }

    pub fn set(&mut self, key: String, value_json: String) -> Result<(), StoreError> {
        let val_len = js_utf16_len(&value_json);
        if val_len > MAX_STORE_VALUE_CHARS {
            return Err(StoreError::ValueTooLarge {
                key,
                len: val_len,
                max: MAX_STORE_VALUE_CHARS,
            });
        }

        let key_len = js_utf16_len(&key);
        let old_entry_len = self
            .entries
            .get(&key)
            .map_or(0, |old_val| key_len + js_utf16_len(old_val));
        let new_entry_len = key_len + val_len;
        let next_total = self.total_chars - old_entry_len + new_entry_len;

        if next_total > MAX_STORE_TOTAL_CHARS {
            return Err(StoreError::TotalTooLarge {
                total: next_total,
                max: MAX_STORE_TOTAL_CHARS,
            });
        }

        self.entries.insert(key.clone(), value_json.clone());
        self.total_chars = next_total;
        self.writes.delete.remove(&key);
        self.writes.set.insert(key, value_json);
        Ok(())
    }

    pub fn delete(&mut self, key: &str) {
        if let Some(old_val) = self.entries.remove(key) {
            let removed = js_utf16_len(key) + js_utf16_len(&old_val);
            self.total_chars = self.total_chars.saturating_sub(removed);
        }
        self.writes.set.remove(key);
        self.writes.delete.insert(key.to_string());
    }

    pub fn total_chars(&self) -> usize {
        self.total_chars
    }

    pub fn into_writes(self) -> StoreWrites {
        self.writes
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedStoreFile {
    version: u32,
    entries: BTreeMap<String, Value>,
}

/// Shared KV store backend for `codemode mcp` (in-memory or JSON-file-backed) and `codemode exec`.
#[derive(Debug)]
pub struct StoreBackend {
    inner: Mutex<BTreeMap<String, String>>,
    file_path: Option<PathBuf>,
}

impl StoreBackend {
    /// Creates an ephemeral in-memory store (no disk persistence).
    pub fn in_memory() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(BTreeMap::new()),
            file_path: None,
        })
    }

    /// Opens an in-memory or JSON-file-backed store.
    ///
    /// If `file_path` is `Some(path)` and the file already exists, it is loaded and validated
    /// immediately (returning [`StoreError::CorruptFile`] if invalid). If the file does not yet
    /// exist, the store initializes empty and creates the file on the first committed write.
    pub fn open(file_path: Option<PathBuf>) -> Result<Arc<Self>, StoreError> {
        let entries = match &file_path {
            Some(path) if path.exists() => load_entries_from_file(path)?,
            _ => BTreeMap::new(),
        };
        Ok(Arc::new(Self {
            inner: Mutex::new(entries),
            file_path,
        }))
    }

    pub fn file_path(&self) -> Option<&Path> {
        self.file_path.as_deref()
    }

    /// Captures a copy-isolated [`StoreSession`] snapshot for a script execution.
    pub fn snapshot(&self) -> Result<StoreSession, StoreError> {
        let mut guard = self.inner.lock().expect("store lock poisoned");
        if let Some(ref path) = self.file_path
            && path.exists()
        {
            *guard = load_entries_from_file(path)?;
        }
        Ok(StoreSession::from_snapshot(guard.clone()))
    }

    /// Atomically applies a script's `{ set, delete }` delta using last-writer-wins per key.
    ///
    /// Re-validates the `1_048_576`-char aggregate cap after merging against any concurrent
    /// sibling commits (and reloading from disk when file-backed). If validation or persistence
    /// fails, neither in-memory state nor the on-disk file is modified.
    pub fn commit(&self, writes: StoreWrites) -> Result<(), StoreError> {
        if writes.is_empty() {
            return Ok(());
        }

        let mut guard = self.inner.lock().expect("store lock poisoned");
        let mut merged = match &self.file_path {
            Some(path) if path.exists() => load_entries_from_file(path)?,
            _ => guard.clone(),
        };

        for key in &writes.delete {
            merged.remove(key);
        }
        for (key, value_json) in writes.set {
            let val_len = js_utf16_len(&value_json);
            if val_len > MAX_STORE_VALUE_CHARS {
                return Err(StoreError::ValueTooLarge {
                    key,
                    len: val_len,
                    max: MAX_STORE_VALUE_CHARS,
                });
            }
            merged.insert(key, value_json);
        }

        let merged_total = compute_total_chars(&merged);
        if merged_total > MAX_STORE_TOTAL_CHARS {
            return Err(StoreError::TotalTooLarge {
                total: merged_total,
                max: MAX_STORE_TOTAL_CHARS,
            });
        }

        if let Some(ref path) = self.file_path {
            write_entries_atomically(path, &merged)?;
        }

        *guard = merged;
        Ok(())
    }
}

fn js_utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn compute_total_chars(entries: &BTreeMap<String, String>) -> usize {
    entries
        .iter()
        .map(|(k, v)| js_utf16_len(k) + js_utf16_len(v))
        .sum()
}

fn load_entries_from_file(path: &Path) -> Result<BTreeMap<String, String>, StoreError> {
    let raw = fs::read_to_string(path).map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let parsed: PersistedStoreFile =
        serde_json::from_str(&raw).map_err(|err| StoreError::CorruptFile {
            path: path.to_path_buf(),
            reason: err.to_string(),
        })?;
    if parsed.version != STORE_FILE_VERSION {
        return Err(StoreError::CorruptFile {
            path: path.to_path_buf(),
            reason: format!(
                "unsupported store file version {} (expected {STORE_FILE_VERSION})",
                parsed.version
            ),
        });
    }

    let mut entries = BTreeMap::new();
    for (key, val) in parsed.entries {
        let value_json = serde_json::to_string(&val).map_err(|err| StoreError::CorruptFile {
            path: path.to_path_buf(),
            reason: format!("failed to re-encode entry `{key}`: {err}"),
        })?;
        let val_len = js_utf16_len(&value_json);
        if val_len > MAX_STORE_VALUE_CHARS {
            return Err(StoreError::CorruptFile {
                path: path.to_path_buf(),
                reason: format!(
                    "entry `{key}` exceeds {MAX_STORE_VALUE_CHARS} chars ({val_len} chars)"
                ),
            });
        }
        entries.insert(key, value_json);
    }

    let total = compute_total_chars(&entries);
    if total > MAX_STORE_TOTAL_CHARS {
        return Err(StoreError::CorruptFile {
            path: path.to_path_buf(),
            reason: format!("total store size {total} exceeds {MAX_STORE_TOTAL_CHARS} chars"),
        });
    }

    Ok(entries)
}

fn write_entries_atomically(
    path: &Path,
    entries: &BTreeMap<String, String>,
) -> Result<(), StoreError> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent).map_err(|source| StoreError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let mut json_entries = BTreeMap::new();
    for (k, raw_json) in entries {
        let val: Value = serde_json::from_str(raw_json).map_err(|err| StoreError::CorruptFile {
            path: path.to_path_buf(),
            reason: format!("invalid staged JSON for key `{k}`: {err}"),
        })?;
        json_entries.insert(k.clone(), val);
    }

    let payload = PersistedStoreFile {
        version: STORE_FILE_VERSION,
        entries: json_entries,
    };
    let bytes = serde_json::to_vec_pretty(&payload).map_err(|err| StoreError::CorruptFile {
        path: path.to_path_buf(),
        reason: err.to_string(),
    })?;

    let mut tmp = NamedTempFile::new_in(parent).map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    tmp.write_all(&bytes).map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    tmp.flush().map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    tmp.as_file().sync_all().map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    tmp.persist(path).map_err(|err| StoreError::Io {
        path: path.to_path_buf(),
        source: err.error,
    })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn session_supports_read_your_own_writes_and_delete() {
        let backend = StoreBackend::in_memory();
        let mut session = backend.snapshot().unwrap();

        assert_eq!(session.get("missing"), None);
        session
            .set("cursor".to_string(), r#"{"page":2}"#.to_string())
            .unwrap();
        assert_eq!(session.get("cursor"), Some(r#"{"page":2}"#));

        session.delete("cursor");
        assert_eq!(session.get("cursor"), None);

        backend.commit(session.into_writes()).unwrap();
        let next = backend.snapshot().unwrap();
        assert_eq!(next.get("cursor"), None);
    }

    #[test]
    fn enforces_single_value_and_total_caps_without_corrupting_staged_state() {
        let backend = StoreBackend::in_memory();
        let mut session = backend.snapshot().unwrap();

        // Single value > 262_144 chars fails.
        let oversized = format!("\"{}\"", "a".repeat(MAX_STORE_VALUE_CHARS));
        let err = session.set("big".to_string(), oversized).unwrap_err();
        assert!(matches!(err, StoreError::ValueTooLarge { .. }));
        assert!(err.is_range_error());
        assert_eq!(session.get("big"), None);

        // Fill near 1 MiB with valid <= 256 KiB values, then overflow total cap.
        let chunk = format!("\"{}\"", "x".repeat(250_000)); // 250_002 chars
        for i in 0..4 {
            session.set(format!("k{i}"), chunk.clone()).unwrap();
        }
        let err = session
            .set(
                "overflow".to_string(),
                format!("\"{}\"", "y".repeat(60_000)),
            )
            .unwrap_err();
        assert!(matches!(err, StoreError::TotalTooLarge { .. }));
        assert!(err.is_range_error());
        assert_eq!(session.get("overflow"), None);
        assert!(session.get("k0").is_some());
    }

    #[test]
    fn concurrent_delta_commits_preserve_disjoint_keys_and_recheck_total_cap() {
        let backend = StoreBackend::in_memory();

        let mut s1 = backend.snapshot().unwrap();
        let mut s2 = backend.snapshot().unwrap();

        s1.set("a".to_string(), "1".to_string()).unwrap();
        s2.set("b".to_string(), "2".to_string()).unwrap();

        backend.commit(s1.into_writes()).unwrap();
        backend.commit(s2.into_writes()).unwrap();

        let snap = backend.snapshot().unwrap();
        assert_eq!(snap.get("a"), Some("1"));
        assert_eq!(snap.get("b"), Some("2"));

        // Now push two concurrent sessions that individually fit in 1 MiB but exceed 1 MiB combined.
        let mut big1 = backend.snapshot().unwrap();
        let mut big2 = backend.snapshot().unwrap();
        let chunk = format!("\"{}\"", "z".repeat(200_000));
        for i in 0..3 {
            big1.set(format!("p{i}"), chunk.clone()).unwrap();
            big2.set(format!("q{i}"), chunk.clone()).unwrap();
        }
        backend.commit(big1.into_writes()).unwrap();
        let err = backend.commit(big2.into_writes()).unwrap_err();
        assert!(matches!(err, StoreError::TotalTooLarge { .. }));

        // Store remains valid with big1's keys intact and none of big2's keys leaked.
        let after = backend.snapshot().unwrap();
        assert!(after.get("p0").is_some());
        assert_eq!(after.get("q0"), None);
    }

    #[test]
    fn json_file_persistence_roundtrips_and_rejects_corrupt_files() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nested").join("store.json");

        let b1 = StoreBackend::open(Some(path.clone())).unwrap();
        assert!(!path.exists(), "empty store does not create file eagerly");

        let mut s1 = b1.snapshot().unwrap();
        s1.set("cursor".to_string(), r#"{"page":2}"#.to_string())
            .unwrap();
        b1.commit(s1.into_writes()).unwrap();
        assert!(path.exists());

        // Reopen in a fresh backend instance.
        let b2 = StoreBackend::open(Some(path.clone())).unwrap();
        let s2 = b2.snapshot().unwrap();
        assert_eq!(s2.get("cursor"), Some(r#"{"page":2}"#));

        // Corrupt the file and verify explicit error rather than silent wipe.
        fs::write(&path, "{not valid json").unwrap();
        let err = StoreBackend::open(Some(path.clone())).unwrap_err();
        assert!(matches!(err, StoreError::CorruptFile { .. }));
    }
}
