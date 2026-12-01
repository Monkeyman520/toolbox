# Multi-Host Agent Distribution & Antigravity Cross-Surface Parity

**Status:** Completed
**Date:** 2026-12-01

## Context

The Hashline editing tool must serve both as a mainstream coding-agent tool (usable in Claude Code, Codex CLI, Cursor, Gemini CLI, OpenCode, and generic MCP/CLI workflows) and with complete first-class support across all three Google Antigravity surfaces: **Antigravity App**, **Antigravity CLI (`agy`)**, and **Antigravity IDE**.

Verification against Antigravity's customization documentation (`plugins.md`, `mcp.md`, `hooks.md`) and [ADR-0002](./0002-antigravity-plugin-coexistence-and-host-boundaries.md) confirms:
- Antigravity App, CLI, and IDE all discover native plugin bundles uniformly from `~/.gemini/config/plugins/<name>/` (global) and `<workspace>/.agents/plugins/<name>/` (workspace), including `plugin.json`, `mcp_config.json` (Stdio MCP + `"eager": true`), root-level `hooks.json`, `agents/*.md`, `skills/*/SKILL.md`, and `rules/AGENTS.md`.
- `~/.gemini/config/config.json` is owned by the Antigravity Language Server and must never be hand-edited by external installers.
- Other mainstream coding agents use distinct configuration files and schemas (e.g., Claude Code `~/.claude.json` / `.mcp.json`, Codex CLI `~/.codex/config.toml` / `.codex/config.toml`, Cursor `~/.cursor/mcp.json` / `.cursor/mcp.json`, Gemini CLI `~/.gemini/settings.json`, OpenCode `~/.config/opencode/opencode.json` / `opencode.json`).

Known alternatives considered:
- **Antigravity-only installer with manual JSON snippets for other agents:** Simpler installer code, but creates friction when adopting the tool across mainstream coding agents.
- **Strict Antigravity takeover by default (`hooks.json` enabled on install):** Closer to Pi's default replacement of built-in `edit`, but risks breaking unrelated Antigravity sessions immediately upon installation.

## Decision

1. **Antigravity App/CLI/IDE unified native plugin with ADR-0002 dual-mode coexistence:**
   - Package `plugins/hashline/` with `plugin.json`, `mcp_config.json` (eager registration of core hashline tools), root `hooks.json` (shipped `"enabled": false` by default), `agents/hashline.md` (strict Custom Agent with `mainAgent: true`, `subagent: true`), `skills/hashline/SKILL.md`, and `rules/AGENTS.md` (default hybrid guidance).
   - Provide opt-in strict enforcement (`--strict-hook`) via `hashline hook pre-tool-use` (redirecting native `read_file`/`view_file`/`edit_file`/`replace_file_content`/`multi_replace_file_content`/`write_file`/`create_file`/`grep_search` to hashline tools and blocking hash-echoed native writes) and optional `hashline hook session-start` (supporting `autoReadAll` injection when configured).
   - Never read or modify `~/.gemini/config/config.json`.
2. **First-class multi-host installer & generic export:**
   - Implement `hashline install --host <target>` and `hashline uninstall --host <target>` (supporting `global` and `workspace` scopes plus `--target-dir` / `--config-path` overrides) for: `antigravity`, `claude-code`, `codex`, `cursor`, `gemini-cli`, and `opencode`.
   - Perform format-preserving, non-destructive JSON/TOML merges with atomic temp-file writes so unrelated host entries are never clobbered, and remove only the `hashline` entry on uninstall.
   - Provide `hashline print-config --host <target|generic>` and standalone CLI subcommands so unsupported or future MCP/shell agents (Windsurf, Cline, Roo Code, Zed, VS Code Copilot, etc.) can integrate immediately.

## Consequences

- Delivers identical native plugin behavior across Antigravity App, CLI, and IDE while keeping unrelated Antigravity chats safe by default.
- Enables single-command installation and clean removal across the major coding-agent ecosystems.
- Requires keeping host config-file schema adapters tested against real JSON/TOML fixtures and maintaining strict non-destructive merge guarantees.
- Keeps `hashline` decoupled from `codemode` as an independent crate and plugin, leaving optional cross-integration (`codemode` calling anchored read/edit) as a clean future evolution.
