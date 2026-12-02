# CLI/MCP Wiring, Plugin Docs Sync & P2 End-to-End Verification

**Ticket ID:** T0005
**Source:** [0009-codemode-p2-upstream-mcp-dts-discovery.md](../../spec/0009-codemode-p2-upstream-mcp-dts-discovery.md) (`REQ-M01`–`REQ-M07`, `REQ-D04`, `REQ-D05`, `REQ-S05`, End-to-End Tests 1–5)
**Status:** Done

## Goal

Wire `--mcp-config`, `--no-builtin-tools`, `--allow-tools`, and `--inline-budget` into `codemode mcp` and `codemode exec`, serve Prompt-Cache-stable dynamic `tools/list` descriptions, update plugin agent/skill documentation, and verify all 5 P2 End-to-End scenarios (including real `hashline mcp` and 25-tool mock server integration).

## Affected Surfaces

- `crates/codemode-cli/src/cli.rs`: Add `--mcp-config <path>`, `--no-builtin-tools`, and `--allow-tools <patterns>` to both `ExecArgs` and `McpArgs`; add `--inline-budget <tokens>` (default `3000`) to `McpArgs`.
- `crates/codemode-cli/src/lib.rs`: Build `ToolRegistry` in `run_exec`, pass into `sandbox::execute`, and call `registry.shutdown()` before exit.
- `crates/codemode-cli/src/mcp.rs`: Hold `Arc<ToolRegistry>` and `inline_budget` in `McpServerConfig`; trigger bounded first-use discovery on first `tools/list` or `tools/call`; render dynamic `tools/list` description from the session-cached snapshot; pass `registry` into `sandbox::execute`; call `registry.shutdown()` on stdin EOF / clean exit.
- `plugins/codemode/agents/codemode.md` & `plugins/codemode/skills/codemode/SKILL.md`: Document upstream MCP server orchestration (`--mcp-config` / `CODEMODE_MCP_CONFIG`, `<ns>__<tool>` calling, pure-MCP mode) and the 4 discovery APIs (`ALL_TOOLS`, `searchTools`, `describeTool`, `describeNamespace`).
- `crates/codemode-cli/tests/integration.rs`: Add comprehensive subprocess E2E tests covering all 5 scenarios in Spec `0009`.

## Approach

- Wire CLI flags with clear precedence (`--mcp-config` > `CODEMODE_MCP_CONFIG`; `--inline-budget` default `3000`, rejecting `0` or invalid values clearly; `--allow-tools` supporting repeatable flags and comma-separated values).
- In `mcp.rs`:
  - Construct `ToolRegistry` at startup without connecting to upstreams so server startup and local built-in execution are never blocked.
  - Handle `tools/list` asynchronously (or via cached discovery snapshot) so the first `tools/list` runs bounded concurrent upstream discovery once and caches the rendered description for Prompt-Cache-identical subsequent responses; keep `ping` responsive during discovery and execution.
  - Ensure `registry.shutdown().await` executes on clean EOF exit so managed Stdio upstream subprocesses are terminated and Streamable HTTP sessions receive `DELETE`.
- Sync `plugins/codemode/agents/codemode.md` and `plugins/codemode/skills/codemode/SKILL.md` with the updated `.d.ts` discovery signatures and workflow guidance (discover with `searchTools` / `describeTool` / `describeNamespace`, then batch-call `tools.<ns>__<tool>` alongside local tools).
- Build E2E test harnesses in `crates/codemode-cli/tests/integration.rs`:
  - **Scenario 1 (Real `hashline` MCP + Built-In Mixed Orchestration):** Spawn `codemode mcp` / `codemode exec` mounting the workspace `hashline` binary as namespace `"hashline"`, run a single TS script that calls `searchTools("outline")`, `describeTool("hashline__outline")`, `tools.hashline__outline(...)`, and `tools.read(...)`, verifying collision safety (`tools.read` stays local) and zero extra host schema entries in `tools/list`.
  - **Scenario 2 (25-Tool + 5-Tool Mock Stdio Upstreams):** Verify `--inline-budget 800` round-robin fairness across namespaces, byte-identical repeated `tools/list` responses, `ALL_TOOLS` completeness, BM25 `searchTools` ranking, `describeNamespace`, and calling a deferred tool.
  - **Scenario 3 (Local Streamable HTTP Test Server):** Verify `${ENV_VAR}` header expansion, `Mcp-Session-Id` propagation, `application/json` + `text/event-stream` SSE responses, `outputSchema`+`structuredContent` unwrapping, `isError: true` passthrough, and `DELETE` on shutdown.
  - **Scenario 4 (Offline Upstream Isolation & Lazy Hot Reconnect):** Verify dead upstream does not block startup or `tools.read`, throws catchable JS `Error` while offline, and lazily reconnects and succeeds once the server comes online.
  - **Scenario 5 (Pure-MCP Mode & Allowlist Pruning):** Verify `--no-builtin-tools` and `--allow-tools`, confirming `tools.read` throws `TypeError` with `ALL_TOOLS`/`searchTools` guidance and `ALL_TOOLS` reflects the filtered tool set.

## Dependencies and Coordination

- **Blocked by:** `T0004` (requires sandbox dynamic `tools` Proxy, discovery globals, and upstream execution bridge).
- **Blocks:** None (completes CodeMode P2).
- **Coordination risks:** Integration test Scenario 1 invokes the `hashline` binary from the same Cargo workspace; ensure tests locate or build `hashline` cleanly (or fall back via `cargo build -p hashline-cli` / `CARGO_BIN_EXE_*` convention) so `cargo test --workspace` succeeds cleanly on Linux, macOS, and Windows.

## Acceptance

- [ ] `codemode mcp` and `codemode exec` accept `--mcp-config` (with `CODEMODE_MCP_CONFIG` fallback), `--no-builtin-tools`, and `--allow-tools`; `codemode mcp` accepts `--inline-budget` (default `3000`).
- [ ] `tools/list` exposes only the single `codemode` tool with dynamically rendered, fairly budgeted `.d.ts` declarations and byte-identical output across repeated calls.
- [ ] All 5 Spec `0009` End-to-End tests pass in `crates/codemode-cli/tests/integration.rs`, including real `hashline mcp` integration (`searchTools("outline")` → `tools.hashline__outline(...)` + `tools.read(...)`).
- [ ] `plugins/codemode/agents/codemode.md` and `plugins/codemode/skills/codemode/SKILL.md` accurately document upstream MCP orchestration and all 4 discovery APIs.
- [ ] `cargo test --workspace` and `cargo clippy --workspace --all-targets` pass with zero warnings or regressions to P0/P1 behavior.

## Out of Scope

- Packaging pre-populated third-party MCP servers into `plugins/codemode/mcp_config.json` by default (users supply their own `--mcp-config` / `CODEMODE_MCP_CONFIG`).
- OAuth 2.1 interactive authentication or legacy `2024-11-05` HTTP-SSE-only upstream servers.
