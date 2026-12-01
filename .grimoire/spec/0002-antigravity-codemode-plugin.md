# Antigravity Pi-Style CodeMode Plugin & Standalone Binary (`codemode`)

**Spec ID:** 0002
**Status:** Draft
**Date:** 2026-12-01
**Sources:** User request (`/grimoire-refine`) and settled decisions (Round 1 A1–A4, Round 2 A1–A4); Antigravity customization/plugin/MCP/hooks/subagents documentation (`antigravity.google/docs/{mcp,subagents}.md`, `agy-customizations/docs/{plugins,mcp_servers,hooks}.md`); Pi Codemode (`pi.dev` / `@earendil-works/pi-codemode`) verified mechanics; `d:\work\toolbox\Cargo.toml`.

## Requirements

### 1. Workspace Integration & Dual Distribution
- **REQ-D01 (Rust Cargo Workspace Member):** Add a new Rust crate `crates/codemode-cli` to the `d:\work\toolbox` Cargo Workspace (root `Cargo.toml`), producing a standalone, zero-runtime-dependency cross-platform binary `codemode` (`codemode.exe` on Windows) targeting Linux, Windows, and macOS consistent with `toolbox`'s distribution model.
  - *Constraint note:* Rust is mandated by user preference after verifying that Antigravity plugins spawn any native executable via Stdio MCP (`mcp_config.json`) and lifecycle hooks (`hooks.json`) and do not require the Antigravity Python SDK.
- **REQ-D02 (Standalone Binary Mode):** The `codemode` binary MUST be usable directly outside Antigravity via CLI subcommands:
  - `codemode exec` — execute a JavaScript/TypeScript CodeMode script (from inline flag, file path, or `stdin`) against a target working directory and print structured or text output.
  - `codemode mcp` — run as a Model Context Protocol (MCP) Stdio server exposing the CodeMode tool.
  - `codemode hook pre-tool-use` — run as an Antigravity `PreToolUse` hook filter reading protojson from `stdin` and emitting a `PreToolUse` decision JSON on `stdout`.
  - `codemode install` / `codemode uninstall` — install, update, or remove the Antigravity plugin bundle into either the user-global plugin root (`~/.gemini/config/plugins/codemode/`) or a workspace plugin root (`<workspace>/.agents/plugins/codemode/`), wiring `mcp_config.json` and `hooks.json` to the resolved binary path.
- **REQ-D03 (Antigravity Plugin / Extension Bundle):** Provide a native Antigravity plugin directory at `plugins/codemode/` containing:
  - `plugin.json` (manifest with `name: "codemode"`, `displayName`, `description`, `version`, `suggestedPrompts`, using only supported top-level manifest fields).
  - `mcp_config.json` (Stdio MCP server entry named `"codemode"` running `codemode mcp`, with `"tools": { "codemode": { "eager": true } }` so the model invokes it directly without a lazy schema-read round-trip).
  - `agents/codemode.md` (strict-mode Custom Agent with `mainAgent: true` and `subagent: true`).
  - `skills/codemode/SKILL.md` (on-demand `/codemode` runbook and TypeScript `.d.ts` API reference).
  - `rules/AGENTS.md` (default hybrid-mode guidance).
  - `hooks.json` (strict-mode `PreToolUse` hook placed strictly at the plugin root per Antigravity native plugin discovery rules, shipped with `"enabled": false` by default).

### 2. Pi-Parity CodeMode Sandbox & Language Semantics
- **REQ-S01 (Embedded QuickJS Sandbox):** Execute model-generated scripts inside an embedded QuickJS engine compiled into the Rust binary (no external Node/Bun/Deno/Python runtime required).
- **REQ-S02 (Strict Capability Isolation):** Consistent with Pi Codemode, each invocation runs in a fresh, isolated QuickJS context with **no raw filesystem access, no raw network access, no OS timers/process spawning, and no Node/Bun standard library APIs**. The script can interact with the host environment **only** through the explicitly injected host globals (`tools.*`, `text`, `image`, `console`).
- **REQ-S03 (TypeScript & JavaScript Input):** Accept both JavaScript and TypeScript scripts. Strip TypeScript type annotations in-process before evaluating in QuickJS, and publish a concise `.d.ts` type contract in the MCP tool description, skill, and custom agent prompt so models write accurately typed async scripts.
- **REQ-S04 (Async Execution & Concurrency):** Wrap script execution in an async top-level context supporting `await`, `Promise.all`, `Promise.allSettled`, loops, and in-memory filtering/transformation across concurrent host tool invocations.
- **REQ-S05 (Pi-Style Options Pragma & Resource Budgets):** Support Pi's first-line options pragma `// @options: {"timeout_ms": <int>, "max_output_tokens": <int>}` alongside explicit MCP tool arguments (bounded by configurable hard ceilings on the server/CLI) to enforce:
  - Execution wall-clock timeout (interrupting runaway JS loops and killing spawned child processes on expiry).
  - QuickJS memory ceiling.
  - Output token/character budget truncation so large intermediate tool results remain inside the sandbox and only bounded final output enters the LLM context ("no context tax").
