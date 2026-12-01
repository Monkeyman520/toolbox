# `fsm-cli` Protocol & Metadata Specification

This document specifies the on-disk formats produced and consumed by `fsm-cli`.

## 1. `raw` Mode Metadata (`<original_filename>.meta.json`)

In `raw` mode, chunks contain pure source bytes named `<original_filename>.part0001` (zero-padded to at least 4 digits, auto-widening when `total_chunks > 9999`). Metadata is written atomically via same-directory temporary file replacement:

```json
{
  "original_filename": "backup.tar.gz",
  "original_size": 10737418240,
  "original_sha256": "e3b0c44298fc1c149afbf4c8996fb924...",
  "chunk_size": 524288000,
  "total_chunks": 21,
  "chunks": [
    {
      "index": 1,
      "filename": "backup.tar.gz.part0001",
      "offset": 0,
      "size": 524288000,
      "sha256": "a1b2c3d4..."
    }
  ]
}
```

- All byte sizes and offsets are 64-bit unsigned integers (`u64`).
- `index` is 1-based (`1..=total_chunks`).
- A 0-byte source file produces `total_chunks = 1` with one chunk entry of `size = 0`.

## 2. `embedded` Mode Binary Frame (`FSM1`)

In `embedded` mode, each chunk (default name `<original_filename>.part0001.fsm`) is self-describing and begins with an `FSM1` frame header:

| Offset | Field | Size | Encoding / Meaning |
| --- | --- | --- | --- |
| `0` | `Magic` | 4 bytes | ASCII `FSM1` (`0x46 0x53 0x4D 0x31`) |
| `4` | `Flags` | 1 byte | Reserved bitmask, currently `0x00` |
| `5` | `MetaLen` | 4 bytes | `u32` little-endian byte length of `MetaBody` |
| `9` | `MetaBody` | `MetaLen` bytes | Protobuf3-encoded `toolbox.fsm.ChunkHeader` |
| `9 + MetaLen` | `MetaCRC32` | 4 bytes | `u32` little-endian IEEE CRC32 computed over `MetaBody` |
| `13 + MetaLen` | `Payload` | `payload_size` bytes | Raw chunk payload from the source file |

### Protobuf Schema (`crates/fsm-cli/proto/chunk_meta.proto`)

```protobuf
syntax = "proto3";
package toolbox.fsm;

message ChunkHeader {
  string original_filename = 1;
  uint64 original_size     = 2;
  bytes  original_sha256   = 3; // 32 bytes when --with-file-hash is enabled; empty otherwise
  uint64 chunk_size        = 4; // uniform payload stride across all chunks
  uint32 total_chunks      = 5;
  uint32 index             = 6; // 1-based
  uint64 offset            = 7;
  uint64 payload_size      = 8;
  bytes  payload_sha256    = 9; // fixed 32 bytes
}
```

### Single-Pass Streaming & Placeholder Backpatch

To avoid reading the source file twice per chunk:

1. Construct `ChunkHeader` with `payload_sha256 = [0u8; 32]` (non-empty 32-byte slice, fixed wire length of 34 bytes in Protobuf3).
2. Write `[Magic][Flags][MetaLen][placeholder MetaBody][placeholder MetaCRC32]`.
3. Stream `payload_size` bytes from source `offset` to the temporary chunk file using an `8 MiB` heap buffer while feeding SHA-256.
4. Set `header.payload_sha256` to the computed 32-byte digest, re-encode `MetaBody`, assert its byte length equals `MetaLen`, recompute `MetaCRC32`, seek to offset `9`, overwrite `MetaBody` + `MetaCRC32`, flush, and atomically persist to the final path.

### Hard Physical Size Cap

When `-s/--chunk-size` is specified in `embedded` mode, `fsm-cli` computes the worst-case Protobuf header length (using maximum varint values for `index`, `offset`, `payload_size`, plus 32-byte `payload_sha256` and optional 32-byte `original_sha256`) and subtracts `13 + worst_header_len` via fixed-point iteration. Every resulting `.fsm` file therefore shares a uniform `chunk_size` payload stride while strictly guaranteeing `physical_size <= requested_limit`.

### Header Corruption, Mixed Directories & Duplicate Indices

- **Corrupt header (`MetaCRC32` mismatch):** The file is flagged as `HEADER_CORRUPT` (warning) because its `index` cannot be trusted; missing-index detection handles the gap in `1..=total_chunks`.
- **Mixed source files in one directory:** Operations fail with an ambiguity error listing conflicting `original_filename` values unless `--filter <filename>` is supplied.
- **Duplicate `index` files:** A valid copy supersedes corrupt duplicates. If multiple valid copies exist with differing `payload_sha256`, the operation fails and instructs the user to clean up duplicates.

## 3. Resumable Merge State (`<output>.merging.state.json`)

Created during `fsm-cli merge --resume` alongside `<output>.merging.tmp`, updated atomically after each chunk is flushed, and automatically removed once the merge finishes:

```json
{
  "original_size": 10737418240,
  "chunk_size": 524288000,
  "total_chunks": 21,
  "completed": {
    "1": { "status": "OK", "sha256": "a1b2c3d4..." },
    "10": { "status": "PLACEHOLDER", "sha256": null }
  }
}
```

- Chunks marked `OK` whose recorded SHA-256 matches current metadata are skipped on resume.
- Chunks marked `PLACEHOLDER` are re-verified on resume and overwritten in place if repaired.
