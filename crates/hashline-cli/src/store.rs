use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::config::ensure_state_dir;
use crate::error::{ErrorCode, HashlineError, HashlineResult};

const STORE_VERSION: &str = "8";
const BUSY_TIMEOUT_MS: u32 = 5_000;

#[derive(Debug, Clone)]
pub struct FileSnapshotRecord {
    pub path: String,
    pub content_hash: u64,
    pub anchors: Vec<String>,
    pub checksums: Vec<u64>,
}

#[derive(Debug, Clone)]
pub struct UndoRecord {
    pub path: String,
    pub pre_bytes: Vec<u8>,
    pub post_bytes: Vec<u8>,
    pub pre_anchors: Vec<String>,
    pub pre_checksums: Vec<u64>,
    pub post_hash: u64,
    pub updated_at: i64,
}

pub struct HashStore {
    db_path: PathBuf,
    conn: Connection,
}

impl HashStore {
    pub fn open(state_dir: &Path) -> HashlineResult<Self> {
        ensure_state_dir(state_dir)?;
        let db_path = state_dir.join("hash-store.sqlite");
        match Self::open_and_init(&db_path) {
            Ok(store) => Ok(store),
            Err(_) => {
                Self::quarantine_corrupt(&db_path);
                Self::open_and_init(&db_path)
            }
        }
    }

    fn open_and_init(db_path: &Path) -> HashlineResult<Self> {
        let conn = Connection::open(db_path).map_err(|err| {
            HashlineError::new(
                ErrorCode::StoreUnavailable,
                format!("Failed to open SQLite store `{}`: {err}", db_path.display()),
            )
        })?;

        conn.execute_batch(&format!(
            "PRAGMA busy_timeout = {BUSY_TIMEOUT_MS};
             PRAGMA journal_mode = WAL;
             PRAGMA secure_delete = ON;"
        ))
        .map_err(|err| {
            HashlineError::new(
                ErrorCode::StoreUnavailable,
                format!("Failed to configure SQLite store: {err}"),
            )
        })?;

        // Health check detects corrupt files so open() can quarantine and rebuild.
        let check: String = conn
            .query_row("PRAGMA quick_check;", [], |row| row.get(0))
            .map_err(|err| {
                HashlineError::new(
                    ErrorCode::StoreUnavailable,
                    format!("SQLite health check failed: {err}"),
                )
            })?;
        if check != "ok" {
            return Err(HashlineError::new(
                ErrorCode::StoreUnavailable,
                format!("SQLite health check reported corruption: {check}"),
            ));
        }

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS snapshots (
                path TEXT PRIMARY KEY,
                content_hash INTEGER NOT NULL,
                anchors_json TEXT NOT NULL,
                checksums_json TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS undo_history (
                path TEXT PRIMARY KEY,
                pre_bytes BLOB NOT NULL,
                post_bytes BLOB NOT NULL,
                pre_anchors_json TEXT NOT NULL,
                pre_checksums_json TEXT NOT NULL,
                post_hash INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );",
        )
        .map_err(|err| {
            HashlineError::new(
                ErrorCode::StoreUnavailable,
                format!("Failed to initialize SQLite schema: {err}"),
            )
        })?;

        let existing_version: Option<String> = conn
            .query_row("SELECT value FROM meta WHERE key = 'version'", [], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|err| {
                HashlineError::new(
                    ErrorCode::StoreUnavailable,
                    format!("Failed to read store version: {err}"),
                )
            })?;

        if existing_version.as_deref() != Some(STORE_VERSION) {
            conn.execute_batch("DELETE FROM snapshots; DELETE FROM undo_history;")
                .map_err(|err| {
                    HashlineError::new(
                        ErrorCode::StoreUnavailable,
                        format!("Failed to reset store on version upgrade: {err}"),
                    )
                })?;
            conn.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES ('version', ?1)",
                params![STORE_VERSION],
            )
            .map_err(|err| {
                HashlineError::new(
                    ErrorCode::StoreUnavailable,
                    format!("Failed to save store version: {err}"),
                )
            })?;
        }

