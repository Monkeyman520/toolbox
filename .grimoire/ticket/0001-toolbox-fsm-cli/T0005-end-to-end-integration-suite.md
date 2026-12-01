# End-to-End Integration Test Suite (`crates/fsm-cli/tests/integration.rs`)

**Ticket ID:** T0005
**Source:** [0001-toolbox-fsm-cli.md](../../spec/0001-toolbox-fsm-cli.md) (End-to-End Tests 1–6, Test Plan, EDGE-01..EDGE-05)
**Status:** Todo

## Goal

Deliver an automated end-to-end integration test suite in `crates/fsm-cli/tests/integration.rs` that executes the compiled `fsm-cli` binary across every acceptance scenario and edge case in Spec `0001`.

## Affected Surfaces

- `crates/fsm-cli/tests/integration.rs`
- `crates/fsm-cli/Cargo.toml` (only if test-only dev-dependencies such as `assert_cmd` are needed, optional—`std::process::Command` with `env!("CARGO_BIN_EXE_fsm-cli")` suffices with zero extra deps)

## Approach

- Invoke `env!("CARGO_BIN_EXE_fsm-cli")` in isolated temporary directories (`tempfile::tempdir()`) to assert exact exit codes, stdout/stderr diagnostics, file sizes, state-file lifecycles, and byte-for-byte / SHA-256 fidelity.
- Cover all 6 End-to-End Tests from Spec `0001`:
  1. Dual-mode (`raw` and `embedded --with-file-hash`) split + strict verified merge on non-multiple random binary files.
  2. Rename-resilient `embedded` verify and merge with no `meta.json`.
  3. Hard physical size cap: `5.5 MiB` file with `--format embedded -s 1M` asserting every `.fsm` file `<= 1,048,576` bytes.
  4. Corrupt chunk 10 (payload tampering in `raw` and both payload & header tampering in `embedded`) → `verify` (exit `1` + repair command) → `merge --sparse` (zeros in chunk 10) → `split --chunks 10` (inheriting size/hash settings) → `merge --patch 10 --strict --verify-output` (exit `0` + full-file SHA-256 match).
  5. Resumable merge: corrupt chunk 5 → `merge --resume --strict` pauses keeping `.merging.tmp` + `.merging.state.json` (chunks 1..4 `OK`) → repair chunk 5 → re-run `merge --resume --strict --verify-output` completes, deletes `.merging.state.json`, exits `0`.
  6. `--verify-output` on `embedded` chunks without `--with-file-hash` exits `1` with explicit missing-hash error.
- Cover remaining edge cases:
  - 0-byte empty file split/verify/merge in both modes.
  - Idempotent re-split vs `--force`.
  - Mixed `embedded` directory conflict error and `--filter <filename>` success.
  - Duplicate `embedded` chunk indices (valid preferred over corrupt; conflicting valid chunks fail).
  - `--patch --strict` pre-validation leaves target file unmodified when one requested chunk is bad.
  - Non-strict `--patch` overwrites existing non-zero region with physical zeros (not sparse skip).
  - `--patch` + `--resume` mutual exclusion rejected by CLI.

## Dependencies and Coordination

- **Blocked by:** `T0002`, `T0003`, `T0004` (requires working `split`, `verify`, and `merge` CLI commands).
- **Blocks:** None.
- **Coordination risks:** Independent of `T0006` and `T0007` (no shared files).

## Acceptance

- [ ] `cargo test -p fsm-cli` executes and passes all 6 spec acceptance scenarios and edge-case integration tests cleanly on the host platform.
- [ ] Every test uses isolated temporary directories and leaves no untracked artifacts in the workspace.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passes with zero warnings on `tests/integration.rs`.

## Out of Scope

- Shell/PowerShell smoke scripts (`T0006`) and user documentation (`T0007`).
