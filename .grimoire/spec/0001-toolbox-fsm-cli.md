# `toolbox` Workspace Initialization & `fsm-cli` Large File Split/Merge CLI

**Spec ID:** 0001
**Status:** Draft
**Date:** 2026-11-30
**Sources:** User-supplied `fsm-cli` v1.2 requirements and design document + refined decisions (A1–A4) in this conversation.

## Requirements

### 1. Workspace & Distribution Structure
- **REQ-W01 (Cargo Workspace Layout):** Initialize `toolbox` as a Rust Cargo Workspace with root `Cargo.toml` managing `[workspace.dependencies]` and release profiles, containing member crate `crates/fsm-cli` producing binary `fsm-cli` (`fsm-cli.exe` on Windows).
- **REQ-W02 (Library/CLI Separation):** Separate core logic (`crates/fsm-cli/src/lib.rs` and domain modules `cli.rs`, `meta.rs`, `frame.rs`, `split.rs`, `verify.rs`, `merge.rs`, `platform.rs`) from binary entry (`src/main.rs`) so core operations can be invoked directly by tests or future `toolbox` crates.
- **REQ-W03 (Self-Contained Protobuf Build):** Retain `crates/fsm-cli/proto/chunk_meta.proto` and `crates/fsm-cli/build.rs` using `prost-build` paired with `protoc-bin-vendored` so builds succeed without a pre-installed system `protoc`.
- **REQ-W04 (Single Static Binary & Platform Matrix):** Target zero runtime dependencies across Linux (`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`), Windows (`x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`), and macOS (`x86_64-apple-darwin`, `aarch64-apple-darwin`).

### 2. Protocol & Metadata Contracts
- **REQ-P01 (`raw` Metadata File):** `<original_filename>.meta.json` is the single source of truth in `raw` mode, written atomically, containing `original_filename`, `original_size` (`u64`), `original_sha256` (hex string), `chunk_size` (`u64`), `total_chunks` (`u32`), and `chunks[]` (`index` 1-based, `filename`, `offset`, `size`, `sha256`).
- **REQ-P02 (`embedded` Binary Frame):** Each `embedded` chunk (default suffix `.part0001.fsm`) starts with:
  1. `Magic` (4 bytes): `b"FSM1"`
  2. `Flags` (1 byte): `0x00` (reserved)
  3. `MetaLen` (4 bytes, `u32` little-endian): byte length of `MetaBody`
  4. `MetaBody` (`MetaLen` bytes): Protobuf-encoded `toolbox.fsm.ChunkHeader`
  5. `MetaCRC32` (4 bytes, `u32` little-endian): CRC32 of `MetaBody`
  6. `Payload` (`payload_size` bytes): raw slice of source file
- **REQ-P03 (Protobuf Schema):** `proto/chunk_meta.proto` (`syntax = "proto3"; package toolbox.fsm;`) defines `ChunkHeader` with fields `original_filename` (1), `original_size` (2), `original_sha256` (3, 32-byte `bytes` or empty), `chunk_size` (4), `total_chunks` (5), `index` (6, 1-based), `offset` (7), `payload_size` (8), `payload_sha256` (9, 32-byte `bytes`).
- **REQ-P04 (Single-Pass Streaming Header Backpatch):** `embedded` splitting reads the source once per chunk by serializing `ChunkHeader` with `[0u8; 32]` placeholder for `payload_sha256`, streaming `payload_size` bytes while updating SHA-256, re-serializing with the computed 32-byte hash (asserting identical `MetaLen`), seeking to offset `9` to overwrite `MetaBody` + `MetaCRC32`, and atomically persisting the chunk file.
- **REQ-P05 (Merge Checkpoint State):** `<output_filename>.merging.state.json` records `original_size`, `chunk_size`, `total_chunks`, and `completed` map (`"<index>" -> { "status": "OK" | "PLACEHOLDER", "sha256": string | null }`). Applies to both `raw` and `embedded` full merges; deleted automatically on completion and retained on interruption.

