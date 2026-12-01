use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use prost::Message;
use thiserror::Error;

use crate::{FsmError, Result};

pub mod proto {
    include!(concat!(env!("OUT_DIR"), "/toolbox.fsm.rs"));
}

pub use proto::ChunkHeader;

/// 4-byte magic prefix identifying `fsm-cli` embedded chunk frames.
pub const MAGIC: [u8; 4] = *b"FSM1";
/// Default flags byte (`0x00`, reserved for future extensions).
pub const FLAGS_DEFAULT: u8 = 0x00;
/// Offset of `MetaBody` within a frame (`Magic[4] + Flags[1] + MetaLen[4]`).
pub const META_BODY_OFFSET: u64 = 9;
/// Fixed non-Protobuf framing overhead (`Magic[4] + Flags[1] + MetaLen[4] + MetaCRC32[4]`).
pub const FIXED_FRAME_OVERHEAD: u64 = 13;
/// Defensive upper bound for `MetaLen` to prevent excessive allocation on corrupt headers.
const MAX_META_LEN: u32 = 16 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum FrameError {
    #[error("not an FSM1 frame (invalid magic)")]
    NotFsmFrame,

    #[error("unsupported FSM1 flags byte: 0x{0:02x}")]
    UnsupportedFlags(u8),

    #[error("HEADER_CORRUPT: invalid metadata length {0}")]
    InvalidMetaLen(u32),

    #[error("HEADER_CORRUPT: CRC32 mismatch (expected 0x{expected:08x}, actual 0x{actual:08x})")]
    HeaderCorrupt { expected: u32, actual: u32 },

    #[error("HEADER_CORRUPT: protobuf decode failed: {0}")]
    ProtobufDecode(#[from] prost::DecodeError),

    #[error("HEADER_CORRUPT: invalid header field: {0}")]
    InvalidHeader(String),

    #[error("I/O error while reading frame header: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone)]
pub struct ParsedFrameHeader {
    pub header: ChunkHeader,
    pub flags: u8,
    pub meta_len: u32,
    pub payload_offset: u64,
}

#[derive(Debug, Clone)]
pub struct ScannedChunk {
    pub path: PathBuf,
    pub file_size: u64,
    pub parsed: ParsedFrameHeader,
}

#[derive(Debug, Clone)]
pub struct CorruptHeaderFile {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct EmbeddedGroup {
    pub original_filename: String,
    pub original_size: u64,
    pub original_sha256: Option<[u8; 32]>,
    pub chunk_size: u64,
    pub total_chunks: u32,
    pub chunks_by_index: BTreeMap<u32, Vec<ScannedChunk>>,
    pub corrupt_headers: Vec<CorruptHeaderFile>,
}

/// Encode an `FSM1` frame header (`[Magic][Flags][MetaLen][MetaBody][MetaCRC32]`).
/// Returns `(encoded_bytes, meta_len)`.
pub fn encode_frame_header(header: &ChunkHeader) -> Result<(Vec<u8>, u32)> {
    let meta_body = header.encode_to_vec();
    let meta_len = u32::try_from(meta_body.len())
        .map_err(|_| FsmError::InvalidInput("encoded ChunkHeader exceeds u32::MAX".into()))?;
    let crc = crc32fast::hash(&meta_body);

    let mut buf = Vec::with_capacity(FIXED_FRAME_OVERHEAD as usize + meta_body.len());
    buf.extend_from_slice(&MAGIC);
    buf.push(FLAGS_DEFAULT);
    buf.extend_from_slice(&meta_len.to_le_bytes());
    buf.extend_from_slice(&meta_body);
    buf.extend_from_slice(&crc.to_le_bytes());
    Ok((buf, meta_len))
}

/// Overwrite `MetaBody` and `MetaCRC32` in-place at offset 9 after streaming payload data.
/// Asserts that re-serialized `MetaBody` length equals `expected_meta_len`.
pub fn backpatch_frame_header<W: Write + Seek>(
    writer: &mut W,
    header: &ChunkHeader,
    expected_meta_len: u32,
) -> Result<()> {
    let meta_body = header.encode_to_vec();
    if meta_body.len() != expected_meta_len as usize {
        return Err(FsmError::InvalidInput(format!(
            "backpatch header length mismatch: expected {expected_meta_len}, got {}",
            meta_body.len()
        )));
    }
    let crc = crc32fast::hash(&meta_body);
    writer.seek(SeekFrom::Start(META_BODY_OFFSET))?;
    writer.write_all(&meta_body)?;
    writer.write_all(&crc.to_le_bytes())?;
    Ok(())
}

/// Parse and validate an `FSM1` frame header from a reader positioned at offset 0.
pub fn read_frame_header<R: Read>(
    reader: &mut R,
) -> std::result::Result<ParsedFrameHeader, FrameError> {
    let mut prefix = [0u8; 9];
    match reader.read_exact(&mut prefix) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(FrameError::NotFsmFrame);
        }
        Err(e) => return Err(FrameError::Io(e)),
    }

    if prefix[0..4] != MAGIC {
        return Err(FrameError::NotFsmFrame);
    }

    let flags = prefix[4];
    if flags != FLAGS_DEFAULT {
        return Err(FrameError::UnsupportedFlags(flags));
    }

    let meta_len = u32::from_le_bytes([prefix[5], prefix[6], prefix[7], prefix[8]]);
    if meta_len == 0 || meta_len > MAX_META_LEN {
        return Err(FrameError::InvalidMetaLen(meta_len));
    }

    let mut meta_body = vec![0u8; meta_len as usize];
    match reader.read_exact(&mut meta_body) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(FrameError::InvalidHeader("truncated metadata body".into()));
        }
        Err(e) => return Err(FrameError::Io(e)),
    }

    let mut crc_bytes = [0u8; 4];
    match reader.read_exact(&mut crc_bytes) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(FrameError::InvalidHeader("truncated metadata CRC32".into()));
        }
        Err(e) => return Err(FrameError::Io(e)),
    }

    let expected_crc = u32::from_le_bytes(crc_bytes);
    let actual_crc = crc32fast::hash(&meta_body);
    if actual_crc != expected_crc {
        return Err(FrameError::HeaderCorrupt {
            expected: expected_crc,
            actual: actual_crc,
        });
    }

    let header = ChunkHeader::decode(meta_body.as_slice())?;
    validate_chunk_header(&header)?;

    Ok(ParsedFrameHeader {
        header,
        flags,
        meta_len,
        payload_offset: FIXED_FRAME_OVERHEAD + u64::from(meta_len),
    })
}

