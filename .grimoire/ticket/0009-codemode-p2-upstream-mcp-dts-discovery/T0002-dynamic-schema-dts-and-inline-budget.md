# Dynamic JSON Schema → TypeScript `.d.ts` Compiler & Fair Inline Budgeter

**Ticket ID:** T0002
**Source:** [0009-codemode-p2-upstream-mcp-dts-discovery.md](../../spec/0009-codemode-p2-upstream-mcp-dts-discovery.md) (`REQ-D01`–`REQ-D05`)
**Status:** Done

## Goal

Port Pi's `declarations.ts` JSON Schema → TypeScript declaration converter to Rust (`declarations.rs`) and upgrade `dts.rs` to render dynamic, Prompt-Cache-stable, cross-namespace fairly budgeted `tools/list` descriptions under `--inline-budget` (default `3000` estimated tokens).

## Affected Surfaces

- `crates/codemode-cli/src/declarations.rs` (new): JSON Schema → TypeScript type and tool signature compiler with local `$ref` expansion, comments, constraint tags, and `16_000`-char size guard.
- `crates/codemode-cli/src/dts.rs`: Dynamic `CODEMODE_DTS` assembly from tool/namespace descriptors, round-robin cross-namespace `inline_budget` allocator, deferred-tool summary, and runtime discovery global declarations (`ALL_TOOLS`, `searchTools`, `describeTool`, `describeNamespace`), while keeping built-in-only rendering backward-compatible.
- `crates/codemode-cli/src/lib.rs`: Export `pub mod declarations;`.

## Approach

- Implement pure-Rust schema translation in `declarations.rs`:
  - Support `string`, `number`, `integer` (rendered as `number` + `@integer`), `boolean`, `null`, `enum`, `const`, `object` (required vs optional `?`, quoted non-identifier keys, nested objects), `array` (`items`), `tuple` (`prefixItems` and array-valued `items`), `anyOf` / `oneOf` (unions), `allOf` (intersections / merged shapes), and `additionalProperties` (`true` / schema → `[key: string]: T` / `Record<string, T>`).
  - Resolve local JSON Pointer `$ref` (`#/...`) against the root schema with an active-ref recursion stack (cycle detection → safe degradation instead of stack overflow) and a hard maximum expansion counter.
  - Render `description` fields as `//` line comments (properly sanitizing multi-line text) and non-TS validation constraints as `@integer`, `@minimum`, `@maximum`, `@pattern`, `@default`, and `@deprecated` tags.
  - Enforce the `16_000`-character single-tool declaration ceiling: first re-render with constraint tags stripped; if still > `16_000` chars, degrade oversized input/output schema portions to `unknown`.
  - Render return types cleanly: declared `outputSchema` → compiled TypeScript return type; otherwise standard `CallToolResult` type (`{ content: Array<...>; isError?: boolean; structuredContent?: Record<string, unknown> }`), plus exact built-in return types (`ReadResult`, `WriteResult`, `EditResult`, `BashResult`).
- Implement deterministic cross-namespace fair inline budgeting in `dts.rs`:
  - Estimate tokens using `ceil(chars / 4)` (matching P0's estimator) against `inline_budget` (default `3000`).
  - Sort namespaces deterministically (built-in first if enabled, then upstream namespaces lexicographically) and sort tools within each namespace by rendered character cost ascending (tie-breaking by canonical name).
  - Perform round-robin passes across namespaces, admitting each namespace's lowest-cost remaining tool that fits the remaining budget until no tool fits.
  - Emit a concise deferred-tool notice (counts per namespace + discovery helper hints) whenever tools are deferred or upstream namespaces exist, alongside the 4 discovery global declarations (`ALL_TOOLS`, `searchTools`, `describeTool`, `describeNamespace`).

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** `T0003` (`ToolRegistry` calls `declarations.rs` / `dts.rs` to pre-render tool signatures and inline-budgeted `tools/list` output).
- **Coordination risks:** `crates/codemode-cli/src/lib.rs` is also edited by `T0001`; limit changes in `lib.rs` to exporting `pub mod declarations;`. Keep existing `CODEMODE_DTS` constant or built-in default helper compatible so existing unit/MCP tests keep compiling until `T0005`.

## Acceptance

- [ ] `declarations.rs` accurately converts `object`, `array`, `tuple`, `enum`, `const`, `anyOf`, `oneOf`, `allOf`, `additionalProperties`, nullable unions, and local `$ref` schemas into valid TypeScript syntax.
- [ ] Self-referential / mutually cyclic `$ref` schemas and deeply nested schemas terminate cleanly without stack overflow or panic.
- [ ] Field `description` renders as `//` comments, and `@integer`, `@minimum`, `@maximum`, `@pattern`, `@default`, `@deprecated` tags are emitted when present.
- [ ] A single tool exceeding `16_000` chars first strips constraint tags; if still over `16_000` chars, degrades to `unknown` while staying ≤ `16_000` chars.
- [ ] Under a tight `inline_budget` with one large (25-tool) namespace and one small (3-tool) namespace, round-robin allocation includes representative lowest-cost tools from *both* namespaces before exhausting budget, produces byte-identical output across repeated calls, and includes deferred-tool counts and discovery guidance.
- [ ] `cargo test -p codemode-cli declarations` and `cargo test -p codemode-cli dts` pass.

## Out of Scope

- Remote HTTP `$ref` fetching (only local `#/...` JSON Pointers are supported).
- Runtime MCP connections (`T0001`), registry management (`T0003`), or QuickJS bindings (`T0004`).