### 3. `fsm-cli split`
- **FR-S01 (Dual Format):** `--format <raw|embedded>` (default `raw`). `raw` emits bare chunks + `<original_filename>.meta.json`; `embedded` emits self-describing `.fsm` chunks without requiring external `meta.json`.
- **FR-S02 (Chunk Size & Hard Cap):** `-s/--chunk-size` (default `500M`, supporting `B`/`K`/`M`/`G`/`T` and decimals). In `embedded` mode, per-chunk payload capacity automatically subtracts frame header overhead so every physical `.fsm` file is strictly `<=` the requested size limit; reject sizes too small to hold header overhead + payload.
- **FR-S03 (Idempotent Split):** Skip already-valid target chunks: `raw` verifies against existing `meta.json`; `embedded` verifies target chunk's `MetaCRC32`, `payload_size`, and `payload_sha256` directly from the chunk file.
- **FR-S04 (Force & Selective Re-Split):** `--force` re-splits all chunks; `--chunks <SPEC>` (`10`, `2,5,10-12`) re-splits only specified 1-based indices. When `--chunks` is used without explicitly overriding `-s` (or `--with-file-hash`), inherit `chunk_size` (and hash configuration) from existing `meta.json` (`raw`) or existing valid `.fsm` headers in the output directory (`embedded`), preserving untouched entries in `meta.json`.
- **FR-S05 (Parallel Workers):** `-w/--workers` (default `min(4, logical CPUs)`). Workers open independent source handles, read by `offset`, and persist chunks atomically.
- **FR-S06 (Whole-File Hash):** `raw` always computes and stores `original_sha256` in `meta.json`; `embedded` computes and embeds `original_sha256` in every chunk header when `--with-file-hash` is specified.

### 4. `fsm-cli verify`
- **FR-V01 (Auto-Detection):** `<target>` ending in / referencing a `.json` file triggers `raw` verification; a directory path triggers `embedded` verification scanning all files beginning with `FSM1`. Support `--filter <filename>` when an `embedded` directory contains chunks from multiple source files.
- **FR-V02 (Integrity Checks):** `raw` checks existence, size, and SHA-256. `embedded` checks `MetaCRC32` (reporting `HEADER_CORRUPT` on failure), aggregates valid chunks by `original_filename` + `original_size`, detects missing indices in `1..=total_chunks` (`MISSING`), and verifies `payload_size` and `payload_sha256`.
- **FR-V03 (Parallel Verification & Repair Guidance):** Support `-w/--workers`. On any failure, output anomalies ordered by ascending chunk index, print a runnable repair command (`fsm-cli split <source> -o <dir> --chunks ...`, including format/options needed to reproduce matching chunks), and exit with code `1`. Exit `0` when all chunks pass.

### 5. `fsm-cli merge`
- **FR-M01 (Dual-Mode & Rename-Resilient Discovery):** `fsm-cli merge <target>` accepts `meta.json` (`raw`) or a chunk directory (`embedded`, with optional `--filter <filename>`). In `embedded` mode, scan valid `FSM1` headers, verify global metadata consistency (`original_size`, `total_chunks`), and sort by `index` regardless of filenames.
- **FR-M02 (Full Merge & Zero Placeholder):** Stream valid chunk payloads (skipping `13 + MetaLen` bytes in `embedded` mode) into `<output>.merging.tmp`, then atomically replace target output. Missing or corrupt chunks default to writing equal-length `0x00` bytes.
- **FR-M03 (Strict Mode):** `--strict` aborts immediately on any missing chunk, header corruption, or hash mismatch with non-zero exit. Without `--resume`, delete `.merging.tmp` on failure; with `--resume`, preserve `.merging.tmp` and `.merging.state.json`.
- **FR-M04 (Cross-Platform Sparse Placeholder):** `--sparse` seeks past bad/missing regions (`offset + size`) instead of writing physical zero bytes and calls `set_len(original_size)` at completion. On Windows NTFS, invoke `DeviceIoControl(..., FSCTL_SET_SPARSE, ...)` when creating the temporary output file.
- **FR-M05 (Resumable Merge):** `--resume` flushes after each chunk and atomically updates `<output>.merging.state.json`. On resume, skip chunks marked `OK` whose recorded hash matches; re-verify chunks marked `PLACEHOLDER` and overwrite in place if repaired. Auto-delete state file upon completion.
- **FR-M06 (In-Place Partial Patching):** `--patch <CHUNKS>` (accepting chunk range syntax such as `10` or `2,5,10-12`; mutually exclusive with `--resume`) verifies target output size matches metadata and overwrites only the specified chunks at their exact `offset` in place for both `raw` and `embedded` modes. Under `--patch --strict`, pre-validate all target chunks before opening the output file for writing; under non-strict `--patch`, overwrite bad chunks with physical `0x00` bytes (never sparse-skipping).
- **FR-M07 (Whole-File Output Verification):** `--verify-output` streams the final merged/patched output to compute SHA-256 and compares against `original_sha256`. On mismatch **or when `original_sha256` is absent** (e.g., `embedded` chunks created without `--with-file-hash`), fail with an explicit error and exit code `1`.