fn validate_chunk_header(header: &ChunkHeader) -> std::result::Result<(), FrameError> {
    if header.original_filename.is_empty() {
        return Err(FrameError::InvalidHeader(
            "original_filename is empty".into(),
        ));
    }
    if header.total_chunks == 0 {
        return Err(FrameError::InvalidHeader(
            "total_chunks must be >= 1".into(),
        ));
    }
    if header.index == 0 || header.index > header.total_chunks {
        return Err(FrameError::InvalidHeader(format!(
            "chunk index {} out of bounds 1..={}",
            header.index, header.total_chunks
        )));
    }
    if header.payload_sha256.len() != 32 {
        return Err(FrameError::InvalidHeader(format!(
            "payload_sha256 must be 32 bytes, got {}",
            header.payload_sha256.len()
        )));
    }
    if !header.original_sha256.is_empty() && header.original_sha256.len() != 32 {
        return Err(FrameError::InvalidHeader(format!(
            "original_sha256 must be empty or 32 bytes, got {}",
            header.original_sha256.len()
        )));
    }
    Ok(())
}

/// Compute the uniform per-chunk payload capacity and total chunk count in `embedded` mode
/// such that EVERY generated `.fsm` file has physical size `<= max_physical_chunk_size`.
pub fn compute_embedded_payload_capacity(
    original_filename: &str,
    original_size: u64,
    with_file_hash: bool,
    max_physical_chunk_size: u64,
) -> Result<(u64, u32)> {
    let orig_hash = if with_file_hash {
        vec![0xFFu8; 32]
    } else {
        Vec::new()
    };

    if original_size == 0 {
        let probe = ChunkHeader {
            original_filename: original_filename.to_string(),
            original_size: 0,
            original_sha256: orig_hash,
            chunk_size: max_physical_chunk_size,
            total_chunks: 1,
            index: 1,
            offset: 0,
            payload_size: 0,
            payload_sha256: vec![0xFFu8; 32],
        };
        let overhead = FIXED_FRAME_OVERHEAD + probe.encoded_len() as u64;
        if max_physical_chunk_size < overhead {
            return Err(FsmError::InvalidInput(format!(
                "chunk size ({max_physical_chunk_size} B) is smaller than embedded frame header overhead ({overhead} B)"
            )));
        }
        let payload_cap = max_physical_chunk_size - overhead;
        return Ok((payload_cap, 1));
    }

    let mut payload_cap = max_physical_chunk_size
        .checked_sub(FIXED_FRAME_OVERHEAD + 64)
        .filter(|&v| v > 0)
        .ok_or_else(|| {
            FsmError::InvalidInput(format!(
                "chunk size ({max_physical_chunk_size} B) is too small to fit embedded frame header and payload"
            ))
        })?;

    for _ in 0..16 {
        let total_chunks_u64 = original_size.div_ceil(payload_cap);
        let total_chunks = u32::try_from(total_chunks_u64).map_err(|_| {
            FsmError::InvalidInput(format!(
                "total_chunks ({total_chunks_u64}) exceeds u32::MAX; increase --chunk-size"
            ))
        })?;

        let worst_header = ChunkHeader {
            original_filename: original_filename.to_string(),
            original_size,
            original_sha256: orig_hash.clone(),
            chunk_size: payload_cap,
            total_chunks,
            index: total_chunks,
            offset: original_size,
            payload_size: payload_cap,
            payload_sha256: vec![0xFFu8; 32],
        };

        let worst_overhead = FIXED_FRAME_OVERHEAD + worst_header.encoded_len() as u64;
        let next_cap = max_physical_chunk_size.saturating_sub(worst_overhead);
        if next_cap == 0 {
            return Err(FsmError::InvalidInput(format!(
                "chunk size ({max_physical_chunk_size} B) is too small to fit embedded frame header ({worst_overhead} B) + payload"
            )));
        }
        if next_cap == payload_cap {
            return Ok((payload_cap, total_chunks));
        }
        payload_cap = next_cap;
    }

    let total_chunks_u64 = original_size.div_ceil(payload_cap);
    let total_chunks = u32::try_from(total_chunks_u64).map_err(|_| {
        FsmError::InvalidInput(format!(
            "total_chunks ({total_chunks_u64}) exceeds u32::MAX; increase --chunk-size"
        ))
    })?;
    Ok((payload_cap, total_chunks))
}

