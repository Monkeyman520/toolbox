# CodeMode P0: Core Correctness, Fault-Tolerant Observability & Sandbox Hardening

**Spec ID:** 0007
**Status:** Implemented
**Date:** 2026-12-02
**Sources:** User request (`/grimoire-refine` P0-1 through P0-6) and Round 1 settled decisions (A1–A4); amends and refines [0002-antigravity-codemode-plugin.md](./0002-antigravity-codemode-plugin.md); aligned with [ADR-0001](../adr/0001-rust-embedded-quickjs-codemode-distribution.md), [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md), and [CONTEXT.md](../CONTEXT.md); verified against `crates/codemode-cli/Cargo.toml`, `crates/codemode-cli/src/{sandbox.rs,options.rs,transpile.rs,mcp.rs,lib.rs,host_tools.rs,shell.rs,dts.rs,cli.rs}`, `crates/codemode-cli/tests/integration.rs`, and `plugins/codemode/{skills/codemode/SKILL.md,agents/codemode.md}`.

## Requirements

### 1. Partial-Output Preservation, Nested Call Ledger, Structured Result Formatting & Cancellation (`sandbox.rs`, `mcp.rs`, `lib.rs`)
Amends [spec/0002](./0002-antigravity-codemode-plugin.md) **REQ-S06** and **REQ-T01**.

- **REQ-C01 (Unified `ExecutionResult` Model & Pi-Parity Error Taxonomy):**
  - Replace the lossy `Result<ExecutionResult, SandboxError>` discard path with a unified execution result structure containing:
    - `ok: bool`
    - `wall_time_ms: u64`
    - `blocks: Vec<OutputBlock>` (emitted `text()` / `image()` / `return` blocks captured up to termination)
    - `console_lines: Vec<String>` (emitted `console.*` lines captured up to termination)
    - `calls: Vec<NestedCallRecord>`
    - `error: Option<StructuredError>`
    - Budget/spill metadata (`truncated: bool`, `full_output_path: Option<String>`, `full_output_error: Option<String>`, `timeout_ms: u64`, `max_output_tokens: usize`).
  - Classify errors into four Pi-parity categories (`StructuredError.kind`):
    - `script`: syntax/type-strip errors, `// @options:` / empty-script validation errors, runtime JS exceptions (carrying `name`, `message`, and optional `stack`), stalled-promise deadlock errors, and VM output-cap `RangeError`s.
    - `timeout`: wall-clock execution timeout expiry.
    - `aborted`: cooperative cancellation via cancel token / MCP `notifications/cancelled`.
    - `sandbox`: QuickJS runtime/context initialization or internal host-bridge failures.
  - Record every `tools.*` invocation (`read`, `write`, `edit`, `bash`) in `calls` as `NestedCallRecord { name, status, duration_ms }` where `status` is `"ok" | "error" | "cancelled"`. Any tool call still in flight when script execution ends (timeout, abort, error, or early `exit()`) MUST be finalized as `"cancelled"` with elapsed `duration_ms`.

- **REQ-C02 (Unified Structured Header, Multi-Block Separators & CLI/MCP Surface Contract):**
  - Provide a shared structured text formatter used by BOTH `codemode mcp` (`tools/call` text content) and plain-text `codemode exec`, while `codemode exec --json` serializes the structured `ExecutionResult` directly:
    - **Header:** Start with `Script completed` (when `ok == true`) or `Script failed` (when `ok == false`), followed by `Wall time X.Xs` and `Output:`.
    - **Multi-block text separation:** When `text()` calls and non-`undefined` `return` produce more than 1 text block, prefix each text block with `==> text N/M <==` so adjacent outputs never bleed together.
    - **Failure diagnostics:** On failure (`ok == false`), preserve all partial `blocks` (including images) and `console_lines` emitted before the failure, then append:
      - `Script error:\n<formatted error details>`
      - When `calls` is non-empty: `Tool calls made before the failure (they are not undone):` followed by each call's name, status (`ok` / `error` / `cancelled`), and duration.
  - **MCP & CLI status semantics:**
    - `codemode mcp` MUST return `isError: !result.ok`, emitting the formatted text content block alongside any captured MCP `image` content blocks.
    - `codemode exec` (both plain-text and `--json`) MUST still print the complete formatted output or JSON payload to `stdout` when `ok == false` (never discarding partial outputs or call records) and exit with a non-zero status code.

