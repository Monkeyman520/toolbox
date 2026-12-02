# Non-Blocking MCP `notifications/cancelled`, Plugin Docs Sync & Full P0 E2E Suite

**Ticket ID:** T0005
**Source:** [0007-codemode-p0-correctness-sandbox-hardening.md](../../spec/0007-codemode-p0-correctness-sandbox-hardening.md) (`REQ-C03`, `REQ-C06`, `REQ-C08`, End-to-End Tests 1–6)
**Status:** Done

## Goal

Complete the P0 delivery by:
- Upgrading `mcp.rs::run_stdio` to a non-blocking async dispatch loop with MCP 2025-03-26 `notifications/cancelled` compliance (interrupting running JS and `tools.bash` child processes and suppressing cancelled JSON-RPC responses);
- Syncing the runtime `.d.ts` contract across `dts.rs` and the Antigravity plugin bundle (`plugins/codemode/skills/codemode/SKILL.md` and `plugins/codemode/agents/codemode.md`);
- Adding comprehensive end-to-end subprocess tests in `crates/codemode-cli/tests/integration.rs` covering all six P0 acceptance scenarios.

## Affected Surfaces

- `crates/codemode-cli/src/mcp.rs` (non-blocking `run_stdio` reader, concurrent in-flight request cancel-token registry, `mpsc` serialized `stdout` writer, `notifications/cancelled` handling & response suppression, unit tests)
- `crates/codemode-cli/src/dts.rs` (declare `exit(): never`, note `console.debug`, update default `max_output_tokens` pragma example to `10000`, ensure `BashResult` includes `full_output_path?: string` and `full_output_error?: string`)
- `plugins/codemode/skills/codemode/SKILL.md` & `plugins/codemode/agents/codemode.md` (sync `.d.ts` contract and default pragma example with `dts.rs`)
- `crates/codemode-cli/tests/integration.rs` (end-to-end CLI & MCP Stdio subprocess tests for all 6 P0 scenarios)

## Approach

- **Non-blocking MCP Stdio & `notifications/cancelled` (`mcp.rs`):**
  - Mirror the repository's MCP 2025-03-26 pattern from [spec/0005](../../spec/0005-hashline-p1-robustness-experience.md):
    - Wrap `McpServerConfig` in `Arc<McpServerConfig>` inside `run_stdio`.
    - Maintain `Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>` keyed by canonical JSON-RPC `id` (handling integer and string IDs cleanly).
    - Route all outgoing JSON-RPC response frames through a dedicated single `mpsc` `stdout` writer task so concurrent completions never interleave partial lines.
    - Keep `stdin` reading non-blocking by spawning `tools/call` tasks asynchronously (passing the per-request `Arc<AtomicBool>` cancel token into `sandbox::execute`) while handling `initialize`, `ping`, `tools/list`, and `notifications/cancelled` immediately.
    - On `notifications/cancelled` (`params.requestId`): set the matching cancel token to `true`, log via `log_diag` (including optional `params.reason`), ignore unknown/already-completed IDs cleanly without emitting errors or `stdout` output, and suppress writing any JSON-RPC response for the cancelled `requestId` when its task finishes.
    - Always remove completed/cancelled request IDs from the active map to avoid memory growth.
    - Preserve `handle_raw_message` for direct unit testing.
- **Type contract & plugin docs sync (`dts.rs`, `plugins/codemode/`):**
  - Ensure `dts.rs`, `plugins/codemode/skills/codemode/SKILL.md`, and `plugins/codemode/agents/codemode.md` match on `// @options: {"timeout_ms": 30000, "max_output_tokens": 10000}`, `BashResult` (`full_output_path?: string`, `full_output_error?: string`), `exit(): never`, and `console.debug`.
  - Verify `codemode install` embeds/copies the updated plugin assets cleanly.
- **End-to-End Integration Tests (`tests/integration.rs`):**
  - Add self-contained subprocess tests covering all 6 Spec 0007 scenarios:
    1. Failure partial output (`step 1`) + `tools.write` (`ok`) ledger + `Script error:` over MCP (`isError: true`) and CLI (`exec` non-zero exit, `--json` structured payload).
    2. 100 KB Head+Tail truncation (`max_output_tokens: 200`) with readable `[Full output: <path> (read with offset/limit)]`, `max_output_tokens: 0` spill, uncatchable 16 MiB/100k `RangeError`, and `tools.bash` > 1 MiB Head+Tail spill (`full_output_path`).
    3. `console.debug` + `console.log` + `text()` + `return` (`==> text 1/2 <==`, `==> text 2/2 <==`, `<console_output>`) and uncatchable nested `exit()`.
    4. `< 100ms` stalled-promise deadlock detection (`await new Promise(() => {})`) preserving prior output.
    5. Prototype lockdown (`Array.prototype.toJSON` throws `TypeError`), `Error` subclass `this.name` assignment succeeding, and `tools.readFile()` suggesting `Did you mean tools.read?`.
    6. Line-3 `// @options:` & unknown field `{"foo": 1}` pre-compile rejection, 1:1 TS stack line numbers, `while (true) { await Promise.resolve(); }` timeout interruption, and live MCP `notifications/cancelled` aborting an in-flight script + child process with suppressed response and healthy subsequent calls.

## Dependencies and Coordination

- **Blocked by:** `T0003` (cancel-aware `sandbox::execute` and unified `ExecutionResult`) and `T0004` (prototype lockdown and `tools` Proxy verified in E2E).
- **Blocks:** None.
- **Coordination risks:** Modifies `mcp.rs`, `dts.rs`, `plugins/codemode/*`, and `tests/integration.rs` only after `T0001`–`T0004` land.

## Acceptance

- [ ] Sending `notifications/cancelled` for an in-flight MCP `tools/call` (both a JS loop and a sleeping `tools.bash` command) aborts execution promptly, kills the child process tree, emits **no** JSON-RPC response for the cancelled `requestId`, keeps `ping` responsive during execution, and allows subsequent `tools/call` requests to succeed on the same server process.
- [ ] `notifications/cancelled` for unknown or already-completed `requestId`s produces no error and no `stdout` output.
- [ ] `dts.rs`, `plugins/codemode/skills/codemode/SKILL.md`, and `plugins/codemode/agents/codemode.md` consistently declare `exit(): never`, `BashResult.full_output_path`/`full_output_error`, and default `max_output_tokens: 10000`.
- [ ] All 6 end-to-end scenarios from [spec/0007](../../spec/0007-codemode-p0-correctness-sandbox-hardening.md) pass as automated subprocess tests in `crates/codemode-cli/tests/integration.rs`.
- [ ] `cargo test --workspace` and `cargo clippy -p codemode-cli --all-targets` pass with zero warnings.

## Out of Scope

- P1 `storeWrites` or P2 namespace tool additions.
- Modifying `.grimoire/CONTEXT.md` or `.grimoire/adr/`.
