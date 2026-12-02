# Unified `ExecutionResult`, Async Job/Stall/Cancel Loop, `exit()`, Console & VM Guards

**Ticket ID:** T0003
**Source:** [0007-codemode-p0-correctness-sandbox-hardening.md](../../spec/0007-codemode-p0-correctness-sandbox-hardening.md) (`REQ-C01`–`REQ-C05`, `REQ-C07`–`REQ-C09`, `REQ-C13`, `REQ-C14`; amends [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md) `REQ-S04`–`REQ-S06`, `REQ-T01`)
**Status:** Done

## Goal

Re-architect `sandbox.rs` (and adapt `lib.rs` and `mcp.rs` call sites) so every script execution returns a unified, fault-tolerant `ExecutionResult` that preserves partial outputs and nested tool call history on failure, formats output with Pi-style structured headers and multi-block separators, retains `console.*` independently (with `console.debug`), supports uncatchable `exit()` and 16 MiB / 100k output hard caps, detects stalled Promises in `< 100ms`, interrupts tight microtask loops reliably on timeout or cancellation, and aligns runtime stack traces 1:1 with user input lines.

## Affected Surfaces

- `crates/codemode-cli/src/sandbox.rs` (unified `ExecutionResult`, `StructuredError`, `NestedCallRecord`, `Collector` hard caps, `pending_calls`, batched microtask/stall/cancel execution driver, `console.debug`, uncatchable `exit()`, source-map stack remapping, shared Pi-style text formatter)
- `crates/codemode-cli/src/lib.rs` (`run_exec` printing structured JSON or formatted report to `stdout` on both success and failure, exiting non-zero when `!result.ok`)
- `crates/codemode-cli/src/mcp.rs` (`handle_tools_call` mapping unified `ExecutionResult` to formatted text + image blocks and `isError: !ok`; updating `max_output_tokens` JSON Schema `minimum` from `1` to `0`)
- `crates/codemode-cli/tests/integration.rs` (adapt existing assertions to the new Pi-style structured header format so all existing E2E tests remain green)

## Approach

- **Unified execution model (`sandbox.rs`):**
  - Model `ExecutionResult { ok, wall_time_ms, blocks, console_lines, calls, error, truncated, full_output_path, full_output_error, timeout_ms, max_output_tokens }`, `StructuredError { kind: ErrorKind, name: Option<String>, message: String, stack: Option<String> }` (`ErrorKind::{Script, Timeout, Aborted, Sandbox}`), and `NestedCallRecord { name: String, status: CallStatus, duration_ms: u64 }` (`CallStatus::{Ok, Error, Cancelled}`).
  - Return `ExecutionResult` from `sandbox::execute` (and `sandbox::execute_with_cancel` or `ExecuteRequest.cancel: Option<Arc<AtomicBool>>`), capturing pre-eval `OptionsError` / `TranspileError` as `ok: false, error: Some(StructuredError { kind: Script, ... })` and QuickJS init errors as `kind: Sandbox`.
  - Track every `tools.{read,write,edit,bash}` invocation in an ordered call ledger with start `Instant` and atomic `pending_calls` counter; on script termination (error, timeout, abort, or `exit()`), mark any unfinished calls as `Cancelled` with elapsed `duration_ms`.
- **VM guards, `console.debug`, and uncatchable `exit()`:**
  - Track cumulative emitted characters (`text()` + base64 `image()` + `console.*`) and cumulative emission call count in `Collector`; exceeding `16_777_216` chars or `100_000` calls latches `cap_exceeded` and triggers the QuickJS uncatchable interrupt handler, terminating immediately with `StructuredError { kind: Script, name: Some("RangeError"), ... }`.
  - Add `console.debug` alongside `log`/`info`/`warn`/`error`.
  - Expose global `exit()` in the prelude; calling `exit()` latches `exited = true` and triggers the QuickJS uncatchable interrupt handler so user `try/catch` cannot intercept it, resolving the execution cleanly as `ok: true, error: None` while keeping all prior outputs and calls.
- **Batched microtask loop, `< 100ms` stalled-promise detection & cancellation:**
  - Drive QuickJS pending jobs in bounded batches inside the async execution loop, polling `Instant::now() >= deadline`, `cancel` flag, `exited`, and `cap_exceeded` between batches so `while (true) { await Promise.resolve(); }` interrupts promptly without waiting on opcode counters alone.
  - When `execute_pending_job()` drains completely, the top-level Promise is still `Pending`, and `pending_calls == 0`, abort immediately (`< 100ms`) with `StructuredError { kind: Script, message: "The script is waiting on a promise that can never settle: no tool call is pending, and timers do not exist here.", ... }`.
  - Pass `cancel` through to `shell::run_bash_with_cancel` (`T0002`) so cancelled scripts kill active bash child processes immediately.
  - Remap QuickJS exception stack traces through `T0001`'s source-map mapper so runtime stack lines match user input 1:1.
