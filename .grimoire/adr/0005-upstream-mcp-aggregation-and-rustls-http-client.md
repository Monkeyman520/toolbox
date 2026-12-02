# Upstream MCP Aggregation and Pure-Rust Streamable HTTP Client

**Status:** Completed
**Date:** 2026-12-02

## Context

Under [ADR-0001](./0001-rust-embedded-quickjs-codemode-distribution.md), `codemode` ships as a standalone, zero-external-runtime-dependency Rust binary with embedded QuickJS. Through P0 and P1, scripts could only invoke the four built-in local primitives (`tools.read`, `tools.write`, `tools.edit`, `tools.bash`), forcing the host LLM back into sequential main-loop tool calls whenever it needed external MCP servers (such as `hashline`, GitHub, databases, or Chrome DevTools).

Upgrading `codemode` into a general-purpose MCP tool orchestration hub introduces three durable architectural constraints:
1. **Tool namespace & collision boundary:** External MCP servers (including this repository's own `hashline` MCP server, which exposes `read` and `write`) frequently reuse built-in tool names or collide with each other.
2. **Startup availability vs. Prompt Cache stability:** Upstream MCP servers may be offline, slow, or transiently disconnected, yet `tools/list` must avoid mutating tool signatures across turns in ways that thrash LLM Prompt Cache while still exposing representative schemas and full in-sandbox discovery (`ALL_TOOLS`, `searchTools`, `describeTool`, `describeNamespace`).
3. **Single-binary portability for Streamable HTTP:** `crates/codemode-cli/Cargo.toml` currently has no HTTP/TLS client dependency; supporting Streamable HTTP upstreams must not reintroduce a system OpenSSL or external runtime prerequisite.

Known alternatives considered:
- **Nested `tools.<ns>.<tool>` proxy or mandatory `mcp__<ns>__<tool>` prefix:** Diverges from Pi's flat identifier ergonomics (`tools.hashline__outline(...)`) and adds unnecessary nesting/prefix verbosity for common calls.
- **Pure lazy discovery (no upstream probe until a tool is called):** Keeps startup instantaneous, but prevents `tools/list` from inlining representative upstream signatures and leaves `ALL_TOOLS` / `searchTools` blind to uncalled servers.
- **Stdio-only upstream support (deferring Streamable HTTP):** Avoids adding an HTTP client crate, but excludes remote/HTTP MCP servers that standard `mcpServers` configs expect.
- **System TLS (`native-tls` / OpenSSL) or full OAuth 2.1 client in P2:** Breaks static cross-platform single-binary portability (OpenSSL) or significantly expands P2 scope with interactive auth flows (OAuth 2.1).

## Decision

1. **Flat `<ns>__<tool>` upstream naming with built-in collision priority:**
   - Keep built-in local primitives flat (`read`, `write`, `edit`, `bash`) under `namespace = "builtin"`, with `--no-builtin-tools` and allowlist filtering for pure-MCP orchestration mode.
   - Normalize upstream MCP server tools via `toCodemodeIdentifier` into canonical `<ns>__<tool>` identifiers (e.g., `tools.hashline__outline(...)`), where `<ns>` is the configured server key.
   - Support `tools["<rawName>"]` as an alias only when unambiguous across enabled namespaces; on collision, built-in tools take precedence over upstream raw names and ambiguous upstream raw names require the namespaced identifier.

2. **Non-blocking startup, bounded first-use discovery with session caching, and lazy hot reconnect:**
   - Never block `codemode` process startup on upstream MCP connections; local built-in tools remain immediately usable even if all upstreams are down.
   - On the first `tools/list` request or first script execution needing registry metadata, concurrently probe enabled upstream servers with a bounded per-server connect/discovery timeout (default 5s) and cache the discovered namespace/tool snapshot for the session so repeated `tools/list` responses stay stable for LLM Prompt Cache.
   - Record failed or timed-out upstreams as unavailable in namespace metadata and automatically attempt lazy hot reconnect when a script subsequently calls a tool on that server or explicitly reconnects/discovers.

3. **Pure-Rust `reqwest` + `rustls` Streamable HTTP transport (scoped to static headers):**
   - Implement upstream MCP clients for both Stdio subprocesses and MCP `2025-03-26` Streamable HTTP using `reqwest` backed by `rustls` (no system OpenSSL dependency), preserving [ADR-0001](./0001-rust-embedded-quickjs-codemode-distribution.md)'s single-binary portability.
   - Support `POST` JSON-RPC with both `application/json` and `text/event-stream` (SSE) responses, `Mcp-Session-Id` header propagation, static `headers` with `${ENV_VAR}` expansion, and `DELETE` on clean shutdown. Defer OAuth 2.1 / dynamic token refresh to a future iteration.

4. **Upstream `CallToolResult` passthrough vs. transport error boundary:**
   - Return the full MCP `CallToolResult` (`{ content, isError, structuredContent? }`) to scripts—including when `isError: true`—so callers can inspect application-level MCP tool errors without losing structured content blocks.
   - When a tool declares `outputSchema`, succeeds (`isError` is not `true`), and returns `structuredContent`, unwrap and return `structuredContent` directly to match the generated `.d.ts` return type.
   - Convert transport, connection, protocol, and timeout failures into catchable JavaScript `Error` exceptions inside the sandbox.

## Consequences

- Upgrades `codemode` from a local 4-tool sandbox to a unified MCP orchestration hub while keeping LLM host context overhead bounded by a cross-namespace fair inline token budget (default 3000 tokens).
- Preserves cross-platform single-binary distribution (no Node/Python/OpenSSL runtime dependencies), at the cost of adding `reqwest` + `rustls` to `codemode-cli`'s compile-time dependency graph and binary size.
- Keeps `tools/list` Prompt-Cache-stable within a session; dynamically added upstream tools after initial discovery require reconnect/refresh or a new session rather than mutating `tools/list` mid-session.
- Establishes a clean distinction between MCP application errors (`isError: true` returned as data) and transport/timeout faults (thrown as JS `Error`).
