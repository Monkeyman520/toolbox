# CodeMode P2: Upstream MCP Tool Aggregation, Dynamic `.d.ts` Generation & Runtime Tool Discovery

**Source:** [0009-codemode-p2-upstream-mcp-dts-discovery.md](../../spec/0009-codemode-p2-upstream-mcp-dts-discovery.md) (extends [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md), [0007-codemode-p0-correctness-sandbox-hardening.md](../../spec/0007-codemode-p0-correctness-sandbox-hardening.md), [0008-codemode-p1-state-image-lifecycle.md](../../spec/0008-codemode-p1-state-image-lifecycle.md); governed by [ADR-0001](../../adr/0001-rust-embedded-quickjs-codemode-distribution.md), [ADR-0002](../../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md), and [ADR-0005](../../adr/0005-upstream-mcp-aggregation-and-rustls-http-client.md))
**Ticket folder:** `.grimoire/ticket/0009-codemode-p2-upstream-mcp-dts-discovery/`

## Overview

Upgrade `codemode-cli` from a local 4-tool QuickJS sandbox into a unified MCP tool orchestration hub across five independently verifiable tickets:
1. Stdio & pure-Rust `reqwest`/`rustls` Streamable HTTP upstream MCP client manager with config loading, bounded discovery, and lazy hot reconnect (`T0001`).
2. Rust JSON Schema → TypeScript `.d.ts` compiler with `$ref` guards, constraint tags, `16_000`-char fallback, and Prompt-Cache-stable cross-namespace fair inline token budgeting (`T0002`).
3. Unified `ToolRegistry` (canonical `<ns>__<tool>` naming, built-in collision priority, allowlist/pure-MCP filtering) and lightweight BM25 `tool_search` index (`T0003`).
4. Dynamic QuickJS `tools` Proxy, locked-down runtime discovery globals (`ALL_TOOLS`, `searchTools`, `describeTool`, `describeNamespace`), and upstream execution/error/cancellation bridge (`T0004`).
5. CLI/MCP flags (`--mcp-config`, `--no-builtin-tools`, `--allow-tools`, `--inline-budget`), dynamic `tools/list` wiring, plugin docs sync, and full P2 E2E verification including real `hashline` MCP integration (`T0005`).

## Delivery Surfaces

- **Dependencies:** `Cargo.toml`, `crates/codemode-cli/Cargo.toml` (`reqwest` + `rustls`, zero system OpenSSL)
- **Upstream MCP & Registry:** `crates/codemode-cli/src/upstream_mcp.rs`, `crates/codemode-cli/src/tool_registry.rs`, `crates/codemode-cli/src/tool_search.rs`
- **Dynamic `.d.ts` & Budgeting:** `crates/codemode-cli/src/declarations.rs`, `crates/codemode-cli/src/dts.rs`
- **Runtime, CLI & MCP Server:** `crates/codemode-cli/src/sandbox.rs`, `crates/codemode-cli/src/cli.rs`, `crates/codemode-cli/src/mcp.rs`, `crates/codemode-cli/src/lib.rs`
- **Plugin Docs & Tests:** `plugins/codemode/agents/codemode.md`, `plugins/codemode/skills/codemode/SKILL.md`, `crates/codemode-cli/tests/integration.rs`

## Dependencies

| Producer | Consumer | Why consumer cannot proceed first |
| --- | --- | --- |
| T0001 | T0003 | `ToolRegistry` wraps `UpstreamManager` server/tool metadata, bounded discovery, and hot-reconnect handles |
| T0002 | T0003 | `ToolRegistry` pre-renders tool `.d.ts` declarations and inline-budgeted summaries via `declarations.rs` / `dts.rs` |
| T0003 | T0004 | QuickJS sandbox bridge consumes `ToolRegistry` snapshots, alias resolution, dispatch routing, and BM25 `tool_search` APIs |
| T0004 | T0005 | CLI/MCP integration and P2 E2E tests require the sandbox dynamic proxy, discovery globals, and upstream call routing |

## Coordination

| Tickets | Risk | Strategy |
| --- | --- | --- |
| T0001, T0002 | Shared `crates/codemode-cli/src/lib.rs` module exports | Keep each ticket limited to adding its own `pub mod` export; can execute in parallel |
| T0003, T0004 | Shared `ToolRegistry` method signatures and `CallToolResult` / error mapping types | Freeze the `ToolRegistry` and `tool_search` public Rust API in `T0003` before `T0004` binds JS callbacks |
| T0004, T0005 | `ExecuteRequest` struct and `McpServerConfig` wiring | Keep `ExecuteRequest.registry: Option<Arc<ToolRegistry>>` defaulting to built-ins so existing P0/P1 tests remain green throughout |

## Recommended Order

1. **`T0001` & `T0002` (parallel):** Build and unit-test the upstream MCP client (`upstream_mcp.rs`) and JSON Schema → `.d.ts` compiler + budgeter (`declarations.rs`, `dts.rs`) concurrently.
2. **`T0003`:** Integrate `T0001` and `T0002` into `tool_registry.rs` and `tool_search.rs` with full identifier, collision, filtering, and BM25 unit coverage.
3. **`T0004`:** Wire `ToolRegistry` and the 4 discovery globals into `sandbox.rs`, updating the `tools` Proxy and upstream dispatch/cancellation bridge.
4. **`T0005`:** Add CLI/MCP flags and dynamic `tools/list`, sync plugin docs, and run the complete P2 subprocess E2E suite (including real `hashline mcp` + 25-tool mock server).

## Ticket Index

| Ticket | File | Outcome |
| --- | --- | --- |
| T0001 | [T0001-upstream-mcp-clients-and-config.md](./T0001-upstream-mcp-clients-and-config.md) | `mcpServers` config loader, Stdio + pure-Rust `reqwest`/`rustls` Streamable HTTP MCP clients, bounded discovery, and lazy hot reconnect |
| T0002 | [T0002-dynamic-schema-dts-and-inline-budget.md](./T0002-dynamic-schema-dts-and-inline-budget.md) | Rust JSON Schema → `.d.ts` converter (`16_000`-char guard, `$ref` cycle caps, tags) and fair round-robin `inline_budget` renderer |
| T0003 | [T0003-tool-registry-and-bm25-search.md](./T0003-tool-registry-and-bm25-search.md) | Unified `ToolRegistry` (`<ns>__<tool>`, built-in collision priority, allowlist/pure-MCP filters) and BM25 `tool_search` engine |
| T0004 | [T0004-sandbox-dynamic-proxy-and-discovery-globals.md](./T0004-sandbox-dynamic-proxy-and-discovery-globals.md) | Dynamic QuickJS `tools` Proxy, `ALL_TOOLS` / `searchTools` / `describeTool` / `describeNamespace`, and upstream execution/error bridge |
| T0005 | [T0005-cli-mcp-wiring-docs-and-p2-e2e.md](./T0005-cli-mcp-wiring-docs-and-p2-e2e.md) | CLI/MCP flags, Prompt-Cache-stable dynamic `tools/list`, plugin docs sync, and full P2 subprocess E2E verification |
