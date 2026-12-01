use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use rayon::prelude::*;
use tempfile::NamedTempFile;

use crate::cli::{
    DEFAULT_CHUNK_SIZE, SplitArgs, SplitFormat, parse_chunk_spec, parse_size, resolve_workers,
};
use crate::frame::{
    ChunkHeader, backpatch_frame_header, compute_embedded_payload_capacity, encode_frame_header,
    read_frame_header, scan_embedded_dir,
};
use crate::meta::{ChunkMeta, Meta, chunk_filename, meta_path, read_json, write_json_atomic};
use crate::{
    FsmError, Result, chunk_bounds, copy_exact_and_hash, hash_file, hash_file_range,
    make_progress_bar,
};

/// Execute `fsm-cli split`.
pub fn run(args: &SplitArgs) -> Result<()> {
    if !args.input.is_file() {
        return Err(FsmError::InvalidInput(format!(
            "input file '{}' does not exist or is not a regular file",
            args.input.display()
        )));
    }

    let original_filename = args
        .input
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| FsmError::InvalidInput("input filename is not valid UTF-8".into()))?
        .to_string();

    let original_size = fs::metadata(&args.input)?.len();
    let workers = resolve_workers(args.workers)?;
    fs::create_dir_all(&args.output)?;

    let selected_chunks = args.chunks.as_deref().map(parse_chunk_spec).transpose()?;

    let format = resolve_format(args, &original_filename, selected_chunks.is_some());

    match format {
        SplitFormat::Raw => run_raw(
            args,
            &original_filename,
            original_size,
            workers,
            selected_chunks,
        ),
        SplitFormat::Embedded => run_embedded(
            args,
            &original_filename,
            original_size,
            workers,
            selected_chunks,
        ),
    }
}

fn resolve_format(args: &SplitArgs, original_filename: &str, is_partial: bool) -> SplitFormat {
    if let Some(fmt) = args.format {
        return fmt;
    }
    if is_partial {
        let mpath = meta_path(&args.output, original_filename);
        if mpath.is_file() {
            return SplitFormat::Raw;
        }
        if scan_embedded_dir(&args.output, Some(original_filename)).is_ok() {
            return SplitFormat::Embedded;
        }
    }
    SplitFormat::Raw
}

fn run_raw(
    args: &SplitArgs,
    original_filename: &str,
    original_size: u64,
    workers: usize,
    selected_chunks: Option<Vec<u32>>,
) -> Result<()> {
    let mpath = meta_path(&args.output, original_filename);
    let existing_meta: Option<Meta> = if mpath.is_file() {
        read_json::<Meta>(&mpath).ok().filter(|m| {
            m.original_filename == original_filename && m.original_size == original_size
        })
    } else {
        None
    };

    let chunk_size = match args.chunk_size.as_deref() {
        Some(spec) => parse_size(spec)?,
        None if selected_chunks.is_some() => existing_meta
            .as_ref()
            .map(|m| m.chunk_size)
            .unwrap_or(DEFAULT_CHUNK_SIZE),
        None => DEFAULT_CHUNK_SIZE,
    };

    let total_chunks = if original_size == 0 {
        1u32
    } else {
        let count = original_size.div_ceil(chunk_size);
        u32::try_from(count).map_err(|_| {
            FsmError::InvalidInput(format!(
                "total_chunks ({count}) exceeds u32::MAX; increase --chunk-size"
            ))
        })?
    };

    let target_indices = resolve_target_indices(&selected_chunks, total_chunks)?;
    let is_partial = selected_chunks.is_some();

    let matching_existing = existing_meta
        .as_ref()
        .filter(|m| m.chunk_size == chunk_size && m.total_chunks == total_chunks);

    let original_sha256 = if let Some(m) = matching_existing
        && is_partial
        && !args.force
        && m.original_sha256.len() == 64
    {
        m.original_sha256.clone()
    } else {
        hex::encode(hash_file(&args.input, None)?)
    };

    let mut initial_map: BTreeMap<u32, ChunkMeta> = BTreeMap::new();
    if let Some(m) = matching_existing {
        for c in &m.chunks {
            initial_map.insert(c.index, c.clone());
        }
    }

    let shared_meta = Arc::new(Mutex::new(Meta {
        original_filename: original_filename.to_string(),
        original_size,
        original_sha256,
        chunk_size,
        total_chunks,
        chunks: Vec::new(),
    }));
    let shared_chunks = Arc::new(Mutex::new(initial_map));

    let total_work_bytes: u64 = target_indices
        .iter()
        .map(|&idx| chunk_bounds(original_size, chunk_size, idx).1)
        .sum();
    let pb = make_progress_bar(total_work_bytes, "Splitting (raw)");

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .map_err(|e| FsmError::Other(e.into()))?;

    pool.install(|| -> Result<()> {
        target_indices
            .par_iter()
            .try_for_each(|&index| -> Result<()> {
                let (offset, size) = chunk_bounds(original_size, chunk_size, index);
                let filename = chunk_filename(original_filename, index, total_chunks, false);
                let dest_path = args.output.join(&filename);

                // Idempotent skip when not forced and not explicitly requested via --chunks.
                if !args.force && !is_partial {
                    let maybe_existing = {
                        let map = shared_chunks.lock().unwrap();
                        map.get(&index).cloned()
                    };
                    if let Some(entry) = maybe_existing
                        && entry.filename == filename
                        && entry.offset == offset
                        && entry.size == size
                        && dest_path.is_file()
                        && fs::metadata(&dest_path).map(|m| m.len()).ok() == Some(size)
                        && hex::encode(hash_file(&dest_path, None)?) == entry.sha256
                    {
                        pb.inc(size);
                        return Ok(());
                    }
                }

                let mut src = File::open(&args.input)?;
                src.seek(SeekFrom::Start(offset))?;
                let mut tmp = NamedTempFile::new_in(&args.output)?;
                let digest = copy_exact_and_hash(&mut src, tmp.as_file_mut(), size, Some(&pb))?;
                tmp.as_file_mut().flush()?;
                tmp.persist(&dest_path).map_err(|e| FsmError::Io(e.error))?;

                let entry = ChunkMeta {
                    index,
                    filename,
                    offset,
                    size,
                    sha256: hex::encode(digest),
                };
                let mut map = shared_chunks.lock().unwrap();
                map.insert(index, entry);
                Ok(())
            })
    })?;

    pb.finish_and_clear();

    let chunks_vec: Vec<ChunkMeta> = {
        let map = shared_chunks.lock().unwrap();
        map.values().cloned().collect()
    };
    let mut final_meta = shared_meta.lock().unwrap().clone();
    final_meta.chunks = chunks_vec;
    write_json_atomic(&mpath, &final_meta)?;
    Ok(())
}

