# Hash-Anchored Agent Editing Tool & Multi-Host / Antigravity Plugin (`hashline`)

**Source:** [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md)
**Ticket folder:** `.grimoire/ticket/0003-hashline-edit-agent-tool/`

## Overview

Add a standalone, zero-runtime-dependency Rust crate (`crates/hashline-cli`, binary `hashline`) and native Google Antigravity plugin bundle (`plugins/hashline/`) to `d:\work\toolbox`, delivering full `npm:pi-hashline-edit-pro` v7.2.1 parity plus MCP-native `write` and atomic `batch` across **Antigravity App, CLI (`agy`), and IDE** as well as mainstream coding agents (**Claude Code, Codex CLI, Cursor, Gemini CLI, OpenCode**, and generic MCP/CLI hosts).

Key constraints carried from the spec and ADRs ([ADR-0001](../../adr/0001-rust-embedded-quickjs-codemode-distribution.md), [ADR-0002](../../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md), [ADR-0003](../../adr/0003-rust-native-hashline-engine-and-mcp-batch-write-parity.md), [ADR-0004](../../adr/0004-multi-host-agent-distribution-and-antigravity-surface-parity.md)):
- Single native Rust binary with embedded compressed 1,353,139-entry 5-char anchor table, bundled SQLite (`rusqlite`), in-process ripgrep core (`grep-*`/`ignore`), and compiled native `tree-sitter` grammars — zero external Node/Bun/Python/SQLite/`rg` runtime dependencies.
- Allocation-based exclusive session anchors (`anchor│content`), canonicalized xxHash32 line checksums, strict stale/drift rejection (`[E_STALE_ANCHOR]`, `[E_RANGE_STALE]`), zero fuzzy matching, and persistent single-level undo.
- Full 11-tool MCP surface (`read`, `outline`, `replace`, `replace_match`, `insert`, `copy`, `move`, `grep`, `write`, `batch`, `undo_last_change`) with `structuredContent` and strict `stdout` JSON-RPC framing hygiene.
- Dual-mode coexistence in Antigravity (hybrid rules/skill by default with root `hooks.json` `"enabled": false`, strict `agents/hashline.md` Custom Agent, opt-in `--strict-hook`), never touching `~/.gemini/config/config.json`.
- Non-destructive format-preserving JSON/TOML config merges and clean removal for all supported mainstream agent hosts.

## Delivery Surfaces

- **Workspace & Core Crate:** Root `Cargo.toml`, `crates/hashline-cli/Cargo.toml`, `crates/hashline-cli/assets/` (compressed anchor table), `crates/hashline-cli/src/{main.rs,lib.rs,cli.rs,error.rs,config.rs,anchor_table.rs,hasher.rs,store.rs,registry.rs,fs_util.rs,read.rs,edit.rs,replace_match.rs,copy_move.rs,write.rs,batch.rs,undo.rs,diff.rs,fidelity.rs,grep.rs,outline.rs,auto_read_all.rs,mcp.rs,hook.rs,install.rs}`
- **Antigravity Plugin Bundle:** `plugins/hashline/{plugin.json,mcp_config.json,hooks.json,README.md,agents/hashline.md,skills/hashline/SKILL.md,rules/AGENTS.md}`
- **Automated Tests:** Unit tests in `crates/hashline-cli/src/` and end-to-end integration tests in `crates/hashline-cli/tests/`
- **Build, CI & Docs:** `scripts/build.{sh,ps1}`, `scripts/smoke-test.{sh,ps1}`, `.github/workflows/{ci.yml,release.yml}`, `README.md`, `crates/hashline-cli/README.md`, `crates/hashline-cli/THIRD_PARTY_NOTICES.md`, `plugins/hashline/README.md`

## Dependencies

| Producer | Consumer | Why consumer cannot proceed first |
| --- | --- | --- |
| T0001 | T0002 | Core read/edit/write/batch/undo operations require the anchor table, session registry, embedded SQLite store, error codes, and safe FS primitives |
| T0001 | T0003 | Anchored `grep` allocates session anchors and shares binary/size limits and structured error envelopes from `T0001` |
| T0001 | T0004 | Tree-sitter `outline` and `autoReadAll` depend on the session anchor registry, config model, and FS/limit helpers |
| T0002, T0003, T0004 | T0005 | `hashline mcp` exposes JSON-RPC schemas and delegates `tools/call` across all 11 implemented tool engines |
| T0001, T0004 | T0006 | Antigravity hooks and multi-host installer wire into the CLI/config crate (`T0001`), and `hook session-start` delegates directly to `auto_read_all` (`T0004`) |
| T0005, T0006 | T0007 | End-to-end integration suite exercises `hashline mcp`, CLI subcommands, Antigravity hooks/plugin bundle, and multi-host installer/uninstaller together |
| T0005, T0006 | T0008 | Cross-platform build scripts, CI/Release pipelines, and documentation require finalized binary CLI flags, MCP server behavior, and plugin assets |