- **REQ-S06 (Pi-Style Output & Return Semantics):** Support:
  - Explicit `text(value)` and `image(dataOrPath, mimeType?)` output helpers emitting structured MCP content blocks.
  - Capturing the script's top-level `return` value (serialized cleanly as text/JSON when non-`undefined`), plus `console.log`/`console.error` capture when no explicit output is returned, while keeping unprinted intermediate tool results out of the returned payload.
  - Structured error reporting including syntax/type-strip errors, runtime exceptions with line numbers, and tool errors.

### 3. Pi-Parity Minimal Host Tool Surface (Local Only)
- **REQ-T01 (Single Primary MCP Tool):** Expose **one** primary MCP tool named `codemode` accepting `{ code: string, cwd?: string, timeout_ms?: number, max_output_tokens?: number }`. Do **not** expose external MCP proxy/aggregation tools.
- **REQ-T02 (`tools.read`):** Async host function `tools.read({ path, offset?, limit? })`:
  - Reads UTF-8 text files (supporting optional 1-based line `offset` and line `limit` slicing) and returns file content/metadata.
  - Detects supported image files (e.g., PNG, JPEG, WebP, GIF) and returns an image payload compatible with `image(...)` / MCP image content blocks.
  - Resolves relative paths against the active execution `cwd`.
- **REQ-T03 (`tools.write`):** Async host function `tools.write({ path, content })`:
  - Creates a new file or overwrites an existing file, automatically creating missing parent directories and persisting atomically where supported.
