# CodeMode P1: Cross-Call State, Image Validation & Spill, Cancellation Reaping & Concurrency Admission

**Spec ID:** 0008
**Status:** Implemented
**Date:** 2026-12-02
**Sources:** User request (`/grimoire-refine` P1-1 through P1-3) and Round 1 settled decisions (A1–A4); amends and extends [0002-antigravity-codemode-plugin.md](./0002-antigravity-codemode-plugin.md) and [0007-codemode-p0-correctness-sandbox-hardening.md](./0007-codemode-p0-correctness-sandbox-hardening.md); aligned with [ADR-0001](../adr/0001-rust-embedded-quickjs-codemode-distribution.md), [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md), and [CONTEXT.md](../CONTEXT.md); verified against `crates/codemode-cli/Cargo.toml`, `crates/codemode-cli/src/{cli.rs,dts.rs,host_tools.rs,lib.rs,mcp.rs,options.rs,sandbox.rs,shell.rs}`, and `plugins/codemode/{skills/codemode/SKILL.md,agents/codemode.md}`.

## Requirements

### 1. Cross-Call Synchronous KV Store (`store` / `load`) (`store.rs`, `sandbox.rs`, `mcp.rs`, `cli.rs`, `lib.rs`)

- **REQ-P1-01 (Sandbox `store` / `load` API & Copy Semantics):**
  - Inject two synchronous global functions into QuickJS (locked down alongside existing globals by the prelude):
    - `store(key: string, value: unknown): void`
    - `load(key: string): unknown`
  - `load(key)` returns `undefined` when `key` is absent, or a freshly deserialized JSON clone when present so mutating the returned object/array never mutates the underlying store.
  - `store(key, undefined)` deletes `key` from the staged state; subsequent `load(key)` within the same script immediately observes `undefined` (read-your-own-writes within a script).
  - Input validation:
    - Non-string `key` passed to `store` or `load` throws a JS `TypeError`.
    - Values that fail `JSON.stringify` (e.g., circular references, `BigInt`) or produce `undefined` without `value === undefined` (e.g., top-level `function` or `symbol`) throw a JS `TypeError` rather than silently deleting the key.

- **REQ-P1-02 (Pi-Parity Size Ceilings & `RangeError` Contract):**
  - Enforce hard size caps aligned with Pi CodeMode:
    - Single serialized JSON value length ≤ `262_144` characters (`256 KiB` in UTF-16 code units / chars).
    - Aggregate store size across all stored entries (`sum(key.length + value_json.length)`) ≤ `1_048_576` characters (`1 MiB`).
  - Exceeding either limit throws a JS `RangeError` with actionable guidance not to store large payloads or images in the KV store (e.g., use files or `image()` instead) and leaves the staged store unchanged.

- **REQ-P1-03 (Atomic Commit-on-Success & Concurrent Merge Semantics):**
  - Each script execution starts from a consistent snapshot of the store and accumulates mutations into a per-execution delta (`storeWrites: { set, delete }`).
  - Staged writes commit atomically **only** when `ExecutionResult.ok == true` (including clean early termination via `exit()`).
  - If the script fails (`script` error, `timeout`, `aborted`, `sandbox` error, or VM output-cap breach), all staged writes are discarded and prior store state remains untouched.
  - Under concurrent `codemode mcp` execution, commits apply the script's `{ set, delete }` delta onto the current shared store under synchronization (last-writer-wins per key, preserving disjoint keys written by sibling scripts) and re-validate the `1_048_576`-char aggregate cap against the post-merge state. If the merged state would exceed the `1 MiB` ceiling, the commit is rejected without mutating the store and the execution fails with a `RangeError` (`ErrorKind::Script`).

- **REQ-P1-04 (In-Memory Session Store & Atomic JSON File Persistence):**
  - `codemode mcp`: defaults to an in-memory store scoped to the MCP server process lifetime; optionally accepts `--store-file <path>` or `CODEMODE_STORE_FILE` environment variable (CLI flag takes precedence over env var).
  - `codemode exec`: accepts `--store-file <path>` (and respects `CODEMODE_STORE_FILE`, CLI flag taking precedence) so separate CLI invocations can share state; without either, uses an ephemeral in-memory store for that single run.
  - Persistence format (Decision A1): single atomic JSON file (no SQLite / `rusqlite` dependency). Writes serialize to a sibling temporary file in the same directory and atomically rename into place (creating missing parent directories when needed). On file-backed commits, reload-and-merge with the on-disk JSON file (if present) before re-checking the `1 MiB` cap and atomically replacing it. A missing store file initializes as an empty store; a malformed/corrupted store file returns an explicit error instead of silently overwriting data.