## Coordination

| Tickets | Risk | Strategy |
| --- | --- | --- |
| T0002, T0003, T0004 | Shared wiring in `crates/hashline-cli/src/lib.rs`, `src/main.rs`, and `Cargo.toml` | `T0001` establishes module declarations, `Engine` struct, and CLI subcommand dispatch stubs; each Wave 2 ticket owns dedicated modules and its own subcommand handler |
| T0005, T0006 | Consistency of MCP tool names and schemas between `mcp.rs`, `plugins/hashline/mcp_config.json`, `agents/hashline.md`, `skills/hashline/SKILL.md`, and `hook.rs` | Define canonical tool-name constants in `T0001` (`TOOL_NAMES`) referenced by `mcp.rs`, `hook.rs`, and verified by tests against plugin templates |

## Recommended Order

1. **Wave 1:** `T0001` (Cargo workspace crate, compressed 5-char anchor table, xxHash32 hasher, embedded SQLite store, session registry, config, safe FS utilities, CLI stubs).
2. **Wave 2 (parallel with light coordination on `Cargo.toml`/`lib.rs`):** `T0002` (core `read`/`replace`/`replace_match`/`insert`/`copy`/`move`/`write`/`batch`/`undo`), `T0003` (in-process ripgrep-core `grep`), and `T0004` (native tree-sitter `outline` + `autoReadAll`).
3. **Wave 3 (parallel once blockers land):** `T0005` (`hashline mcp` Stdio JSON-RPC server) and `T0006` (`plugins/hashline/` Antigravity bundle, `PreToolUse`/`SessionStart` hooks, and multi-host `install`/`uninstall`/`print-config`).
4. **Wave 4 (parallel):** `T0007` (E2E integration test suite + live Antigravity App/CLI/IDE verification checklist) and `T0008` (build/smoke scripts, GitHub Actions CI/Release matrix, and documentation/attribution parity).

## Ticket Index

| Ticket | File | Outcome |
| --- | --- | --- |
| T0001 | [T0001-crate-anchor-registry-sqlite-foundation.md](./T0001-crate-anchor-registry-sqlite-foundation.md) | `crates/hashline-cli` workspace crate, embedded 5-char anchor table, xxHash32 checksums, session registry, bundled SQLite store, config, safe FS utilities, and CLI schema |
| T0002 | [T0002-core-read-edit-write-batch-undo-engine.md](./T0002-core-read-edit-write-batch-undo-engine.md) | Core `read`, `replace`, `replace_match`, `insert`, `copy`, `move`, MCP-native `write`, atomic `batch`, and persistent `undo_last_change` with diffs and fidelity hints |
| T0003 | [T0003-in-process-ripgrep-anchored-grep.md](./T0003-in-process-ripgrep-anchored-grep.md) | In-process ripgrep-core anchored `grep` returning directly editable hit/context rows with `.gitignore`, timeout, and fragment caps |
| T0004 | [T0004-tree-sitter-outline-and-auto-read-all.md](./T0004-tree-sitter-outline-and-auto-read-all.md) | Native `tree-sitter` structural `outline` engine with head-and-tail fallback plus `autoReadAll` discovery, filtering, ranking, and budget injection |
| T0005 | [T0005-mcp-stdio-server.md](./T0005-mcp-stdio-server.md) | `hashline mcp` Stdio JSON-RPC server exposing all 11 tools with JSON Schemas, `structuredContent`, image blocks, and strict `stdout` framing hygiene |
| T0006 | [T0006-antigravity-plugin-hooks-multihost-installer.md](./T0006-antigravity-plugin-hooks-multihost-installer.md) | Unified Antigravity App/CLI/IDE `plugins/hashline/` bundle, `PreToolUse`/`SessionStart` hooks, and non-destructive multi-host `install`/`uninstall`/`print-config` |
| T0007 | [T0007-e2e-integration-and-live-verification.md](./T0007-e2e-integration-and-live-verification.md) | Subprocess E2E integration suite covering all spec scenarios plus live Antigravity App/CLI/IDE validation checklist |
| T0008 | [T0008-build-ci-and-docs.md](./T0008-build-ci-and-docs.md) | Cross-platform build/smoke scripts, GitHub Actions CI/Release extensions, documentation parity, and third-party license attributions |
