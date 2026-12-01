use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use rayon::prelude::*;

use crate::cli::{VerifyArgs, format_chunk_ranges, resolve_workers};
use crate::frame::{CandidateResolution, resolve_embedded_candidates, scan_embedded_dir};
use crate::meta::{ChunkMeta, Meta, read_json};
use crate::{FsmError, Result, chunk_bounds, hash_file, make_progress_bar};

#[derive(Debug, Clone)]
pub struct ChunkAnomaly {
    pub index: u32,
    pub kind: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct VerifyReport {
    pub original_filename: String,
    pub total_chunks: u32,
    pub anomalies: Vec<ChunkAnomaly>,
    pub repair_command: Option<String>,
}

/// Execute `fsm-cli verify`, printing status/repair instructions and returning an error on failure.
pub fn run(args: &VerifyArgs) -> Result<()> {
    let report = verify_target(args)?;
    if report.anomalies.is_empty() {
        println!(
            "OK: verified all {} chunk(s) for '{}'",
            report.total_chunks, report.original_filename
        );
        return Ok(());
    }

    for anomaly in &report.anomalies {
        eprintln!(
            "chunk #{}: {} - {}",
            anomaly.index, anomaly.kind, anomaly.detail
        );
    }
    if let Some(cmd) = &report.repair_command {
        eprintln!("Repair command:\n  {cmd}");
    }

    Err(FsmError::VerificationFailed(format!(
        "{} of {} chunk(s) failed verification for '{}'",
        report.anomalies.len(),
        report.total_chunks,
        report.original_filename
    )))
}

/// Programmatic verification API returning structured report details.
pub fn verify_target(args: &VerifyArgs) -> Result<VerifyReport> {
    let workers = resolve_workers(args.workers)?;

    if args.target.is_dir() {
        verify_embedded(&args.target, args.filter.as_deref(), workers)
    } else if args.target.is_file()
        && args
            .target
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
    {
        verify_raw(&args.target, workers)
    } else {
        Err(FsmError::InvalidInput(format!(
            "verify target '{}' must be a .json metadata file (raw) or a directory (embedded)",
            args.target.display()
        )))
    }
}

fn verify_raw(meta_file: &Path, workers: usize) -> Result<VerifyReport> {
    let meta: Meta = read_json(meta_file)?;
    if meta.total_chunks == 0 || (meta.original_size > 0 && meta.chunk_size == 0) {
        return Err(FsmError::MetadataInconsistent(format!(
            "invalid meta.json '{}': total_chunks={}, chunk_size={}",
            meta_file.display(),
            meta.total_chunks,
            meta.chunk_size
        )));
    }
    let chunk_dir = meta_file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let chunk_map: BTreeMap<u32, &ChunkMeta> = meta.chunks.iter().map(|c| (c.index, c)).collect();
    let indices: Vec<u32> = (1..=meta.total_chunks).collect();
    let pb = make_progress_bar(meta.original_size, "Verifying (raw)");

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .map_err(|e| FsmError::Other(e.into()))?;

    let mut anomalies: Vec<ChunkAnomaly> = pool.install(|| -> Result<Vec<ChunkAnomaly>> {
        let results: Vec<Option<ChunkAnomaly>> = indices
            .par_iter()
            .map(|&index| -> Result<Option<ChunkAnomaly>> {
                let Some(entry) = chunk_map.get(&index) else {
                    return Ok(Some(ChunkAnomaly {
                        index,
                        kind: "MISSING",
                        detail: "chunk entry absent from meta.json".into(),
                    }));
                };

                let path = chunk_dir.join(&entry.filename);
                if !path.is_file() {
                    return Ok(Some(ChunkAnomaly {
                        index,
                        kind: "MISSING",
                        detail: format!("file '{}' not found", path.display()),
                    }));
                }

                let actual_size = fs::metadata(&path)?.len();
                if actual_size != entry.size {
                    pb.inc(actual_size.min(entry.size));
                    return Ok(Some(ChunkAnomaly {
                        index,
                        kind: "SIZE_MISMATCH",
                        detail: format!(
                            "'{}': expected {} bytes, got {} bytes",
                            path.display(),
                            entry.size,
                            actual_size
                        ),
                    }));
                }

                let actual_sha = hex::encode(hash_file(&path, Some(&pb))?);
                if actual_sha != entry.sha256 {
                    return Ok(Some(ChunkAnomaly {
                        index,
                        kind: "SHA256_MISMATCH",
                        detail: format!(
                            "'{}': expected {}, got {}",
                            path.display(),
                            entry.sha256,
                            actual_sha
                        ),
                    }));
                }

                Ok(None)
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(results.into_iter().flatten().collect())
    })?;

    pb.finish_and_clear();
    anomalies.sort_by_key(|a| a.index);

    let repair_command = if anomalies.is_empty() {
        None
    } else {
        let failed: Vec<u32> = anomalies.iter().map(|a| a.index).collect();
        let ranges = format_chunk_ranges(&failed);
        Some(format!(
            "fsm-cli split {} -o {} --chunks {}",
            meta.original_filename,
            chunk_dir.display(),
            ranges
        ))
    };

    Ok(VerifyReport {
        original_filename: meta.original_filename,
        total_chunks: meta.total_chunks,
        anomalies,
        repair_command,
    })
}

fn verify_embedded(dir: &Path, filter: Option<&str>, workers: usize) -> Result<VerifyReport> {
    let group = scan_embedded_dir(dir, filter)?;

    for corrupt in &group.corrupt_headers {
        eprintln!(
            "warning: HEADER_CORRUPT in '{}' ({})",
            corrupt.path.display(),
            corrupt.reason
        );
    }

    let indices: Vec<u32> = (1..=group.total_chunks).collect();
    let pb = make_progress_bar(group.original_size, "Verifying (embedded)");

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .map_err(|e| FsmError::Other(e.into()))?;

    let mut anomalies: Vec<ChunkAnomaly> = pool.install(|| -> Result<Vec<ChunkAnomaly>> {
        let results: Vec<Option<ChunkAnomaly>> = indices
            .par_iter()
            .map(|&index| -> Result<Option<ChunkAnomaly>> {
                let (expected_offset, expected_size) =
                    chunk_bounds(group.original_size, group.chunk_size, index);

                let Some(candidates) = group.chunks_by_index.get(&index) else {
                    return Ok(Some(ChunkAnomaly {
                        index,
                        kind: "MISSING",
                        detail: "no valid FSM1 chunk found for this index".into(),
                    }));
                };

                let res =
                    resolve_embedded_candidates(index, candidates, expected_offset, expected_size)?;
                pb.inc(expected_size);

                match res {
                    CandidateResolution::Valid { .. } => Ok(None),
                    CandidateResolution::Invalid { reason } => Ok(Some(ChunkAnomaly {
                        index,
                        kind: "PAYLOAD_CORRUPT",
                        detail: reason,
                    })),
                }
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(results.into_iter().flatten().collect())
    })?;

    pb.finish_and_clear();
    anomalies.sort_by_key(|a| a.index);

    let repair_command = if anomalies.is_empty() {
        None
    } else {
        let failed: Vec<u32> = anomalies.iter().map(|a| a.index).collect();
        let ranges = format_chunk_ranges(&failed);
        let hash_flag = if group.original_sha256.is_some() {
            " --with-file-hash"
        } else {
            ""
        };
        Some(format!(
            "fsm-cli split {} -o {} --format embedded{} --chunks {}",
            group.original_filename,
            dir.display(),
            hash_flag,
            ranges
        ))
    };

    Ok(VerifyReport {
        original_filename: group.original_filename,
        total_chunks: group.total_chunks,
        anomalies,
        repair_command,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{SplitArgs, SplitFormat};
    use crate::meta::meta_path;
    use crate::split;

    #[test]
    fn verify_raw_and_embedded_detect_tampering_and_renaming() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("data.bin");
        let payload: Vec<u8> = (0..100_000).map(|i| (i % 251) as u8).collect();
        fs::write(&src, &payload).unwrap();

        // Raw verify pass & fail.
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

        let mpath = meta_path(&raw_dir, "data.bin");
        assert!(
            run(&VerifyArgs {
                target: mpath.clone(),
                workers: Some(2),
                filter: None,
            })
            .is_ok()
        );

        // Tamper chunk 3.
        let chunk3 = raw_dir.join("data.bin.part0003");
        let mut bytes = fs::read(&chunk3).unwrap();
        bytes[0] ^= 0xFF;
        fs::write(&chunk3, bytes).unwrap();

        let rep = verify_target(&VerifyArgs {
            target: mpath,
            workers: Some(2),
            filter: None,
        })
        .unwrap();
        assert_eq!(rep.anomalies.len(), 1);
        assert_eq!(rep.anomalies[0].index, 3);
        assert!(rep.repair_command.unwrap().contains("--chunks 3"));

        // Embedded verify after arbitrary rename.
        let emb_dir = dir.path().join("emb");
        split::run(&SplitArgs {
            input: src,
            output: emb_dir.clone(),
            chunk_size: Some("20K".into()),
            format: Some(SplitFormat::Embedded),
            workers: Some(2),
            force: false,
            chunks: None,
            with_file_hash: true,
        })
        .unwrap();

        for (i, entry) in fs::read_dir(&emb_dir).unwrap().enumerate() {
            let p = entry.unwrap().path();
            fs::rename(&p, emb_dir.join(format!("mystery_{i}.blob"))).unwrap();
        }

        assert!(
            run(&VerifyArgs {
                target: emb_dir,
                workers: Some(2),
                filter: None,
            })
            .is_ok()
        );
    }
}