### 2. Multi-Format `image()`, Magic-Byte Validation & Deduped Temp Spill (`sandbox.rs`, `host_tools.rs`, `mcp.rs`, `lib.rs`)

- **REQ-P1-05 (Unified 5-Format Input Support + Legacy 2-Arg Compatibility):**
  - `image(...)` accepts all of the following inputs (Decision A2):
    1. Base64 `data:` URI string (`data:<declared-mime>;base64,<payload>`) — explicitly reject `http://` and `https://` URLs with a JS `TypeError`.
    2. `{ image_url: string }` — accepts a base64 `data:` URI; rejects `http://`, `https://`, or non-`data:` values with a JS `TypeError`.
    3. MCP / Pi image block `{ type: "image", data: string, mimeType?: string }`.
    4. Local `ReadResult` image object `{ kind: "image", data_base64: string, mime_type?: string }`.
    5. Local file path string — resolved via `HostContext` (preserving `--restrict-root` containment) and read via `host_tools::read_file`.
    6. Legacy 2-argument form `image(base64String, mimeType)` — preserved for backwards compatibility, subject to the exact same base64 + magic-byte validation (ignoring declared `mimeType`).
  - Any unrecognized input shape throws a JS `TypeError`.

- **REQ-P1-06 (Strict Base64 Validation & Magic-Byte MIME Detection):**
  - Strip ASCII whitespace (`' '`, `'\t'`, `'\r'`, `'\n'`) from base64 strings and validate strict standard base64 decoding.
  - Detect the true image MIME type exclusively from decoded byte magic headers (reusing `host_tools::detect_image_mime`):
    - PNG (`\x89PNG\r\n\x1a\n` → `image/png`)
    - JPEG (`\xFF\xD8\xFF` → `image/jpeg`)
    - GIF (`GIF87a` / `GIF89a` → `image/gif`)
    - WebP (`RIFF....WEBP` → `image/webp`)
  - Ignore any untrusted caller-declared `mimeType` / `mime_type` / `data:` header MIME; emit the detected magic-byte MIME and canonical whitespace-free base64.
  - Reject invalid base64 or unsupported/spoofed formats (e.g., text or fake PNG base64) with a clear JS `TypeError`.

- **REQ-P1-07 (Typed Host-Bridge Error Propagation):**
  - Extend the QuickJS host-bridge error envelope (`sandbox.rs`) so host rejections can specify the JS error constructor (`Error`, `TypeError`, `RangeError`), ensuring `store`/`load` violations throw genuine JS `RangeError`/`TypeError` instances and `image()` rejections throw genuine JS `TypeError` instances.

- **REQ-P1-08 (Uniform Temp-File Spill, Content Deduplication & Graceful Degradation):**
  - Spill **all** emitted `image()` outputs (regardless of input format, including local file paths per Decision A2) into the OS temporary directory using a deterministic content-addressed filename derived from SHA-256 of the decoded image bytes and the detected format extension (e.g., `codemode-image-<sha256-hex-16>.<ext>`).
  - Deduplicate identical image bytes: if the content-addressed file already exists on disk, reuse it without rewriting.
  - Attach path/size metadata (`saved_path: Option<String>`, `save_error: Option<String>`, `byte_length: usize`) to `OutputBlock::Image`.
  - In MCP `tools/call` responses, immediately **before** each `{ "type": "image", "data", "mimeType" }` content block, emit a text block:
    - On spill success: `[Image saved to <path> (<mime>, <human-size>)]`
    - On spill failure: `[Image could not be saved: <reason>]` while **preserving** the `{ "type": "image", ... }` block (graceful degradation).
  - In plain-text `codemode exec`, emit the saved-path (or save-error) line alongside each image summary; in `codemode exec --json`, include `saved_path`, `save_error`, and `byte_length` on `OutputBlock::Image`.

### 3. Event-Driven Cancellation, Unawaited Subprocess Reaping & FIFO Concurrency Admission (`mcp.rs`, `sandbox.rs`, `shell.rs`, `cli.rs`)