- **Shared Pi-style formatter & CLI/MCP contract (`sandbox.rs`, `lib.rs`, `mcp.rs`):**
  - Merge text blocks (`text()` + non-`undefined` `return`) using `==> text N/M <==` when there are `> 1` text blocks; always append `<console_output>\n...\n</console_output>` whenever `console_lines` is non-empty; emit `(no output)` only when text blocks, image blocks, and console lines are all empty.
  - Run `T0001`'s Head+Tail truncation + temp-file spill ONLY on the merged user output payload, keeping the header (`Script completed` / `Script failed`, `Wall time X.Xs`, `Output:`) and failure footer (`Script error:\n...` + `Tool calls made before the failure (they are not undone): ...`) intact outside the truncation budget.
  - Update `lib.rs::run_exec` to print either `serde_json::to_string_pretty(&result)` (`--json`) or formatted text (plain mode) to `stdout` regardless of `result.ok`, and return an error / non-zero exit status when `!result.ok`.
  - Update `mcp.rs::handle_tools_call` to return the formatted text block + any preserved image blocks with `isError: !result.ok`, and change `max_output_tokens` schema `minimum` to `0`.

## Dependencies and Coordination

- **Blocked by:** `T0001` (strict options, Head+Tail spill helper, `"use strict"` transpiler & line mapper) and `T0002` (cancel-aware `shell::run_bash`).
- **Blocks:** `T0004` (JS prelude lockdown & `tools` Proxy build on `T0003`'s `ExecutionResult` and updated `install_host_bridge`) and `T0005` (async MCP cancellation & full P0 E2E suite).
- **Coordination risks:** Touches `sandbox.rs`, `lib.rs`, `mcp.rs`, and existing assertions in `tests/integration.rs`. Keep JS prelude lockdown (`T0004`) and async `mcp.rs::run_stdio` refactor (`T0005`) out of this ticket.

## Acceptance

- [ ] A script running `await tools.write(...)`, `text("step 1")`, then `throw new Error("boom")` returns `ok: false` (`mcp` `isError: true`) preserving `"step 1"`, `Error: boom` with 1:1 user stack line number (even after stripped TS `interface` declarations), and `Tool calls made before the failure (they are not undone):` listing `write` (`ok`).
- [ ] An in-flight tool call interrupted by timeout, abort, or `exit()` is recorded in `calls` with status `cancelled` and elapsed `duration_ms`.
- [ ] `console.debug("d"); console.log("dbg"); text("ok"); return 42;` emits `==> text 1/2 <==` (`ok`), `==> text 2/2 <==` (`42`), and `<console_output>` containing both console lines; console-only scripts omit `(no output)`.
- [ ] Calling `exit()` inside a nested helper wrapped in `try { helper(); } catch { text("bad"); }` immediately returns `ok: true`, preserves prior outputs, and executes neither the `catch` block nor subsequent statements.
- [ ] Exceeding `16_777_216` emitted chars or `100_000` `text()`/`image()`/`console.*` calls inside `try { ... } catch {}` terminates unrecoverably with `StructuredError { kind: Script, name: Some("RangeError"), ... }`.
- [ ] `text("before"); await new Promise(() => {});` with `timeout_ms: 10000` fails in `< 100ms` with the exact stalled-promise message and preserves `"before"`.
- [ ] `while (true) { await Promise.resolve(); }` with `timeout_ms: 150` terminates reliably with `kind: Timeout` well under 1s.
- [ ] Triggering the cooperative `cancel` token aborts running JS and active `tools.bash` child processes with `kind: Aborted`.
- [ ] `codemode exec` (plain and `--json`) emits full output/JSON to `stdout` on failure and exits with a non-zero exit code; `codemode mcp` exposes `"minimum": 0` for `max_output_tokens`.
- [ ] `cargo test -p codemode-cli` and `cargo clippy -p codemode-cli --all-targets` pass with zero warnings.

## Out of Scope

- Built-in prototype recursive lockdown and `tools` typo-suggestion `Proxy` (`T0004`).
- Non-blocking MCP `run_stdio` `notifications/cancelled` loop and plugin doc sync (`T0005`).
