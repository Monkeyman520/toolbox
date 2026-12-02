# CodeMode P0: Core Correctness, Fault-Tolerant Observability & Sandbox Hardening

**Source:** [0007-codemode-p0-correctness-sandbox-hardening.md](../../spec/0007-codemode-p0-correctness-sandbox-hardening.md) (amending/refining [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md))
**Ticket folder:** `.grimoire/ticket/0007-codemode-p0-correctness-sandbox-hardening/`

## Overview

Harden `crates/codemode-cli` to Pi-parity reliability, fault-tolerant observability, and sandbox isolation across six P0 areas:
1. Strict first-line `// @options:` validation, empty-script rejection, `"use strict"` transpilation with 1:1 source-map line alignment, UTF-8 Head+Tail output truncation with OS temp-file spill (`max_output_tokens == 0` as 0-token spill budget), and updated defaults (`10_000` tokens / `256 MiB` QuickJS heap) (`REQ-C05`, `REQ-C06`, `REQ-C12`, `REQ-C13`, `REQ-C14`).
2. `tools.bash` 1 MiB Head+Tail streaming spill (`512 KiB` head + `512 KiB` tail in RAM, full output streamed to temp file with `full_output_path`/`full_output_error`) and cooperative cancellation process-tree termination (`REQ-C03`, `REQ-C06`).
3. Unified `ExecutionResult` preserving partial outputs and `NestedCallRecord` (`ok`/`error`/`cancelled`) on failure, four-category `StructuredError` (`script`/`timeout`/`aborted`/`sandbox`), shared Pi-style structured formatter for MCP and plain-text CLI, `console.debug` + independent `<console_output>`, uncatchable `exit()`, VM 16 MiB/100k uncatchable `RangeError` hard cap, `< 100ms` stalled-promise deadlock detection, batched microtask deadline/cancel interruption, and 1:1 runtime stack line numbers (`REQ-C01`–`REQ-C05`, `REQ-C07`–`REQ-C09`, `REQ-C13`, `REQ-C14`).
4. Pi-parity JS prelude lockdown (intrinsic closure capture, recursive freezing of `globalThis`/built-in prototypes/iterator prototypes with override-safe accessors) and a reusable fuzzy typo-suggestion `Proxy` for `tools` (`REQ-C10`, `REQ-C11`).
5. Non-blocking async MCP `run_stdio` dispatch with MCP 2025-03-26 `notifications/cancelled` support, synced `.d.ts` / Antigravity plugin documentation, and comprehensive P0 end-to-end verification (`REQ-C03`, `REQ-C06`, `REQ-C08`).

Key constraints carried from [spec/0007](../../spec/0007-codemode-p0-correctness-sandbox-hardening.md) and [ADR-0001](../../adr/0001-rust-embedded-quickjs-codemode-distribution.md):
- Preserve standalone single-binary Rust + embedded QuickJS distribution across Linux, Windows, and macOS (no external JS/Python runtime).
- Preserve strict MCP `stdout` JSON-RPC framing hygiene (all diagnostics to `stderr` or `--log-file`) and workspace `--restrict-root` containment.
- Do not modify `.grimoire/CONTEXT.md` or `.grimoire/adr/`.

## Delivery Surfaces

- **Options, Budgets & Spill Engine:** `crates/codemode-cli/src/options.rs`
- **TypeScript Transpiler & Line Mapper:** `crates/codemode-cli/src/transpile.rs`
- **Host Shell & Limits:** `crates/codemode-cli/src/host_tools.rs`, `crates/codemode-cli/src/shell.rs`
- **QuickJS Sandbox, Prelude Lockdown & Formatter:** `crates/codemode-cli/src/sandbox.rs`
- **CLI & MCP Stdio Server:** `crates/codemode-cli/src/lib.rs`, `crates/codemode-cli/src/mcp.rs`
- **Type Contract & Plugin Docs:** `crates/codemode-cli/src/dts.rs`, `plugins/codemode/skills/codemode/SKILL.md`, `plugins/codemode/agents/codemode.md`
- **Automated Verification:** Unit tests across `crates/codemode-cli/src/*` and subprocess E2E tests in `crates/codemode-cli/tests/integration.rs`

## Dependencies

