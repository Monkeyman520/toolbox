# CodeMode P2: Upstream MCP Tool Aggregation, Dynamic `.d.ts` Generation & Runtime Tool Discovery

**Spec ID:** 0009
**Status:** Implemented
**Date:** 2026-12-02
**Sources:** User `/grimoire-refine` P2 specification and settled decisions (A1–A5); extends [0002-antigravity-codemode-plugin.md](./0002-antigravity-codemode-plugin.md), [0007-codemode-p0-correctness-sandbox-hardening.md](./0007-codemode-p0-correctness-sandbox-hardening.md), and [0008-codemode-p1-state-image-lifecycle.md](./0008-codemode-p1-state-image-lifecycle.md); governed by [ADR-0001](../adr/0001-rust-embedded-quickjs-codemode-distribution.md), [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md), and [ADR-0005](../adr/0005-upstream-mcp-aggregation-and-rustls-http-client.md).

## Requirements

### P2-1: Upstream MCP Client Aggregation & Namespaced Tool Proxy

- **REQ-M01 (MCP Config Loading & Precedence):** Both `codemode mcp` and `codemode exec` accept `--mcp-config <path>` with `CODEMODE_MCP_CONFIG` environment fallback (`--mcp-config` takes precedence). The JSON config is compatible with standard `mcpServers` definitions supporting:
  - **Stdio servers:** `command`, optional `args`, `env` (with `${ENV_VAR}` expansion or passthrough), and `cwd`.
  - **Streamable HTTP servers:** `url` and optional static `headers` (with `${ENV_VAR}` expansion).
  - **Optional server controls:** `enabled` (default `true`), `timeoutMs` (per-server connect/discovery timeout, default `5000`), `description`, `allowTools`, and `denyTools`.
  - Missing or malformed explicitly specified config files fail fast with an actionable error.

