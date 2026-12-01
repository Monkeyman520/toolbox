# `codemode mcp` Stdio JSON-RPC Server

**Ticket ID:** T0003
**Source:** [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md) (REQ-D02 `mcp`, REQ-T01, REQ-N02)
**Status:** Done

## Goal

Implement the `codemode mcp` Stdio MCP server exposing the single Pi-parity `codemode` tool with JSON Schema and embedded `.d.ts` guidance, strict `stdout` JSON-RPC framing hygiene, and structured `text`/`image`/error result mapping for Antigravity App, CLI, and IDE.

## Affected Surfaces

- `crates/codemode-cli/src/mcp.rs` (Stdio MCP server loop: `initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`)
- `crates/codemode-cli/src/lib.rs` & `crates/codemode-cli/src/main.rs` (wire `codemode mcp` subcommand and optional `--cwd` / `--root` / `--restrict-root` / `--log-file` flags)

## Approach

- Implement standard MCP Stdio newline-delimited JSON-RPC 2.0 handling (supporting MCP protocol versions negotiated by Antigravity) with zero extra noise on `stdout` — route all logs and diagnostics strictly to `stderr` or `--log-file`.
- Register exactly **one** tool named `codemode`:
  - Input JSON Schema: `code` (required string), `cwd` (optional string), `timeout_ms` (optional integer), `max_output_tokens` (optional integer).
  - Tool `description`: concise explanation of Pi-style batching ("no context tax") embedding the canonical `.d.ts` from `dts.rs` (`tools.read`, `tools.write`, `tools.edit`, `tools.bash`, `text`, `image`, `// @options:`).
- On `tools/call` for `codemode`:
  - Invoke `sandbox::execute(...)` with the effective `HostContext` (respecting `--restrict-root` if configured).
  - Map emitted `text` blocks to MCP `{ "type": "text", "text": "..." }` and emitted `image` blocks to MCP `{ "type": "image", "data": "<base64>", "mimeType": "..." }`.
  - Map sandbox/syntax/timeout/tool errors to MCP `CallToolResult` with `"isError": true` and clear diagnostic text rather than crashing the server process.
- Handle clean EOF shutdown on `stdin` close.

## Dependencies and Coordination

- **Blocked by:** `T0002` (consumes `sandbox::execute`, output block types, and canonical `.d.ts` contract in `dts.rs`).
- **Blocks:** `T0005` (E2E MCP integration tests), `T0006` (final CLI flags for packaging & docs).
- **Coordination risks:** Align the tool name (`codemode`) and expected Antigravity eager name (`mcp_codemode_codemode`) with `T0004`'s `mcp_config.json`, `agents/codemode.md`, and `hooks.json`.

## Acceptance

- [ ] `codemode mcp` completes `initialize` → `tools/list` → `tools/call` over Stdio JSON-RPC without writing any non-JSON-RPC bytes to `stdout`.
- [ ] `tools/list` returns exactly one tool named `codemode` whose `inputSchema` declares `code` (required) and optional `cwd`, `timeout_ms`, `max_output_tokens`, and whose `description` includes the `.d.ts` host API contract.
- [ ] `tools/call` returns MCP `text` and `image` content blocks for successful scripts and `isError: true` (keeping the server alive for subsequent requests) on syntax, runtime, timeout, or `tools.edit` errors.
- [ ] Unit/contract tests verify MCP framing, unknown-tool error handling, malformed JSON-RPC error responses, and clean EOF exit.
- [ ] `cargo test -p codemode-cli --lib` and `cargo clippy --workspace --all-targets -- -D warnings` pass with zero warnings.

## Out of Scope

- Streamable HTTP transport (Antigravity local plugins use Stdio transport).
- Proxying or discovering external MCP servers (excluded per spec Out of Scope).