- **REQ-T04 (`tools.edit`):** Async host function `tools.edit({ path, oldText, newText })`:
  - Performs exact surgical string replacement.
  - Fails with an explicit, actionable error if `oldText` matches `0` times or more than `1` time (matching Pi's exact-match `edit` contract, never silently applying ambiguous replacements).
- **REQ-T05 (`tools.bash`):** Async host function `tools.bash({ command, cwd?, timeout_ms? })`:
  - Executes a shell command (`sh -c` on Unix; configured shell or PowerShell/`cmd` on Windows) with working directory resolution, timeout enforcement, and process-tree termination on timeout.
  - Returns a structured object `{ output, exit_code, truncated, wall_time_seconds }` matching Pi's `tools.bash` contract.

### 4. Dual-Mode Coexistence in Antigravity (App, CLI, IDE)
- **REQ-M01 (Default Hybrid Mode):** When the plugin is enabled with default settings:
  - `rules/AGENTS.md` and `skills/codemode/SKILL.md` guide the agent to prefer `codemode` whenever a task involves multi-step exploration, parallel file reads, loops/filtering over large outputs, or chained read-edit-test cycles, while leaving Antigravity native tools functional for single-step interactive operations.
  - `hooks.json` ships `"enabled": false` so ordinary conversations are not disrupted unexpectedly.
- **REQ-M02 (Strict Pi Mode via Custom Agent):** `agents/codemode.md` declares a dedicated agent (`mainAgent: true`, `subagent: true`) whose system prompt embeds the CodeMode `.d.ts` contract and whose `tools` allowlist restricts execution to the `codemode` MCP tool (eliminating sequential native tool-call chatter).
- **REQ-M03 (Optional Global Strict Mode via `PreToolUse` Hook):** When the user enables the hook in `hooks.json` (or via a `codemode install --strict-hook` / toggle flag), `codemode hook pre-tool-use` inspects `toolCall.name` from Antigravity's camelCase protojson `stdin` payload:
  - Returns `{"decision": "deny", "reason": "...use codemode..."}` for direct native file/shell tools (`read_file`, `view_file`, `write_file`, `create_file`, `edit_file`, `replace_file_content`, `multi_replace_file_content`, `run_command`, `grep_search`, `find_by_name`, `list_dir`), redirecting the model to `codemode`.
  - Returns `{"decision": "allow"}` for `codemode` itself (and non-blocked control/UI tools such as `ask_question`, `update_steps`, `update_focus`, `finish`, or explicitly configured allowlisted tools).

### 5. Cross-Platform, Security & Operational Guarantees
- **REQ-N01 (Workspace Path Guardrail Option):** Support an optional `--root <dir>` / `--restrict-root` boundary flag on `codemode mcp` and `codemode exec` that canonicalizes paths and rejects escapes outside the configured workspace root (defaulting to unconstrained host working directory when unset to match Pi's default local developer ergonomics, while allowing strict containment when configured).
- **REQ-N02 (MCP Stdio Framing Hygiene):** `codemode mcp` MUST keep `stdout` strictly reserved for MCP JSON-RPC frames; all diagnostic logging MUST go to `stderr` or an optional log file so MCP framing is never corrupted.
- **REQ-N03 (Cross-Platform Portability):** All core runtime, host tools, installer, and hook logic run natively inside the single Rust binary across Linux, Windows, and macOS without requiring external shell scripts (`sh`/`jq`/`python`/`node`).
- **REQ-N04 (Build, Test & Documentation Parity):** Extend repository build/CI/documentation surfaces (`README.md`, `crates/codemode-cli/README.md`, `plugins/codemode/README.md`, `scripts/`, `.github/workflows/`) to cover `codemode-cli` alongside `fsm-cli`.

## Solution

Organize the implementation as a new Rust crate `crates/codemode-cli` inside the `toolbox` workspace paired with a self-contained plugin template directory `plugins/codemode/`:

1. **Runtime & Sandbox (`crates/codemode-cli/src/sandbox.rs`, `transpile.rs`, `options.rs`):**
   - Parse optional Pi-style first-line `// @options: {...}` pragmas and merge with tool/CLI limits using safe ceilings.
   - Strip TypeScript types in-process (e.g., via `oxc` or `swc` lightweight TS stripping) into clean ES2020+ JavaScript before QuickJS evaluation.
   - Embed QuickJS via `rquickjs` (with async runtime support on Tokio), configuring memory limit and interrupt handler for wall-clock timeouts.
   - Inject only `tools` (`read`, `write`, `edit`, `bash`), `text`, `image`, and `console` into a fresh per-call context; do not expose raw filesystem, network, or Node globals.
   - Collect emitted `text()`/`image()` blocks and the top-level `return` value, enforcing `max_output_tokens` truncation.

2. **Local Host Primitives (`crates/codemode-cli/src/host_tools.rs`, `shell.rs`):**
   - Implement `read` (UTF-8 line slicing + image MIME/base64 detection), `write` (auto parent dir creation + atomic temp-file persist), `edit` (strict unique `oldText` match validation + atomic persist), and `bash` (cross-platform command execution, combined output capture, byte/token truncation flag, wall-clock duration, and timeout process-group/job-object kill).
   - Apply optional workspace root canonicalization guard when `--restrict-root` is enabled.

3. **MCP Stdio Server (`crates/codemode-cli/src/mcp.rs`):**
   - Implement MCP Stdio JSON-RPC transport exposing the single tool `codemode` with JSON Schema and concise embedded `.d.ts` usage guidance in its tool description.
   - Map `text` and `image` sandbox outputs directly to MCP `CallToolResult` content blocks (`type: "text"` and `type: "image"`).

4. **Antigravity Hook & Installer (`crates/codemode-cli/src/hook.rs`, `install.rs`):**
   - `hook.rs` implements the `PreToolUse` stdin/stdout JSON contract (camelCase `toolCall.name`, `decision`, `reason`).
   - `install.rs` materializes `plugins/codemode/` assets (embedded via `include_str!` or copied from template) into `~/.gemini/config/plugins/codemode/` or `.agents/plugins/codemode/`, writing the resolved binary path into `mcp_config.json` and `hooks.json` without touching `~/.gemini/config/config.json`.

5. **Plugin Bundle (`plugins/codemode/`):**
   - `plugin.json`, `mcp_config.json` (`eager: true` for `codemode`), `agents/codemode.md`, `skills/codemode/SKILL.md`, `rules/AGENTS.md`, `hooks.json` (`enabled: false` default), and `README.md`.

### Seams

| Seam | Connects | Expects | Provides |
| --- | --- | --- | --- |
| Antigravity MCP Stdio | Antigravity Host (App/CLI/IDE) → `codemode mcp` | JSON-RPC over `stdin` (`initialize`, `tools/list`, `tools/call` for `codemode`) | Strict JSON-RPC over `stdout`; single `codemode` tool declaration; `text`/`image` content blocks and `isError` status |
| Sandbox-to-Host Bridge | QuickJS Async Runtime → `host_tools` | Validated JS argument objects for `tools.{read,write,edit,bash}` + execution `cwd` & timeout budget | Async JS Promises resolving to typed objects/strings or structured JS `Error`s; zero raw OS access |
| TypeScript Preprocessor | `sandbox` → `transpile` | Raw JS or TS script string | Valid ES module/async-body JS runnable by QuickJS, or syntax error with source line/column |
| Antigravity `PreToolUse` Hook | Antigravity Hook Runner → `codemode hook pre-tool-use` | Protojson camelCase payload on `stdin` (`toolCall.name`, `toolCall.args`, `cwd`, `hookEventName`) | JSON on `stdout` with `decision` (`allow`/`deny`) and redirect `reason` |
| Plugin Installer | `codemode install` → Antigravity Customization Root | Target scope (`global` or `workspace`), resolved `codemode` binary path, optional `--strict-hook` flag | Valid `plugins/codemode/` bundle (`plugin.json`, root `hooks.json`, `mcp_config.json`, `agents/`, `skills/`, `rules/`) without modifying `config.json` |

## End-to-End Tests

### 1. Parallel Read + Filter + Edit + Test in One Turn (No Context Tax)
- **Given:** A temporary workspace containing 10 source files where 2 contain a target token, and a test script that checks replacement.
- **When:** `codemode exec` (and `codemode mcp` via `tools/call`) executes a single TypeScript script using `Promise.all` over `tools.read`, filters matches in JS memory, calls `tools.edit` on the 2 matching files, runs `tools.bash`, and returns a compact JSON summary.
- **Then:** Both files are atomically updated, `tools.bash` reports `exit_code === 0`, and the returned payload contains only the compact summary (none of the 10 raw file bodies).

### 2. Sandbox Isolation & Timeout Enforcement
- **Given:** A malicious or runaway script attempting (a) `require("fs")` / `process.exit` / `fetch(...)`, or (b) an infinite `while (true) {}` loop with `// @options: {"timeout_ms": 200}`.
- **When:** Executed via `codemode exec` or `codemode mcp`.
- **Then:** (a) Fails cleanly with a reference error confirming no Node/OS globals exist; (b) terminates promptly after ~200 ms with a timeout error and leaves no hung worker thread or orphan child process.

### 3. Exact `tools.edit` Guardrail & Output Budget Truncation
- **Given:** A file containing duplicate occurrences of `"foo"`, and a script producing 200 KB of output with `// @options: {"max_output_tokens": 200}`.
- **When:** The script calls `tools.edit({ path, oldText: "foo", newText: "bar" })` and later emits oversized text.
- **Then:** `tools.edit` rejects the ambiguous replacement without modifying the file; the oversized output is truncated to fit the configured token budget with an explicit truncation notice.

### 4. Antigravity Plugin Install & `PreToolUse` Strict Hook Flow
- **Given:** A clean temporary Antigravity customization root (`--target-dir <tmp>`).
- **When:** Running `codemode install --target-dir <tmp>` followed by piping Antigravity `PreToolUse` payloads for `read_file`, `run_command`, and `mcp_codemode_codemode` into `codemode hook pre-tool-use`.
- **Then:** The installed bundle contains valid `plugin.json`, root `hooks.json` (`"enabled": false` by default), `mcp_config.json` (`"eager": true`), `agents/codemode.md`, `skills/codemode/SKILL.md`, and `rules/AGENTS.md`; `codemode hook pre-tool-use` denies `read_file` and `run_command` with a redirect reason and allows `mcp_codemode_codemode` and `ask_question`.

## Decisions

- **Choice:** Implement in **Rust** (`crates/codemode-cli`) with an embedded **QuickJS** engine + in-process TypeScript stripping, rather than Node/Bun/Python.
  - **Reason/source:** User explicitly preferred Rust and dual distribution (standalone binary + internal extension) if Antigravity does not mandate Python SDK. Verified via Antigravity MCP (`mcp_servers.md`) and Hook (`hooks.md`) docs that plugins spawn any native Stdio executable. Matches `toolbox`'s zero-runtime-dependency Rust workspace philosophy (`Cargo.toml`).
- **Choice:** Pure Pi-style minimalist local toolset (`tools.read`, `tools.write`, `tools.edit`, `tools.bash`) exposed through a single primary MCP tool (`codemode`), with **no external MCP proxying**.
  - **Reason/source:** User selected pure Pi-style scope (Round 1 A1) and Pi parity for sandbox/API surface (Round 2 A2–A4). Verified Pi Codemode mechanics via `pi.dev` / `@earendil-works/pi-codemode`.
- **Choice:** Dual-mode coexistence in Antigravity: hybrid rules/skill by default + strict `agents/codemode.md` Custom Agent + opt-in `PreToolUse` hook (`"enabled": false` by default) in `hooks.json`.
  - **Reason/source:** User selected dual-mode coexistence (Round 1 A2) and Pi parity (Round 2 A3). Keeping `hooks.json` disabled by default prevents unexpectedly breaking unrelated Antigravity chats while allowing one-switch strict enforcement across App and CLI.
- **Choice:** Place `hooks.json` directly at `plugins/codemode/hooks.json` and never modify `~/.gemini/config/config.json` during `codemode install`.
  - **Reason/source:** Verified Antigravity plugin constraints (`agy-customizations/docs/plugins.md`, `builtin/skills/plugin/SKILL.md`): native plugins only discover root `hooks.json`, and `config.json` is owned by the Antigravity Language Server.

### Explicit Assumptions (Reversible)
- **Crate & binary naming:** Crate at `crates/codemode-cli`, binary named `codemode` (`codemode.exe`), plugin directory and manifest `name` set to `codemode`.
- **Tool name in Custom Agent allowlist:** Because Antigravity registers eager MCP tools as `mcp_<serverName>_<toolName>` (`docs/mcp.md`) and `docs/subagents.md` warns that unmapped tool names in `agents/*.md` `tools:` can cause hangs, the exact `tools:` entry in `agents/codemode.md` (`mcp_codemode_codemode`) must be validated against a live Antigravity App/CLI session during plugin verification.
- **Default resource budgets:** When neither `// @options:` nor tool args specify limits, default ceilings (e.g., 30s timeout, bounded output budget, bounded QuickJS heap) will be configurable via CLI/env flags rather than hardcoded irreversibly.

## Test Plan

- **Unit tests (`crates/codemode-cli/src/`):** Options pragma parsing, TS-to-JS type stripping (interfaces, type annotations, generics, `as` casts, async functions), QuickJS sandbox isolation & timeout interruption, `tools.{read,write,edit,bash}` edge cases (missing file, image MIME detection, 0-match/multi-match `edit`, atomic write, Windows & Unix shell execution), output token truncation, and `PreToolUse` hook decision logic.
- **Integration tests (`crates/codemode-cli/tests/`):** Subprocess MCP Stdio JSON-RPC handshake (`initialize` → `tools/list` → `tools/call`), CLI `exec`/`install`/`uninstall`/`hook` end-to-end tests, and plugin manifest/JSON validation.
- **Live Antigravity smoke verification (manual/interactive):** Install into `~/.gemini/config/plugins/codemode/`, verify live discovery in Antigravity App & CLI (`agy`), confirm eager tool registration and `agents/codemode.md` tool invocation without hanging, and verify optional strict hook behavior when enabled.

## Out of Scope

- Proxying, discovering, or aggregating other external MCP servers inside the CodeMode sandbox (explicitly excluded in Round 1 A1).
- Persistent multi-turn REPL memory state across separate `codemode` tool calls (excluded to remain consistent with Pi's isolated per-execution QuickJS sandbox model).
- Invoking Antigravity host-private internal tools or modifying Antigravity's core planner loop / `~/.gemini/config/config.json`.
- Built-in non-LLM auxiliary model bindings (e.g., classifier/vision models) or `pi-codemode-snippets` disk-snippet promotion (deferred to Future Evolution).

## Future Evolution

- **Snippet Promotion (`// @snippet:`):** Save frequently used CodeMode scripts into reusable named skills or tools once core Pi parity is stable.
- **Optional External MCP Bridge Mode:** If users later want Cloudflare/Pi-1.0-style MCP aggregation, add an opt-in `--mcp-bridge` module behind a Cargo feature flag without bloating the default minimalist binary.
- **OS-Level Bash Containment (`pi-sandbox` parity):** Integrate optional OS-level sandboxing for `tools.bash` beyond path-root checks if untrusted-repo execution becomes a requirement.
