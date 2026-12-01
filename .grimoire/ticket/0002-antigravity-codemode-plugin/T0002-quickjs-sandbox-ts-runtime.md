# Embedded QuickJS Sandbox, TypeScript Stripping & `codemode exec`

**Ticket ID:** T0002
**Source:** [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md) (REQ-D02 `exec`, REQ-S01..S06, REQ-N03)
**Status:** Done

## Goal

Implement the embedded QuickJS isolated async sandbox, in-process TypeScript type stripping, Pi-style `// @options:` pragma & budget enforcement, `tools.*` / `text()` / `image()` / `console` bindings, and the standalone `codemode exec` CLI command.

## Affected Surfaces

- `crates/codemode-cli/Cargo.toml` (add QuickJS runtime binding e.g. `rquickjs`, Tokio runtime, and in-process TS stripping crate)
- `crates/codemode-cli/src/options.rs` (first-line `// @options: {...}` parser, ceiling clamping, token/char output budget tracker)
- `crates/codemode-cli/src/transpile.rs` (in-process TS-to-JS type stripping preserving line numbers/diagnostics)
- `crates/codemode-cli/src/sandbox.rs` (isolated QuickJS async runtime, memory limit & timeout interrupt handler, `tools.{read,write,edit,bash}` + `text`/`image`/`console` injection, top-level async wrapper, output collector)
- `crates/codemode-cli/src/dts.rs` (canonical TypeScript `.d.ts` contract describing `tools`, `text`, `image`, and `// @options:` for reuse by MCP and plugin docs)
- `crates/codemode-cli/src/lib.rs` & `crates/codemode-cli/src/main.rs` (wire `codemode exec` branch)

## Approach

- Parse optional first-line `// @options: {...}` JSON pragma (`timeout_ms`, `max_output_tokens`) and merge with explicit call/CLI overrides clamped to server-configured hard ceilings.
- Strip TypeScript syntax (type annotations, `interface`/`type` declarations, generics, `as` casts, `satisfies`) in-process without external runtimes, surfacing clear syntax errors with line numbers.
- Wrap user code in an async IIFE (`(async () => { ... })()`) evaluated inside a brand-new per-call QuickJS `AsyncRuntime`/`AsyncContext` with:
  - Hard QuickJS memory limit and wall-clock interrupt handler aborting infinite loops cleanly.
  - Zero Node/Bun/OS globals (no `require`, `process`, `fetch`, `Bun`, `Deno`, raw `fs`, or unbounded OS timers).
  - Async JS globals: `tools.read`, `tools.write`, `tools.edit`, `tools.bash` bridged to `host_tools` so `Promise.all` and `Promise.allSettled` run concurrently.
  - Output helpers: `text(value)` and `image(dataOrPath, mimeType?)` appending structured output blocks, plus top-level `return` value serialization and `console.log`/`console.error` capture fallback.
- Enforce `max_output_tokens` budget on collected text output with a clear truncation marker so intermediate tool payloads processed in JS never inflate returned context.
- Wire `codemode exec` to accept inline code (`-e`/`--code`), script file path, or `stdin`, with `--cwd`, `--root`/`--restrict-root`, `--timeout-ms`, `--max-output-tokens`, and `--json` output modes.

## Dependencies and Coordination

- **Blocked by:** `T0001` (requires `crates/codemode-cli` crate, `HostContext`, and `host_tools` implementations).
- **Blocks:** `T0003` (`codemode mcp` delegates execution and output blocks to `sandbox.rs` and imports the canonical `.d.ts` from `dts.rs`).
- **Coordination risks:** Shares `lib.rs` and `main.rs` with `T0004`; edit only the `exec` dispatch branch and sandbox module exports. Define the canonical `.d.ts` contract in `dts.rs` (or a shared template) so `T0003` and `T0004` stay aligned.

## Acceptance

- [ ] A fresh QuickJS context executes plain JS and TypeScript (`interface`, typed params, generics, `as` casts, `async`/`await`) with zero external JS/TS runtime installed.
- [ ] `Promise.all([tools.read(...), tools.bash(...)])` executes concurrently and returns only the script's final `return` / `text()` / `image()` output (intermediate file contents stay inside QuickJS).
- [ ] Attempts to access `require`, `process`, `fetch`, or raw filesystem APIs fail inside the sandbox with JS reference errors.
- [ ] `// @options: {"timeout_ms": 200}` interrupts `while (true) {}` promptly and returns a structured timeout error without hanging.
- [ ] `// @options: {"max_output_tokens": 200}` truncates oversized output with an explicit truncation notice.
- [ ] `codemode exec` works with inline code, file path, and `stdin` on the host OS; `cargo test -p codemode-cli --lib` passes with zero Clippy warnings.

## Out of Scope

- MCP JSON-RPC Stdio framing (`T0003`).
- Persistent cross-call REPL variable state (excluded per spec Out of Scope).
- External MCP tool proxying (excluded per spec Out of Scope).