| Producer | Consumer | Why consumer cannot proceed first |
| --- | --- | --- |
| T0001 | T0003 | `sandbox.rs` consumes strict `parse_options_pragma` (blanked line 1), `truncate_head_tail` with temp-file spill, `"use strict"` transpile output, and the source-map line mapper |
| T0002 | T0003 | `sandbox.rs` threads the cooperative cancellation token into `shell::run_bash` |
| T0003 | T0004 | Prelude lockdown and `tools` typo-suggestion `Proxy` build on `T0003`'s updated `install_host_bridge` prelude (`console.debug`, `exit()`, bridge wrappers) and verify against `T0003`'s `ExecutionResult` error contract |
| T0003 | T0005 | Non-blocking MCP `notifications/cancelled` dispatch requires `T0003`'s cancel-aware `sandbox::execute` and unified `ExecutionResult` |
| T0004 | T0005 | Full P0 end-to-end integration suite verifies all 6 scenarios including prototype lockdown and `tools` typo-suggestion `Proxy` |

## Coordination

| Tickets | Risk | Strategy |
| --- | --- | --- |
| T0001, T0002 | Both are parallel starting slices; zero overlapping files | Execute `T0001` (`options.rs`, `transpile.rs`) and `T0002` (`host_tools.rs`, `shell.rs`) concurrently without conflict |
| T0003, T0004 | Both modify `crates/codemode-cli/src/sandbox.rs` | `T0003` owns execution model, async job loop, formatter, and host bridge callbacks; `T0004` owns the JS lockdown prelude & `tools` Proxy inside `install_host_bridge`. Execute `T0003` → `T0004` sequentially |
| T0003, T0005 | Both modify `crates/codemode-cli/src/mcp.rs` and `crates/codemode-cli/tests/integration.rs` | `T0003` adapts `handle_tools_call` + `max_output_tokens` schema (`minimum: 0`) and updates existing test assertions to compile green; `T0005` upgrades `run_stdio` to async cancellation dispatch and adds full P0 E2E scenarios |

## Recommended Order

1. **`T0001`** and **`T0002`** in parallel (zero shared files, both independently verifiable).
2. **`T0003`** (core sandbox engine, unified result/formatter, runtime guards, CLI/MCP call-site adaptation).
3. **`T0004`** (JS prelude prototype lockdown & `tools` typo-suggestion `Proxy`).
4. **`T0005`** (async MCP `notifications/cancelled`, `.d.ts` & plugin doc sync, full P0 E2E verification).

## Ticket Index

| Ticket | File | Outcome |
| --- | --- | --- |
| T0001 | [T0001-strict-options-head-tail-spill-and-line-mapping.md](./T0001-strict-options-head-tail-spill-and-line-mapping.md) | Strict line-1 `// @options:` & empty-script validation, Head+Tail truncation with temp-file spill (`0`-token support), `10_000`/`256 MiB` defaults, `"use strict"` transpilation, and 1:1 source-map line mapper (`REQ-C05`, `REQ-C06`, `REQ-C12`, `REQ-C13`, `REQ-C14`) |
| T0002 | [T0002-bash-1mib-head-tail-spill-and-cancellation.md](./T0002-bash-1mib-head-tail-spill-and-cancellation.md) | Raise `tools.bash` limit to 1 MiB (`512 KiB` head + `512 KiB` tail) with bounded-RAM streaming spill (`full_output_path`/`full_output_error`) and cooperative cancellation process-tree kill (`REQ-C03`, `REQ-C06`) |
| T0003 | [T0003-unified-sandbox-result-async-loop-and-runtime-guards.md](./T0003-unified-sandbox-result-async-loop-and-runtime-guards.md) | Unified `ExecutionResult` preserving partial outputs & `NestedCallRecord` ledger, shared Pi-style formatter, `console.debug`/`<console_output>`, uncatchable `exit()` & 16 MiB/100k `RangeError` cap, `< 100ms` stalled-promise detection, batched microtask cancel/timeout loop, 1:1 runtime stack lines, and CLI/MCP adaptation (`REQ-C01`–`REQ-C05`, `REQ-C07`–`REQ-C09`, `REQ-C13`, `REQ-C14`) |
| T0004 | [T0004-prelude-prototype-lockdown-and-tools-typo-proxy.md](./T0004-prelude-prototype-lockdown-and-tools-typo-proxy.md) | Capture bridge intrinsics, recursively freeze `globalThis`/built-in & iterator prototypes with override-safe accessors, and wrap `tools` in a reusable fuzzy typo-suggestion `Proxy` (`REQ-C10`, `REQ-C11`) |
| T0005 | [T0005-async-mcp-cancellation-docs-sync-and-p0-e2e.md](./T0005-async-mcp-cancellation-docs-sync-and-p0-e2e.md) | Non-blocking MCP `run_stdio` with `notifications/cancelled` compliance, synced `dts.rs` & plugin docs, and full P0 subprocess E2E coverage (`REQ-C03`, `REQ-C06`, `REQ-C08`) |