        restrict_db_permissions(db_path);
        Ok(Self {
            db_path: db_path.to_path_buf(),
            conn,
        })
    }

    fn quarantine_corrupt(db_path: &Path) {
        let ts = now_unix_secs();
        for suffix in ["", "-wal", "-shm"] {
            let src = PathBuf::from(format!("{}{}", db_path.display(), suffix));
            if src.exists() {
                let dst = PathBuf::from(format!("{}.corrupt-{ts}{suffix}", db_path.display()));
                let _ = fs::rename(&src, &dst);
            }
        }
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn get_snapshot(&self, path: &Path) -> HashlineResult<Option<FileSnapshotRecord>> {
        let key = path_key(path);
        let row: Option<(i64, String, String)> = self
            .conn
            .query_row(
                "SELECT content_hash, anchors_json, checksums_json FROM snapshots WHERE path = ?1",
                params![&key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|err| {
                HashlineError::new(
                    ErrorCode::StoreUnavailable,
                    format!("Failed to load snapshot: {err}"),
                )
            })?;

        let Some((hash, anchors_json, checksums_json)) = row else {
            return Ok(None);
        };
        let Ok(anchors) = serde_json::from_str::<Vec<String>>(&anchors_json) else {
            return Ok(None);
        };
        let Ok(checksums) = serde_json::from_str::<Vec<u64>>(&checksums_json) else {
            return Ok(None);
        };
        if anchors.len() != checksums.len() {
            return Ok(None);
        }
        Ok(Some(FileSnapshotRecord {
            path: key,
            content_hash: hash as u64,
            anchors,
            checksums,
        }))
    }

    pub fn save_snapshot(
        &self,
        path: &Path,
        content_hash: u64,
        anchors: &[String],
        checksums: &[u64],
    ) -> HashlineResult<()> {
        let key = path_key(path);
        let anchors_json = serde_json::to_string(anchors).map_err(|e| {
            HashlineError::new(
                ErrorCode::StoreUnavailable,
                format!("Serialize anchors: {e}"),
            )
        })?;
        let checksums_json = serde_json::to_string(checksums).map_err(|e| {
            HashlineError::new(
                ErrorCode::StoreUnavailable,
                format!("Serialize checksums: {e}"),
            )
        })?;
        self.conn
            .execute(
                "INSERT OR REPLACE INTO snapshots (path, content_hash, anchors_json, checksums_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![key, content_hash as i64, anchors_json, checksums_json, now_unix_secs()],
            )
            .map_err(|err| {
                HashlineError::new(
                    ErrorCode::StoreUnavailable,
                    format!("Failed to persist snapshot: {err}"),
                )
            })?;
        restrict_db_permissions(&self.db_path);
        Ok(())
    }

    pub fn delete_snapshot(&self, path: &Path) -> HashlineResult<()> {
        let key = path_key(path);
        self.conn
            .execute("DELETE FROM snapshots WHERE path = ?1", params![key])
            .map_err(|err| {
                HashlineError::new(
                    ErrorCode::StoreUnavailable,
                    format!("Failed to delete snapshot: {err}"),
                )
            })?;
        Ok(())
    }

    pub fn save_undo(&self, record: &UndoRecord) -> HashlineResult<()> {
        let anchors_json = serde_json::to_string(&record.pre_anchors).map_err(|e| {
            HashlineError::new(
                ErrorCode::UndoUnavailable,
                format!("Serialize undo anchors: {e}"),
            )
        })?;
        let checksums_json = serde_json::to_string(&record.pre_checksums).map_err(|e| {
            HashlineError::new(
                ErrorCode::UndoUnavailable,
                format!("Serialize undo checksums: {e}"),
            )
        })?;
        self.conn
            .execute(
                "INSERT OR REPLACE INTO undo_history
                 (path, pre_bytes, post_bytes, pre_anchors_json, pre_checksums_json, post_hash, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    &record.path,
                    &record.pre_bytes,
                    &record.post_bytes,
                    anchors_json,
                    checksums_json,
                    record.post_hash as i64,
                    record.updated_at,
                ],
            )
            .map_err(|err| {
                HashlineError::new(
                    ErrorCode::UndoUnavailable,
                    format!("Failed to persist undo record: {err}"),
                )
            })?;
        Ok(())
    }

    pub fn get_undo(&self, path: &Path) -> HashlineResult<Option<UndoRecord>> {
        type RawUndoRow = (Vec<u8>, Vec<u8>, String, String, i64, i64);
        let key = path_key(path);
        let row: Option<RawUndoRow> = self
            .conn
            .query_row(
                "SELECT pre_bytes, post_bytes, pre_anchors_json, pre_checksums_json, post_hash, updated_at
                 FROM undo_history WHERE path = ?1",
                params![&key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()
            .map_err(|err| {
                HashlineError::new(
                    ErrorCode::StoreUnavailable,
                    format!("Failed to read undo record: {err}"),
                )
            })?;

        let Some((pre_bytes, post_bytes, anchors_json, checksums_json, post_hash, updated_at)) =
            row
        else {
            return Ok(None);
        };
        let pre_anchors = serde_json::from_str::<Vec<String>>(&anchors_json).unwrap_or_default();
        let pre_checksums = serde_json::from_str::<Vec<u64>>(&checksums_json).unwrap_or_default();
        Ok(Some(UndoRecord {
            path: key,
            pre_bytes,
            post_bytes,
            pre_anchors,
            pre_checksums,
            post_hash: post_hash as u64,
            updated_at,
        }))
    }

    pub fn clear_undo(&self, path: &Path) -> HashlineResult<()> {
        let key = path_key(path);
        self.conn
            .execute("DELETE FROM undo_history WHERE path = ?1", params![key])
            .map_err(|err| {
                HashlineError::new(
                    ErrorCode::StoreUnavailable,
                    format!("Failed to clear undo history: {err}"),
                )
            })?;
        Ok(())
    }

    pub fn prune_expired_undo(&self, retention_days: u32) -> HashlineResult<usize> {
        if retention_days == 0 {
            return Ok(0);
        }
        let cutoff = now_unix_secs() - (retention_days as i64) * 86_400;
        let deleted = self
            .conn
            .execute(
                "DELETE FROM undo_history WHERE updated_at < ?1",
                params![cutoff],
            )
            .map_err(|err| {
                HashlineError::new(
                    ErrorCode::StoreUnavailable,
                    format!("Failed to prune expired undo records: {err}"),
                )
            })?;
        Ok(deleted)
    }

    pub fn prune_missing_snapshots(&self) -> HashlineResult<Vec<PathBuf>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path FROM snapshots")
            .map_err(|err| {
                HashlineError::new(
                    ErrorCode::StoreUnavailable,
                    format!("Failed to list snapshots: {err}"),
                )
            })?;
        let paths: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .map_err(|err| {
                HashlineError::new(
                    ErrorCode::StoreUnavailable,
                    format!("Failed to iterate snapshots: {err}"),
                )
            })?
            .filter_map(Result::ok)
            .collect();

        let mut removed = Vec::new();
        for p in paths {
            let pb = PathBuf::from(&p);
            if let Err(err) = fs::metadata(&pb)
                && err.kind() == std::io::ErrorKind::NotFound
            {
                let _ = self
                    .conn
                    .execute("DELETE FROM snapshots WHERE path = ?1", params![&p]);
                removed.push(pb);
            }
        }
        Ok(removed)
    }
}

pub fn path_key(path: &Path) -> String {
    #[cfg(windows)]
    {
        path.to_string_lossy().to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_string_lossy().into_owned()
    }
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn restrict_db_permissions(db_path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["", "-wal", "-shm"] {
            let p = PathBuf::from(format!("{}{}", db_path.display(), suffix));
            if p.exists() {
                let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o600));
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = db_path;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn persists_snapshots_undo_and_prunes_expired() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("hello.rs");
        {
            let store = HashStore::open(dir.path()).unwrap();
            store
                .save_snapshot(&file, 1234, &["abcde".into()], &[99])
                .unwrap();
            store
                .save_undo(&UndoRecord {
                    path: path_key(&file),
                    pre_bytes: b"old\n".to_vec(),
                    post_bytes: b"new\n".to_vec(),
                    pre_anchors: vec!["abcde".into()],
                    pre_checksums: vec![1],
                    post_hash: 2,
                    updated_at: now_unix_secs() - 40 * 86_400,
                })
                .unwrap();
        }

        let reopened = HashStore::open(dir.path()).unwrap();
        let snap = reopened.get_snapshot(&file).unwrap().unwrap();
        assert_eq!(snap.anchors, vec!["abcde"]);
        assert_eq!(reopened.prune_expired_undo(30).unwrap(), 1);
        assert!(reopened.get_undo(&file).unwrap().is_none());
    }

    #[test]
    fn quarantines_corrupt_sqlite_and_rebuilds() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("hash-store.sqlite");
        fs::write(&db, b"not a valid sqlite database file at all!").unwrap();

        let store = HashStore::open(dir.path()).unwrap();
        assert!(store.db_path().exists());
        let has_quarantine = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("hash-store.sqlite.corrupt-")
            });
        assert!(has_quarantine);
    }

    #[test]
    fn upgrades_v7_store_to_v8_clearing_legacy_tables() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("hash-store.sqlite");
        let file = dir.path().join("legacy.rs");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE snapshots (
                     path TEXT PRIMARY KEY,
                     content_hash INTEGER NOT NULL,
                     anchors_json TEXT NOT NULL,
                     checksums_json TEXT NOT NULL,
                     updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE undo_history (
                     path TEXT PRIMARY KEY,
                     pre_bytes BLOB NOT NULL,
                     post_bytes BLOB NOT NULL,
                     pre_anchors_json TEXT NOT NULL,
                     pre_checksums_json TEXT NOT NULL,
                     post_hash INTEGER NOT NULL,
                     updated_at INTEGER NOT NULL
                 );
                 INSERT INTO meta (key, value) VALUES ('version', '7');",
            )
            .unwrap();
            let key = path_key(&file);
            conn.execute(
                "INSERT INTO snapshots (path, content_hash, anchors_json, checksums_json, updated_at)
                 VALUES (?1, 12345, '[\"abcde\"]', '[999]', 1)",
                params![&key],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO undo_history (path, pre_bytes, post_bytes, pre_anchors_json, pre_checksums_json, post_hash, updated_at)
                 VALUES (?1, X'61', X'62', '[\"abcde\"]', '[999]', 54321, 1)",
                params![&key],
            )
            .unwrap();
        }

        let upgraded = HashStore::open(dir.path()).unwrap();
        assert!(upgraded.get_snapshot(&file).unwrap().is_none());
        assert!(upgraded.get_undo(&file).unwrap().is_none());

        let version: String = upgraded
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(version, "8");
    }

    #[test]
    fn roundtrips_high_bit_u64_hashes_losslessly() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("highbit.rs");
        let high_content = u64::MAX;
        let high_post = 0xF000_0000_0000_0001u64;
        let high_lines = vec![1u64 << 63, 0xEF46_DB37_51D8_E999, u64::MAX];

        {
            let store = HashStore::open(dir.path()).unwrap();
            store
                .save_snapshot(
                    &file,
                    high_content,
                    &["aaaaa".into(), "bbbbb".into(), "ccccc".into()],
                    &high_lines,
                )
                .unwrap();
            store
                .save_undo(&UndoRecord {
                    path: path_key(&file),
                    pre_bytes: b"pre\n".to_vec(),
                    post_bytes: b"post\n".to_vec(),
                    pre_anchors: vec!["aaaaa".into()],
                    pre_checksums: vec![high_post],
                    post_hash: high_post,
                    updated_at: now_unix_secs(),
                })
                .unwrap();
        }

        let reopened = HashStore::open(dir.path()).unwrap();
        let snap = reopened.get_snapshot(&file).unwrap().unwrap();
        assert_eq!(snap.content_hash, high_content);
        assert_eq!(snap.checksums, high_lines);

        let undo = reopened.get_undo(&file).unwrap().unwrap();
        assert_eq!(undo.post_hash, high_post);
        assert_eq!(undo.pre_checksums, vec![high_post]);
    }
}