- **REQ-P1-09 (Event-Driven Hierarchical Cancellation):**
  - Replace the 10–15ms `AtomicBool` sleep-polling loops in `sandbox.rs` and `shell.rs` with an event-driven cooperative cancellation token (`CancelToken`, e.g., `AtomicBool` + `tokio::sync::Notify` supporting child tokens linked to a parent external token).
  - Each `tools/call` request registers its request-scoped token in `mcp.rs`; each `sandbox::execute` creates an execution-scoped child token linked to the external token. Cancelling the parent immediately wakes the QuickJS async event loop and all active child host tasks (`shell::run_bash_with_cancel`).

- **REQ-P1-10 (Deterministic Reaping of Unawaited Nested Calls):**
  - Track every spawned host-tool task (`JoinHandle`) inside `SandboxState`.
  - Whenever a script finishes normally, calls `exit()`, throws, times out, or is externally cancelled:
    1. Immediately trigger the execution-scoped child `CancelToken`.
    2. Finalize the `CallLedger` so any still-running nested calls (including unawaited `tools.bash(...)` invocations) are recorded as `CallStatus::Cancelled`.
    3. Await completion of all spawned host-tool tasks (ensuring `kill_process_tree` finishes killing Unix process groups / Windows process trees) before `sandbox::execute` returns `ExecutionResult` and before MCP releases the concurrency permit. Apply a bounded safety grace timeout on task draining so a stuck OS call cannot deadlock shutdown.

- **REQ-P1-11 (MCP Cancellation Response Semantics — Aligned with Spec 0007):**
  - Per Decision A3 and [spec/0007](./0007-codemode-p0-correctness-sandbox-hardening.md) (`REQ-C03`), `codemode mcp` continues to suppress the JSON-RPC response per MCP 2025-03-26 when `notifications/cancelled` arrives for a queued or in-flight `tools/call`.
  - Internally, `sandbox::execute` returns `ExecutionResult { ok: false, error: Some(StructuredError { kind: ErrorKind::Aborted, ... }), ... }` within `< 1s` after all child process trees are confirmed reaped.

- **REQ-P1-12 (FIFO Concurrency Admission Control):**
  - Bound concurrent script executions in `codemode mcp` with a configurable worker-slot ceiling:
    - CLI flag: `--max-concurrent <N>` on `codemode mcp`.
    - Environment variable fallback: `CODEMODE_MAX_CONCURRENT`.
    - Precedence: `--max-concurrent` > `CODEMODE_MAX_CONCURRENT` > default `4` (Decision A3). Invalid or `< 1` values produce a clear startup configuration error.
  - Enforce strict **FIFO** admission order (e.g., via `tokio::sync::Semaphore`).
  - Budget accounting during queue wait (Decision A3):
    - Resolve the request's `timeout_ms` budget before waiting for a slot (accounting for explicit `timeout_ms`, first-line `// @options:`, and server ceiling).
    - Queue wait time counts against that `timeout_ms` deadline.
    - If the deadline expires while queued, return a `tools/call` failure (`isError: true`, `ErrorKind::Timeout` report mentioning concurrency queue wait timeout) without launching QuickJS.
    - If `notifications/cancelled` arrives while queued, immediately cancel the waiter without consuming a slot, remove it from `in_flight`, and suppress the JSON-RPC response.
    - Once a permit is acquired, pass the remaining deadline budget to `sandbox::execute` and hold the permit until `sandbox::execute` finishes (including subprocess reaping and store commit).

### 4. Type Contract & Plugin Documentation Sync (`dts.rs`, `mcp.rs`, `plugins/codemode/`)

- **REQ-P1-13 (Documentation & Schema Parity):**
  - Update `CODEMODE_DTS` in `crates/codemode-cli/src/dts.rs`, MCP `tools/list` description in `crates/codemode-cli/src/mcp.rs`, `plugins/codemode/skills/codemode/SKILL.md`, and `plugins/codemode/agents/codemode.md` to declare:
    - `store(key: string, value: unknown): void` and `load(key: string): unknown`
    - Expanded `image(...)` input union (`string`, `{ image_url: string }`, `{ type: "image"; data: string; mimeType?: string }`, `{ kind?: "image"; data_base64: string; mime_type?: string }`, plus `(base64: string, mimeType: string)`)
    - Key behavioral contracts (atomic commit-on-success, size caps, magic-byte validation).

## Solution

