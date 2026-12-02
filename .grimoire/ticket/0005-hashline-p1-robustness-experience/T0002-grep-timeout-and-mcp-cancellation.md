# Configurable `grep` Timeout Protection & MCP `notifications/cancelled`

**Ticket ID:** T0002
**Source:** [0005-hashline-p1-robustness-experience.md](../../spec/0005-hashline-p1-robustness-experience.md) (`REQ-P13`, `REQ-P14`, `REQ-P15`; refining [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) `REQ-T08`, `REQ-M01`)
**Status:** Done

## Goal

Prevent heavy or broad-regex `grep` queries from stalling an MCP stdio session by exposing configurable timeouts (`config.json`, MCP `grep`, and CLI), enforcing fine-grained deadline and cooperative-cancellation checks inside every search loop (including `grep-searcher` `Sink`), and dispatching MCP stdio tool calls asynchronously with MCP 2025-03-26 `notifications/cancelled` support.

## Affected Surfaces

- `crates/hashline-cli/src/config.rs` & `crates/hashline-cli/src/lib.rs` (`grepTimeoutMs` / `grep_timeout_ms: u64`, default `10_000`, clamped `500..=300_000`, `hashline config --set grepTimeoutMs=...`)
- `crates/hashline-cli/src/cli.rs` & `crates/hashline-cli/src/main.rs` (`hashline grep --timeout-ms <MS>`, config fallback + clamp)
- `crates/hashline-cli/src/grep.rs` (cancel-aware execution, `HitCollector` deadline/cancel abort via `Ok(false)`, inner `tf.lines` & row-rendering checks, accurate sub-second duration formatting, `ErrorCode::GrepTimeout` and `ErrorCode::OpAborted`)
- `crates/hashline-cli/src/mcp.rs` (MCP `grep` schema `timeoutMs`, async non-blocking `run_stdio` reader + `spawn_blocking` dispatch, canonical JSON-RPC `id` cancellation map, `notifications/cancelled` handler, MCP 2025-03-26 response suppression + `log_diag` logging)
- `crates/hashline-cli/tests/mcp_e2e.rs` & `crates/hashline-cli/tests/cli_and_install_e2e.rs` (timeout and live `notifications/cancelled` E2E tests)

## Approach

- **Config & CLI/MCP timeout wiring (`REQ-P13`):**
  - Add `MIN_GREP_TIMEOUT_MS = 500`, `MAX_GREP_TIMEOUT_MS = 300_000`, and `DEFAULT_GREP_TIMEOUT_MS = 10_000`.
  - Add `grep_timeout_ms: u64` (`grepTimeoutMs`, default `10_000`) to `Config`, clamp in `Config::clamp()`, and support `grepTimeoutMs` in `lib.rs::apply_config_setting`.
  - Expose optional `timeoutMs` (`integer`, `minimum: 500`, `maximum: 300000`) in MCP `tools/list` for `grep`; in `parse_grep_args`, resolve `args.timeoutMs` (clamped `500..=300_000`) or fall back to `config.grep_timeout_ms`.
  - Add `--timeout-ms <MS>` to `GrepArgs` in `cli.rs` and apply the same precedence + clamp in `main.rs`. Keep `GrepRequest.timeout_ms` unclamped inside `execute_grep` so unit tests can test millisecond timeouts quickly.
- **Fine-grained `grep` interruption (`REQ-P14`):**
  - Add cooperative cancellation support (e.g., `execute_grep_with_cancel(engine, req, cancel: Option<&AtomicBool>)`, with `execute_grep` delegating `None`).
  - Pass `deadline` and `cancel` into `HitCollector`; check periodically (e.g., every 64 matches or on every `matched`/`context` call with low-overhead counter) and return `Ok(false)` while recording `AbortReason::Timeout` or `AbortReason::Cancelled` so `search_path` aborts immediately.
  - Check both `cancel` and `Instant::now() > deadline` in the `WalkBuilder` loop, `candidate_files` loop, `tf.lines` re-verification loop, and row-rendering loop. Never call `reg.mark_served` for an aborted file.
  - Format timeout messages cleanly (e.g., `{ms}ms` for `< 1000ms`, `{secs:.1}s` or `{secs}s` for `>= 1000ms`) so sub-second timeouts never report `"0 seconds"`.
- **Non-blocking MCP stdio & `notifications/cancelled` (`REQ-P15`):**
  - Wrap `McpServer` in `Arc` inside `run_stdio` and use an `mpsc` channel + writer task for atomic single-line JSON-RPC `stdout` writes.
  - Track active requests in an `Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>` keyed by canonical JSON-RPC `id` (distinguishing numeric vs string IDs).
  - Handle `notifications/cancelled` directly on the stdin loop: extract `params.requestId` (and optional `params.reason`), set the matching `AtomicBool` to `true`, and log via `log_diag` (no stdout response; unknown IDs ignored silently).
  - Handle `ping` immediately without waiting behind an in-flight `grep`.
  - Run `tools/call` on `tokio::task::spawn_blocking` (passing the request's `Arc<AtomicBool>` to `grep`, and serializing mutating tool executions via an engine/write guard or lock discipline so edits remain race-free).
  - Before writing a tool response to `stdout`, remove the `requestId` from the active map and check whether its cancellation flag is set: if cancelled, log the internal `E_OP_ABORTED` / cancellation event via `log_diag` and **suppress** sending any JSON-RPC response per MCP 2025-03-26.
  - Preserve `pub fn handle_raw_message` so existing synchronous MCP unit tests continue passing.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** None.
- **Coordination risks:** Shares `crates/hashline-cli/src/config.rs` and `crates/hashline-cli/src/lib.rs` with `T0003` (which adds `autoReadAllMaxBytes`). Keep `grepTimeoutMs` changes cleanly separated, or execute after `T0003`.

## Acceptance

- [ ] `config.json` supports `grepTimeoutMs` (default `10000`, clamped to `500..=300000`) and `hashline config --set grepTimeoutMs=<ms>` persists and clamps it.
- [ ] MCP `tools/list` exposes optional `timeoutMs` on `grep`, CLI exposes `hashline grep --timeout-ms <MS>`, and per-call values override `config.grepTimeoutMs` (clamped to `500..=300000`).
- [ ] `grep` aborts promptly with `ErrorCode::GrepTimeout` (with accurate ms/s formatting) or `ErrorCode::OpAborted` during directory traversal, single-file `HitCollector` scanning, and `tf.lines` re-verification without serving partial anchors from an aborted file.
- [ ] In live `hashline mcp` stdio E2E tests, sending `notifications/cancelled` for an in-flight `grep` immediately aborts the search (logged in diagnostic log), suppresses any stdout JSON-RPC response for the cancelled `requestId`, and allows a subsequent `ping` to reply immediately without stalling.
- [ ] Unknown/late `notifications/cancelled` request IDs are ignored cleanly without errors or stdout output.
- [ ] `cargo test -p hashline-cli` and `cargo clippy -p hashline-cli --all-targets` pass with zero warnings.

## Out of Scope

- Adding cooperative cancellation checkpoints inside fast non-`grep` tools (`read`, `replace`, `batch`, `write`, `undo_last_change`).
- Emitting non-standard JSON-RPC error frames for cancelled MCP requests (explicitly suppressed per MCP 2025-03-26 and Decision A2).