- **REQ-C03 (Sandbox Cancellation Propagation & Non-Blocking MCP `notifications/cancelled`):**
  - Thread an optional cooperative cancellation flag (`Arc<AtomicBool>`) through `sandbox::execute`, the QuickJS interrupt handler / microtask batch loop, and `shell::run_bash` (terminating active child process trees immediately when cancelled) so cancellation produces a clean `aborted` `ExecutionResult` with partial outputs and in-flight calls marked `"cancelled"`.
  - Refactor `mcp.rs::run_stdio` from sequential request processing into a non-blocking async dispatch loop (matching the repository's MCP 2025-03-26 cancellation pattern in [spec/0005](./0005-hashline-p1-robustness-experience.md)):
    - Track active JSON-RPC request IDs (integer or string) → `Arc<AtomicBool>` cancellation tokens in a concurrent map, removing entries on completion/abort.
    - Keep `stdin` responsive to `notifications/cancelled` and `ping` while `tools/call` executes asynchronously, serializing all outgoing `stdout` JSON-RPC frames atomically on a single writer so lines never interleave.
    - When `notifications/cancelled` arrives with `params.requestId`, set the matching cancel token to `true`, log the cancellation via `log_diag`, ignore unknown/already-finished IDs cleanly, and suppress emitting any JSON-RPC response for the cancelled `requestId`.

### 2. Head + Tail Truncation, Temp-File Spill & VM OOM Hard Caps (`options.rs`, `sandbox.rs`, `host_tools.rs`, `shell.rs`, `dts.rs`)
Amends [spec/0002](./0002-antigravity-codemode-plugin.md) **REQ-S05** and **REQ-T05**.

- **REQ-C04 (VM-Side Anti-OOM Output Hard Caps):**
  - Enforce hard host-tracked VM emission ceilings across `text()`, `image()`, and `console.*`:
    - Cumulative emitted text + base64 image characters MUST NOT exceed **16 MiB** (`16_777_216` characters).
    - Cumulative call count across `text()`, `image()`, and `console.*` MUST NOT exceed **100,000** calls.
  - Upon crossing either limit, immediately terminate the script with a `RangeError` (`error.kind = "script"`, `error.name = "RangeError"`). Termination MUST NOT be recoverable or suppressible by user `try/catch` blocks.

- **REQ-C05 (Head + Tail Output Budget Truncation & Temp-File Spill):**
  - Compute the character budget as `max_output_tokens * 4`.
  - Apply truncation to the merged user text payload (`text()` + `return` + `<console_output>`), keeping the structured header (`Script completed`/`Script failed`, `Wall time`), `Script error:`, and `Tool calls made before the failure (they are not undone):` intact outside the truncated region.
  - When merged user text exceeds the character budget:
    - If `max_output_tokens > 0`: retain the leading ~50% and trailing ~50% on valid UTF-8 character boundaries and insert `…<N> tokens truncated…` in the middle.
    - If `max_output_tokens == 0`: treat as a 0-token text budget—truncate all merged user text to the `…<N> tokens truncated…` summary and spill the complete text to disk.
    - Write the complete untruncated output to a unique file in the OS temp directory (`codemode-output-<id>.txt`) and append `[Full output: <path> (read with offset/limit)]` at the end.
    - If temp-file writing fails, degrade gracefully by appending an explicit write-failure reason notice (and populating `full_output_error`) without discarding the truncated main output.

- **REQ-C06 (Budget Default Adjustments & `tools.bash` 1 MiB Head+Tail Spill):**
  - Raise `DEFAULT_MAX_OUTPUT_TOKENS` in `options.rs` from `4_000` to `10_000` while retaining `DEFAULT_MAX_OUTPUT_TOKENS_CEILING = 32_000`, `CODEMODE_MAX_OUTPUT_TOKENS` / `CODEMODE_MAX_OUTPUT_TOKENS_CEILING` env overrides, and CLI `--max-output-tokens` overrides.
  - Allow `max_output_tokens == 0` in budget resolution (`0..=ceiling`) and MCP `tools/list` JSON Schema (`"minimum": 0`).
  - Raise `DEFAULT_MAX_BASH_OUTPUT_BYTES` in `host_tools.rs` / `shell.rs` from `256 KiB` to `1 MiB` (`1_048_576` bytes):
    - When combined `stdout`/`stderr` exceeds `1 MiB`, retain the first `512 KiB` and last `512 KiB` (head + tail, respecting UTF-8 boundaries, using bounded in-memory buffers so runaway processes cannot OOM the host) and stream the full output to an OS temp file (`codemode-bash-<id>.txt`).
    - Extend `BashOutput` (`shell.rs`) and `BashResult` (`dts.rs`, plus `plugins/codemode/skills/codemode/SKILL.md` and `plugins/codemode/agents/codemode.md`) with optional `full_output_path?: string` and `full_output_error?: string` (populated on truncation / spill failure).

### 3. Independent `console.*` Retention & `exit()` Early-Return Primitive (`sandbox.rs`, `dts.rs`)
Amends [spec/0002](./0002-antigravity-codemode-plugin.md) **REQ-S06**.

- **REQ-C07 (Independent `<console_output>` Preservation & `console.debug`):**
  - Add `console.debug` alongside `console.log`, `console.info`, `console.warn`, and `console.error`.
  - Whenever at least one `console.*` line is emitted—regardless of whether `text()`, `image()`, or `return` also produced output—ALWAYS append `<console_output>\n...\n</console_output>` after all normal output blocks.
  - Emit `(no output)` ONLY when there are zero text blocks, zero image blocks, and zero console lines.

- **REQ-C08 (Global `exit(): never` Early-Return Primitive):**
  - Expose global `exit(): never` in the sandbox prelude and declare it in `dts.rs` (and synced plugin docs).
  - Calling `exit()` from top-level code or any nested helper function MUST immediately terminate execution in a **success** state (`ok: true`, `error: None`), executing no subsequent statements and preserving all previously emitted `text()`, `image()`, and `console.*` outputs as well as recorded tool calls.
  - `exit()` MUST NOT be interceptable or suppressible by surrounding user `try/catch` blocks.

### 4. Stalled-Promise Deadlock Detection (`sandbox.rs`)
Refines [spec/0002](./0002-antigravity-codemode-plugin.md) **REQ-S04**.

- **REQ-C09 (Immediate Stalled-Promise Detection):**
  - Track the count of currently active host-side async tool calls (`pending_calls`).
  - Whenever the QuickJS microtask/job queue drains completely, the top-level script `Promise` remains unsettled (`Pending`), and `pending_calls == 0`, terminate execution immediately (target `< 100ms`, never waiting for `timeout_ms`) with a `script` error:
    `"The script is waiting on a promise that can never settle: no tool call is pending, and timers do not exist here."`
  - Preserve any partial output and tool calls recorded prior to entering the deadlock.

### 5. Built-In Prototype Lockdown & `tools` Typo-Suggestion Proxy (`sandbox.rs`)
Refines [spec/0002](./0002-antigravity-codemode-plugin.md) **REQ-S02**.

- **REQ-C10 (Intrinsic Capture, Prototype Lockdown & Override-Mistake Mitigation):**
  - Before evaluating user code (following Pi `prelude-source.ts` semantics), capture internal closure references (`JSON.stringify`, `JSON.parse`, `Promise.prototype.then`, `Error`, `TypeError`, `Object.freeze`, etc.) so bridge serialization and host-call unwrapping remain immune to user tampering.
  - Recursively freeze `globalThis`, built-in constructors/prototypes (including `Object.prototype`, `Array.prototype`, `Function.prototype`, `Promise.prototype`, `Error.prototype`, typed arrays, collections, etc.), and intrinsic iterator prototypes (`ArrayIterator`, `MapIterator`, `SetIterator`, `StringIterator`, `Generator`, `AsyncGenerator`, etc.).
  - Convert common subclass-assigned properties (`constructor`, `name`, `message`, `toString`, `valueOf`, `toJSON`) on frozen prototypes to override-safe accessors so legitimate subclassing (e.g., `class MyErr extends Error { constructor() { super("x"); this.name = "MyErr"; } }`) continues to work without triggering the JS override mistake, while mutating frozen prototypes directly (e.g., `Array.prototype.toJSON = ...`) throws `TypeError` under `"use strict"`.

- **REQ-C11 (`tools` Fuzzy-Match Typo-Suggestion Proxy):**
  - Wrap `tools` in a reusable `Proxy` helper (usable by future namespace objects as well):
    - Accessing an unknown string property performs normalized fuzzy matching against existing keys on the target and throws `TypeError: tools.<prop> does not exist. Did you mean tools.<bestMatch>?` (or `TypeError: tools.<prop> does not exist.` when no close candidate exists).
    - Pass through `in` (`has` trap), `then`, `toJSON`, and `Symbol` property accesses without throwing so `Promise` assimilation, `JSON.stringify`, and JS runtime introspection behave normally.

### 6. Strict `// @options:` Validation, 1:1 Line-Number Alignment & Microtask Interrupt Hardening (`options.rs`, `transpile.rs`, `sandbox.rs`)
Amends [spec/0002](./0002-antigravity-codemode-plugin.md) **REQ-S03** and **REQ-S05**.

- **REQ-C12 (Strict First-Line `// @options:` Pragma & Empty-Script Validation):**
  - Recognize `// @options:` ONLY on **line 1** (leading horizontal whitespace on line 1 allowed).
  - If a `// @options:` directive appears on line 2 or later, reject before compilation with an explicit error stating it must appear on line 1.
  - Reject unknown JSON fields in `// @options:`, non-positive or non-integer `timeout_ms` (`<= 0`, floats, strings, nulls, booleans), negative or non-integer `max_output_tokens` (`< 0`, floats, strings, nulls, booleans), and empty scripts (whitespace-only or containing only a line-1 `// @options:` pragma with no script body).

- **REQ-C13 (Exact 1:1 User Line-Number Alignment):**
  - Replace a parsed line-1 `// @options:` line with an empty line before parsing/transpiling so line indices are never shifted by pragma stripping.
  - Ensure both compile/transpile diagnostics (`transpile.rs`) AND QuickJS runtime exception stack traces (`sandbox.rs`) align 1:1 with the user's original input line numbers—including scripts with TypeScript `interface`/`type` blocks stripped by `oxc_codegen` and `"use strict"` async IIFE wrapping.

- **REQ-C14 (Batched Microtask Interrupt Hardening & 256 MiB Default QuickJS Heap):**
  - Poll deadline and cancellation state in bounded batches inside the QuickJS async job execution loop so tight microtask loops (`while (true) { await Promise.resolve(); }`) terminate reliably within `timeout_ms` (and promptly on cancellation) without relying solely on QuickJS opcode interrupt counters.
  - Raise `DEFAULT_MEMORY_LIMIT_BYTES` in `options.rs` from `64 MiB` to `256 MiB` (`256 * 1024 * 1024`), preserving `CODEMODE_MEMORY_LIMIT_MB` override support.

## Solution

All six P0 capabilities remain localized inside `crates/codemode-cli` (plus synchronized TypeScript `.d.ts` documentation in `plugins/codemode/`), preserving `toolbox`'s standalone Rust + embedded QuickJS single-binary architecture ([ADR-0001](../adr/0001-rust-embedded-quickjs-codemode-distribution.md)):

1. **Strict Options, Line Mapping & Strict-Mode Transpiler (`options.rs`, `transpile.rs`):**
   - Enforce line-1-only `// @options:` detection, scan remaining lines for misplaced `// @options:` pragmas, validate JSON manually (or via strict `serde` struct with `deny_unknown_fields` + integer range checks: `timeout_ms >= 1`, `max_output_tokens >= 0`), and reject empty bodies after blanking line 1.
   - Update `DEFAULT_MAX_OUTPUT_TOKENS = 10_000`, `DEFAULT_MEMORY_LIMIT_BYTES = 256 * 1024 * 1024`, and `BudgetCeilings::resolve` (`max_output_tokens` clamped to `0..=ceiling`).
   - Implement Head + Tail UTF-8-safe truncation (`truncate_head_tail`) with temp-file spill (`codemode-output-<id>.txt`) and graceful fallback on I/O failure.
   - Wrap user code in `"use strict"` async IIFE inside `transpile.rs`, generate an `oxc_codegen` source map alongside the transpiled JS, and expose a line-remapping helper so QuickJS stack frames (`at ... (codemode.js:<line>:<col>)`) map 1:1 back to original user line numbers.

2. **Hardened QuickJS Sandbox Engine (`sandbox.rs`):**
   - Replace `Result<ExecutionResult, SandboxError>` with unified `ExecutionResult` + `StructuredError { kind, name, message, stack }` + `NestedCallRecord { name, status, duration_ms }`.
   - Maintain shared host state: `Collector` (with 16 MiB char and 100k call hard caps), `pending_calls: Arc<AtomicUsize>`, call ledger `Mutex<Vec<NestedCallRecord>>`, `exited: Arc<AtomicBool>`, `cap_exceeded: Arc<Mutex<Option<String>>>`, `timed_out: Arc<AtomicBool>`, and optional `cancel: Option<Arc<AtomicBool>>`.
   - Drive QuickJS execution via an explicit batched job-pumping loop (combining `ctx.execute_pending_job()`, deadline/cancel checks, and pending host future wakeup notifications) so:
     - Tight `while (true) { await Promise.resolve(); }` loops interrupt reliably on deadline/cancel.
     - Drained job queue + `PromiseState::Pending` + `pending_calls == 0` immediately triggers the stalled-promise error (`< 100ms`).
     - `exit()` and VM output-cap `RangeError` latch host flags and trigger QuickJS's uncatchable interrupt mechanism so user `try/catch` cannot intercept or recover from them.
   - Upgrade the JS prelude in `install_host_bridge` with Pi-style intrinsic capture, recursive lockdown of `globalThis`/prototypes/iterator prototypes with override-safe accessors (`constructor`, `name`, `message`, `toString`, `valueOf`, `toJSON`), `console.debug`, `exit()`, and a reusable typo-suggesting `Proxy` wrapper around `tools`.

3. **Bounded Streaming `tools.bash` Spill & Updated `.d.ts` (`host_tools.rs`, `shell.rs`, `dts.rs`, `plugins/codemode/`):**
   - Raise `DEFAULT_MAX_BASH_OUTPUT_BYTES` to `1 MiB`; replace head-only `read_bounded` in `shell.rs` with head (512 KiB) + ring-buffer tail (512 KiB) capture plus on-overflow streaming spill to `codemode-bash-<id>.txt`, returning `full_output_path` / `full_output_error` on `BashOutput`.
   - Pass the sandbox cancellation flag into `shell::run_bash` so cancelled executions kill child process trees immediately.
   - Update `dts.rs`, `plugins/codemode/skills/codemode/SKILL.md`, and `plugins/codemode/agents/codemode.md` with `exit(): never`, `console.debug`, `BashResult.full_output_path` / `full_output_error`, and the updated `10000` default `max_output_tokens`.

4. **Shared Result Formatter, CLI Exit Contract & Async MCP Cancellation (`sandbox.rs`, `mcp.rs`, `lib.rs`):**
   - Implement a shared formatting helper converting `ExecutionResult` into Pi-style text (`Script completed`/`Script failed`, `Wall time`, `Output:`, `==> text N/M <==`, `<console_output>`, truncation + spill path, `Script error:`, `Tool calls made before the failure (they are not undone):`) plus preserved image blocks.
   - Update `lib.rs::run_exec` to emit structured JSON (`--json`) or formatted text (plain mode) to `stdout` on both success and failure, exiting non-zero when `!result.ok`.
   - Upgrade `mcp.rs::run_stdio` to spawn async `tools/call` tasks with per-request `Arc<AtomicBool>` cancel tokens, an `mpsc` serialized `stdout` writer, and `notifications/cancelled` handling (suppressing responses for cancelled requests per MCP 2025-03-26).

### Seams

| Seam | Connects | Expects | Provides |
| --- | --- | --- | --- |
| Options & Transpile Pipeline | `sandbox.rs` → `options.rs`, `transpile.rs` | Raw user script string + `BudgetCeilings` + explicit overrides | Validated `ExecutionBudgets`, line-1-blanked `"use strict"` async-IIFE JS, and source-map line mapper (or `StructuredError` with exact user line) |
| Sandbox Prelude & Lockdown Bridge | QuickJS User Script ↔ `sandbox.rs` Host Bridge | Strict-mode JS calls to `tools.*`, `text()`, `image()`, `console.*`, `exit()` | Immutable intrinsics/prototypes with override-safe accessors, fuzzy-matched `tools` Proxy, 16 MiB/100k uncatchable caps, uncatchable `exit()`, and tracked `pending_calls` / `NestedCallRecord` ledger |
| Async Job & Stall/Cancel Loop | `sandbox.rs` Tokio driver ↔ `rquickjs::AsyncRuntime` & `shell.rs` | `deadline`, optional `Arc<AtomicBool>` cancel token, `pending_calls` counter | Bounded-batch microtask deadline/cancel polling, `< 100ms` stalled-promise detection, and immediate child-process tree termination on cancel/timeout |
| Output Budget & Spill Engine | `sandbox.rs` / `shell.rs` → `options.rs` & OS Temp Dir | Merged text + `max_output_tokens` (or bash stream + 1 MiB limit) | Head+Tail UTF-8-safe truncated text with `…N tokens truncated…`, temp-file path (`[Full output: <path> (read with offset/limit)]` or `full_output_path`), or graceful `full_output_error` |
| Unified Result Presentation & MCP Cancellation | `mcp.rs` & `lib.rs` ← `sandbox.rs` | `ExecutionResult` + incoming JSON-RPC stream (`tools/call`, `notifications/cancelled`) | Pi-style structured text + image blocks (`isError: !ok`) for MCP/CLI, structured JSON for `exec --json`, non-zero CLI exit on `!ok`, and MCP 2025-03-26 response suppression on cancelled requests |

## End-to-End Tests

### 1. Failure Partial-Output Preservation & Nested Call Ledger (P0-1)
- **Given:** A clean temporary workspace.
- **When:** `codemode mcp` (`tools/call`) and `codemode exec` execute a script that runs `await tools.write({ path: "a.txt", content: "hi" })`, calls `text("step 1")`, and then executes `throw new Error("boom")`.
- **Then:** MCP returns `isError: true` with formatted text containing `Script failed`, `Wall time`, `step 1`, `Script error:` with `Error: boom` and 1:1 user stack line number, and `Tool calls made before the failure (they are not undone):` listing `write` (`ok`); `codemode exec` exits non-zero while still emitting the full formatted report (or structured `ExecutionResult` JSON under `--json`); `a.txt` remains written on disk.

### 2. Head + Tail Truncation, Temp-File Spill, `max_output_tokens: 0` & Bash 1 MiB Spill (P0-2)
- **Given:** Scripts producing (a) 100 KB of text with `HEAD_MARKER` at the start and `TAIL_MARKER` at the end under `// @options: {"max_output_tokens": 200}`, (b) text under `// @options: {"max_output_tokens": 0}`, (c) > 16 MiB or > 100,000 `text()` calls inside `try { ... } catch {}`, and (d) a `tools.bash` command outputting > 1 MiB with distinct head and tail markers.
- **Then:** (a) Output contains both `HEAD_MARKER` and `TAIL_MARKER`, `…<N> tokens truncated…`, and `[Full output: <path> (read with offset/limit)]` pointing to an existing readable file containing the full 100 KB; (b) `max_output_tokens: 0` truncates all text and spills the full output to disk; (c) VM hard cap aborts with uncatchable `RangeError` (`isError: true`); (d) `tools.bash` returns `truncated: true`, head + tail markers in `output`, and a readable `full_output_path`.

### 3. Independent `console.*` Output & Uncatchable `exit()` Early Return (P0-3)
- **Given:** (a) A script running `console.debug("d"); console.log("dbg"); text("ok"); return 42;`, and (b) a script calling `exit()` inside a nested helper wrapped in `try { helper(); } catch { text("bad"); } text("after");`.
- **Then:** (a) Returns `isError: false` with `==> text 1/2 <==` (`ok`), `==> text 2/2 <==` (`42`), and `<console_output>` containing `dbg` and `d`; (b) returns `isError: false` preserving outputs emitted before `exit()`, while neither `"bad"` nor `"after"` executes.

### 4. Stalled-Promise Deadlock Instant Detection (P0-4)
- **Given:** A script executing `text("before"); await new Promise(() => {});` with `// @options: {"timeout_ms": 10000}`.
- **When:** Executed via `codemode exec` and `codemode mcp`.
- **Then:** Fails in `< 100ms` (well below `timeout_ms`) with `error.kind == "script"`, message `"The script is waiting on a promise that can never settle: no tool call is pending, and timers do not exist here."`, and preserves `"before"` in partial output.

### 5. Prototype Lockdown, Override-Mistake Compatibility & `tools` Typo Proxy (P0-5)
- **Given:** Scripts attempting (a) `Array.prototype.toJSON = () => "hacked"`, (b) `class MyErr extends Error { constructor(m: string) { super(m); this.name = "MyErr"; } } return new MyErr("ok").name;`, and (c) `await (tools as any).readFile({ path: "x" })` plus `"read" in tools` and `Promise.resolve(tools)`.
- **Then:** (a) Fails with `TypeError`; (b) succeeds returning `"MyErr"`; (c) `tools.readFile` fails with `TypeError` containing `tools.readFile does not exist. Did you mean tools.read?`, while `"read" in tools` and `Promise.resolve(tools)` succeed.

### 6. Strict `// @options:`, 1:1 Line Numbers, Microtask Timeout & MCP Cancellation (P0-6 + A3)
- **Given:** (a) Scripts with `// @options:` on line 3, unknown key `{"foo": 1}`, `timeout_ms: 0`, `max_output_tokens: -1`, or empty body after line-1 options; (b) a TypeScript script with a multi-line `interface` block and `throw new Error("boom")` on line 10; (c) `while (true) { await Promise.resolve(); }` with `// @options: {"timeout_ms": 150}`; (d) a long-running MCP `tools/call` cancelled via `notifications/cancelled`.
- **Then:** (a) All rejected before compilation with clear errors; (b) runtime stack trace reports line `10`; (c) interrupts reliably near `150ms` with `error.kind == "timeout"`; (d) MCP cancels execution promptly, kills any active bash child process, emits no JSON-RPC response for the cancelled `requestId`, and remains healthy for subsequent requests.

## Decisions

- **Choice (`max_output_tokens: 0` & Defaults — A1):** `max_output_tokens: 0` represents a 0-token text budget (all merged user text is truncated to the `…N tokens truncated…` notice and spilled to a temp file); raise default to `10_000` while keeping ceiling at `32_000` (both env/CLI overridable).
  - **Reason/source:** Settled in Round 1 A1 to resolve the boundary between P0-6's rejection of negative integers (`>= 0`) and Pi's spill-file truncation semantics.
- **Choice (`ExecutionResult` vs Formatted Output Contract — A2):** Keep structured fields (`ok`, `wall_time_ms`, `blocks`, `console_lines`, `calls`, `error`, spill metadata) on `ExecutionResult` for `codemode exec --json` and Rust callers; share one Pi-style formatted text renderer between `codemode mcp` and plain-text `codemode exec`; on failure `codemode exec` prints the full output/JSON to `stdout` and exits non-zero.
  - **Reason/source:** Settled in Round 1 A2 to preserve machine-readability for `--json` while giving both MCP models and interactive CLI users full post-mortem observability on failure.
- **Choice (Full Cancellation & Non-Blocking MCP Dispatch — A3):** Wire cooperative cancellation across `sandbox.rs`, `shell.rs`, and the microtask loop AND upgrade `mcp.rs::run_stdio` to non-blocking async dispatch supporting MCP 2025-03-26 `notifications/cancelled`.
  - **Reason/source:** Settled in Round 1 A3; aligns `codemode` MCP cancellation with the repository's established pattern in [spec/0005](./0005-hashline-p1-robustness-experience.md) and exercises the P0-1 `aborted` error category end-to-end.
- **Choice (No `CONTEXT.md` or ADR Modifications — A4):** Keep `.grimoire/CONTEXT.md` and `.grimoire/adr/` untouched; persist this P0 scope strictly in `.grimoire/spec/0007-*` and `.grimoire/ticket/0007-*`.
  - **Reason/source:** Settled in Round 1 A4; [ADR-0001](../adr/0001-rust-embedded-quickjs-codemode-distribution.md) and [CONTEXT.md](../CONTEXT.md) remain accurate without architectural revision.

### Explicit Assumptions (Reversible)
- **Error footer outside truncation budget:** Head+Tail `max_output_tokens` truncation applies only to merged user output (`text()` + `return` + `<console_output>`), keeping the header, `Script error:`, and `Tool calls made before the failure (they are not undone):` untruncated.
- **Console-only output omits `(no output)`:** When only `console.*` output is emitted, `<console_output>...</console_output>` is emitted without prepending `(no output)`.
- **Uncatchable `exit()` and VM hard cap:** Implemented via host latch flags + QuickJS uncatchable interrupt so user `try/catch` cannot intercept `exit()` or suppress the 16 MiB / 100k `RangeError`.
- **Plugin documentation sync:** Updating `dts.rs` (`exit()`, `console.debug`, `BashResult.full_output_path`/`full_output_error`, `max_output_tokens: 10000`) also syncs `plugins/codemode/skills/codemode/SKILL.md` and `plugins/codemode/agents/codemode.md`.
- **Bounded RAM during `tools.bash` spill:** Streaming full bash output to a temp file upon exceeding 1 MiB while keeping only 512 KiB head + 512 KiB tail in RAM avoids host OOM on unbounded child output.

## Test Plan

- **Unit tests (`crates/codemode-cli/src/`):**
  - `options.rs`: line-1 vs line-N `// @options:`, unknown fields, invalid/negative/zero bounds, empty scripts, UTF-8 Head+Tail truncation (`max_output_tokens > 0` and `== 0`), temp-file spill & write-error fallback, new `10_000` token / `256 MiB` heap defaults.
  - `transpile.rs`: `"use strict"` injection, blanked line-1 preservation, 1:1 syntax/transform error line numbers, and source-map remapping across stripped TS `interface`/`type` declarations.
  - `sandbox.rs`: unified `ExecutionResult` on success/error/timeout/abort, partial output + nested call ledger (`ok`/`error`/`cancelled`), multi-block `==> text N/M <==` & `<console_output>` formatting, `console.debug`, uncatchable `exit()`, 16 MiB / 100k uncatchable `RangeError`, `< 100ms` stalled-promise detection, prototype lockdown + `Error` subclass `this.name` override safety, `tools` Proxy fuzzy suggestions + `in`/`then`/`toJSON` passthrough, batched microtask loop interruption, and 1:1 runtime stack line numbers.
  - `shell.rs`: 1 MiB head (512 KiB) + tail (512 KiB) truncation, streaming temp-file spill (`full_output_path`), and cancellation-triggered process-tree kill.
  - `mcp.rs`: `isError` + structured header formatting, `max_output_tokens` schema `minimum: 0`, concurrent `ping` / `notifications/cancelled` handling, and suppressed response on cancelled `requestId`.
- **Integration tests (`crates/codemode-cli/tests/integration.rs`):**
  - Update existing CLI/MCP assertions for the new structured header format while preserving all prior invariants (no context tax, isolation, root restriction, plugin install/hook).
  - Add end-to-end subprocess coverage for all 6 scenarios above (`cargo test -p codemode-cli` and `cargo clippy -p codemode-cli --all-targets`).

## Out of Scope

- P1 features such as persistent cross-call `storeWrites` / key-value store state (referenced only as future compatibility for `exit()`).
- P2 namespace tool extensions beyond ensuring the `tools` typo-suggestion `Proxy` helper is reusable for namespace objects.
- External MCP server proxying or OS-level `tools.bash` sandboxing (remain out of scope per [spec/0002](./0002-antigravity-codemode-plugin.md)).
- Automatic background GC/sweeper daemon for OS temp-directory spill files (temp files follow OS temp cleanup conventions).

## Future Evolution

- **P1 Store Integration:** When P1 introduces `storeWrites`, `exit()` and `ExecutionResult` can carry store-write summaries using the same unified result envelope established here.
- **P2 Namespaced Tool Proxies:** Reuse the `sandbox.rs` typo-suggestion `Proxy` factory directly on P2 namespace sub-objects (`tools.<namespace>.*`).