fn run_embedded(
    args: &SplitArgs,
    original_filename: &str,
    original_size: u64,
    workers: usize,
    selected_chunks: Option<Vec<u32>>,
) -> Result<()> {
    let is_partial = selected_chunks.is_some();

    let existing_group = if is_partial {
        scan_embedded_dir(&args.output, Some(original_filename))
            .ok()
            .filter(|g| g.original_size == original_size)
    } else {
        None
    };

    let with_file_hash = args.with_file_hash
        || existing_group
            .as_ref()
            .is_some_and(|g| g.original_sha256.is_some());

    let (payload_chunk_size, total_chunks) = match args.chunk_size.as_deref() {
        Some(spec) => {
            let max_physical = parse_size(spec)?;
            compute_embedded_payload_capacity(
                original_filename,
                original_size,
                with_file_hash,
                max_physical,
            )?
        }
        None if is_partial => {
            if let Some(g) = &existing_group {
                (g.chunk_size, g.total_chunks)
            } else {
                compute_embedded_payload_capacity(
                    original_filename,
                    original_size,
                    with_file_hash,
                    DEFAULT_CHUNK_SIZE,
                )?
            }
        }
        None => compute_embedded_payload_capacity(
            original_filename,
            original_size,
            with_file_hash,
            DEFAULT_CHUNK_SIZE,
        )?,
    };

    let target_indices = resolve_target_indices(&selected_chunks, total_chunks)?;

    let original_sha256: Vec<u8> = if with_file_hash {
        if let Some(g) = &existing_group
            && is_partial
            && !args.force
            && let Some(h) = g.original_sha256
        {
            h.to_vec()
        } else {
            hash_file(&args.input, None)?.to_vec()
        }
    } else {
        Vec::new()
    };

    let total_work_bytes: u64 = target_indices
        .iter()
        .map(|&idx| chunk_bounds(original_size, payload_chunk_size, idx).1)
        .sum();
    let pb = make_progress_bar(total_work_bytes, "Splitting (embedded)");

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .map_err(|e| FsmError::Other(e.into()))?;

    pool.install(|| -> Result<()> {
        target_indices
            .par_iter()
            .try_for_each(|&index| -> Result<()> {
                let (offset, payload_size) = chunk_bounds(original_size, payload_chunk_size, index);
                let filename = chunk_filename(original_filename, index, total_chunks, true);
                let dest_path = args.output.join(&filename);

                if !args.force
                    && !is_partial
                    && is_valid_existing_embedded_chunk(
                        &dest_path,
                        original_filename,
                        original_size,
                        &original_sha256,
                        payload_chunk_size,
                        total_chunks,
                        index,
                        offset,
                        payload_size,
                    )?
                {
                    pb.inc(payload_size);
                    return Ok(());
                }

                let mut header = ChunkHeader {
                    original_filename: original_filename.to_string(),
                    original_size,
                    original_sha256: original_sha256.clone(),
                    chunk_size: payload_chunk_size,
                    total_chunks,
                    index,
                    offset,
                    payload_size,
                    payload_sha256: vec![0u8; 32],
                };

                let (placeholder_frame_hdr, meta_len) = encode_frame_header(&header)?;
                let mut src = File::open(&args.input)?;
                src.seek(SeekFrom::Start(offset))?;

                let mut tmp = NamedTempFile::new_in(&args.output)?;
                tmp.as_file_mut().write_all(&placeholder_frame_hdr)?;

                let digest =
                    copy_exact_and_hash(&mut src, tmp.as_file_mut(), payload_size, Some(&pb))?;
                header.payload_sha256 = digest.to_vec();

                backpatch_frame_header(tmp.as_file_mut(), &header, meta_len)?;
                tmp.as_file_mut().flush()?;
                tmp.persist(&dest_path).map_err(|e| FsmError::Io(e.error))?;
                Ok(())
            })
    })?;

    pb.finish_and_clear();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn is_valid_existing_embedded_chunk(
    path: &Path,
    original_filename: &str,
    original_size: u64,
    original_sha256: &[u8],
    payload_chunk_size: u64,
    total_chunks: u32,
    index: u32,
    offset: u64,
    payload_size: u64,
) -> Result<bool> {
    if !path.is_file() {
        return Ok(false);
    }
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(_) => return Ok(false),
    };
    let file_size = match file.metadata() {
        Ok(m) => m.len(),
        Err(_) => return Ok(false),
    };
    let parsed = match read_frame_header(&mut file) {
        Ok(p) => p,
        Err(_) => return Ok(false),
    };
    let h = &parsed.header;
    if h.original_filename != original_filename
        || h.original_size != original_size
        || h.original_sha256 != original_sha256
        || h.chunk_size != payload_chunk_size
        || h.total_chunks != total_chunks
        || h.index != index
        || h.offset != offset
        || h.payload_size != payload_size
    {
        return Ok(false);
    }
    if file_size != parsed.payload_offset + payload_size {
        return Ok(false);
    }
    let digest = hash_file_range(path, parsed.payload_offset, payload_size, None)?;
    Ok(digest.as_slice() == h.payload_sha256.as_slice())
}