1. **Dedicated KV Store Module (`crates/codemode-cli/src/store.rs`, `cli.rs`, `lib.rs`):**
   - Introduce `StoreBackend` (in-memory `Arc<Mutex<BTreeMap<String, String>>>` + optional `PathBuf` JSON persistence) and `StoreSession` (execution-scoped snapshot + `set`/`delete` delta with UTF-16/char size validation against `262_144` / `1_048_576`).
   - Add `sha2` (already in workspace `Cargo.toml`) to `crates/codemode-cli/Cargo.toml` for image spill hashing; keep zero new native/C dependencies.
   - Add `--store-file <path>` to `ExecArgs` and `McpArgs` (with `CODEMODE_STORE_FILE` fallback) and `--max-concurrent <N>` to `McpArgs` (with `CODEMODE_MAX_CONCURRENT` fallback).
   - Provide `CancelToken` (lightweight event-driven cancellation primitive using `AtomicBool` + `tokio::sync::Notify` with parent→child linking) shared across `mcp.rs`, `sandbox.rs`, and `shell.rs` (no new external crate required unless desired).

2. **QuickJS Host Bridge Extensions (`crates/codemode-cli/src/sandbox.rs`, `host_tools.rs`):**
   - Extend host-bridge JSON error envelopes with an optional `errorType` (`"TypeError" | "RangeError" | "Error"`) mapped to captured intrinsic constructors (`_TypeError`, `_RangeError`, `_Error`) in the locked-down JS prelude.
   - Inject synchronous `__cm_store_get` / `__cm_store_set` / `__cm_store_delete` primitives wrapped by `globalThis.store` and `globalThis.load` (performing `JSON.stringify` / `JSON.parse` with captured `_jsonStringify` / `_jsonParse` inside JS so `load()` always yields a fresh clone and circular/`BigInt`/non-JSON values raise native `TypeError`).
   - Commit `StoreSession` deltas via `StoreBackend::commit(...)` strictly when `ok == true` before finalizing `ExecutionResult`; surface post-merge cap overflow as a clean `ErrorKind::Script` `RangeError` failure.
   - Upgrade `handle_emit_image` to dispatch across all 5 input formats + legacy 2-arg form, strip whitespace and strictly base64-decode, invoke `host_tools::detect_image_mime`, compute SHA-256 hex prefix, spill atomically/deduped to `std::env::temp_dir()`, and store `saved_path` / `save_error` / `byte_length` on `OutputBlock::Image`.

3. **Deterministic Subprocess Reaping & Event-Driven Cancellation (`sandbox.rs`, `shell.rs`):**
   - Replace `Option<Arc<AtomicBool>>` with `CancelToken` across `ExecuteRequest`, `SandboxState`, and `shell::run_bash_with_cancel`.
   - Record spawned host-tool `JoinHandle`s in `SandboxState`; after the QuickJS blocking task finishes, flip the execution child `CancelToken`, finalize the `CallLedger`, and await all tracked host-tool tasks (bounded by a short safety timeout) so `kill_process_tree` completes before `sandbox::execute` returns.

4. **FIFO Concurrency Admission & MCP Image Formatting (`mcp.rs`, `lib.rs`, `dts.rs`, `plugins/codemode/`):**
   - Hold an `Arc<Semaphore>` (size = configured `max_concurrent`, default 4) and `Arc<StoreBackend>` inside `McpServerConfig`.
   - In `mcp.rs`, before launching `sandbox::execute`, parse the effective `timeout_ms` budget and `tokio::select!` across `semaphore.acquire_owned()`, `cancel_token.cancelled()`, and the deadline timer; pass the remaining timeout to `sandbox::execute` and drop the permit only after execution and reaping finish.
   - In `mcp.rs`, emit the `[Image saved to ...]` (or `[Image could not be saved: ...]`) text block immediately before each `{ "type": "image", ... }` block in the MCP `content` array.
   - Sync `dts.rs`, `mcp.rs`, `SKILL.md`, and `codemode.md`.

### Seams

