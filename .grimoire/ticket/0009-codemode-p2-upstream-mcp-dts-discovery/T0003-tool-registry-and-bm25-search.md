# Unified Tool Registry, Identifier Normalization & BM25 Tool Search Engine

**Ticket ID:** T0003
**Source:** [0009-codemode-p2-upstream-mcp-dts-discovery.md](../../spec/0009-codemode-p2-upstream-mcp-dts-discovery.md) (`REQ-M02`, `REQ-M04`, `REQ-M06`, `REQ-D04`, `REQ-D05`, `REQ-S01`–`REQ-S04`), [ADR-0005](../../adr/0005-upstream-mcp-aggregation-and-rustls-http-client.md)
**Status:** Done

## Goal

Create `tool_registry.rs` and `tool_search.rs` to unify built-in local primitives and upstream MCP servers into a session-cached, filterable registry with canonical `<ns>__<tool>` identifiers, built-in collision priority, rendered `.d.ts` snapshots, and lightweight BM25 runtime tool search.

## Affected Surfaces

- `crates/codemode-cli/src/tool_registry.rs` (new): `to_codemode_identifier`, `ToolFilterPolicy` (`--no-builtin-tools`, `--allow-tools`, per-server `allowTools`/`denyTools`), `ToolRegistry`, `ToolRegistrySnapshot`, `NamespaceInfo`, `ToolEntry`, session-cached first-use discovery, and dispatch/alias resolution.
- `crates/codemode-cli/src/tool_search.rs` (new): Lightweight BM25 inverted index and query scorer for `searchTools(query, { limit, namespace })`.
- `crates/codemode-cli/src/lib.rs`: Export `pub mod tool_registry;` and `pub mod tool_search;`.

## Approach

- Implement `to_codemode_identifier(name: &str) -> String`: replace non-JS-identifier characters with `_`, prefix leading digits with `_`, handle JS reserved words safely, and deterministically disambiguate any post-normalization collision within a namespace.
- Build `ToolRegistry`:
  - Built-in primitives (`read`, `write`, `edit`, `bash`) live under `namespace = "builtin"` unless `--no-builtin-tools` is set.
  - Upstream tools use canonical `<ns>__<tool>` (normalized via `to_codemode_identifier`).
  - Maintain an alias table mapping `tools["<rawName>"]` to a `ToolEntry` only when unambiguous across enabled namespaces, with built-in tools strictly winning any raw-name collision (e.g., `hashline`'s `read`/`write` never overwrite built-in `read`/`write`; `<ns>/<rawTool>` and `<ns>__<rawTool>` always resolve unambiguously when present).
  - Apply `--allow-tools` (exact canonical name, raw name, or `<ns>__*` prefix glob) and per-server `allowTools`/`denyTools` before compiling `.d.ts` signatures and building the BM25 index.
  - Perform first-use concurrent bounded discovery once via `tokio::sync::OnceCell` (or locked session snapshot) so `tools/list` and `ALL_TOOLS` stay Prompt-Cache-stable; retain offline/error diagnostics per namespace so `describeNamespace` reports availability transparently and tool calls trigger lazy hot reconnect via `UpstreamManager`.
  - Pre-compute `ALL_TOOLS` entries (`{ name, description }`), full `describeTool(name)` strings (description + namespace + complete `.d.ts`), `describeNamespace(name)` payloads (`{ name, description?, instructions?, tools }`), and budgeted `render_tools_list_dts(inline_budget)` output.
- Implement `tool_search.rs`:
  - Tokenize queries and documents by splitting on whitespace, `_`, `-`, `/`, `.`, and camelCase boundaries (lowercased).
  - Index weighted fields (tool name, namespace, description, parameter property names/descriptions) using standard BM25 (`k1 = 1.2`, `b = 0.75`).
  - Support optional `namespace` filter and `limit` (default `8`), deterministic tie-breaking by canonical name, and empty-query graceful handling.

## Dependencies and Coordination

- **Blocked by:** `T0001` (upstream MCP client/config types), `T0002` (JSON Schema → `.d.ts` compiler and budget allocator).
- **Blocks:** `T0004` (sandbox consumes `ToolRegistry` snapshot, alias resolution, dispatch target lookup, and BM25 search).
- **Coordination risks:** Keep `ToolRegistry::builtin_only()` constructor ergonomic so existing P0/P1 sandbox & MCP unit tests require minimal changes.

## Acceptance

- [ ] `to_codemode_identifier` handles hyphens, dots, slashes, spaces, leading digits, reserved words, and intra-namespace collisions deterministically.
- [ ] When `hashline` (exposing `read`, `write`, `outline`, `grep`, etc.) is registered alongside built-ins, `read`/`write` resolve to built-ins, `hashline__read`/`hashline__write`/`hashline__outline` resolve to `hashline`, and unambiguous raw aliases (like `outline`) resolve cleanly without shadowing built-ins.
- [ ] `--no-builtin-tools`, `--allow-tools` (exact + `ns__*`), and per-server `allowTools`/`denyTools` accurately prune exposed tools, `.d.ts` output, `ALL_TOOLS`, and BM25 search results.
- [ ] `ToolSearchIndex::search("outline", None, Some(8))` ranks `hashline__outline` at the top, respects `namespace` filter and `limit`, and matches camelCase/snake_case parameter field names.
- [ ] `describeTool` resolves by canonical name, unambiguous raw name, or `<ns>/<rawTool>` and returns `None` for unknown tools; `describeNamespace` returns `"builtin"` and upstream server `instructions`/`description`/`tools` (including offline status notes) and `None` for unknown namespaces.
- [ ] Repeated `render_tools_list_dts(budget)` calls return byte-identical output from the cached session snapshot.
- [ ] `cargo test -p codemode-cli tool_registry` and `cargo test -p codemode-cli tool_search` pass.

## Out of Scope

- QuickJS prelude/callback installation (`T0004`).
- CLI flag parsing and MCP server stdio wiring (`T0005`).