### 6. Non-Functional Constraints & Edge Cases
- **NFR-01 (Bounded Memory):** Use fixed 8 MiB heap buffers for all I/O, hashing, and zero-fill loops; steady-state RSS remains bounded within `workers * 8 MiB + 10 MiB` regardless of file size.
- **NFR-02 (Atomic File Replacement):** All chunk writes, `meta.json` updates, `.merging.state.json` updates, and final merge outputs use same-directory temporary files persisted via `tempfile::NamedTempFile::persist`.
- **NFR-03 (Concurrency Safety):** Protect shared `raw` `meta.json` state with `Arc<Mutex<Meta>>`; `embedded` chunk writes require no shared metadata lock.
- **NFR-04 (TTY-Aware Progress):** `indicatif` progress bars display throughput/ETA on interactive TTYs and degrade silently when stdout/stderr is piped or redirected.
- **EDGE-01 (Empty File):** A 0-byte input splits into 1 chunk with `payload_size = 0` and merges back into a 0-byte file without division-by-zero or integer underflow.
- **EDGE-02 (64-Bit Offsets):** All file sizes and byte offsets use `u64`.
- **EDGE-03 (Mixed `embedded` Directory):** If multiple distinct `original_filename` groups exist in one directory and `--filter` is not given, fail with an error listing conflicting filenames and instructing `--filter <filename>`.
- **EDGE-04 (Duplicate `embedded` Indices):** When multiple files share the same `index`, prefer a verified valid chunk; if multiple valid chunks exist with differing content/hashes, fail and instruct cleanup.
- **EDGE-05 (Corrupt `embedded` Header):** On `MetaCRC32` failure, treat the file as untrusted (cannot trust its `index`), emit a warning, and let missing-index detection handle placeholder/error behavior.

### 7. Documentation, Scripts & CI Deliverables
- **REQ-D01 (Documentation):** Provide workspace root `README.md`, crate-level `crates/fsm-cli/README.md`, and detailed protocol/CLI usage documentation under `docs/`.
- **REQ-D02 (Build & Packaging Scripts):** Provide `scripts/build.sh` and `scripts/build.ps1` to build and package release binaries for the cross-compile target matrix.
- **REQ-D03 (Smoke Test Scripts):** Provide `scripts/smoke-test.sh` and `scripts/smoke-test.ps1` executing end-to-end CLI verification flows (raw/embedded split, verify, sparse merge, patch, resume).
- **REQ-D04 (GitHub Actions CI & Release):** Provide `.github/workflows/` CI workflow (format, clippy, build, `cargo test -p fsm-cli` across Linux/Windows/macOS) and multi-platform Release build/upload workflow covering the target matrix.

## Solution

Organize `toolbox` as a Cargo Workspace whose root `Cargo.toml` centralizes shared dependency versions (`clap`, `serde`, `serde_json`, `prost`, `prost-build`, `protoc-bin-vendored`, `crc32fast`, `sha2`, `hex`, `rayon`, `indicatif`, `anyhow`, `thiserror`, `tempfile`, `windows-sys`) and optimized release settings.

Inside `crates/fsm-cli`:
- `build.rs` sets `PROTOC` from `protoc_bin_vendored::protoc_bin_path()` and invokes `prost_build::compile_protos(&["proto/chunk_meta.proto"], &["proto/"])`.
- `cli.rs` defines the `clap` derive interface (`split`, `verify`, `merge`), human-size parser, and chunk range parser (`10`, `2,5,10-12`), enforcing mutual exclusions (such as `--patch` vs `--resume`).
- `frame.rs` owns `FSM1` frame reading/writing, CRC32 validation, worst-case header overhead computation for hard size capping, and single-pass placeholder backpatching.
- `meta.rs` owns `raw` `Meta` (`meta.json`), `MergeState` (`.merging.state.json`), and atomic JSON persistence helpers.
- `platform.rs` encapsulates OS-specific behavior, notably Windows `FSCTL_SET_SPARSE` via `windows-sys` and no-op POSIX sparse support.
- `split.rs`, `verify.rs`, and `merge.rs` implement streaming 8 MiB buffered I/O, worker-pool execution, TTY-aware progress reporting, and the full fault-tolerant / resumable / patchable lifecycle, exported through `lib.rs` and wired into `main.rs` with clear exit codes (`0` success, `1` verification/business failure).

