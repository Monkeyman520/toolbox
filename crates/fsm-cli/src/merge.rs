use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::cli::{MergeArgs, parse_chunk_spec};
use crate::frame::{
    CandidateResolution, EmbeddedGroup, resolve_embedded_candidates, scan_embedded_dir,
};
use crate::meta::{
    ChunkMergeRecord, ChunkMergeStatus, ChunkMeta, MergeState, Meta, merging_state_path,
    merging_tmp_path, read_json, write_json_atomic,
};
use crate::{
    FsmError, Result, chunk_bounds, copy_exact_and_hash, hash_file, make_progress_bar, platform,
    write_zeros_exact,
};

enum MergeSource {
    Raw {
        meta: Meta,
        chunk_dir: PathBuf,
        chunks_by_index: BTreeMap<u32, ChunkMeta>,
    },
    Embedded {
        group: EmbeddedGroup,
    },
}

struct ValidChunkSource {
    path: PathBuf,
    payload_offset: u64,
    size: u64,
    sha256_hex: String,
}

enum ChunkInspection {
    Valid(ValidChunkSource),
    Invalid(String),
}

impl MergeSource {
    fn open(target: &Path, filter: Option<&str>) -> Result<Self> {
        if target.is_dir() {
            let group = scan_embedded_dir(target, filter)?;
            for corrupt in &group.corrupt_headers {
                eprintln!(
                    "warning: HEADER_CORRUPT in '{}' ({})",
                    corrupt.path.display(),
                    corrupt.reason
                );
            }
            Ok(Self::Embedded { group })
        } else if target.is_file()
            && target
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
        {
            let meta: Meta = read_json(target)?;
            if meta.total_chunks == 0 || (meta.original_size > 0 && meta.chunk_size == 0) {
                return Err(FsmError::MetadataInconsistent(format!(
                    "invalid meta.json '{}': total_chunks={}, chunk_size={}",
                    target.display(),
                    meta.total_chunks,
                    meta.chunk_size
                )));
            }
            let chunk_dir = target
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf();
            let chunks_by_index = meta.chunks.iter().map(|c| (c.index, c.clone())).collect();
            Ok(Self::Raw {
                meta,
                chunk_dir,
                chunks_by_index,
            })
        } else {
            Err(FsmError::InvalidInput(format!(
                "merge target '{}' must be a .json metadata file (raw) or a directory (embedded)",
                target.display()
            )))
        }
    }

    fn original_filename(&self) -> &str {
        match self {
            Self::Raw { meta, .. } => &meta.original_filename,
            Self::Embedded { group } => &group.original_filename,
        }
    }

    fn original_size(&self) -> u64 {
        match self {
            Self::Raw { meta, .. } => meta.original_size,
            Self::Embedded { group } => group.original_size,
        }
    }

    fn chunk_size(&self) -> u64 {
        match self {
            Self::Raw { meta, .. } => meta.chunk_size,
            Self::Embedded { group } => group.chunk_size,
        }
    }

    fn total_chunks(&self) -> u32 {
        match self {
            Self::Raw { meta, .. } => meta.total_chunks,
            Self::Embedded { group } => group.total_chunks,
        }
    }

    fn original_sha256_hex(&self) -> Option<String> {
        match self {
            Self::Raw { meta, .. } => {
                if meta.original_sha256.len() == 64 {
                    Some(meta.original_sha256.clone())
                } else {
                    None
                }
            }
            Self::Embedded { group } => group.original_sha256.map(hex::encode),
        }
    }

    /// Return the expected SHA-256 hex recorded in metadata/header for fast `--resume` OK skip check.
    fn expected_chunk_sha256_hint(&self, index: u32) -> Option<String> {
        match self {
            Self::Raw {
                chunks_by_index, ..
            } => chunks_by_index.get(&index).map(|c| c.sha256.clone()),
            Self::Embedded { group } => group
                .chunks_by_index
                .get(&index)
                .filter(|cands| cands.len() == 1)
                .map(|cands| hex::encode(&cands[0].parsed.header.payload_sha256)),
        }
    }