/// Scan a directory for `FSM1` chunks, validating headers and grouping by `original_filename`.
pub fn scan_embedded_dir(dir: &Path, filter: Option<&str>) -> Result<EmbeddedGroup> {
    if !dir.is_dir() {
        return Err(FsmError::InvalidInput(format!(
            "embedded target '{}' is not a directory",
            dir.display()
        )));
    }

    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.is_file())
        .collect();
    entries.sort();

    let mut valid_chunks: Vec<ScannedChunk> = Vec::new();
    let mut corrupt_headers: Vec<CorruptHeaderFile> = Vec::new();

    for path in entries {
        let mut file = File::open(&path)?;
        let file_size = file.metadata()?.len();
        let mut magic_buf = [0u8; 4];
        match file.read_exact(&mut magic_buf) {
            Ok(()) if magic_buf == MAGIC => {}
            Ok(()) => continue,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => continue,
            Err(e) => return Err(FsmError::Io(e)),
        }

        file.seek(SeekFrom::Start(0))?;
        match read_frame_header(&mut file) {
            Ok(parsed) => {
                valid_chunks.push(ScannedChunk {
                    path,
                    file_size,
                    parsed,
                });
            }
            Err(FrameError::NotFsmFrame) => continue,
            Err(err) => {
                corrupt_headers.push(CorruptHeaderFile {
                    path,
                    reason: err.to_string(),
                });
            }
        }
    }

    if valid_chunks.is_empty() {
        if !corrupt_headers.is_empty() {
            return Err(FsmError::VerificationFailed(format!(
                "no valid FSM1 headers found in '{}' ({} file(s) had HEADER_CORRUPT)",
                dir.display(),
                corrupt_headers.len()
            )));
        }
        return Err(FsmError::InvalidInput(format!(
            "no FSM1 chunks found in directory '{}'",
            dir.display()
        )));
    }

    let filenames: BTreeSet<String> = valid_chunks
        .iter()
        .map(|c| c.parsed.header.original_filename.clone())
        .collect();

    let selected_name = match filter {
        Some(wanted) => {
            if !filenames.contains(wanted) {
                let available = filenames.into_iter().collect::<Vec<_>>().join(", ");
                return Err(FsmError::InvalidInput(format!(
                    "no FSM1 chunks matching --filter '{wanted}' in '{}' (found: {available})",
                    dir.display()
                )));
            }
            wanted.to_string()
        }
        None => {
            if filenames.len() > 1 {
                let list = filenames.into_iter().collect::<Vec<_>>().join(", ");
                return Err(FsmError::AmbiguousDirectory(format!(
                    "directory '{}' contains FSM1 chunks for multiple source files: [{list}]. Re-run with --filter <filename>",
                    dir.display()
                )));
            }
            filenames.into_iter().next().unwrap()
        }
    };

    let filtered: Vec<ScannedChunk> = valid_chunks
        .into_iter()
        .filter(|c| c.parsed.header.original_filename == selected_name)
        .collect();

    let first = &filtered[0].parsed.header;
    let original_size = first.original_size;
    let total_chunks = first.total_chunks;
    let chunk_size = first.chunk_size;
    let mut original_sha256: Option<[u8; 32]> = if first.original_sha256.len() == 32 {
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&first.original_sha256);
        Some(arr)
    } else {
        None
    };

    let mut chunks_by_index: BTreeMap<u32, Vec<ScannedChunk>> = BTreeMap::new();

    for chunk in filtered {
        let h = &chunk.parsed.header;
        if h.original_size != original_size
            || h.total_chunks != total_chunks
            || h.chunk_size != chunk_size
        {
            return Err(FsmError::MetadataInconsistent(format!(
                "inconsistent FSM1 metadata for '{}' in '{}': expected (size={original_size}, total_chunks={total_chunks}, chunk_size={chunk_size}), found (size={}, total_chunks={}, chunk_size={})",
                selected_name,
                chunk.path.display(),
                h.original_size,
                h.total_chunks,
                h.chunk_size
            )));
        }

        if h.original_sha256.len() == 32 {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&h.original_sha256);
            match original_sha256 {
                Some(existing) if existing != arr => {
                    return Err(FsmError::MetadataInconsistent(format!(
                        "conflicting original_sha256 across FSM1 chunks for '{}'",
                        selected_name
                    )));
                }
                None => original_sha256 = Some(arr),
                _ => {}
            }
        }

        chunks_by_index.entry(h.index).or_default().push(chunk);
    }

    Ok(EmbeddedGroup {
        original_filename: selected_name,
        original_size,
        original_sha256,
        chunk_size,
        total_chunks,
        chunks_by_index,
        corrupt_headers,
    })
}

