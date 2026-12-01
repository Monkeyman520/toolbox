# `toolbox` Workspace Initialization & `fsm-cli` Implementation

**Source:** [0001-toolbox-fsm-cli.md](../../spec/0001-toolbox-fsm-cli.md)
**Ticket folder:** `.grimoire/ticket/0001-toolbox-fsm-cli/`

## Overview

Initialize the `toolbox` Rust Cargo Workspace and implement the `fsm-cli` large-file split, verify, and fault-tolerant merge utility in both `raw` (`meta.json`) and self-describing `embedded` (`FSM1` + Protobuf) modes, complete with unit/integration tests, cross-platform build and smoke scripts, GitHub Actions CI/Release workflows, and documentation.

Key constraints carried from the spec:
- Self-contained Protobuf build using `prost-build` + `protoc-bin-vendored` (no system `protoc` prerequisite).
- Fixed 8 MiB streaming buffers, atomic same-directory file replacement (`tempfile::NamedTempFile::persist`), 64-bit offsets (`u64`), and cross-platform sparse support (Windows `FSCTL_SET_SPARSE`).
- Locked CLI contracts: `--patch <CHUNKS>` range syntax; `--chunks` auto-inherits `chunk_size`/hash config from existing `meta.json` or `.fsm` headers; `--verify-output` exits `1` if `original_sha256` is absent.

## Delivery Surfaces

- **Workspace & Build:** Root `Cargo.toml`, `crates/fsm-cli/Cargo.toml`, `crates/fsm-cli/build.rs`, `crates/fsm-cli/proto/chunk_meta.proto`
- **Core Library & CLI:** `crates/fsm-cli/src/{main.rs,lib.rs,cli.rs,meta.rs,frame.rs,platform.rs,split.rs,verify.rs,merge.rs}`
- **Automated Tests:** Unit tests in `crates/fsm-cli/src/` and end-to-end CLI suite in `crates/fsm-cli/tests/integration.rs`
- **Scripts & CI/Release:** `scripts/{build.sh,build.ps1,smoke-test.sh,smoke-test.ps1}`, `.github/workflows/{ci.yml,release.yml}`
- **Documentation:** `README.md`, `crates/fsm-cli/README.md`, `docs/`

## Dependencies

| Producer | Consumer | Why consumer cannot proceed first |
| --- | --- | --- |
| T0001 | T0002 | `split` requires Cargo workspace, generated Protobuf `ChunkHeader`, `FSM1` frame codec/backpatch, `Meta` persistence, and `cli` parsers |
| T0001 | T0003 | `verify` requires Cargo workspace, `FSM1` frame/directory scanner, `Meta` structs, and `cli` argument definitions |
| T0001 | T0004 | `merge` requires Cargo workspace, `FSM1` frame/directory scanner, `Meta`/`MergeState` persistence, `platform` sparse helper, and `cli` definitions |
| T0002, T0003, T0004 | T0005 | End-to-end integration tests exercise full `split` → `verify` → `merge`/`--sparse`/`--patch`/`--resume` CLI flows together |
| T0002, T0003, T0004 | T0006 | Smoke test scripts and CI test verification execute the complete `fsm-cli` subcommand surface |
| T0002, T0003, T0004 | T0007 | CLI usage examples and flag documentation must be verified against the implemented `fsm-cli` commands and `--help` output |

## Coordination

| Tickets | Risk | Strategy |
| --- | --- | --- |
| T0002, T0003, T0004 | Shared wiring files (`crates/fsm-cli/src/lib.rs`, `crates/fsm-cli/src/main.rs`) | T0001 establishes module declarations and subcommand dispatch stubs; each ticket updates only its own module and dispatch branch |
| T0003, T0004 | Shared `embedded` directory scanning, grouping (`--filter`), duplicate-index, and corrupt-header logic | Place reusable `FSM1` directory discovery and consistency grouping in `frame.rs` during T0001 so T0003 and T0004 consume one contract without divergence |
| T0006, T0007 | Script filenames and flags documented in `README.md` / `docs/` | Both adhere to spec paths (`scripts/build.{sh,ps1}`, `scripts/smoke-test.{sh,ps1}`); align script flags if T0006 adjusts defaults |

## Recommended Order

1. **Wave 1:** `T0001` (establishes buildable workspace, protocol codecs, platform helpers, and CLI schema).
2. **Wave 2 (parallel with light coordination on `lib.rs`/`main.rs`):** `T0002` (`split`), `T0003` (`verify`), `T0004` (`merge`). If executed sequentially, run `T0002` → `T0003` → `T0004`.
3. **Wave 3 (parallel):** `T0005` (E2E integration suite), `T0006` (build/smoke scripts & GitHub Actions CI/Release), `T0007` (workspace, crate, and protocol docs).

## Ticket Index

| Ticket | File | Outcome |
| --- | --- | --- |
| T0001 | [T0001-workspace-and-protocol-foundation.md](./T0001-workspace-and-protocol-foundation.md) | Cargo workspace, vendored Protobuf build, `FSM1` frame/scanner codec, JSON metadata/state persistence, CLI parsers, and platform sparse primitive |
| T0002 | [T0002-split-engine.md](./T0002-split-engine.md) | Multi-threaded `fsm-cli split` supporting `raw` and `embedded` formats, hard size caps, idempotency, `--force`, and `--chunks` inheritance |
| T0003 | [T0003-verify-engine.md](./T0003-verify-engine.md) | Multi-threaded `fsm-cli verify` with auto-detection, CRC32/SHA-256 checks, edge-case handling, and runnable repair commands |
| T0004 | [T0004-merge-fault-tolerant-resume-patch.md](./T0004-merge-fault-tolerant-resume-patch.md) | Fault-tolerant `fsm-cli merge` with rename-resilient discovery, zero/sparse placeholders, `--strict`, `--resume`, `--patch`, and `--verify-output` |
| T0005 | [T0005-end-to-end-integration-suite.md](./T0005-end-to-end-integration-suite.md) | Automated CLI integration test suite covering all acceptance scenarios and edge cases |
| T0006 | [T0006-build-smoke-scripts-and-ci.md](./T0006-build-smoke-scripts-and-ci.md) | Cross-platform build/packaging scripts, end-to-end smoke scripts, and GitHub Actions CI/Release workflows |
| T0007 | [T0007-workspace-and-protocol-docs.md](./T0007-workspace-and-protocol-docs.md) | Workspace `README.md`, `crates/fsm-cli/README.md`, and protocol/CLI documentation under `docs/` |