fn resolve_target_indices(selected: &Option<Vec<u32>>, total_chunks: u32) -> Result<Vec<u32>> {
    match selected {
        Some(indices) => {
            for &idx in indices {
                if idx > total_chunks {
                    return Err(FsmError::InvalidInput(format!(
                        "requested chunk index {idx} exceeds total_chunks ({total_chunks})"
                    )));
                }
            }
            Ok(indices.clone())
        }
        None => Ok((1..=total_chunks).collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_pattern_bytes(len: usize) -> Vec<u8> {
        (0..len).map(|i| ((i * 31 + 17) % 251) as u8).collect()
    }

    #[test]
    fn split_raw_and_embedded_hard_cap_and_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("sample.bin");
        let data = make_pattern_bytes(5_500_000);
        fs::write(&src, &data).unwrap();

        // Embedded with 1M hard cap.
        let emb_dir = dir.path().join("emb");
        run(&SplitArgs {
            input: src.clone(),
            output: emb_dir.clone(),
            chunk_size: Some("1M".into()),
            format: Some(SplitFormat::Embedded),
            workers: Some(2),
            force: false,
            chunks: None,
            with_file_hash: true,
        })
        .unwrap();

        let entries: Vec<_> = fs::read_dir(&emb_dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert!(entries.len() >= 6);
        for p in &entries {
            let sz = fs::metadata(p).unwrap().len();
            assert!(sz <= 1_048_576, "{} was {} bytes", p.display(), sz);
        }

        // Tamper chunk 2 and re-split with --chunks 2 (inheriting size & with_file_hash).
        let chunk2 = emb_dir.join("sample.bin.part0002.fsm");
        fs::write(&chunk2, b"corrupted").unwrap();
        run(&SplitArgs {
            input: src.clone(),
            output: emb_dir.clone(),
            chunk_size: None,
            format: None,
            workers: Some(2),
            force: false,
            chunks: Some("2".into()),
            with_file_hash: false,
        })
        .unwrap();
        let mut f = File::open(&chunk2).unwrap();
        let parsed = read_frame_header(&mut f).unwrap();
        assert_eq!(parsed.header.index, 2);
        assert_eq!(parsed.header.original_sha256.len(), 32);

        // 0-byte empty file in both modes.
        let empty = dir.path().join("empty.dat");
        fs::write(&empty, b"").unwrap();
        let empty_raw = dir.path().join("empty_raw");
        let empty_emb = dir.path().join("empty_emb");
        run(&SplitArgs {
            input: empty.clone(),
            output: empty_raw.clone(),
            chunk_size: Some("1K".into()),
            format: Some(SplitFormat::Raw),
            workers: Some(1),
            force: false,
            chunks: None,
            with_file_hash: false,
        })
        .unwrap();
        let meta: Meta = read_json(&meta_path(&empty_raw, "empty.dat")).unwrap();
        assert_eq!(meta.original_size, 0);
        assert_eq!(meta.total_chunks, 1);
        assert_eq!(meta.chunks[0].size, 0);

        run(&SplitArgs {
            input: empty,
            output: empty_emb.clone(),
            chunk_size: Some("1K".into()),
            format: Some(SplitFormat::Embedded),
            workers: Some(1),
            force: false,
            chunks: None,
            with_file_hash: true,
        })
        .unwrap();
        let group = scan_embedded_dir(&empty_emb, None).unwrap();
        assert_eq!(group.original_size, 0);
        assert_eq!(group.total_chunks, 1);
    }
}
