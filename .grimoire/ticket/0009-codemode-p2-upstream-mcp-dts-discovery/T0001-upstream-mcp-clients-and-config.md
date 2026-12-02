# Upstream MCP Clients (Stdio & Pure-Rust Streamable HTTP) and Config Loader

**Ticket ID:** T0001
**Source:** [0009-codemode-p2-upstream-mcp-dts-discovery.md](../../spec/0009-codemode-p2-upstream-mcp-dts-discovery.md) (`REQ-M01`, `REQ-M03`, `REQ-M04`, `REQ-M05`, `REQ-M07`), [ADR-0001](../../adr/0001-rust-embedded-quickjs-codemode-distribution.md), [ADR-0005](../../adr/0005-upstream-mcp-aggregation-and-rustls-http-client.md)
**Status:** Done

## Goal

Implement the upstream MCP configuration loader and transport clients (Stdio subprocess + pure-Rust `reqwest`/`rustls` Streamable HTTP) supporting concurrent bounded discovery, `CallToolResult` passthrough, cancellation propagation, lazy hot reconnect, and clean shutdown without blocking local startup.

## Affected Surfaces

- `Cargo.toml` & `crates/codemode-cli/Cargo.toml`: Add pure-Rust HTTP/TLS dependency (`reqwest` with `rustls` TLS and streaming/JSON features, no system OpenSSL).
- `crates/codemode-cli/src/upstream_mcp.rs` (new): Config types/loader (`mcpServers` JSON + `--mcp-config`/`CODEMODE_MCP_CONFIG` precedence + `${ENV_VAR}` expansion), `StdioClient`, `StreamableHttpClient`, and `UpstreamManager`.
- `crates/codemode-cli/src/lib.rs`: Export `pub mod upstream_mcp;`.

## Approach

- Parse standard `mcpServers` JSON supporting Stdio (`command`, `args`, `env`, `cwd`) and Streamable HTTP (`url`, `headers`), plus optional `enabled` (default `true`), `timeoutMs` (default `5000`), `description`, `allowTools`, and `denyTools`. Expand `${ENV_VAR}` placeholders in `headers` and `env` values cleanly, failing fast on malformed/missing explicit config paths.
- Build `StdioClient` over `tokio::process::Command` with framed newline-delimited JSON-RPC, background reader loop dispatching responses by request ID, stderr draining (without touching `codemode`'s stdout), MCP handshake (`initialize` → `notifications/initialized` → `tools/list`), `notifications/cancelled` on `CancelToken` abort/timeout, and process-tree cleanup on drop/shutdown.
- Build `StreamableHttpClient` over `reqwest` (`default-features = false`, `rustls` TLS + `json` + `stream`) sending `POST` JSON-RPC with `Accept: application/json, text/event-stream`, handling both direct `application/json` bodies and `text/event-stream` SSE `data:` frames, persisting `Mcp-Session-Id` across requests, cancelling in-flight HTTP futures via `CancelToken`, and issuing `DELETE` with `Mcp-Session-Id` on shutdown.
- Implement `UpstreamManager`:
  - Construction never spawns or connects to upstreams (non-blocking startup).
  - `discover_all()` probes all enabled servers concurrently, each guarded by its `timeoutMs` budget, recording discovered `instructions`, tool definitions (`name`, `description`, `inputSchema`, `outputSchema`), or offline error diagnostics per namespace.
  - `call_tool(namespace, raw_tool_name, args, cancel, deadline)` lazily connects or hot-reconnects if the server was offline or its transport broke (e.g., Stdio child exited), returning raw `CallToolResult` (`content`, `isError`, `structuredContent`) or a typed transport/protocol/timeout error.
  - `shutdown()` cleanly terminates Stdio children and sends HTTP `DELETE` for active HTTP sessions.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** `T0003` (`ToolRegistry` wraps `UpstreamManager` and its discovered tool/namespace metadata).
- **Coordination risks:** `crates/codemode-cli/src/lib.rs` is also edited by `T0002`; limit changes in `lib.rs` to exporting `pub mod upstream_mcp;`.

## Acceptance

- [ ] `--mcp-config <path>` overrides `CODEMODE_MCP_CONFIG`; missing or invalid JSON config fails with a clear error; valid Stdio and Streamable HTTP configs expand `${ENV_VAR}` properly.
- [ ] `UpstreamManager::new` returns immediately without connecting even when configured upstreams have unreachable URLs or invalid commands.
- [ ] `discover_all()` runs configured servers concurrently with bounded per-server `timeoutMs`, capturing server `instructions` and tool schemas (`inputSchema`, `outputSchema`) for healthy servers while recording unavailable diagnostics for failed/timed-out servers.
- [ ] Stdio client completes MCP `initialize` + `tools/list` + `tools/call`, propagates `notifications/cancelled` on `CancelToken`, cleans up child processes on shutdown, and hot-reconnects automatically if the child process crashes between calls.
- [ ] Streamable HTTP client builds without system OpenSSL (`rustls` only), handles both `application/json` and `text/event-stream` SSE responses, propagates `Mcp-Session-Id` and expanded static `headers`, preserves `isError: true` in `CallToolResult`, converts connection/protocol/timeout errors into Rust errors, and sends `DELETE` on shutdown.
- [ ] `cargo test -p codemode-cli upstream_mcp` passes against in-process mock Stdio and local HTTP/SSE test servers.

## Out of Scope

- OAuth 2.1 login or dynamic bearer token refresh.
- Legacy `2024-11-05` separate GET-SSE-only MCP transport.
- Identifier normalization, `.d.ts` rendering (`T0002`), tool registry (`T0003`), or QuickJS sandbox integration (`T0004`).
