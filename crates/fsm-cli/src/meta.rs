use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::{FsmError, Result};

/// `raw` mode metadata persisted as `<original_filename>.meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Meta {
    pub original_filename: String,
    pub original_size: u64,
    pub original_sha256: String,
    pub chunk_size: u64,
    pub total_chunks: u32,
    pub chunks: Vec<ChunkMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChunkMeta {
    pub index: u32,
    pub filename: String,
    pub offset: u64,
    pub size: u64,
    pub sha256: String,
}

/// Resumable merge checkpoint persisted as `<output_filename>.merging.state.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeState {
    pub original_size: u64,
    pub chunk_size: u64,
    pub total_chunks: u32,
    pub completed: BTreeMap<u32, ChunkMergeRecord>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
pub enum ChunkMergeStatus {
    Ok,
    Placeholder,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChunkMergeRecord {
    pub status: ChunkMergeStatus,
    pub sha256: Option<String>,
}

/// Format standard chunk filename (`part{:04}` minimum width, auto-widening past 9999).
pub fn chunk_filename(
    original_filename: &str,
    index: u32,
    total_chunks: u32,
    embedded: bool,
) -> String {
    let width = total_chunks.to_string().len().max(4);
    if embedded {
        format!("{original_filename}.part{index:0width$}.fsm")
    } else {
        format!("{original_filename}.part{index:0width$}")
    }
}

/// Compute `<output_dir>/<original_filename>.meta.json`.
pub fn meta_path(output_dir: &Path, original_filename: &str) -> PathBuf {
    output_dir.join(format!("{original_filename}.meta.json"))
}

/// Compute `<output>.merging.tmp`.
pub fn merging_tmp_path(output: &Path) -> PathBuf {
    let mut os = output.as_os_str().to_os_string();
    os.push(".merging.tmp");
    PathBuf::from(os)
}

/// Compute `<output>.merging.state.json`.
pub fn merging_state_path(output: &Path) -> PathBuf {
    let mut os = output.as_os_str().to_os_string();
    os.push(".merging.state.json");
    PathBuf::from(os)
}

/// Read and deserialize a JSON file.
pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let file = File::open(path)?;
    let value = serde_json::from_reader(file)?;
    Ok(value)
}

/// Atomically serialize and replace a JSON file via a same-directory temporary file.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let mut tmp = NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(tmp.as_file_mut(), value)?;
    tmp.as_file_mut().write_all(b"\n")?;
    tmp.as_file_mut().flush()?;
    tmp.persist(path).map_err(|e| FsmError::Io(e.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_json_round_trip_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let path = meta_path(dir.path(), "backup.tar.gz");
        let meta = Meta {
            original_filename: "backup.tar.gz".into(),
            original_size: 1024,
            original_sha256: "a".repeat(64),
            chunk_size: 512,
            total_chunks: 2,
            chunks: vec![
                ChunkMeta {
                    index: 1,
                    filename: chunk_filename("backup.tar.gz", 1, 2, false),
                    offset: 0,
                    size: 512,
                    sha256: "b".repeat(64),
                },
                ChunkMeta {
                    index: 2,
                    filename: chunk_filename("backup.tar.gz", 2, 2, false),
                    offset: 512,
                    size: 512,
                    sha256: "c".repeat(64),
                },
            ],
        };

        write_json_atomic(&path, &meta).unwrap();
        let loaded: Meta = read_json(&path).unwrap();
        assert_eq!(loaded, meta);
    }

    #[test]
    fn merge_state_json_matches_schema() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("backup.tar.gz");
        let state_path = merging_state_path(&out);

        let mut completed = BTreeMap::new();
        completed.insert(
            1,
            ChunkMergeRecord {
                status: ChunkMergeStatus::Ok,
                sha256: Some("deadbeef".into()),
            },
        );
        completed.insert(
            10,
            ChunkMergeRecord {
                status: ChunkMergeStatus::Placeholder,
                sha256: None,
            },
        );

        let state = MergeState {
            original_size: 10_737_418_240,
            chunk_size: 524_288_000,
            total_chunks: 21,
            completed,
        };

        write_json_atomic(&state_path, &state).unwrap();
        let raw = fs::read_to_string(&state_path).unwrap();
        assert!(raw.contains("\"1\""));
        assert!(raw.contains("\"OK\""));
        assert!(raw.contains("\"PLACEHOLDER\""));

        let loaded: MergeState = read_json(&state_path).unwrap();
        assert_eq!(loaded, state);
    }

    #[test]
    fn chunk_filename_auto_widens_past_9999() {
        assert_eq!(chunk_filename("a.bin", 1, 21, false), "a.bin.part0001");
        assert_eq!(chunk_filename("a.bin", 1, 21, true), "a.bin.part0001.fsm");
        assert_eq!(
            chunk_filename("a.bin", 42, 12_000, true),
            "a.bin.part00042.fsm"
        );
    }
}