    fn inspect_chunk(&self, index: u32) -> Result<ChunkInspection> {
        let (expected_offset, expected_size) =
            chunk_bounds(self.original_size(), self.chunk_size(), index);

        match self {
            Self::Raw {
                chunk_dir,
                chunks_by_index,
                ..
            } => {
                let Some(entry) = chunks_by_index.get(&index) else {
                    return Ok(ChunkInspection::Invalid(
                        "chunk entry absent from meta.json".into(),
                    ));
                };
                let path = chunk_dir.join(&entry.filename);
                if !path.is_file() {
                    return Ok(ChunkInspection::Invalid(format!(
                        "file '{}' not found",
                        path.display()
                    )));
                }
                let actual_size = fs::metadata(&path)?.len();
                if actual_size != entry.size || entry.size != expected_size {
                    return Ok(ChunkInspection::Invalid(format!(
                        "size mismatch for '{}' (expected {}, actual {})",
                        path.display(),
                        expected_size,
                        actual_size
                    )));
                }
                let actual_sha = hex::encode(hash_file(&path, None)?);
                if actual_sha != entry.sha256 {
                    return Ok(ChunkInspection::Invalid(format!(
                        "SHA-256 mismatch for '{}' (expected {}, actual {})",
                        path.display(),
                        entry.sha256,
                        actual_sha
                    )));
                }
                Ok(ChunkInspection::Valid(ValidChunkSource {
                    path,
                    payload_offset: 0,
                    size: expected_size,
                    sha256_hex: actual_sha,
                }))
            }
            Self::Embedded { group } => {
                let Some(candidates) = group.chunks_by_index.get(&index) else {
                    return Ok(ChunkInspection::Invalid(
                        "no valid FSM1 chunk found for this index".into(),
                    ));
                };
                match resolve_embedded_candidates(
                    index,
                    candidates,
                    expected_offset,
                    expected_size,
                )? {
                    CandidateResolution::Valid { chunk, sha256_hex } => {
                        Ok(ChunkInspection::Valid(ValidChunkSource {
                            path: chunk.path,
                            payload_offset: chunk.parsed.payload_offset,
                            size: expected_size,
                            sha256_hex,
                        }))
                    }
                    CandidateResolution::Invalid { reason } => Ok(ChunkInspection::Invalid(reason)),
                }
            }
        }
    }
}

/// Execute `fsm-cli merge`.
pub fn run(args: &MergeArgs) -> Result<()> {
    if args.resume && args.patch.is_some() {
        return Err(FsmError::InvalidInput(
            "--resume and --patch are mutually exclusive".into(),
        ));
    }

    let source = MergeSource::open(&args.target, args.filter.as_deref())?;
    let expected_full_hash = source.original_sha256_hex();

    if args.verify_output && expected_full_hash.is_none() {
        return Err(FsmError::VerificationFailed(format!(
            "--verify-output requested, but original_sha256 is absent for '{}' (re-split with --with-file-hash in embedded mode)",
            source.original_filename()
        )));
    }

    let output_path = args
        .output
        .clone()
        .unwrap_or_else(|| PathBuf::from(source.original_filename()));

    if let Some(patch_spec) = args.patch.as_deref() {
        run_patch(args, &source, &output_path, patch_spec)?;
    } else {
        run_full_merge(args, &source, &output_path)?;
    }

    if let Some(expected_hex) = expected_full_hash
        && args.verify_output
    {
        let pb = make_progress_bar(source.original_size(), "Verifying output");
        let actual_hex = hex::encode(hash_file(&output_path, Some(&pb))?);
        pb.finish_and_clear();
        if actual_hex != expected_hex {
            return Err(FsmError::VerificationFailed(format!(
                "output file '{}' SHA-256 mismatch: expected {expected_hex}, got {actual_hex}",
                output_path.display()
            )));
        }
    }

    Ok(())
}

fn run_patch(
    args: &MergeArgs,
    source: &MergeSource,
    output_path: &Path,
    patch_spec: &str,
) -> Result<()> {
    let indices = parse_chunk_spec(patch_spec)?;
    let total_chunks = source.total_chunks();
    for &idx in &indices {
        if idx > total_chunks {
            return Err(FsmError::InvalidInput(format!(
                "patch chunk index {idx} exceeds total_chunks ({total_chunks})"
            )));
        }
    }

    if !output_path.is_file() {
        return Err(FsmError::InvalidInput(format!(
            "patch target '{}' does not exist or is not a regular file",
            output_path.display()
        )));
    }

    let existing_len = fs::metadata(output_path)?.len();
    if existing_len != source.original_size() {
        return Err(FsmError::MetadataInconsistent(format!(
            "patch target '{}' size ({existing_len}) does not match metadata original_size ({})",
            output_path.display(),
            source.original_size()
        )));
    }

    // Pre-validate all target chunks BEFORE opening the output file for writing.
    let mut inspections: Vec<(u32, ChunkInspection)> = Vec::with_capacity(indices.len());
    for &idx in &indices {
        let insp = source.inspect_chunk(idx)?;
        if args.strict
            && let ChunkInspection::Invalid(reason) = &insp
        {
            return Err(FsmError::StrictViolation(format!(
                "patch pre-validation failed at chunk #{idx}: {reason}"
            )));
        }
        inspections.push((idx, insp));
    }

    let total_bytes: u64 = indices
        .iter()
        .map(|&idx| chunk_bounds(source.original_size(), source.chunk_size(), idx).1)
        .sum();
    let pb = make_progress_bar(total_bytes, "Patching in place");

    let mut out_file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(output_path)?;

    for (idx, insp) in inspections {
        let (offset, size) = chunk_bounds(source.original_size(), source.chunk_size(), idx);
        out_file.seek(SeekFrom::Start(offset))?;
        match insp {
            ChunkInspection::Valid(valid) => {
                let mut src = File::open(&valid.path)?;
                src.seek(SeekFrom::Start(valid.payload_offset))?;
                copy_exact_and_hash(&mut src, &mut out_file, valid.size, Some(&pb))?;
            }
            ChunkInspection::Invalid(reason) => {
                // Non-strict patch ALWAYS writes physical zeros rather than sparse-skipping.
                eprintln!(
                    "warning: chunk #{idx} invalid ({reason}); overwriting target range with zero bytes"
                );
                write_zeros_exact(&mut out_file, size, Some(&pb))?;
            }
        }
    }

    out_file.flush()?;
    pb.finish_and_clear();
    Ok(())
}

