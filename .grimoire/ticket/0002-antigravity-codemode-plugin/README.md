# Antigravity Pi-Style CodeMode Plugin & Standalone Binary (`codemode`)

**Source:** [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md)
**Ticket folder:** `.grimoire/ticket/0002-antigravity-codemode-plugin/`

## Overview

Add a standalone, zero-runtime-dependency Rust crate (`crates/codemode-cli`, binary `codemode`) and an installable Antigravity plugin bundle (`plugins/codemode/`) to `d:\work\toolbox`, delivering Pi-parity CodeMode execution across Antigravity App, CLI, and IDE as well as standalone CLI usage.

Key constraints carried from the spec:
- Embedded QuickJS sandbox compiled into the Rust binary with in-process TypeScript type stripping — no external Node/Bun/Deno/Python runtime required.
- Pure Pi-style minimalist local tool surface (`tools.read`, `tools.write`, `tools.edit`, `tools.bash`) exposed via a single primary MCP tool (`codemode`, registered `"eager": true`), with **no external MCP proxying** and **no persistent cross-call REPL state**.
- Dual-mode coexistence in Antigravity: hybrid rules/skill by default, strict `agents/codemode.md` Custom Agent (`mainAgent: true`), and opt-in root `hooks.json` (`"enabled": false` by default) calling `codemode hook pre-tool-use`.
- Installer never modifies `~/.gemini/config/config.json`; `codemode mcp` keeps `stdout` strictly reserved for MCP JSON-RPC frames.

## Delivery Surfaces

- **Workspace & Core Crate:** Root `Cargo.toml`, `crates/codemode-cli/Cargo.toml`, `crates/codemode-cli/src/{main.rs,lib.rs,cli.rs,host_tools.rs,shell.rs,options.rs,transpile.rs,sandbox.rs,mcp.rs,hook.rs,install.rs}`
- **Antigravity Plugin Bundle:** `plugins/codemode/{plugin.json,mcp_config.json,hooks.json,README.md,agents/codemode.md,skills/codemode/SKILL.md,rules/AGENTS.md}`
- **Automated Tests:** Unit tests in `crates/codemode-cli/src/` and end-to-end integration tests in `crates/codemode-cli/tests/`
- **Build, CI & Docs:** `scripts/build.{sh,ps1}`, `.github/workflows/{ci.yml,release.yml}`, `README.md`, `crates/codemode-cli/README.md`, `plugins/codemode/README.md`

## Dependencies

| Producer | Consumer | Why consumer cannot proceed first |
| --- | --- | --- |
| T0001 | T0002 | Sandbox runtime binds directly to `host_tools` (`read`/`write`/`edit`/`bash`) and wires `codemode exec` into the `crates/codemode-cli` crate |
| T0001 | T0004 | `codemode hook` and `codemode install`/`uninstall` plug into the `crates/codemode-cli` workspace crate and CLI command schema |
| T0002 | T0003 | `codemode mcp` delegates `tools/call` execution and `text`/`image`/error serialization to the QuickJS sandbox engine |
| T0003, T0004 | T0005 | End-to-end integration suite exercises `exec`, `mcp` JSON-RPC, `install`, `hook`, and the complete `plugins/codemode/` bundle together |
| T0003, T0004 | T0006 | Build/packaging scripts, CI release matrix, and documentation require finalized CLI flags, binary outputs, and plugin bundle structure |

## Coordination

| Tickets | Risk | Strategy |
| --- | --- | --- |
| T0002, T0004 | Shared wiring files (`crates/codemode-cli/src/lib.rs`, `src/main.rs`, `Cargo.toml`) | `T0001` establishes module declarations and subcommand dispatch stubs; `T0002` owns `sandbox`/`transpile`/`options` + `exec` branch, `T0004` owns `hook`/`install` + plugin assets |
| T0003, T0004 | Embedded `.d.ts` API description consistency across MCP tool description (`mcp.rs`), `agents/codemode.md`, and `skills/codemode/SKILL.md` | Share one canonical `.d.ts` contract string/file referenced by both `mcp.rs` and plugin markdown templates so API signatures never drift |

## Recommended Order

1. **Wave 1:** `T0001` (Cargo workspace member, CLI schema, path guardrail, and 4 Pi-parity local host primitives).
2. **Wave 2 (parallel with light coordination on `lib.rs`/`main.rs`):** `T0002` (embedded QuickJS sandbox, TS stripping, options pragma, `codemode exec`) and `T0004` (Antigravity plugin bundle, `PreToolUse` hook, `codemode install`/`uninstall`).
3. **Wave 3:** `T0003` (`codemode mcp` Stdio JSON-RPC server exposing the eager `codemode` tool).
4. **Wave 4 (parallel):** `T0005` (automated E2E integration suite + live Antigravity verification checklist) and `T0006` (cross-platform build scripts, GitHub Actions CI/Release, and documentation).

## Ticket Index

| Ticket | File | Outcome |
| --- | --- | --- |
| T0001 | [T0001-crate-scaffold-host-primitives.md](./T0001-crate-scaffold-host-primitives.md) | `crates/codemode-cli` workspace setup, CLI schema, optional root guardrail, and Pi-parity `read`/`write`/`edit`/`bash` host primitives |
| T0002 | [T0002-quickjs-sandbox-ts-runtime.md](./T0002-quickjs-sandbox-ts-runtime.md) | Embedded QuickJS isolated async sandbox, in-process TS stripping, `// @options:` budgets, `text`/`image` outputs, and `codemode exec` |
| T0003 | [T0003-mcp-stdio-server.md](./T0003-mcp-stdio-server.md) | `codemode mcp` Stdio JSON-RPC server exposing the single `codemode` tool with strict stdout framing hygiene |
| T0004 | [T0004-antigravity-plugin-hook-installer.md](./T0004-antigravity-plugin-hook-installer.md) | `plugins/codemode/` Antigravity plugin bundle (hybrid rules/skill, strict Custom Agent, opt-in root `hooks.json`), `codemode hook`, and `codemode install`/`uninstall` |
| T0005 | [T0005-e2e-integration-and-live-verification.md](./T0005-e2e-integration-and-live-verification.md) | End-to-end automated integration suite covering all spec scenarios plus live Antigravity App/CLI verification |
| T0006 | [T0006-build-ci-and-docs.md](./T0006-build-ci-and-docs.md) | Cross-platform build/packaging scripts, CI/Release workflow extensions, and workspace/crate/plugin documentation |
