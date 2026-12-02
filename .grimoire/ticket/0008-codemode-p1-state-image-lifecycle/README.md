# CodeMode P1: Cross-Call State, Image Validation & Spill, Cancellation Reaping & Concurrency Admission

**Source:** [0008-codemode-p1-state-image-lifecycle.md](../../spec/0008-codemode-p1-state-image-lifecycle.md) (amending/extending [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md) and [0007-codemode-p0-correctness-sandbox-hardening.md](../../spec/0007-codemode-p0-correctness-sandbox-hardening.md))
**Ticket folder:** `.grimoire/ticket/0008-codemode-p1-state-image-lifecycle/`

## Overview

Deliver CodeMode P1 across four independently verifiable tickets:
1. Cross-call synchronous KV storage (`store(key, value)` / `load(key)`) with copy-on-read isolation, `262_144`-char value / `1_048_576`-char total `RangeError` caps, typed host-bridge JS errors (`TypeError` / `RangeError`), atomic commit-on-success with concurrent delta merge, and optional single-file atomic JSON persistence (`--store-file` / `CODEMODE_STORE_FILE`) (`REQ-P1-01`–`REQ-P1-04`, `REQ-P1-07`).
2. Multi-format `image()` support (all 5 canonical input forms plus legacy 2-arg compatibility), strict base64 + magic-byte MIME verification (`PNG`/`JPEG`/`GIF`/`WebP`, rejecting `http(s)://` and spoofed payloads with `TypeError`), uniform SHA-256 content-deduped temp-file spill with graceful degradation, and `[Image saved to <path> (<mime>, <size>)]` rendering in MCP and CLI (`REQ-P1-05`–`REQ-P1-08`).
3. Event-driven hierarchical cancellation (`CancelToken`) replacing 10–15ms polling loops in `sandbox.rs` and `shell.rs`, plus deterministic tracking and reaping of all spawned (including unawaited) host-tool tasks and child process trees before `sandbox::execute` returns, while preserving MCP 2025-03-26 response suppression (`REQ-P1-09`–`REQ-P1-11`).
4. FIFO worker concurrency admission (`--max-concurrent` / `CODEMODE_MAX_CONCURRENT`, default `4`) with queue-wait accounting against `timeout_ms` and immediate queued cancellation, synced `.d.ts` / Antigravity plugin documentation, and full P1 subprocess E2E coverage (`REQ-P1-12`, `REQ-P1-13`).

Key constraints carried from [spec/0008](../../spec/0008-codemode-p1-state-image-lifecycle.md), [ADR-0001](../../adr/0001-rust-embedded-quickjs-codemode-distribution.md), and [ADR-0002](../../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md):
- Preserve standalone single-binary Rust + embedded QuickJS distribution across Linux, Windows, and macOS (no SQLite/C dependencies; reuse workspace `sha2`).
- Preserve MCP `stdout` JSON-RPC framing hygiene, MCP 2025-03-26 `notifications/cancelled` response suppression, and `--restrict-root` containment.

## Delivery Surfaces

- **KV Store & Persistence:** `crates/codemode-cli/src/store.rs` (new), `crates/codemode-cli/src/cli.rs`, `crates/codemode-cli/src/lib.rs`, `crates/codemode-cli/src/mcp.rs`
- **QuickJS Sandbox, Typed Bridge & Image Spill:** `crates/codemode-cli/Cargo.toml`, `crates/codemode-cli/src/sandbox.rs`, `crates/codemode-cli/src/host_tools.rs`
- **Cancellation & Subprocess Reaping:** `crates/codemode-cli/src/shell.rs`, `crates/codemode-cli/src/sandbox.rs`, `crates/codemode-cli/src/mcp.rs`
- **Concurrency Admission, Type Contract & Plugin Docs:** `crates/codemode-cli/src/mcp.rs`, `crates/codemode-cli/src/cli.rs`, `crates/codemode-cli/src/dts.rs`, `plugins/codemode/skills/codemode/SKILL.md`, `plugins/codemode/agents/codemode.md`
- **Automated Verification:** Unit tests across `crates/codemode-cli/src/*` and subprocess E2E tests in `crates/codemode-cli/tests/integration.rs`

