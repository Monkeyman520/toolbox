# Fault-Tolerant `fsm-cli merge` with Sparse Placeholders, Resume & In-Place Patch

**Ticket ID:** T0004
**Source:** [0001-toolbox-fsm-cli.md](../../spec/0001-toolbox-fsm-cli.md) (REQ-P05, FR-M01..FR-M07, NFR-01..NFR-02, NFR-04, EDGE-01..EDGE-05)
**Status:** Todo

## Goal

Implement `fsm-cli merge` for both `raw` (`meta.json`) and rename-resilient `embedded` (`FSM1` directory) sources, covering zero-byte and cross-platform sparse placeholders, `--strict` enforcement, `--resume` checkpointing, `--patch <CHUNKS>` in-place repair, and `--verify-output` whole-file SHA-256 verification.

## Affected Surfaces

- `crates/fsm-cli/src/merge.rs`
- `crates/fsm-cli/src/lib.rs` (export `merge` API)
- `crates/fsm-cli/src/main.rs` (wire `merge` subcommand)

## Approach

- Resolve input source via `meta.json` (`raw`) or `frame.rs` `FSM1` directory scanner (`embedded`, supporting `--filter`, global `original_size`/`total_chunks` consistency validation, rename resilience, duplicate handling, and corrupt-header fallback) (`FR-M01`, `EDGE-03..05`).
- Default output path to `./<original_filename>` when `-o/--output` is omitted (per spec assumption); stream payloads with fixed 8 MiB buffers (`NFR-01`), skipping `13 + MetaLen` bytes in `embedded` mode.
- **Full merge (`FR-M02`..`FR-M04`):**
  - Write to same-directory `<output>.merging.tmp`, calling `platform::enable_sparse` when `--sparse` is enabled.
  - For missing/corrupt chunks: abort immediately under `--strict` (removing `.merging.tmp` unless `--resume` is set); under `--sparse`, seek past `(offset + size)` and finalize with `set_len(original_size)`; otherwise write equal-length `0x00` bytes.
  - Handle 0-byte `original_size` cleanly (`EDGE-01`).
  - Atomically persist temporary output to target path (`NFR-02`).
- **Resumable merge (`FR-M05`, `REQ-P05`):**
  - On `--resume`, load existing `<output>.merging.state.json` (verifying `original_size`, `chunk_size`, `total_chunks` match) and reopen `<output>.merging.tmp`.
  - Skip chunks recorded as `OK` with matching hash; re-verify `PLACEHOLDER` chunks and overwrite at `offset` if now valid; flush and atomically persist `.merging.state.json` after each chunk; delete state file automatically upon completion.
- **In-place patching (`FR-M06`):**
  - Enforce mutual exclusion with `--resume`. Verify existing target output file size equals `original_size`.
  - Under `--patch <CHUNKS> --strict`, pre-validate all requested chunks before opening the target output file for writing.
  - Seek to each chunk's `offset` and overwrite only the target range; under non-strict `--patch`, overwrite bad chunks with physical `0x00` bytes (never sparse-skipping).
- **Whole-file output check (`FR-M07`):**
  - On `--verify-output`, if `original_sha256` is absent (empty), fail immediately with an explicit error and exit code `1`; otherwise stream-hash the output file and fail with exit code `1` on mismatch.
- Attach TTY-aware `indicatif` progress bar (`NFR-04`).

## Dependencies and Coordination

- **Blocked by:** `T0001` (requires workspace, `frame.rs`, `meta.rs`, `platform.rs`, `cli.rs`).
- **Blocks:** `T0005`, `T0006`, `T0007`.
- **Coordination risks:** Shared dispatch edits in `lib.rs` and `main.rs` with `T0002` and `T0003`; rely on shared `frame.rs` scanner so `verify` and `merge` interpret `embedded` directories identically.

## Acceptance

- [ ] `fsm-cli merge` reconstructs byte-identical output from `meta.json` (`raw`) and from arbitrarily renamed `FSM1` directories (`embedded`), including 0-byte files.
- [ ] Default fault-tolerant merge fills missing/corrupt chunks with zero bytes; `--sparse` seeks past gaps, calls `set_len(original_size)`, enables Windows NTFS sparse flag on Windows, and reads zeros in skipped regions.
- [ ] `--strict` aborts immediately on any bad/missing chunk, deleting `.merging.tmp` when not resuming and retaining `.merging.tmp` + `.merging.state.json` when `--resume` is set.
- [ ] `--resume` skips previously `OK` chunks, repairs previously `PLACEHOLDER` chunks when fixed, and removes `.merging.state.json` on completion.
- [ ] `--patch <CHUNKS>` overwrites only specified offsets in place; `--patch --strict` leaves the target file untouched if any requested chunk fails pre-validation; non-strict `--patch` writes physical zeros for bad chunks.
- [ ] `--verify-output` exits `0` on matching SHA-256 and exits `1` on hash mismatch or when `original_sha256` is missing.
- [ ] Module tests for `merge` pass under `cargo test -p fsm-cli`.

## Out of Scope

- `split` and `verify` implementations (`T0002`, `T0003`).
- Full cross-command CLI E2E suite (`T0005`).
