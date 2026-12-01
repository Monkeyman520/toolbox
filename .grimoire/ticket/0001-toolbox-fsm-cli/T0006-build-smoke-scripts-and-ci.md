# Cross-Platform Build Scripts, Smoke Tests & GitHub Actions CI/Release

**Ticket ID:** T0006
**Source:** [0001-toolbox-fsm-cli.md](../../spec/0001-toolbox-fsm-cli.md) (REQ-W04, REQ-D02..REQ-D04)
**Status:** Todo

## Goal

Provide reproducible cross-platform build/packaging scripts, end-to-end CLI smoke test scripts for Unix and Windows, and GitHub Actions CI and multi-platform Release workflows covering the full target matrix.

## Affected Surfaces

- `scripts/build.sh`
- `scripts/build.ps1`
- `scripts/smoke-test.sh`
- `scripts/smoke-test.ps1`
- `.github/workflows/ci.yml`
- `.github/workflows/release.yml`

## Approach

- **`scripts/build.sh` & `scripts/build.ps1` (`REQ-D02`):**
  - Build release `fsm-cli` (`cargo build --release -p fsm-cli [--target <triple>]`) and package binary + SHA-256 checksum archive into `dist/`.
  - Support specifying target triples (defaulting to host target) and document/handle the release matrix (`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`, `x86_64-apple-darwin`, `aarch64-apple-darwin`).
- **`scripts/smoke-test.sh` & `scripts/smoke-test.ps1` (`REQ-D03`):**
  - Exercise a compiled `fsm-cli` binary in a temporary directory through: `raw` split/verify/merge, `embedded` split (`--with-file-hash`, hard cap check) + rename + verify + merge, tamper → sparse merge → `--chunks` re-split → `--patch --strict --verify-output`, and `--resume --strict` interruption + recovery.
  - Clean up temporary directories on exit and fail fast (`set -euo pipefail` / `$ErrorActionPreference = "Stop"`).
- **`.github/workflows/ci.yml` (`REQ-D04`):**
  - Trigger on push and pull request; run `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test -p fsm-cli`, and host smoke test script across `ubuntu-latest`, `windows-latest`, and `macos-latest`.
- **`.github/workflows/release.yml` (`REQ-D04`):**
  - Trigger on version tags (`v*`) and manual dispatch; build static Linux `musl` (`x86_64`, `aarch64`), Windows MSVC (`x86_64`, `aarch64`), and macOS (`x86_64`, `aarch64`) binaries, generate checksums, and publish release assets.

## Dependencies and Coordination

- **Blocked by:** `T0002`, `T0003`, `T0004` (smoke scripts and build verification require functional `fsm-cli` commands).
- **Blocks:** None.
- **Coordination risks:** Align script entry paths and invocation flags with documentation written in `T0007`.

## Acceptance

- [ ] Running `scripts/build.ps1` on Windows (or `scripts/build.sh` on Unix) builds `fsm-cli` in release mode and outputs packaged artifact + checksum under `dist/`.
- [ ] Running `scripts/smoke-test.ps1` on Windows (or `scripts/smoke-test.sh` on Unix) against the built binary completes all flows with exit code `0` and leaves no stray temp files.
- [ ] `.github/workflows/ci.yml` and `.github/workflows/release.yml` are valid YAML covering formatting, clippy, tests, smoke tests, and all target triples from `REQ-W04`.

## Out of Scope

- Core Rust feature implementation (`T0001`–`T0004`) and Cargo integration tests (`T0005`).
- Prose user/protocol documentation (`T0007`).