### Seams

| Seam | Connects | Expects | Provides |
| --- | --- | --- | --- |
| Protobuf schema compilation | `build.rs` → `frame.rs` | `proto/chunk_meta.proto`, vendored `protoc` | Generated `toolbox::fsm::ChunkHeader` Rust message type |
| CLI to core library | `main.rs` / `cli.rs` → `lib.rs` (`split`, `verify`, `merge`) | Validated command options, parsed chunk sizes & index ranges | Structured execution outcome / typed errors mapped to exit codes (`0` / `1`) |
| `FSM1` binary frame contract | `split.rs` → `frame.rs` → `verify.rs` / `merge.rs` | `ChunkHeader` fields, 32-byte SHA-256 placeholder or digest, stream reader/writer | Exact `FSM1` frame layout, CRC32 integrity check, worst-case header size bound, payload offset (`13 + MetaLen`) |
| `raw` & checkpoint JSON contract | `split.rs` / `merge.rs` → `meta.rs` → `verify.rs` / `merge.rs` | `Meta` / `MergeState` structs and target paths | Atomic JSON persistence (`NamedTempFile::persist`) and schema validation |
| Platform sparse file contract | `merge.rs` → `platform.rs` | Open writable `File` handle | NTFS `FSCTL_SET_SPARSE` enablement on Windows; POSIX-compatible no-op on Linux/macOS |
| Cross-platform build & CI | `scripts/` & `.github/workflows/` → Cargo Workspace | Target triples and release profile in root `Cargo.toml` | Reproducible binaries (`fsm-cli` / `fsm-cli.exe`) and automated test/smoke validation |

## End-to-End Tests

### 1. Dual-Mode Split and Strict Verified Merge
- **Given:** A non-chunk-multiple random binary file.
- **When:** Running `fsm-cli split --format raw` followed by `fsm-cli merge --strict --verify-output`, and repeating with `fsm-cli split --format embedded --with-file-hash` followed by `fsm-cli merge --strict --verify-output`.
- **Then:** Both runs exit `0`, merged files are byte-for-byte identical to the source, and whole-file SHA-256 verification passes.

### 2. Self-Describing Rename-Resilient Verify and Merge
- **Given:** An `embedded` chunk directory with no `meta.json` whose `.fsm` files have all been randomly renamed.
- **When:** Running `fsm-cli verify <dir>` and `fsm-cli merge <dir> --strict -o <out>`.
- **Then:** Both commands scan `FSM1` headers, reconstruct the 1..N sequence, exit `0`, and produce an output byte-identical to the source.

### 3. Hard Physical Size Cap in `embedded` Mode
- **Given:** A 5.5 MiB input file.
- **When:** Running `fsm-cli split <src> --format embedded -s 1M -o <dir>`.
- **Then:** Every generated `.fsm` file has physical size `<= 1,048,576` bytes, and merging restores the exact 5.5 MiB source.

### 4. Corrupt Chunk Detection, Sparse Placeholder Merge, Selective Re-Split, and In-Place Patch
- **Given:** Split chunks (tested for both `raw` and `embedded`, with chunk 10 payload or embedded header tampered).
- **When:** Running `fsm-cli verify` → `fsm-cli merge --sparse` → `fsm-cli split --chunks 10` → `fsm-cli merge --patch 10 --strict --verify-output`.
- **Then:** `verify` reports chunk 10 anomaly with repair guidance and exits `1`; `--sparse` merge produces expected logical size with chunk 10 reading all zeros; `--chunks 10` restores only chunk 10 inheriting chunk size/hash settings; `--patch 10 --strict --verify-output` repairs the output in place, verifies whole-file SHA-256, and exits `0`.