fn run_full_merge(args: &MergeArgs, source: &MergeSource, output_path: &Path) -> Result<()> {
    let parent = output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let tmp_path = merging_tmp_path(output_path);
    let state_path = merging_state_path(output_path);

    let (mut tmp_file, mut state) = if args.resume && state_path.is_file() && tmp_path.is_file() {
        let loaded: MergeState = read_json(&state_path)?;
        if loaded.original_size != source.original_size()
            || loaded.chunk_size != source.chunk_size()
            || loaded.total_chunks != source.total_chunks()
        {
            return Err(FsmError::MetadataInconsistent(format!(
                "resume state '{}' does not match source metadata",
                state_path.display()
            )));
        }
        let file = OpenOptions::new().read(true).write(true).open(&tmp_path)?;
        if args.sparse {
            platform::enable_sparse(&file)?;
        }
        (file, loaded)
    } else {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&tmp_path)?;
        if args.sparse {
            platform::enable_sparse(&file)?;
        }
        let fresh = MergeState {
            original_size: source.original_size(),
            chunk_size: source.chunk_size(),
            total_chunks: source.total_chunks(),
            completed: BTreeMap::new(),
        };
        if args.resume {
            write_json_atomic(&state_path, &fresh)?;
        }
        (file, fresh)
    };

    let pb = make_progress_bar(source.original_size(), "Merging");

    for index in 1..=source.total_chunks() {
        let (offset, expected_size) =
            chunk_bounds(source.original_size(), source.chunk_size(), index);

        if args.resume
            && let Some(rec) = state.completed.get(&index)
            && rec.status == ChunkMergeStatus::Ok
        {
            let hint = source.expected_chunk_sha256_hint(index);
            if rec.sha256.is_some() && rec.sha256 == hint {
                pb.inc(expected_size);
                continue;
            }
        }

        let inspection = match source.inspect_chunk(index) {
            Ok(i) => i,
            Err(err) => {
                drop(tmp_file);
                if !args.resume {
                    let _ = fs::remove_file(&tmp_path);
                }
                pb.finish_and_clear();
                return Err(err);
            }
        };

        match inspection {
            ChunkInspection::Valid(valid) => {
                tmp_file.seek(SeekFrom::Start(offset))?;
                let mut src = File::open(&valid.path)?;
                src.seek(SeekFrom::Start(valid.payload_offset))?;
                copy_exact_and_hash(&mut src, &mut tmp_file, valid.size, Some(&pb))?;

                if args.resume {
                    tmp_file.flush()?;
                    state.completed.insert(
                        index,
                        ChunkMergeRecord {
                            status: ChunkMergeStatus::Ok,
                            sha256: Some(valid.sha256_hex),
                        },
                    );
                    write_json_atomic(&state_path, &state)?;
                }
            }
            ChunkInspection::Invalid(reason) => {
                if args.strict {
                    drop(tmp_file);
                    if !args.resume {
                        let _ = fs::remove_file(&tmp_path);
                    }
                    pb.finish_and_clear();
                    return Err(FsmError::StrictViolation(format!(
                        "chunk #{index} invalid: {reason}"
                    )));
                }

                eprintln!(
                    "warning: chunk #{index} invalid ({reason}); filling with {}",
                    if args.sparse {
                        "sparse hole"
                    } else {
                        "zero bytes"
                    }
                );

                if args.sparse {
                    tmp_file.seek(SeekFrom::Start(offset + expected_size))?;
                    pb.inc(expected_size);
                } else {
                    tmp_file.seek(SeekFrom::Start(offset))?;
                    write_zeros_exact(&mut tmp_file, expected_size, Some(&pb))?;
                }

                if args.resume {
                    tmp_file.flush()?;
                    state.completed.insert(
                        index,
                        ChunkMergeRecord {
                            status: ChunkMergeStatus::Placeholder,
                            sha256: None,
                        },
                    );
                    write_json_atomic(&state_path, &state)?;
                }
            }
        }
    }

    tmp_file.set_len(source.original_size())?;
    tmp_file.flush()?;
    drop(tmp_file);

    // Replace destination atomically using tempfile's cross-platform persist routine.
    let temp_guard = tempfile::TempPath::try_from_path(&tmp_path)?;
    if let Err(err) = temp_guard.persist(output_path) {
        if args.resume {
            let _ = err.path.keep();
        }
        return Err(FsmError::Io(err.error));
    }

    if state_path.exists() {
        let _ = fs::remove_file(&state_path);
    }

    pb.finish_and_clear();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{SplitArgs, SplitFormat};
    use crate::meta::meta_path;
    use crate::split;

    fn make_bytes(len: usize) -> Vec<u8> {
        (0..len).map(|i| ((i * 19 + 7) % 251) as u8).collect()
    }

    #[test]
    fn merge_sparse_patch_resume_and_missing_hash_check() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("archive.bin");
        let original = make_bytes(120_000);
        fs::write(&src, &original).unwrap();

        // Split into 6 chunks of 20K in raw mode.
        let raw_dir = dir.path().join("raw");
        split::run(&SplitArgs {
            input: src.clone(),
            output: raw_dir.clone(),
            chunk_size: Some("20K".into()),
            format: Some(SplitFormat::Raw),
            workers: Some(2),
            force: false,
            chunks: None,
            with_file_hash: false,
        })
        .unwrap();
        let mpath = meta_path(&raw_dir, "archive.bin");

        // Corrupt chunk 4, merge with --sparse, verify chunk 4 is zeros, then re-split & --patch 4.
        let c4 = raw_dir.join("archive.bin.part0004");
        fs::write(&c4, b"bad").unwrap();

        let out = dir.path().join("restored.bin");
        run(&MergeArgs {
            target: mpath.clone(),
            output: Some(out.clone()),
            strict: false,
            sparse: true,
            resume: false,
            patch: None,
            verify_output: false,
            filter: None,
        })
        .unwrap();

        let merged_with_hole = fs::read(&out).unwrap();
        assert_eq!(merged_with_hole.len(), original.len());
        let chunk_size = 20 * 1024usize;
        assert!(
            merged_with_hole[3 * chunk_size..4 * chunk_size]
                .iter()
                .all(|&b| b == 0)
        );

        // --patch 4 --strict must fail pre-validation while chunk 4 is still corrupt.
        assert!(
            run(&MergeArgs {
                target: mpath.clone(),
                output: Some(out.clone()),
                strict: true,
                sparse: false,
                resume: false,
                patch: Some("4".into()),
                verify_output: true,
                filter: None,
            })
            .is_err()
        );

        // Repair chunk 4 and patch in place.
        split::run(&SplitArgs {
            input: src.clone(),
            output: raw_dir.clone(),
            chunk_size: None,
            format: None,
            workers: Some(1),
            force: false,
            chunks: Some("4".into()),
            with_file_hash: false,
        })
        .unwrap();

        run(&MergeArgs {
            target: mpath.clone(),
            output: Some(out.clone()),
            strict: true,
            sparse: false,
            resume: false,
            patch: Some("4".into()),
            verify_output: true,
            filter: None,
        })
        .unwrap();
        assert_eq!(fs::read(&out).unwrap(), original);

        // Test --verify-output fails when embedded chunks have no original_sha256.
        let emb_no_hash = dir.path().join("emb_no_hash");
        split::run(&SplitArgs {
            input: src,
            output: emb_no_hash.clone(),
            chunk_size: Some("20K".into()),
            format: Some(SplitFormat::Embedded),
            workers: Some(2),
            force: false,
            chunks: None,
            with_file_hash: false,
        })
        .unwrap();

        let err = run(&MergeArgs {
            target: emb_no_hash,
            output: Some(dir.path().join("out_no_hash.bin")),
            strict: true,
            sparse: false,
            resume: false,
            patch: None,
            verify_output: true,
            filter: None,
        })
        .unwrap_err();
        assert!(matches!(err, FsmError::VerificationFailed(_)));
    }
}