## Dependencies

| Producer | Consumer | Why consumer cannot proceed first |
| --- | --- | --- |
| T0001 | T0002 | `T0002` relies on `T0001`'s typed host-bridge error envelope (`TypeError` / `RangeError` / `Error`) in `sandbox.rs` so `image()` rejections throw genuine JS `TypeError` instances without duplicate bridge refactors |
| T0001 | T0004 | `T0004` syncs `store`/`load` into `.d.ts`/plugin docs and verifies concurrent `store`/`load` delta commits in the P1 E2E suite |
| T0002 | T0004 | `T0004` syncs the expanded `image()` signature into `.d.ts`/plugin docs and verifies MCP image spill blocks in the P1 E2E suite |
| T0003 | T0004 | `T0004`'s FIFO concurrency admission integrates directly with `T0003`'s event-driven `CancelToken` for immediate queued cancellation and permit-held subprocess reaping |

## Coordination

| Tickets | Risk | Strategy |
| --- | --- | --- |
| T0001, T0003 | Both modify `sandbox.rs` and `mcp.rs` | `T0001` owns `store.rs`, host-bridge error typing, `store`/`load` globals, and `--store-file`; `T0003` owns `CancelToken`, task reaping, and `shell.rs`. Prefer sequential execution (`T0001` → `T0002` → `T0003` → `T0004`) or coordinate cleanly on `ExecuteRequest` / `McpServerConfig` fields |
| T0002, T0003 | Both modify `sandbox.rs` and `mcp.rs` | `T0002` owns `handle_emit_image`, `OutputBlock::Image`, and MCP/CLI image block emission; `T0003` owns cancellation and host-task lifecycle |

## Recommended Order

1. `T0001` — Cross-call KV store engine, typed bridge errors, and CLI/MCP `--store-file` persistence.
2. `T0002` — Multi-format `image()`, magic-byte validation, and SHA-256 content-deduped temp spill (unblocked by `T0001`).
3. `T0003` — Event-driven hierarchical `CancelToken` and deterministic unawaited subprocess reaping (can also run in parallel with `T0001`/`T0002` if `ExecuteRequest` edits are coordinated).
4. `T0004` — MCP FIFO concurrency admission, `.d.ts` & plugin docs sync, and full P1 subprocess E2E suite (after `T0001`, `T0002`, and `T0003`).

## Ticket Index

| Ticket | File | Outcome |
| --- | --- | --- |
| T0001 | [T0001-kv-store-engine-and-cli-persistence.md](./T0001-kv-store-engine-and-cli-persistence.md) | Synchronous `store`/`load` KV store with Pi size caps, typed JS errors, atomic commit-on-success, and atomic JSON `--store-file` persistence |
| T0002 | [T0002-image-multi-format-validation-and-dedup-spill.md](./T0002-image-multi-format-validation-and-dedup-spill.md) | 5-format + legacy 2-arg `image()` with strict base64/magic-byte validation and SHA-256 deduped temp spill blocks |
| T0003 | [T0003-event-driven-cancellation-and-unawaited-reaping.md](./T0003-event-driven-cancellation-and-unawaited-reaping.md) | Event-driven `CancelToken` and deterministic reaping of unawaited `tools.bash` process trees before return |
| T0004 | [T0004-mcp-fifo-concurrency-admission-docs-and-p1-e2e.md](./T0004-mcp-fifo-concurrency-admission-docs-and-p1-e2e.md) | FIFO concurrency admission (`--max-concurrent` / `CODEMODE_MAX_CONCURRENT`), synced `.d.ts`/plugin docs, and full P1 E2E suite |