| Seam | Connects | Expects | Provides |
| --- | --- | --- | --- |
| KV Store & Atomic Persistence | `sandbox.rs`, `mcp.rs`, `lib.rs` → `store.rs` | Snapshot request, staged `{ set, delete }` delta, optional `--store-file` path | Copy-isolated snapshots, 256 KiB / 1 MiB enforcement, concurrent delta merge, atomic JSON file persistence |
| Typed Host Bridge | QuickJS Prelude ↔ `sandbox.rs` | Calls to `store()`, `load()`, `image()`, `tools.*` | Native JS `TypeError` / `RangeError` / `Error` propagation without breaking prototype lockdown |
| Image Validation & Spill Pipeline | `sandbox.rs` → `host_tools.rs` & OS Temp Dir | Any of the 5 `image()` input forms or legacy `(base64, mimeType)` | Magic-byte-verified `(canonical_base64, real_mime, byte_length)` + SHA-256 content-deduped temp file path (or graceful degrade error) |
| Hierarchical Cancellation & Task Reaping | `mcp.rs` → `sandbox.rs` → `shell.rs` | Request-scoped `CancelToken` & tracked host-tool `JoinHandle`s | Zero-polling cancellation wakeup, deterministic `kill_process_tree` completion before return, `cancelled` ledger recording |
| FIFO Worker Admission | `mcp.rs` dispatch → `Semaphore` & `sandbox::execute` | `max_concurrent` ceiling, request `timeout_ms`, `CancelToken` | Strict FIFO execution admission, queue-wait timeout enforcement, immediate dequeue on cancel |

## End-to-End Tests

### 1. Cross-Call `store` / `load` Persistence & Atomic Rollback (P1-1)
- **Given:** A running `codemode mcp` session (in-memory) and two sequential `codemode exec --store-file <path>` invocations.
- **When:** Call 1 executes `store("cursor", { page: 2 }); return "ok";`; Call 2 executes `const c = load("cursor"); c.page = 99; return load("cursor");`; Call 3 executes `store("bad", 1); throw new Error("fail");`; Call 4 executes `return { cursor: load("cursor"), bad: load("bad") };`; Call 5 executes `store("cursor", undefined); return load("cursor");`.
- **Then:** Call 2 returns `{ page: 2 }` (mutating returned copy does not affect store); Call 3 fails without committing; Call 4 observes `{ cursor: { page: 2 }, bad: undefined }` (or `bad` omitted in JSON); Call 5 deletes `cursor` and returns `undefined`. The same holds across separate `codemode exec --store-file` processes and across MCP restart using `--store-file`.

### 2. Store Size Caps & Invalid Value Rejection (P1-1)
- **Given:** A sandbox with `store` / `load`.
- **When:** A script attempts (a) `store("big", "x".repeat(262_145))`, (b) storing multiple ~200 KiB keys exceeding `1_048_576` total chars, (c) `store(123 as any, "v")`, and (d) storing a circular object or `() => {}`.
- **Then:** (a) and (b) throw `RangeError` mentioning not to store large data/images and do not corrupt previously valid keys; (c) and (d) throw `TypeError`.

### 3. Multi-Format `image()`, Magic-Byte Spoofing Rejection & Deduped Temp Spill (P1-2)
- **Given:** A workspace containing a real PNG file `sample.png` and a script emitting images via: (1) `data:image/jpeg;base64,<valid-png-b64>` (mismatched declared MIME), (2) `{ image_url: "data:image/png;base64,<valid-png-b64>" }`, (3) `{ type: "image", data: "<valid-png-b64>", mimeType: "image/gif" }`, (4) `await tools.read({ path: "sample.png" })`, (5) `"sample.png"`, and (6) legacy `image("<valid-png-b64>", "image/webp")`.
- **Then:** All 6 succeed, report real `mimeType: "image/png"` (ignoring spoofed MIME), deduplicate identical PNG bytes to a single existing temp file on disk, and in MCP responses emit `[Image saved to <path> (image/png, ...)]` immediately before each `{ "type": "image", ... }` block. Passing `https://example.com/a.png`, `{ image_url: "https://..." }`, corrupt base64, or base64-encoded plain text throws JS `TypeError`.

### 4. MCP `notifications/cancelled` & Unawaited `tools.bash` Process-Tree Reaping (P1-3)
- **Given:** A running `codemode mcp` server and a direct `sandbox::execute` test harness.
- **When:** (a) An MCP `tools/call` executes `await tools.bash({ command: "<long sleep>" })` and receives `notifications/cancelled` after child launch; (b) a script launches an unawaited `tools.bash({ command: "<long sleep>" })` and immediately returns `"fast"`.
- **Then:** In (a), cancellation completes within `< 1s`, the MCP server suppresses the JSON-RPC response per MCP 2025-03-26, `sandbox::execute` reports `ErrorKind::Aborted` with the bash call marked `cancelled`, and the spawned OS child PID is confirmed dead immediately after completion. In (b), `sandbox::execute` returns `"fast"` with the unawaited bash call marked `cancelled` and the child PID already terminated in the OS process table.

