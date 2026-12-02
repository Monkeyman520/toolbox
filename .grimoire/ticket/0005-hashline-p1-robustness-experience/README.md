# Hashline P1 Robustness, Cancellation & Budget Configurability

**Source:** [0005-hashline-p1-robustness-experience.md](../../spec/0005-hashline-p1-robustness-experience.md) (amending/refining [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md))
**Ticket folder:** `.grimoire/ticket/0005-hashline-p1-robustness-experience/`

## Overview

Deliver three P1 robustness and operational experience upgrades in `crates/hashline-cli` with zero new external Cargo crates:
1. Upgrade line and content checksums from 32-bit `xxh32` to 64-bit `xxh64` across engine, SQLite store (`STORE_VERSION` `"7"` → `"8"` auto-reset), and versioned session sidecars (`REQ-P11`, `REQ-P12`).
2. Make `grep` timeouts configurable across `config.json` (`grepTimeoutMs`), MCP (`timeoutMs`), and CLI (`--timeout-ms`), add fine-grained deadline/cancel checks across every search loop (including `HitCollector::matched`), and refactor MCP stdio into non-blocking request dispatch supporting MCP 2025-03-26 `notifications/cancelled` response suppression (`REQ-P13`–`REQ-P15`).
3. Expose `autoReadAllMaxBytes` (`Option<usize>`, clamped to `200 KiB..=2 MiB`) in `config.json` and `hashline config --set` to control `autoReadAll` byte budgets across both `outline` and `full` modes while preserving backward-compatible defaults when unset (`REQ-P16`).

Key constraints carried from [spec/0005](../../spec/0005-hashline-p1-robustness-experience.md), [CONTEXT.md](../../CONTEXT.md), and [ADR-0003](../../adr/0003-rust-native-hashline-engine-and-mcp-batch-write-parity.md):
- Zero new crates or runtime dependencies; preserve standalone single-binary distribution and atomic single-line JSON-RPC `stdout` framing.
- Preserve exact line canonicalization (strip `\r`, trim trailing whitespace, first 500 bytes on UTF-8 boundary) and strict zero-fuzzy-matching anchor verification.
- On MCP `notifications/cancelled`, abort in-flight `grep` internally with `E_OP_ABORTED`, log via `log_diag`, and suppress any JSON-RPC `stdout` response for the cancelled `requestId`.

## Delivery Surfaces

- **64-Bit Checksum & Persistence Layer:** `crates/hashline-cli/Cargo.toml`, `src/hasher.rs`, `src/store.rs`, `src/registry.rs`, `src/fs_util.rs`, `src/edit.rs`, `src/batch.rs`, `src/copy_move.rs`, `src/undo.rs`
- **Grep Timeout & Async MCP Cancellation:** `crates/hashline-cli/src/grep.rs`, `src/mcp.rs`, `src/config.rs`, `src/lib.rs`, `src/cli.rs`, `src/main.rs`
- **Configurable `autoReadAll` Budget:** `crates/hashline-cli/src/config.rs`, `src/lib.rs`, `src/auto_read_all.rs`
- **Automated Verification:** Unit tests in `crates/hashline-cli/src/{hasher.rs,store.rs,registry.rs,grep.rs,mcp.rs,config.rs,auto_read_all.rs}` and E2E tests in `crates/hashline-cli/tests/{mcp_e2e.rs,cli_and_install_e2e.rs}`

## Coordination

All three tickets are semantically independent (no blocking dependency edges), so any ticket can be implemented and verified on its own. Shared-file merge coordination applies only to:

| Tickets | Risk | Strategy |
| --- | --- | --- |
| T0002, T0003 | Both add fields to `Config` (`src/config.rs`) and keys in `apply_config_setting` (`src/lib.rs`) | `T0003` owns `autoReadAllMaxBytes` (`Option<usize>`, `204_800..=2_097_152`); `T0002` owns `grepTimeoutMs` (`u64`, `500..=300_000`). Sequence `T0003` → `T0002` or merge disjoint struct fields and match arms cleanly. |
| T0001–T0003 | Integration tests appended to `crates/hashline-cli/tests/{mcp_e2e.rs,cli_and_install_e2e.rs}` | Append self-contained test functions at the end of each test file to keep merges trivial. |

## Recommended Order

Because there are no semantic blockers, `T0001` can execute in parallel with `T0003` immediately. For sequential or lowest-conflict execution:

1. **`T0003`** (smallest surface: `config.rs`, `lib.rs`, `auto_read_all.rs`).
2. **`T0001`** (`Cargo.toml`, `hasher.rs`, `store.rs`, `registry.rs`, `fs_util.rs` — zero overlap with `T0003`).
3. **`T0002`** (`config.rs`, `lib.rs`, `cli.rs`, `main.rs`, `grep.rs`, `mcp.rs` — largest behavioral change, cleanly builds on `config.rs` after `T0003`).

## Ticket Index

| Ticket | File | Outcome |
| --- | --- | --- |
| T0001 | [T0001-xxh64-checksum-and-store-v8-migration.md](./T0001-xxh64-checksum-and-store-v8-migration.md) | Upgrade line/content checksums from `xxh32` to `xxh64` with seamless SQLite v7→v8 cache rebuild and versioned session sidecars (`REQ-P11`, `REQ-P12`) |
| T0002 | [T0002-grep-timeout-and-mcp-cancellation.md](./T0002-grep-timeout-and-mcp-cancellation.md) | Expose configurable `grep` timeouts (`config.json`, MCP, CLI), enforce inner-loop timeout/cancel checks, and support non-blocking MCP `notifications/cancelled` (`REQ-P13`–`REQ-P15`) |
| T0003 | [T0003-configurable-auto-read-all-budget.md](./T0003-configurable-auto-read-all-budget.md) | Expose `autoReadAllMaxBytes` (`Option<usize>`, `200 KiB–2 MiB`) in `config.json` and `hashline config` with backward-compatible defaults and 40% directory-cap scaling (`REQ-P16`) |
