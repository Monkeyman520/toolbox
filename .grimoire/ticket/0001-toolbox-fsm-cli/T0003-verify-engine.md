# Dual-Mode Parallel `fsm-cli verify` Engine & Repair Guidance

**Ticket ID:** T0003
**Source:** [0001-toolbox-fsm-cli.md](../../spec/0001-toolbox-fsm-cli.md) (FR-V01..FR-V03, NFR-01, NFR-04, EDGE-02..EDGE-05)
**Status:** Todo

## Goal

Implement `fsm-cli verify` to auto-detect `raw` (`meta.json`) or `embedded` (`FSM1` directory) targets, validate chunk integrity in parallel with bounded memory, handle mixed/duplicate/corrupt-header edge cases, print ascending anomaly reports with runnable repair commands, and return accurate exit codes (`0` / `1`).

## Affected Surfaces

- `crates/fsm-cli/src/verify.rs`
- `crates/fsm-cli/src/lib.rs` (export `verify` API)
- `crates/fsm-cli/src/main.rs` (wire `verify` subcommand)

## Approach

- Auto-detect mode from `<target>` (`FR-V01`): `.json` file triggers `raw` verification; directory path triggers `embedded` verification using `frame.rs` `FSM1` scanner and optional `--filter <filename>`.
- In `raw` mode, check every chunk listed in `meta.json` concurrently (`-w/--workers`, 8 MiB streaming buffer) for existence (`MISSING`), byte size mismatch, and SHA-256 mismatch.
- In `embedded` mode:
  - Detect and report files whose `FSM1` header fails `MetaCRC32` as `HEADER_CORRUPT` warnings without trusting their `index` (`EDGE-05`).
  - Reject directories containing multiple distinct `original_filename` groups unless `--filter` selects one, listing conflicting filenames (`EDGE-03`).
  - Resolve duplicate `index` files by preferring a verified valid chunk; error when multiple valid chunks for the same index disagree in content (`EDGE-04`).
  - Check all expected indices `1..=total_chunks` for `MISSING`, `payload_size` mismatch, and `payload_sha256` mismatch concurrently.
- On failure, sort anomalies by ascending chunk index, emit a copy-pasteable repair command (`fsm-cli split <source> -o <dir> --chunks ...` including `--format embedded` when applicable), and return a verification failure mapped to exit code `1` (`FR-V03`).
- Use TTY-aware `indicatif` progress bar (`NFR-04`).

## Dependencies and Coordination

- **Blocked by:** `T0001` (requires workspace, `frame.rs` scanner, `meta.rs`, `cli.rs`).
- **Blocks:** `T0005`, `T0006`, `T0007`.
- **Coordination risks:** Shared dispatch edits in `lib.rs` and `main.rs` with `T0002` and `T0004`; keep shared `FSM1` scanning/grouping logic inside `frame.rs` (owned by `T0001`) rather than duplicating in `verify.rs`.

## Acceptance

- [ ] `fsm-cli verify <meta.json>` validates `raw` chunks and exits `0` when all pass or `1` with ascending anomaly list + repair command when any chunk is missing, resized, or corrupted.
- [ ] `fsm-cli verify <dir>` validates `embedded` chunks even when all `.fsm` files have been arbitrarily renamed and no `meta.json` exists.
- [ ] Corrupt `FSM1` headers trigger `HEADER_CORRUPT` warnings and corresponding missing-index detection; mixed-source directories error listing conflicting filenames and succeed when `--filter <filename>` is supplied; conflicting valid duplicates error while a valid copy supersedes a corrupt duplicate.
- [ ] Repair command printed on failure includes exact failing chunk ranges in compact ascending form and exits with code `1`.
- [ ] Module tests exercising all verification states pass under `cargo test -p fsm-cli`.

## Out of Scope

- `split` and `merge` implementations (`T0002`, `T0004`).
- Full cross-command E2E suite (`T0005`).
