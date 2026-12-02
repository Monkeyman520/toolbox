# Event-Driven Hierarchical Cancellation & Unawaited Subprocess Reaping

**Ticket ID:** T0003
**Source:** [0008-codemode-p1-state-image-lifecycle.md](../../spec/0008-codemode-p1-state-image-lifecycle.md) (`REQ-P1-09`, `REQ-P1-10`, `REQ-P1-11`)
**Status:** Done

## Goal

Eliminate cancellation polling lag by introducing an event-driven hierarchical `CancelToken` across `mcp.rs`, `sandbox.rs`, and `shell.rs`, and deterministically track and reap all spawned host-tool tasks (including unawaited `tools.bash` child process trees) before `sandbox::execute` returns, recording unfinished calls as `cancelled` while preserving MCP 2025-03-26 response suppression.

## Affected Surfaces

- `crates/codemode-cli/src/sandbox.rs`: Introduce (or import from a small shared module/type) hierarchical `CancelToken`, update `ExecuteRequest.cancel` and `SandboxState`, replace polling in `wait_for_cancel` / `dispatch_host_tool`, track spawned host-tool `JoinHandle`s, and await full task/subprocess reaping before returning `ExecutionResult`.
- `crates/codemode-cli/src/shell.rs`: Update `run_bash_with_cancel` to accept `Option<CancelToken>` and wake immediately via `CancelToken::cancelled()` instead of polling every 15ms.
- `crates/codemode-cli/src/mcp.rs`: Migrate `in_flight` map from `Arc<AtomicBool>` to `CancelToken`, firing `token.cancel()` immediately on `notifications/cancelled` and stdin EOF while maintaining MCP 2025-03-26 response suppression.

## Approach

- Implement a compact, dependency-free `CancelToken` backed by `Arc<CancelState>` containing `AtomicBool`, `tokio::sync::Notify`, and `Mutex<Vec<CancelToken>>` child links (so `child_token()` inherits already-cancelled state and receives immediate fan-out `cancel()` notifications when its parent cancels, with `is_cancelled()` and `async fn cancelled(&self)`).
- Replace `exec_cancel: Arc<AtomicBool>` and `external_cancel: Option<Arc<AtomicBool>>` in `SandboxState` with a single execution-scoped `exec_cancel: CancelToken` created via `external.child_token()` (or fresh root `CancelToken::new()` if no external token was supplied), plus a `is_externally_cancelled()` check on the parent token so external aborts classify as `ErrorKind::Aborted` while internal completion/timeout cleanup only triggers child cancellation.
- In `install_host_bridge`'s `host_invoke`, store each spawned `tokio::task::JoinHandle<()>` in a synchronized `Vec<JoinHandle<()>>` on `SandboxState` (pruning completed handles opportunistically if desired).
- In `sandbox::execute`, after `run_in_quickjs_blocking` finishes:
  1. Call `exec_cancel.cancel()` immediately.
  2. Finalize the `CallLedger` so any still-running nested calls (including unawaited `tools.bash(...)`) are recorded as `CallStatus::Cancelled`.
  3. Drain and await all tracked host-tool `JoinHandle`s (with a bounded safety grace timeout, e.g., 3s, aborting stragglers only if exceeded) BEFORE constructing/returning `ExecutionResult`. This guarantees `kill_process_tree` (`SIGKILL` process group on Unix / `taskkill /F /T` on Windows) has finished before callers observe completion or release concurrency slots.
- In `shell::run_bash_with_cancel`, replace `wait_for_cancel`'s 15ms interval loop with `token.cancelled().await`, and remove the 10ms watcher task in `sandbox.rs::dispatch_host_tool`.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** `T0004` (FIFO concurrency admission consumes `CancelToken` for immediate queued cancellation and depends on guaranteed reaping before permit release).
- **Coordination risks:** Shares `sandbox.rs` and `mcp.rs` with `T0001` and `T0002`; isolate edits to cancellation plumbing and host-task tracking.

## Acceptance

- [ ] No 10–15ms cancellation sleep-polling loops remain in `sandbox.rs` or `shell.rs`.
- [ ] Cancelling an active `sandbox::execute` running a long `tools.bash` command returns `ExecutionResult { ok: false, error: Some(StructuredError { kind: ErrorKind::Aborted, .. }) }` in `< 1s`, marks the bash call as `cancelled` in `calls`, and leaves zero live child processes in the OS process table immediately upon return.
- [ ] A script that starts an unawaited `tools.bash({ command: "<long sleep>" })` and immediately returns `"done"` (or throws / times out) marks the unawaited bash call as `cancelled` and terminates its child process tree **before** `sandbox::execute` returns.
- [ ] In `codemode mcp`, `notifications/cancelled` triggers `CancelToken::cancel()` immediately, reaps child processes within `< 1s`, and continues to suppress the JSON-RPC response per MCP 2025-03-26 (existing P0 cancellation tests remain green).
- [ ] `cargo test -p codemode-cli` passes on the host OS with cross-platform PID liveness tests for both external cancellation and unawaited `tools.bash` reaping.

## Out of Scope

- Changing MCP 2025-03-26 response suppression behavior (`spec/0007` `REQ-C03` remains intact).
- FIFO worker concurrency admission (`T0004`), KV store (`T0001`), and `image()` validation/spill (`T0002`).
