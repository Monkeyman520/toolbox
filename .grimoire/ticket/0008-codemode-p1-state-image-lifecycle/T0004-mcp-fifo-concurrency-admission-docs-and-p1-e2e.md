# MCP FIFO Concurrency Admission, Docs Sync & P1 End-to-End Suite

**Ticket ID:** T0004
**Source:** [0008-codemode-p1-state-image-lifecycle.md](../../spec/0008-codemode-p1-state-image-lifecycle.md) (`REQ-P1-12`, `REQ-P1-13`, and E2E verification for `REQ-P1-01`–`REQ-P1-13`)
**Status:** Done

## Goal

Add configurable FIFO worker concurrency admission (`--max-concurrent` / `CODEMODE_MAX_CONCURRENT`, default `4`) to `codemode mcp` with queue-wait accounting against `timeout_ms` and immediate queued cancellation, synchronize the TypeScript `.d.ts` contract and Antigravity plugin docs with all P1 APIs, and add comprehensive subprocess E2E tests covering all 5 Spec 0008 scenarios.

## Affected Surfaces

- `crates/codemode-cli/src/cli.rs`: Add `--max-concurrent <N>` to `McpArgs`.
- `crates/codemode-cli/src/mcp.rs`: Resolve `max_concurrent` (`--max-concurrent` > `CODEMODE_MAX_CONCURRENT` > `4`, rejecting `< 1` or unparseable env with a clear startup error), hold `Arc<tokio::sync::Semaphore>` in `McpServerConfig`, enforce FIFO admission with `timeout_ms` queue-wait accounting and immediate `CancelToken` dequeue, and update `tools/list` description.
- `crates/codemode-cli/src/dts.rs`: Declare `store`, `load`, and the expanded `image()` input union in `CODEMODE_DTS`.
- `plugins/codemode/skills/codemode/SKILL.md`: Sync sandbox contract docs with `store`, `load`, and multi-format `image()`.
- `plugins/codemode/agents/codemode.md`: Sync runtime `.d.ts` block and principles with `store`, `load`, and multi-format `image()`.
- `crates/codemode-cli/tests/integration.rs`: Add subprocess E2E tests for all 5 Spec 0008 end-to-end scenarios.

## Approach

- Resolve effective concurrency limit at `mcp::run_stdio` startup: `--max-concurrent` CLI arg if present, else parse `CODEMODE_MAX_CONCURRENT` if set and non-empty, else default `4`; return an error if value is `0` or invalid.
- In `handle_tools_call_with_cancel`, after validating `ToolCallParams`, `CodemodeToolArgs`, and `cwd`, compute the request's resolved `timeout_ms` budget (inspecting explicit `args.timeout_ms`, first-line `// @options:` via `parse_script_options` if valid, and `config.ceilings`) and start `let admission_started = Instant::now()`.
- Race `config.semaphore.clone().acquire_owned()` against `cancel.cancelled()` and `tokio::time::sleep_until(deadline)` in `tokio::select!` (`biased;`):
  - If `cancel.cancelled()` fires while queued: immediately return (response suppressed per MCP 2025-03-26, permit never acquired).
  - If deadline expires while queued: return a standard Pi-formatted `ExecutionResult` failure (`isError: true`, `ErrorKind::Timeout` noting concurrency queue wait timeout) without spawning QuickJS.
  - Once permit is acquired: compute remaining timeout `remaining_ms = deadline.saturating_duration_since(Instant::now()).as_millis() as u64` (returning timeout immediately if `0`), pass `remaining_ms` to `sandbox::execute`, and keep `_permit` alive until `sandbox::execute` completes (including subprocess reaping and store commit).
- Note: `tokio::sync::Semaphore` grants permits strictly in FIFO waiter order; ensure permit acquisition begins synchronously or in deterministic arrival order before yielding so back-to-back MCP requests on stdin preserve exact arrival FIFO ordering (e.g., create/register the semaphore waiter future or bounded arrival queue before spawning, or use a FIFO ticket/queue so Tokio task scheduling cannot reorder two simultaneously spawned tasks before they reach `acquire_owned().await`).
- Update `dts.rs`, `mcp.rs`, `SKILL.md`, and `codemode.md` so all type contracts stay identical.
- Add end-to-end subprocess integration tests in `crates/codemode-cli/tests/integration.rs` covering:
  1. Cross-call `store`/`load` persistence, copy isolation, `undefined` deletion, failure rollback, `exit()` commit, and `codemode exec --store-file` / MCP restart persistence.
  2. Store `262_144` / `1_048_576` `RangeError` caps, concurrent MCP delta merge, and `TypeError` invalid values.
  3. Multi-format `image()` (`data:` URI, `{ image_url }`, MCP `{ type: "image" }`, `ReadResult`, local file path, legacy 2-arg), spoofed MIME override, `http(s)://` / corrupt base64 `TypeError`, SHA-256 temp spill dedup, and `[Image saved to ...]` MCP block ordering.
  4. MCP `notifications/cancelled` with `tools.bash` sleep reaping within `< 1s` + OS PID liveness check + response suppression, plus unawaited `tools.bash` cleanup.
  5. `--max-concurrent 1` & `CODEMODE_MAX_CONCURRENT` FIFO arrival ordering, queued request cancellation without slot consumption, and queued request `timeout_ms` expiration.

## Dependencies and Coordination

- **Blocked by:** `T0001` (`store`/`load` implementation), `T0002` (`image()` multi-format & spill), `T0003` (`CancelToken` & deterministic reaping).
- **Blocks:** None.
- **Coordination risks:** Pay special attention to FIFO ordering across consecutive stdin lines: spawning two `tokio::spawn` tasks back-to-back without ordering guarantees can let task 2 poll `acquire_owned()` before task 1; acquire/enqueue waiter registration synchronously in the stdin dispatch loop (e.g., via `OwnedSemaphorePermit` waiter or an explicit FIFO channel/queue) to guarantee strict arrival-order FIFO.

## Acceptance

- [ ] `codemode mcp` enforces `--max-concurrent` > `CODEMODE_MAX_CONCURRENT` > default `4`, rejecting `0` or invalid values at startup.
- [ ] Submitting requests exceeding `max_concurrent` executes them strictly in arrival FIFO order without exceeding the active slot limit.
- [ ] Cancelling a queued request via `notifications/cancelled` immediately removes it without consuming a slot and suppresses its JSON-RPC response.
- [ ] A queued request whose `timeout_ms` elapses while waiting returns `isError: true` with a timeout report and never executes QuickJS.
- [ ] `dts.rs`, `mcp.rs` `tools/list`, `plugins/codemode/skills/codemode/SKILL.md`, and `plugins/codemode/agents/codemode.md` all accurately document `store`, `load`, and the expanded `image()` contract.
- [ ] All 5 P1 E2E scenarios in `crates/codemode-cli/tests/integration.rs` plus all existing P0/baseline tests pass via `cargo test -p codemode-cli`.

## Out of Scope

- Distributed / cross-process concurrency coordination across independent `codemode mcp` servers.
- Priority queues or non-FIFO scheduling policies.