### 5. FIFO Concurrency Admission & Queued Cancellation / Timeout (P1-3)
- **Given:** `codemode mcp --max-concurrent 1` (and tested with `CODEMODE_MAX_CONCURRENT=2`).
- **When:** Three `tools/call` requests (R1, R2, R3) are submitted sequentially while R1 holds the single slot; additionally, in a separate case, R2 waits in queue and receives `notifications/cancelled` (or exceeds its `timeout_ms`) before R1 finishes.
- **Then:** R1, R2, and R3 execute strictly in FIFO arrival order (`R1` → `R2` → `R3`) without overlapping beyond the configured limit. When queued R2 is cancelled, R2 is immediately removed without waiting for R1 or consuming a slot, and R3 runs immediately after R1. When queued R2's `timeout_ms` elapses before acquiring a slot, R2 returns an `isError: true` timeout response without running QuickJS.

## Decisions

- **Choice (A1): Atomic single JSON file persistence for `--store-file` / `CODEMODE_STORE_FILE` (no SQLite).**
  - **Reason/source:** User decision A1. Total store size is hard-capped at `1 MiB`, so atomic temp-file + rename JSON persistence delivers sub-millisecond reads/writes, human inspectability, and zero new native/C dependencies—aligned with [ADR-0001](../adr/0001-rust-embedded-quickjs-codemode-distribution.md)'s lightweight single-binary distribution goal.
- **Choice (A2): Uniform temp-file spill with SHA-256 content deduplication for all `image()` sources, plus backwards-compatible 2-argument `image(base64, mimeType)`.**
  - **Reason/source:** User decision A2. Guarantees every image output (including local paths) has a stable, copyable temp path even if the script later modifies/deletes workspace files, satisfies P1-2's acceptance criterion that all input classes include a saved path, and preserves compatibility with existing P0 callers/tests while strictly enforcing magic-byte verification.
- **Choice (A3): Keep MCP 2025-03-26 response suppression on `notifications/cancelled`; default `max_concurrent = 4` with FIFO queue wait counted against `timeout_ms`.**
  - **Reason/source:** User decision A3. Preserves backward compatibility with [spec/0007](./0007-codemode-p0-correctness-sandbox-hardening.md) `REQ-C03` and MCP 2025-03-26 while strengthening deterministic child-process reaping and adding bounded FIFO worker admission.
- **Choice (A4): Deliver Spec (`0008`) → Slice (`ticket/0008/`), and record updated `CodeMode` definition in `.grimoire/CONTEXT.md`.**
  - **Reason/source:** User decision A4. No new ADR is created because all P1 choices stay within [ADR-0001](../adr/0001-rust-embedded-quickjs-codemode-distribution.md) and [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md).

## Test Plan

- **Unit tests (`store.rs`):** Snapshot isolation, read-your-own-writes, `undefined` deletion, `262_144` single-value and `1_048_576` aggregate limits, concurrent delta merge & post-merge cap rejection, atomic JSON save/reload, corrupted file error handling.
- **Unit tests (`sandbox.rs`, `shell.rs`):** Typed `TypeError`/`RangeError` bridge propagation, all 6 `image()` input forms, whitespace-padded base64, PNG/JPEG/GIF/WebP magic-byte detection with spoofed declared MIME, `http(s)://` rejection, SHA-256 temp spill dedup and unwritable-dir graceful fallback, `CancelToken` immediate wakeup, unawaited `tools.bash` task reaping + OS PID liveness checks (cross-platform Unix/Windows).
- **Subprocess E2E tests (`crates/codemode-cli/tests/integration.rs`):** Full MCP stdio & CLI `exec --store-file` workflows covering all 5 End-to-End scenarios above, including `--max-concurrent` / `CODEMODE_MAX_CONCURRENT` precedence, FIFO ordering, queued cancellation, and queued timeout.

## Out of Scope

- SQLite-backed KV store (`rusqlite`) or cross-machine distributed store synchronization.
- Remote image fetching over `http://` / `https://` (explicitly prohibited by security/isolation contract).
- Additional image formats beyond PNG, JPEG, GIF, and WebP (e.g., SVG, TIFF, BMP, HEIC).
- Automatic garbage collection / TTL eviction of spilled temp image files across process restarts (relies on OS temp cleanup, consistent with P0's `codemode-output-*` and `codemode-bash-*` spill files).
- Breaking changes to P0's MCP 2025-03-26 `notifications/cancelled` response-suppression contract.
