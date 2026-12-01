# Dual-Mode Parallel `fsm-cli split` Engine

**Ticket ID:** T0002
**Source:** [0001-toolbox-fsm-cli.md](../../spec/0001-toolbox-fsm-cli.md) (REQ-P01, REQ-P04, FR-S01..FR-S06, NFR-01..NFR-04, EDGE-01..EDGE-02)
**Status:** Todo

## Goal

Implement `fsm-cli split` supporting both `raw` (with atomic `meta.json`) and `embedded` (self-describing `FSM1` frames with hard physical size cap and single-pass header backpatch) modes, concurrent workers, idempotent skipping, `--force`, and selective `--chunks` re-splitting with metadata inheritance.

## Affected Surfaces

- `crates/fsm-cli/src/split.rs`
- `crates/fsm-cli/src/lib.rs` (export `split` API)
- `crates/fsm-cli/src/main.rs` (wire `split` subcommand)

## Approach

- Implement streaming chunking using fixed 8 MiB heap buffers (`NFR-01`), `u64` offsets/sizes (`EDGE-02`), and worker pool (`-w/--workers`, default `min(4, logical CPUs)`) where each worker opens an independent read handle to the source file and writes via same-directory `NamedTempFile::persist`.
- Handle 0-byte input files by emitting 1 chunk with `payload_size = 0` (`EDGE-01`).
- In `raw` mode: stream/compute `original_sha256`, write `<original_filename>.part{:04}` (auto-widening beyond 9999 chunks), coordinate `Meta` updates under `Arc<Mutex<Meta>>`, and persist `<original_filename>.meta.json` atomically.
- In `embedded` mode: compute uniform payload capacity by subtracting worst-case `FSM1` header length from `-s/--chunk-size` (rejecting sizes smaller than header overhead), optionally compute `original_sha256` when `--with-file-hash` is set, write `.part{:04}.fsm` via single-pass placeholder header + payload stream + seek-to-9 backpatch + atomic persist.
- Implement idempotent skipping (`FR-S03`): `raw` verifies existing chunk size and SHA-256 against `meta.json`; `embedded` verifies existing `.fsm` `MetaCRC32`, `payload_size`, and `payload_sha256`.
- Implement `--force` and `--chunks <SPEC>` (`FR-S04`): when `--chunks` is provided without explicit `-s` (or `--with-file-hash`), inherit `chunk_size` (and hash settings) from existing `meta.json` (`raw`) or valid `.fsm` headers in the output directory (`embedded`), preserving untouched chunk records in `meta.json`.
- Attach TTY-aware `indicatif` progress bar (`NFR-04`) that stays silent when non-interactive.

## Dependencies and Coordination

- **Blocked by:** `T0001` (requires workspace, `frame.rs`, `meta.rs`, `cli.rs`).
- **Blocks:** `T0005`, `T0006`, `T0007`.
- **Coordination risks:** Shared dispatch edits in `lib.rs` and `main.rs` with `T0003` and `T0004`; restrict edits outside `split.rs` to the `split` export and match arm.

## Acceptance

- [ ] `fsm-cli split` defaults to `--format raw`, `-s 500M`, `-o .`, and `-w min(4, logical CPUs)` and produces valid `<name>.meta.json` + bare chunks with accurate `original_sha256` and per-chunk SHA-256.
- [ ] `fsm-cli split --format embedded -s 1M` on a 5.5 MiB file produces `.fsm` chunks whose physical file sizes are every one `<= 1,048,576` bytes, each with valid `FSM1` magic, `MetaCRC32`, and backpatched `payload_sha256` (and `original_sha256` when `--with-file-hash` is set).
- [ ] Re-running `split` without `--force` skips already-valid chunks in both `raw` and `embedded` modes; `--force` rewrites all chunks.
- [ ] Running `split --chunks <SPEC>` re-splits only the requested 1-based indices, inherits `chunk_size` and hash settings from existing `meta.json` / `.fsm` headers when not explicitly passed, and preserves untouched entries in `meta.json`.
- [ ] Splitting a 0-byte file produces 1 valid zero-length chunk in both modes without error; specifying `-s` too small for `embedded` header overhead fails with a clear error.
- [ ] Unit/module tests for `split` pass under `cargo test -p fsm-cli`.

## Out of Scope

- `verify` and `merge` implementations (`T0003`, `T0004`).
- Full cross-command E2E suite (`T0005`).
