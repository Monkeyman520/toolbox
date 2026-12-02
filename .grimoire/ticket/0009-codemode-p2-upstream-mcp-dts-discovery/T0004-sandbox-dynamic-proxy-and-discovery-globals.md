# Sandbox Dynamic `tools` Proxy, Runtime Discovery Globals & Upstream Execution Bridge

**Ticket ID:** T0004
**Source:** [0009-codemode-p2-upstream-mcp-dts-discovery.md](../../spec/0009-codemode-p2-upstream-mcp-dts-discovery.md) (`REQ-M02`, `REQ-M03`, `REQ-M06`, `REQ-M07`, `REQ-S01`–`REQ-S05`), [ADR-0005](../../adr/0005-upstream-mcp-aggregation-and-rustls-http-client.md)
**Status:** Done

## Goal

Wire `ToolRegistry` and `tool_search` into the QuickJS sandbox (`sandbox.rs`) so scripts can dynamically call built-in and upstream MCP tools via `tools.<jsName>` / `tools["<rawName>"]`, inspect `ALL_TOOLS`, call `searchTools` / `describeTool` / `describeNamespace`, and receive accurate `CallToolResult` / `structuredContent` values, catchable transport errors, and updated Proxy typo hints.

## Affected Surfaces

- `crates/codemode-cli/src/sandbox.rs`:
  - Extend `ExecuteRequest` with `pub registry: Option<Arc<ToolRegistry>>` (defaulting to built-in-only when `None`).
  - Dynamic `tools` Proxy target & alias binding from registry snapshot.
  - Updated `createNamespaceProxy` missing-property `TypeError` message referencing `ALL_TOOLS` and `searchTools(query)`.
  - Host callbacks and locked-down JS globals for `ALL_TOOLS`, `searchTools`, `describeTool`, and `describeNamespace`.
  - Updated `dispatch_host_tool` routing built-ins to local `host_tools`/`shell` and upstream tools to `ToolRegistry` / `UpstreamManager` with `CancelToken`, `CallLedger`, `outputSchema` unwrap, and error boundary semantics.

## Approach

- Ensure `sandbox::execute` resolves the effective `ToolRegistry` (calling `ensure_discovered()` once if upstream servers are configured) and passes its snapshot into `install_host_bridge`.
- Dynamically construct the `tools` object in the JS prelude from the registry snapshot:
  - Bind every enabled canonical `<jsName>` (and built-in name) as an own callable property on the Proxy target.
  - Bind every unambiguous `<rawName>` alias on the Proxy target (with built-in precedence already resolved by `ToolRegistry`) so both `tools.hashline__outline(args)` and `tools["outline"](args)` / `tools["hashline/outline"](args)` work seamlessly.
  - When `--no-builtin-tools` is active, omit built-in properties so accessing `tools.read` triggers the missing-tool `TypeError`.
- Update `createNamespaceProxy` missing-property `TypeError`:
  - Keep P0-5's closest-key suggestion (`tools.<prop> does not exist. Did you mean tools.<closest>?`) and append guidance to inspect `ALL_TOOLS` or call `searchTools(query)`.
- Inject the 4 discovery globals into the locked-down QuickJS environment (capturing intrinsics before `Object.freeze` lockdown per P0-5):
  - `ALL_TOOLS`: deeply frozen `ReadonlyArray<{ name: string; description: string }>`.
  - `searchTools(query, options?)`: validate string `query` and optional `{ limit?, namespace? }` (throwing `TypeError` on invalid types), return a `Promise` resolving to ranked `{ name, description }[]` via host callback.
  - `describeTool(name)`: validate string `name`, return a `Promise` resolving to `string | undefined`.
  - `describeNamespace(name)`: validate string `name`, return a `Promise` resolving to `{ name, description?, instructions?, tools } | undefined`.
- Update `dispatch_host_tool`:
  - Route built-in targets to existing `host_tools` / `shell` implementations unchanged.
  - Route upstream targets to `registry.call_upstream_tool(...)`, passing `state.exec_cancel` and remaining script deadline.
  - If the upstream tool declares `outputSchema`, returns without `isError: true`, and contains `structuredContent`, return `structuredContent` directly; otherwise return the full MCP `CallToolResult` JSON object (including `isError: true`).
  - Convert upstream connection/transport/protocol/timeout errors into `err_envelope(...)` so scripts catch a standard JS `Error` with `try / catch`.
  - Record every call in `CallLedger` under its canonical tool name with accurate `CallStatus` (`Ok` / `Error` / `Cancelled`) and `duration_ms`.

## Dependencies and Coordination

- **Blocked by:** `T0003` (`ToolRegistry`, alias table, `tool_search` BM25 index, and discovery snapshot types).
- **Blocks:** `T0005` (CLI/MCP integration and end-to-end verification require the live sandbox bridge).
- **Coordination risks:** Preserve all existing P0/P1 sandbox invariants (prototype lockdown, `store`/`load` atomic commit, `image()` multi-format validation & spill, `STALLED_PROMISE_MESSAGE`, and `CancelToken` subprocess reaping). Ensure `ExecuteRequest` callers with `registry: None` continue passing unchanged.

## Acceptance

- [ ] Scripts can call built-in tools (`tools.read`) and upstream tools (`tools.hashline__outline` and unambiguous `tools["<rawName>"]`) concurrently via `Promise.all` inside a single QuickJS execution.
- [ ] Upstream tool returning `outputSchema` + `structuredContent` (non-error) resolves directly to the structured object; upstream tool returning `isError: true` resolves to `{ content, isError: true, ... }` without throwing; upstream transport/timeout failure rejects with a catchable JS `Error`.
- [ ] Upstream `image` content blocks (`{ type: "image", data, mimeType }`) can be passed directly into P1's `image(block)` helper.
- [ ] `ALL_TOOLS` is frozen (`Object.isFrozen(ALL_TOOLS) === true`) and lists both inlined and deferred callable tools; `searchTools`, `describeTool`, and `describeNamespace` return expected results and validate argument types with `TypeError`.
- [ ] Accessing a non-existent tool on `tools` (including `tools.read` under `--no-builtin-tools`) throws `TypeError` mentioning both the closest suggestion (if any) and `ALL_TOOLS` / `searchTools`.
- [ ] Script timeout or external `CancelToken` cancels in-flight upstream calls cleanly and records canonical tool names in `ExecutionResult.calls`.
- [ ] All existing P0/P1 tests plus new sandbox discovery/upstream unit tests pass under `cargo test -p codemode-cli sandbox`.

## Out of Scope

- CLI flag parsing (`--mcp-config`, `--inline-budget`, `--no-builtin-tools`, `--allow-tools`) and MCP server `tools/list` wiring (`T0005`).
- Updating plugin markdown documentation (`T0005`).