- **REQ-M02 (Canonical Naming, Identifier Normalization & Collision Priority):**
  - Built-in local primitives remain flat (`read`, `write`, `edit`, `bash`) under `namespace = "builtin"`.
  - Each configured upstream server defines an independent namespace (`<ns>`). Upstream tools map to canonical JS identifiers via `toCodemodeIdentifier` (`<ns>__<tool>`, replacing characters illegal in JS identifiers with `_`, sanitizing leading digits / reserved words, and deterministically disambiguating rare post-normalization collisions within a namespace).
  - Scripts can invoke tools via `tools.<jsName>(args)` and `tools["<rawName>"](args)`. Unprefixed `<rawName>` aliases resolve on `tools` only when unambiguous across enabled namespaces; on collision, built-in tools always take precedence (e.g., `hashline`'s `read`/`write` never overwrite `tools.read`/`tools.write`), and ambiguous upstream raw names require the namespaced identifier.

- **REQ-M03 (Upstream `CallToolResult` Passthrough & Error Boundary):**
  - Calling an upstream MCP tool returns the full MCP `CallToolResult` object (`{ content, isError, structuredContent? }`), including when the upstream tool returns `isError: true`.
  - When a tool declares `outputSchema`, returns without `isError: true`, and includes `structuredContent`, `tools.<name>(args)` unwraps and returns `structuredContent` directly so runtime values match the generated `.d.ts` return type.
  - Upstream connection, transport, JSON-RPC protocol, or timeout errors reject with a standard JS `Error` catchable by `try / catch` inside the script.
  - Returned MCP image content blocks (`{ type: "image", data, mimeType }`) remain directly compatible with P1's `image(block)` helper.

- **REQ-M04 (Non-Blocking Startup, Bounded First-Use Discovery, Session Cache & Lazy Hot Reconnect):**
  - `codemode mcp` and `codemode exec` start immediately without blocking on unreachable or slow upstream servers; local built-in tools remain operational even if all configured upstreams fail.
  - On the first `tools/list` request or first script execution needing registry metadata, enabled upstreams are probed concurrently (`initialize`, `notifications/initialized`, `tools/list`) using each server's bounded timeout (default `5000ms`), and the resulting namespace/tool snapshot is cached in-memory for the session to keep `tools/list` Prompt-Cache-stable.
  - Offline, timed-out, or crashed upstream servers are recorded as unavailable in namespace metadata and automatically retried (lazy hot reconnect) when a script invokes a tool in that namespace. Clean shutdown terminates managed Stdio child processes and sends HTTP `DELETE` for active Streamable HTTP sessions.

- **REQ-M05 (Stdio & Pure-Rust Streamable HTTP Transports):**
  - **Stdio transport:** Spawns upstream child processes, exchanges newline-delimited JSON-RPC over stdin/stdout (discarding or logging stderr to `--log-file` without corrupting `codemode`'s own stdout), and sends `notifications/cancelled` when a call is aborted or times out.
  - **Streamable HTTP transport:** Implemented with pure-Rust `reqwest` + `rustls` (zero system OpenSSL dependency, preserving [ADR-0001](../adr/0001-rust-embedded-quickjs-codemode-distribution.md)). Sends `POST` JSON-RPC with `Accept: application/json, text/event-stream`, handles both `application/json` responses and `text/event-stream` (SSE) event streams, tracks and echoes `Mcp-Session-Id`, expands `${ENV_VAR}` in static `headers`, and sends `DELETE` on clean session teardown.

- **REQ-M06 (Pure-MCP Mode & Tool Filtering):**
  - `--no-builtin-tools` disables the four local primitives (`read`, `write`, `edit`, `bash`), allowing pure upstream-MCP orchestration.
  - Optional `--allow-tools` (repeatable or comma-separated exact tool names or `ns__*` prefix patterns) and per-server `allowTools` / `denyTools` prune the exposed tool set before `.d.ts` generation, sandbox binding, and discovery indexing. Core helpers (`text`, `image`, `store`, `load`, `exit`, `console`, and the 4 discovery globals) remain available.

- **REQ-M07 (Cancellation, Timeout & Call Ledger Parity):**
  - Every upstream tool invocation is recorded in `ExecutionResult.calls` using its canonical tool name, `CallStatus`, and `duration_ms`.
  - Script `timeout_ms` and external MCP `notifications/cancelled` propagate through `CancelToken` to abort in-flight upstream requests cleanly and prevent orphaned Stdio subprocesses.

### P2-2: Dynamic JSON Schema → TypeScript `.d.ts` Generation & Token Budget Pruning

- **REQ-D01 (JSON Schema to TypeScript Converter):** `crates/codemode-cli/src/declarations.rs` ports the core Pi `declarations.ts` converter to Rust, translating JSON Schema `inputSchema` and optional `outputSchema` into valid TypeScript declarations covering:
  - Primitives (`string`, `number`, `integer` → `number`, `boolean`, `null`), `enum`, `const`.
  - `object` (required vs `?` optional properties, quoted property keys when needed), `additionalProperties` (`true` / schema → `[key: string]: T` / `Record<string, T>`).
  - `array` (`items`), `tuple` (`prefixItems` or array-valued `items`).
  - Combinators: `anyOf`, `oneOf` (unions), `allOf` (intersections / merged object forms).
  - Local `$ref` (`#/$defs/...`, `#/definitions/...`, JSON Pointer) expansion with cycle detection (degrading recursive refs safely rather than overflowing the stack) and a hard maximum expansion count.

- **REQ-D02 (Comments & Constraint Tags):**
  - Renders schema/property `description` fields as `//` line comments.
  - Renders TypeScript-inexpressible validation constraints as structured comment tags: `@integer`, `@minimum`, `@maximum`, `@pattern`, `@default`, and `@deprecated`.

- **REQ-D03 (16,000-Character Single-Tool Size Guard):**
  - If a single tool's rendered `.d.ts` declaration exceeds `16_000` characters, first re-render with constraint tags stripped.
  - If it still exceeds `16_000` characters, degrade oversized argument/return schemas to `unknown` so the declaration remains syntactically valid and bounded.

- **REQ-D04 (Cross-Namespace Fair Inline Token Budget):**
  - `codemode mcp` accepts `--inline-budget <tokens>` (default `3000` estimated tokens, using the same `ceil(chars / 4)` estimator used by P0 output budgeting).
  - When building `tools/list` for the `codemode` tool description, the renderer allocates the inline budget round-robin across enabled namespaces, picking the lowest-cost (smallest rendered declaration) un-inlined tool from each namespace in turn until no remaining tool fits the budget.
  - Every enabled namespace with at least one tool that fits gets representative inline coverage before any large namespace consumes the entire budget. Tools not selected remain callable as deferred tools.

- **REQ-D05 (Prompt-Cache Stability & Deferred Summary):**
  - Namespaces and tools within each namespace are ordered deterministically, and the session-cached registry snapshot ensures repeated `tools/list` calls return byte-identical output without deferred-tool churn invalidating LLM Prompt Cache.
  - When any tools are deferred (or when upstream servers are configured), the `tools/list` description includes a concise summary of deferred tool counts / namespaces and points the model to `ALL_TOOLS`, `searchTools(query)`, `describeTool(name)`, and `describeNamespace(name)`.

### P2-3: In-Sandbox Runtime Tool Discovery

- **REQ-S01 (`ALL_TOOLS` Global):** Every sandbox execution exposes a frozen global `ALL_TOOLS: ReadonlyArray<{ name: string; description: string }>` listing all currently registered callable tools (both inlined and deferred, across enabled built-in and upstream namespaces) with their canonical `name` and compact rendered description / `.d.ts` signature summary.

- **REQ-S02 (`searchTools` with Lightweight BM25):** Exposes `searchTools(query: string, options?: { limit?: number; namespace?: string }): Promise<Array<{ name: string; description: string }>>` backed by an in-process BM25 scorer (`crates/codemode-cli/src/tool_search.rs`):
  - Indexes tokenized tool name (splitting `_`, `-`, `/`, camelCase), namespace, description, and parameter property names/descriptions.
  - Supports optional `namespace` filtering and `limit` (default `8`; rejects invalid non-positive/non-integer limits or non-string queries with `TypeError` or clamps safely per JS validation rules).

- **REQ-S03 (`describeTool`):** Exposes `describeTool(name: string): Promise<string | undefined>` accepting either a canonical JS identifier (`hashline__outline`), an unambiguous raw name (`read`, `outline`), or `<ns>/<rawTool>`, returning the full description and complete `.d.ts` signature (or `undefined` when not found).

- **REQ-S04 (`describeNamespace`):** Exposes `describeNamespace(name: string): Promise<{ name: string; description?: string; instructions?: string; tools: string[] } | undefined>` returning namespace metadata (including MCP `initialize` `instructions`, configured `description`, offline diagnostic note if unavailable, and canonical tool list) for `"builtin"` and all configured upstream namespaces, or `undefined` if the namespace is unknown.

- **REQ-S05 (Proxy Discovery Guidance & Plugin Documentation Sync):**
  - P0-5's `tools` Proxy missing-property `TypeError` retains the closest-match suggestion (`Did you mean tools.<closest>?`) and appends guidance to inspect `ALL_TOOLS` or call `searchTools(query)`.
  - All 4 discovery globals are locked down against prototype tampering consistent with P0-5.
  - `dts.rs`, `plugins/codemode/agents/codemode.md`, and `plugins/codemode/skills/codemode/SKILL.md` are updated to reflect dynamic upstream orchestration and the 4 runtime discovery APIs.

## Solution

The implementation adds four focused Rust modules to `crates/codemode-cli/src/` and wires them into the existing CLI, MCP server, and QuickJS sandbox without breaking P0/P1 behavior:

1. **`upstream_mcp.rs` — Upstream MCP Client Manager (Stdio + Streamable HTTP):**
   - Parses `--mcp-config` / `CODEMODE_MCP_CONFIG` (`mcpServers` JSON) with `${ENV_VAR}` expansion.
   - Implements a unified `UpstreamClient` abstraction over two transports:
     - `StdioClient`: `tokio::process::Command` with framed JSON-RPC request/response demultiplexing, bounded initialize/list/call timeouts, stderr capture/logging, `notifications/cancelled` propagation, and graceful process cleanup on drop/shutdown.
     - `StreamableHttpClient`: `reqwest` (with `rustls` TLS, no OpenSSL) sending `POST` JSON-RPC, parsing both `application/json` and SSE `data:` frames, persisting `Mcp-Session-Id`, applying expanded static headers, and issuing `DELETE` on clean teardown.
   - Exposes concurrent bounded discovery (`discover_all`) and per-server lazy hot reconnect (`call_tool` reconnects if disconnected/offline, refreshes tool handle if needed, and executes with `CancelToken`).

2. **`tool_registry.rs` — Unified Namespace & Tool Registry:**
   - Unifies built-in local primitives (`namespace = "builtin"`) and upstream MCP servers into a single session-cached `ToolRegistry`.
   - Applies `--no-builtin-tools`, `--allow-tools`, and per-server `allowTools`/`denyTools` filters.
   - Implements `to_codemode_identifier` normalization, `<ns>__<tool>` canonical naming, and unambiguous `<rawName>` alias mapping (built-ins strictly win collisions).
   - Stores pre-rendered `.d.ts` signatures (full + compact summary) and namespace metadata (`description`, `instructions`, connection status) for O(1) lookup and Prompt-Cache-stable rendering.

3. **`declarations.rs` & `dts.rs` — JSON Schema → `.d.ts` Compiler & Cross-Namespace Fair Budget Allocator:**
   - Pure Rust schema-to-TypeScript compiler handling all required JSON Schema constructs, local `$ref` cycle/depth guards, `//` description comments, `@integer`/`@minimum`/`@maximum`/`@pattern`/`@default`/`@deprecated` tags, and the `16_000`-char two-step fallback (strip tags → `unknown`).
   - Renders `CODEMODE_DTS` dynamically from a `ToolRegistrySnapshot` under `--inline-budget` (default `3000` tokens): round-robin across sorted namespaces choosing each namespace's smallest un-inlined declaration first, then emitting deferred-tool summary and runtime discovery declarations (`ALL_TOOLS`, `searchTools`, `describeTool`, `describeNamespace`).
   - Preserves backward-compatible built-in-only rendering when no `--mcp-config` is supplied.

4. **`tool_search.rs` & `sandbox.rs` — BM25 Discovery & Dynamic Sandbox Bridge:**
   - Builds a lightweight BM25 inverted index (`k1 = 1.2`, `b = 0.75`) over canonical name, raw name, namespace, description, and schema property fields (tokenizing snake_case, kebab-case, camelCase, and punctuation).
   - Extends `ExecuteRequest` with an `Arc<ToolRegistry>` (defaulting to built-ins when `None`).
   - Dynamically populates `tools` Proxy in the QuickJS prelude from the registry snapshot (both `<jsName>` and unambiguous `<rawName>` aliases), updating the missing-property `TypeError` to mention `ALL_TOOLS` and `searchTools(query)`.
   - Injects frozen `ALL_TOOLS` and async bridge functions `searchTools`, `describeTool`, and `describeNamespace` backed by Rust host callbacks.
   - Routes `dispatch_host_tool` to local `host_tools`/`shell` for built-ins and to `UpstreamClient::call_tool` for upstream tools, applying the `outputSchema` + `structuredContent` unwrap rule vs. full `CallToolResult` passthrough and recording every call in `CallLedger`.

### Seams

| Seam | Connects | Expects | Provides |
| --- | --- | --- | --- |
| MCP Config | CLI/Env (`--mcp-config`, `CODEMODE_MCP_CONFIG`, `--no-builtin-tools`, `--allow-tools`, `--inline-budget`) → `ToolRegistry` & `UpstreamManager` | Standard `mcpServers` JSON + CLI overrides | Validated server descriptors, filter policy, inline token budget |
| Upstream Transport | `UpstreamManager` → Stdio / Streamable HTTP MCP servers | MCP `2025-03-26` JSON-RPC (`initialize`, `tools/list`, `tools/call`, `notifications/cancelled`), `CancelToken`, per-server timeout | Server `instructions`, tool schemas (`inputSchema`, `outputSchema`), raw `CallToolResult`, or typed transport error |
| Schema Compiler | `ToolRegistry` → `declarations.rs` / `dts.rs` | Built-in descriptors + upstream tool schemas + `inline_budget` | Bounded `.d.ts` per tool (`≤ 16_000` chars), fair round-robin inlined `tools/list` description, deferred counts |
| Discovery Index | `ToolRegistry` → `tool_search.rs` | Registered callable tools + parameter field metadata | Frozen `ALL_TOOLS` payload, ranked BM25 `searchTools` results, `describeTool` full `.d.ts`, `describeNamespace` metadata |
| Sandbox Bridge | QuickJS prelude (`sandbox.rs`) → `ToolRegistry` / `UpstreamManager` | `tools.<name>(args)`, `searchTools`, `describeTool`, `describeNamespace`, `CancelToken` | Unwrapped `structuredContent` or full `CallToolResult` (`isError` preserved), catchable JS `Error` on transport fault, updated `CallLedger` |

## End-to-End Tests

### 1. Real `hashline` MCP + Built-In Mixed Orchestration & Collision Safety
- **Given:** `codemode mcp --mcp-config <cfg>` (and `codemode exec --mcp-config <cfg>`) configured with this repository's `hashline mcp` Stdio server under namespace `"hashline"` alongside built-in local tools.
- **When:** The host calls `tools/list` and then executes a single TypeScript script that calls `await searchTools("outline")`, `await describeTool("hashline__outline")`, `await tools.hashline__outline({ path })`, and `await tools.read({ path })`.
- **Then:** `tools.read` invokes the built-in local reader (not overwritten by `hashline`'s `read`), `tools.hashline__read` and `tools.hashline__outline` invoke `hashline` MCP, `searchTools("outline")` returns `hashline__outline` as top hit, the script returns a compact combined result, and `tools/list` contains only the single `codemode` tool with zero extra host schema entries.

### 2. 20+ Tool Upstream Server: Fair Inline Budget, Prompt-Cache Stability & Runtime Discovery
- **Given:** `codemode mcp` mounted with a 25-tool Stdio mock MCP server plus a second 5-tool namespace, configured with `--inline-budget 800`.
- **When:** The host invokes `tools/list` twice in a row, then runs a script inspecting `ALL_TOOLS`, `await searchTools("...", { limit: 5, namespace: "..." })`, `await describeNamespace(...)`, and invoking a deferred tool not present in `tools/list`.
- **Then:** Both `tools/list` responses are byte-identical (Prompt-Cache-stable), stay within the inline budget, include representative tools from every namespace via round-robin selection, note the deferred count, `ALL_TOOLS` lists all 30+ callable tools, `searchTools` ranks the matching deferred tool accurately, and calling the deferred tool succeeds.

### 3. Streamable HTTP Upstream (JSON + SSE + `Mcp-Session-Id` + Env Header Expansion)
- **Given:** A local test HTTP MCP server implementing MCP `2025-03-26` Streamable HTTP (validating an `Authorization` header expanded from `${TEST_MCP_TOKEN}`, issuing `Mcp-Session-Id`, returning `application/json` for one tool and `text/event-stream` SSE for another, and returning `structuredContent` for an `outputSchema`-declared tool).
- **When:** A script invokes both tools and an `isError: true` tool via `codemode`.
- **Then:** The `outputSchema` tool returns the unwrapped `structuredContent` object directly; the standard tool returns `{ content, isError: false, ... }`; the `isError: true` tool returns `{ content, isError: true, ... }` without throwing; and clean shutdown sends HTTP `DELETE` with `Mcp-Session-Id`.

### 4. Non-Blocking Startup, Offline Upstream Isolation & Lazy Hot Reconnect
- **Given:** `--mcp-config` containing one unreachable HTTP port / invalid Stdio command and one healthy upstream server (or a server that starts after `codemode` boots).
- **When:** `codemode mcp` starts, serves `tools.read(...)`, and later runs a script calling a tool on the previously offline server once that server comes online (or catching an error while it is still offline).
- **Then:** Startup and `tools.read(...)` succeed immediately without blocking; calling the offline server's tool throws a JS `Error` catchable with `try / catch`; once the server becomes reachable, a subsequent call lazily reconnects and succeeds.

### 5. Pure-MCP Mode (`--no-builtin-tools`), Allowlist Pruning & Proxy Error Guidance
- **Given:** `codemode` started with `--no-builtin-tools` and `--allow-tools hashline__outline,hashline__grep` (or `hashline__*`).
- **When:** A script accesses `tools.read` or `tools.nonexistent_tool`, and inspects `ALL_TOOLS` / `describeNamespace("builtin")`.
- **Then:** `tools.read` and `tools.nonexistent_tool` throw `TypeError` whose message suggests inspecting `ALL_TOOLS` / calling `searchTools(...)`, and `ALL_TOOLS` contains only the allowlisted upstream tools.

## Decisions

- **Choice (A1): Flat built-ins (`read`/`write`/`edit`/`bash`, `namespace = "builtin"`) + `<ns>__<tool>` canonical upstream names; unambiguous `<rawName>` aliases with built-in priority.**
  - **Reason/source:** User decision A1 and [ADR-0005](../adr/0005-upstream-mcp-aggregation-and-rustls-http-client.md). Matches the P2 acceptance criterion (`tools.hashline__outline(...)` + `tools.read(...)`) and prevents real-world collisions such as `hashline`'s `read`/`write` clobbering local primitives.
- **Choice (A2): Non-blocking startup + bounded concurrent first-use discovery (default 5s/server) cached per session + lazy hot reconnect on call.**
  - **Reason/source:** User decision A2 and [ADR-0005](../adr/0005-upstream-mcp-aggregation-and-rustls-http-client.md). Satisfies both "dead upstreams never block local tools" and "Prompt-Cache-stable `tools/list` with full `ALL_TOOLS` / `searchTools` visibility".
- **Choice (A3): Passthrough full `CallToolResult` (including `isError: true`); unwrap `structuredContent` directly only on non-error calls with declared `outputSchema`; throw JS `Error` on transport/protocol/timeout faults.**
  - **Reason/source:** User decision A3 and [ADR-0005](../adr/0005-upstream-mcp-aggregation-and-rustls-http-client.md). Keeps application-level MCP errors inspectable as data while preserving ergonomic typed return values for structured tools and `try/catch` resilience for transport failures.
- **Choice (A4): Pure-Rust `reqwest` + `rustls` Streamable HTTP client (POST JSON/SSE, `Mcp-Session-Id`, `${ENV}` static headers, shutdown `DELETE`; no OAuth 2.1).**
  - **Reason/source:** User decision A4, [ADR-0001](../adr/0001-rust-embedded-quickjs-codemode-distribution.md), and [ADR-0005](../adr/0005-upstream-mcp-aggregation-and-rustls-http-client.md). Delivers full standard `mcpServers` HTTP interoperability without breaking static zero-OpenSSL single-binary distribution.
- **Choice (A5): Deliver Spec (`0009`) → Slice (`ticket/0009/`), update `.grimoire/CONTEXT.md`, and record [ADR-0005](../adr/0005-upstream-mcp-aggregation-and-rustls-http-client.md).**
  - **Reason/source:** User decision A5.

## Test Plan

- **Unit tests (`declarations.rs`):** Every JSON Schema construct (`object`, `array`, `tuple`, `enum`, `const`, `anyOf`, `oneOf`, `allOf`, `additionalProperties`, nested required/optional props), local `$ref` resolution, cyclic `$ref` termination, max-expansion cap, `//` description escaping, `@integer`/`@minimum`/`@maximum`/`@pattern`/`@default`/`@deprecated` tags, `16_000`-char tag-stripping fallback and `unknown` degradation, and round-robin cross-namespace `inline_budget` fairness.
- **Unit tests (`tool_registry.rs`, `tool_search.rs`):** `to_codemode_identifier` edge cases (hyphens, dots, slashes, leading digits, JS keywords, intra-namespace collision disambiguation), built-in vs. upstream `<rawName>` collision priority, `--no-builtin-tools` and `--allow-tools` / `allowTools` / `denyTools` filtering, BM25 tokenization (snake_case/camelCase/kebab-case) and ranking accuracy, `limit` and `namespace` filtering, `describeTool` alias resolution, `describeNamespace` offline status reporting.
- **Unit & mock-transport tests (`upstream_mcp.rs`):** `mcpServers` JSON parsing and `${ENV}` expansion, Stdio request/response framing + timeout + cancellation + child-process reaping + hot reconnect after child crash, Streamable HTTP `application/json` + SSE parsing + `Mcp-Session-Id` propagation + `DELETE` teardown + connection-refused error handling.
- **Subprocess E2E tests (`crates/codemode-cli/tests/integration.rs`):** All 5 End-to-End scenarios above across both `codemode mcp` and `codemode exec`, including real `hashline` binary integration (built in the same workspace) and a 25-tool test MCP server.

## Out of Scope

- OAuth 2.1 interactive login, dynamic client registration, or automatic OAuth token refresh for Streamable HTTP upstreams.
- Legacy HTTP+SSE-only MCP transport (`2024-11-05` separate SSE GET endpoint handshake) where servers do not implement `2025-03-26` Streamable HTTP POST.
- Server-initiated MCP callbacks from upstream servers (upstream `sampling/createMessage`, `elicitation/create`, or `roots/list` requests).
- Mid-session dynamic `notifications/tools/list_changed` mutation of `codemode`'s own `tools/list` output (intentionally excluded to avoid Prompt Cache thrashing).
- Nested `tools.<ns>.<tool>` proxy hierarchy (flat `tools.<ns>__<tool>` is canonical per Decision A1).

## Future Evolution

- **OAuth 2.1 & Credential Helpers:** If remote SaaS MCP servers require interactive OAuth flows, add an opt-in auth provider layer without affecting static header / Stdio workflows.
- **Explicit Session Refresh Helper:** If long-lived sessions need to pick up newly deployed upstream tools without restarting `codemode mcp`, a future opt-in refresh call can update the discovery index while keeping `tools/list` frozen unless explicitly invalidated.
