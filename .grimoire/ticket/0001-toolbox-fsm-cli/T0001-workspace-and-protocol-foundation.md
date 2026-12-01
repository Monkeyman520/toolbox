# Cargo Workspace, Protocol Codecs, CLI Schema & Platform Primitives

**Ticket ID:** T0001
**Source:** [0001-toolbox-fsm-cli.md](../../spec/0001-toolbox-fsm-cli.md) (REQ-W01..W04, REQ-P01..P05, NFR-01..NFR-02, EDGE-02..EDGE-05)
**Status:** Todo

## Goal

Establish the `toolbox` Rust Cargo Workspace and the shared `fsm-cli` foundation—Protobuf schema compilation via `protoc-bin-vendored`, `FSM1` frame/directory discovery codec, `raw`/`merging.state` atomic JSON persistence, CLI argument & range/size parsers, and cross-platform sparse file support—so `split`, `verify`, and `merge` can be built independently against one verified contract.

## Affected Surfaces

- `Cargo.toml` (workspace root, `[workspace.dependencies]`, release profile)
- `crates/fsm-cli/Cargo.toml`
- `crates/fsm-cli/build.rs`
- `crates/fsm-cli/proto/chunk_meta.proto`
- `crates/fsm-cli/src/frame.rs`
- `crates/fsm-cli/src/meta.rs`
- `crates/fsm-cli/src/platform.rs`
- `crates/fsm-cli/src/cli.rs`
- `crates/fsm-cli/src/lib.rs` (error types, shared 8 MiB buffer constant, module exports, command entry stubs)
- `crates/fsm-cli/src/main.rs` (CLI entrypoint and exit-code mapping)

## Approach

- Configure root `Cargo.toml` (Rust Edition 2024 per spec assumption) with `[workspace.dependencies]` covering `clap`, `serde`, `serde_json`, `prost`, `prost-build`, `protoc-bin-vendored`, `crc32fast`, `sha2`, `hex`, `rayon`, `indicatif`, `anyhow`, `thiserror`, `tempfile`, and Windows-gated `windows-sys`.
- In `build.rs`, set `PROTOC` via `protoc_bin_vendored::protoc_bin_path()` before calling `prost_build::compile_protos(&["proto/chunk_meta.proto"], &["proto/"])` for `toolbox.fsm.ChunkHeader`.
- In `frame.rs`, implement `FSM1` frame serialization/parsing (`Magic`, `Flags`, `MetaLen`, `MetaBody`, `MetaCRC32`, payload offset `13 + MetaLen`), single-pass placeholder backpatch support (`[0u8; 32]` length-invariance assertion), worst-case header size calculation for uniform payload sizing under hard caps, and reusable `FSM1` directory scanning/grouping (handling `--filter`, mixed-file conflicts, corrupt headers, and duplicate indices).
- In `meta.rs`, implement `Meta` (`meta.json`), `ChunkEntry`, `MergeState` (`.merging.state.json`), and atomic JSON persistence using same-directory `tempfile::NamedTempFile::persist`.
- In `platform.rs`, implement `enable_sparse(file: &File)` calling `DeviceIoControl(..., FSCTL_SET_SPARSE, ...)` on `#[cfg(windows)]` and returning `Ok(())` on non-Windows targets.
- In `cli.rs`, define `split`, `verify`, and `merge` commands, `--format`, `--filter`, `--patch <CHUNKS>` / `--resume` mutual exclusion, human-size parser (`B/K/M/G/T` + decimals), and 1-based chunk spec parser (`10`, `2,5,10-12`).

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** `T0002`, `T0003`, `T0004` (all consume workspace setup, codecs, metadata structs, platform helper, and CLI types).
- **Coordination risks:** None (first wave). Keep `lib.rs` and `main.rs` dispatch stubs clean so Wave 2 tickets edit disjoint modules with minimal merge friction.

## Acceptance

- [ ] `cargo build -p fsm-cli` succeeds cleanly on a host without system `protoc` installed.
- [ ] `proto/chunk_meta.proto` matches all 9 `toolbox.fsm.ChunkHeader` fields and types specified in `REQ-P03`.
- [ ] Unit tests in `frame.rs` verify `FSM1` encode/decode round-trip, `MetaCRC32` corruption rejection, placeholder backpatch byte-length invariance, worst-case header overhead computation, and directory scanning for valid, renamed, corrupt-header, mixed-file, and duplicate-index cases.
- [ ] Unit tests in `meta.rs` verify `Meta` and `MergeState` JSON schemas and atomic persistence.
- [ ] Unit tests in `cli.rs` verify size parsing (`B/K/M/G/T`, decimals, invalid values), chunk range parsing (`10`, `2,5,10-12`, invalid ranges), and `--patch` vs `--resume` conflict rejection.
- [ ] `platform::enable_sparse` compiles and passes a unit test on the host OS (verifying NTFS sparse enablement on Windows).
- [ ] `cargo test -p fsm-cli --lib` passes with zero warnings under `cargo clippy --workspace --all-targets -- -D warnings`.

## Out of Scope

- Full `split`, `verify`, and `merge` operational workflows (covered by `T0002`–`T0004`).
- Documentation, scripts, and CI workflows (`T0006`–`T0007`).