### 5. Resumable Merge After Mid-Stream Failure
- **Given:** Split chunks where chunk 5 is corrupted.
- **When:** Running `fsm-cli merge --resume --strict` (fails at chunk 5), fixing chunk 5, and re-running `fsm-cli merge --resume --strict --verify-output`.
- **Then:** First run stops at chunk 5 leaving `.merging.tmp` and `.merging.state.json` with chunks 1..4 marked `OK`; second run skips chunks 1..4, completes remaining chunks, removes `.merging.state.json`, and exits `0` with matching SHA-256.

### 6. Missing Whole-File Hash Under `--verify-output`
- **Given:** `embedded` chunks generated without `--with-file-hash` (so `original_sha256` is empty).
- **When:** Running `fsm-cli merge <dir> --verify-output`.
- **Then:** Command fails with a clear error stating `original_sha256` is absent and exits `1`.

## Decisions

- **Choice:** Use `prost-build` with `protoc-bin-vendored` in `crates/fsm-cli/build.rs`.
- **Reason/source:** Confirmed by user (A2); preserves `proto/chunk_meta.proto` + `build.rs` from v1.2 design while avoiding a system `protoc` prerequisite (verified absent on host).

- **Choice:** Deliver full documentation (`README.md` at root and crate + `docs/`), build/packaging scripts (`scripts/build.sh`, `scripts/build.ps1`), smoke test scripts (`scripts/smoke-test.sh`, `scripts/smoke-test.ps1`), and GitHub Actions CI/Release workflows (`.github/workflows/`).
- **Reason/source:** Confirmed by user (A3).

- **Choice:** Lock CLI contracts: `--patch <CHUNKS>` uses range syntax (`10`, `2,5,10-12`); `--chunks` inherits `chunk_size` and hash settings from existing `meta.json` / `.fsm` headers; `--verify-output` exits `1` when `original_sha256` is missing.
- **Reason/source:** Confirmed by user (A4).

### Explicit Assumptions (Unconfirmed Reversible Defaults)
- **Rust Edition:** `2024` (supported by installed `rustc 1.96.1`; reversible to `2021` if lower MSRV is required).
- **Default Output Paths:** `split -o` defaults to current working directory `.`; `merge -o` defaults to `./<original_filename>`.
- **Worst-Case Embedded Header Bound:** Compute uniform payload capacity by subtracting worst-case Protobuf varint header length (max `index`, max `offset`, max `payload_size`, 32-byte `payload_sha256`, plus 32-byte `original_sha256` when `--with-file-hash` is enabled) so all chunks share one stride while strictly obeying physical size `<= -s`.
- **Chunk Filename Padding:** Zero-padded to at least 4 digits (`part{:04}`), expanding automatically when `total_chunks > 9999`.

## Test Plan

- **Unit tests** inside `crates/fsm-cli/src/`:
  - Human-readable byte size parser (`B/K/M/G/T`, decimals, invalid inputs) and chunk range parser (`10`, `2,5,10-12`, out-of-range/duplicates).
  - `FSM1` frame encode/decode, `MetaCRC32` corruption detection, worst-case header size calculation, and placeholder backpatch length invariance.
  - `meta.json` and `.merging.state.json` serialization round-trips.
- **Integration tests** in `crates/fsm-cli/tests/integration.rs`:
  - All 6 End-to-End Test scenarios above.
  - Edge cases: 0-byte empty file (both modes), idempotent skip vs `--force`, mixed `embedded` directory error + `--filter`, duplicate `embedded` indices (valid preferred; conflicting valid errors), `--patch --strict` pre-validation preventing partial writes on bad chunk, non-strict `--patch` zeroing existing bytes instead of sparse-skipping, `--patch` + `--resume` mutual exclusion.
- **Smoke tests:** Run `scripts/smoke-test.ps1` (Windows) / `scripts/smoke-test.sh` (Unix) against compiled `fsm-cli` binary.
- **Static checks:** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test -p fsm-cli`.

## Out of Scope

- Compression or encryption inside `FSM1` payloads (reserved for future `Flags` bitmask evolution).
- Network transport, cloud storage SDK upload/download, or GUI/TUI beyond `indicatif` CLI progress bars.
- Other future `toolbox` workspace crates beyond `fsm-cli`.

## Future Evolution

- `FSM1` `Flags` byte (`offset 4`) is reserved (`0x00` today) to introduce optional payload compression or alternate hash algorithms in a backward-detectable way without breaking the outer frame parser.
- Additional CLI utilities can be added under `crates/` sharing root `[workspace.dependencies]`.