/// Outcome of verifying one or more candidate `FSM1` files claiming the same `index`.
#[derive(Debug, Clone)]
pub enum CandidateResolution {
    Valid {
        chunk: ScannedChunk,
        sha256_hex: String,
    },
    Invalid {
        reason: String,
    },
}

/// Verify all candidate files for a single embedded chunk `index`.
/// Prefers a verified valid copy over corrupt duplicates; returns `ConflictingDuplicate`
/// when multiple valid candidates disagree in payload hash or size.
pub fn resolve_embedded_candidates(
    index: u32,
    candidates: &[ScannedChunk],
    expected_offset: u64,
    expected_payload_size: u64,
) -> Result<CandidateResolution> {
    let mut valid_matches: Vec<(&ScannedChunk, [u8; 32])> = Vec::new();
    let mut failure_reasons: Vec<String> = Vec::new();

    for cand in candidates {
        let h = &cand.parsed.header;
        if h.offset != expected_offset {
            failure_reasons.push(format!(
                "{}: offset mismatch (expected {expected_offset}, header {})",
                cand.path.display(),
                h.offset
            ));
            continue;
        }
        if h.payload_size != expected_payload_size {
            failure_reasons.push(format!(
                "{}: header payload_size mismatch (expected {expected_payload_size}, header {})",
                cand.path.display(),
                h.payload_size
            ));
            continue;
        }

        let actual_payload_len = cand.file_size.checked_sub(cand.parsed.payload_offset);
        if actual_payload_len != Some(expected_payload_size) {
            failure_reasons.push(format!(
                "{}: physical payload length mismatch (expected {expected_payload_size}, actual {:?})",
                cand.path.display(),
                actual_payload_len
            ));
            continue;
        }

        let computed = crate::hash_file_range(
            &cand.path,
            cand.parsed.payload_offset,
            expected_payload_size,
            None,
        )?;
        if computed.as_slice() != h.payload_sha256.as_slice() {
            failure_reasons.push(format!(
                "{}: payload SHA-256 mismatch (expected {}, actual {})",
                cand.path.display(),
                hex::encode(&h.payload_sha256),
                hex::encode(computed)
            ));
            continue;
        }

        valid_matches.push((cand, computed));
    }

    if valid_matches.is_empty() {
        return Ok(CandidateResolution::Invalid {
            reason: failure_reasons.join("; "),
        });
    }

    let (first_cand, first_hash) = valid_matches[0];
    for (other_cand, other_hash) in &valid_matches[1..] {
        if *other_hash != first_hash {
            return Err(FsmError::ConflictingDuplicate {
                index,
                details: format!(
                    "multiple valid FSM1 chunks with differing hashes: '{}' ({}) vs '{}' ({}); please clean up duplicates",
                    first_cand.path.display(),
                    hex::encode(first_hash),
                    other_cand.path.display(),
                    hex::encode(other_hash)
                ),
            });
        }
    }

    Ok(CandidateResolution::Valid {
        chunk: first_cand.clone(),
        sha256_hex: hex::encode(first_hash),
    })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn sample_header(index: u32, total_chunks: u32) -> ChunkHeader {
        ChunkHeader {
            original_filename: "backup.tar.gz".into(),
            original_size: 10_000,
            original_sha256: vec![0xAA; 32],
            chunk_size: 1024,
            total_chunks,
            index,
            offset: u64::from(index - 1) * 1024,
            payload_size: 1024,
            payload_sha256: vec![0x00; 32],
        }
    }

    #[test]
    fn encode_decode_and_backpatch_length_invariance() {
        let placeholder = sample_header(1, 10);
        let (encoded, meta_len) = encode_frame_header(&placeholder).unwrap();

        let mut buf = Cursor::new(encoded);
        let parsed = read_frame_header(&mut buf).unwrap();
        assert_eq!(parsed.meta_len, meta_len);
        assert_eq!(
            parsed.payload_offset,
            FIXED_FRAME_OVERHEAD + u64::from(meta_len)
        );
        assert_eq!(parsed.header.payload_sha256, vec![0x00; 32]);

        let mut updated = placeholder;
        updated.payload_sha256 = vec![0x5A; 32];
        backpatch_frame_header(&mut buf, &updated, meta_len).unwrap();

        buf.set_position(0);
        let reparsed = read_frame_header(&mut buf).unwrap();
        assert_eq!(reparsed.header.payload_sha256, vec![0x5A; 32]);
    }

    #[test]
    fn crc_corruption_is_detected() {
        let header = sample_header(2, 10);
        let (mut encoded, _) = encode_frame_header(&header).unwrap();
        // Flip a bit inside MetaBody.
        encoded[10] ^= 0x01;

        let mut cursor = Cursor::new(encoded);
        let err = read_frame_header(&mut cursor).unwrap_err();
        assert!(matches!(err, FrameError::HeaderCorrupt { .. }));
    }

    #[test]
    fn embedded_capacity_strictly_obeys_physical_limit() {
        let original_size = 5_500_000u64;
        let limit = 1_048_576u64; // 1 MiB
        let (cap, total_chunks) =
            compute_embedded_payload_capacity("random.bin", original_size, true, limit).unwrap();

        assert!(cap < limit);
        for idx in 1..=total_chunks {
            let offset = u64::from(idx - 1) * cap;
            let payload_size = (original_size - offset).min(cap);
            let h = ChunkHeader {
                original_filename: "random.bin".into(),
                original_size,
                original_sha256: vec![0x11; 32],
                chunk_size: cap,
                total_chunks,
                index: idx,
                offset,
                payload_size,
                payload_sha256: vec![0x22; 32],
            };
            let (frame_hdr, _) = encode_frame_header(&h).unwrap();
            let physical = frame_hdr.len() as u64 + payload_size;
            assert!(
                physical <= limit,
                "chunk {idx} physical size {physical} exceeded {limit}"
            );
        }
    }

    #[test]
    fn embedded_capacity_rejects_tiny_chunk_size() {
        let err = compute_embedded_payload_capacity("a.bin", 1024, true, 32).unwrap_err();
        assert!(matches!(err, FsmError::InvalidInput(_)));
    }

    #[test]
    fn scan_embedded_dir_handles_renamed_corrupt_mixed_and_duplicate() {
        let dir = tempfile::tempdir().unwrap();

        // Write valid chunk 1 with arbitrary filename and valid chunk 2.
        for idx in [1u32, 2u32] {
            let mut h = sample_header(idx, 3);
            h.payload_sha256 = vec![idx as u8; 32];
            let (hdr, _) = encode_frame_header(&h).unwrap();
            let mut data = hdr;
            data.extend(vec![idx as u8; 1024]);
            fs::write(dir.path().join(format!("renamed_{idx}.dat")), data).unwrap();
        }

        // Write a duplicate for chunk 2.
        {
            let mut h = sample_header(2, 3);
            h.payload_sha256 = vec![2u8; 32];
            let (hdr, _) = encode_frame_header(&h).unwrap();
            let mut data = hdr;
            data.extend(vec![2u8; 1024]);
            fs::write(dir.path().join("dup_2.fsm"), data).unwrap();
        }

        // Write a corrupt-header FSM1 file.
        {
            let h = sample_header(3, 3);
            let (mut hdr, _) = encode_frame_header(&h).unwrap();
            hdr[12] ^= 0xFF;
            fs::write(dir.path().join("broken_3.fsm"), hdr).unwrap();
        }

        // Non-FSM1 file should be ignored.
        fs::write(dir.path().join("notes.txt"), b"hello world").unwrap();

        let group = scan_embedded_dir(dir.path(), None).unwrap();
        assert_eq!(group.original_filename, "backup.tar.gz");
        assert_eq!(group.total_chunks, 3);
        assert_eq!(group.chunks_by_index.get(&1).unwrap().len(), 1);
        assert_eq!(group.chunks_by_index.get(&2).unwrap().len(), 2);
        assert!(!group.chunks_by_index.contains_key(&3));
        assert_eq!(group.corrupt_headers.len(), 1);

        // Add a second unrelated file's FSM1 chunk -> ambiguous without --filter.
        let mut other = sample_header(1, 1);
        other.original_filename = "other.bin".into();
        other.original_size = 100;
        other.payload_size = 100;
        other.payload_sha256 = vec![9u8; 32];
        let (hdr, _) = encode_frame_header(&other).unwrap();
        fs::write(dir.path().join("other.fsm"), hdr).unwrap();

        let err = scan_embedded_dir(dir.path(), None).unwrap_err();
        assert!(matches!(err, FsmError::AmbiguousDirectory(_)));

        let filtered = scan_embedded_dir(dir.path(), Some("other.bin")).unwrap();
        assert_eq!(filtered.original_filename, "other.bin");
        assert_eq!(filtered.total_chunks, 1);
    }
}
