# Antigravity App/CLI/IDE Native Plugin Bundle, Lifecycle Hooks & Multi-Host Agent Installer

**Ticket ID:** T0006
**Source:** [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) (REQ-AG01..AG04, REQ-MH02, REQ-MH03, REQ-D02)
**Status:** Done

## Goal

Deliver the unified native Google Antigravity plugin bundle (`plugins/hashline/`) working identically across **Antigravity App, Antigravity CLI (`agy`), and Antigravity IDE**, implement Antigravity `PreToolUse` and `SessionStart` hooks, and build the non-destructive multi-host installer/uninstaller (`antigravity`, `claude-code`, `codex`, `cursor`, `gemini-cli`, `opencode`, `all`) plus `print-config`.

## Affected Surfaces

- `plugins/hashline/plugin.json` (supported top-level manifest fields only: `name`, `displayName`, `description`, `version`, `suggestedPrompts`)
- `plugins/hashline/mcp_config.json` (Stdio server `"hashline"` running `hashline mcp` with `"eager": true` on core hashline tools)
- `plugins/hashline/hooks.json` (placed strictly at plugin root per ADR-0002, shipped `"enabled": false` by default, wiring `PreToolUse` and `SessionStart`)
- `plugins/hashline/agents/hashline.md` (strict Custom Agent with `mainAgent: true`, `subagent: true`, tool allowlist pinned to `mcp_hashline_*` tools)
- `plugins/hashline/skills/hashline/SKILL.md` (`/hashline` runbook, anchor workflow, batch/copy/move/replace_match guidance, error-recovery table)
- `plugins/hashline/rules/AGENTS.md` (default hybrid-mode guidance preferring hashline tools over exact-string edits)
- `plugins/hashline/README.md` (App/CLI/IDE installation, hybrid vs. strict mode, hook toggles)
- `crates/hashline-cli/Cargo.toml` (add `toml_edit` for format-preserving Codex TOML editing)
- `crates/hashline-cli/src/hook.rs` (`hashline hook pre-tool-use` and `hashline hook session-start` camelCase protojson handlers)
- `crates/hashline-cli/src/install.rs` (multi-host `install`, `uninstall`, and `print-config` adapters with atomic non-destructive JSON/TOML merging)
- `crates/hashline-cli/src/cli.rs`, `src/main.rs` (wire `hook`, `install`, `uninstall`, `print-config`)

## Approach

- Embed `plugins/hashline/` templates into the binary via `include_str!` (matching `crates/codemode-cli/src/install.rs`) so `hashline install --host antigravity` works from a standalone downloaded binary without needing the git repo.
- In `hook.rs`:
  - `pre-tool-use`: parse camelCase protojson (`toolCall.name`, `toolCall.args`, `cwd`). In strict mode, deny `read_file`, `view_file`, `edit_file`, `replace_file_content`, `multi_replace_file_content`, `write_file`, `create_file`, `grep_search` with an actionable redirect `reason` naming the corresponding `mcp_hashline_*` tool; always allow `mcp_hashline_*` and control/shell tools (`ask_question`, `update_steps`, `update_focus`, `run_command`, `finish`, etc.). Also support write-echo guard checking native `write_file` content for copied `anchor│` prefixes (`[E_WRITE_HASH_ECHO]`).
  - `session-start`: parse `SessionStart` protojson (`cwd`, `workspacePaths`); when `config.autoReadAll` is `"outline"` or `"full"`, invoke `auto_read_all::build_injection` (`T0004`) and emit `{ "injectSteps": [{ "systemMessage": { "systemMessage": "..." } }] }`; otherwise emit `{}`.
- In `install.rs`:
  - `antigravity`: materialize `~/.gemini/config/plugins/hashline/` (global) or `.agents/plugins/hashline/` (workspace) with resolved binary path in `mcp_config.json` and root `hooks.json` (`enabled: args.strict_hook`). **Never read or modify `~/.gemini/config/config.json`.**
  - `claude-code`: merge/remove `mcpServers.hashline` in `~/.claude.json` or `.mcp.json`.
  - `codex`: merge/remove `[mcp_servers.hashline]` in `~/.codex/config.toml` or `.codex/config.toml` using `toml_edit` to preserve existing comments and formatting.
  - `cursor`: merge/remove `mcpServers.hashline` in `~/.cursor/mcp.json` or `.cursor/mcp.json`.
  - `gemini-cli`: merge/remove `mcpServers.hashline` in `~/.gemini/settings.json` or `.gemini/settings.json`.
  - `opencode`: merge/remove `mcp.hashline` (`{ "type": "local", "command": [bin, "mcp"], "enabled": true }`) in `~/.config/opencode/opencode.json` or `opencode.json`.
  - Persist every modified config file atomically via temp file + rename.
  - Implement `print-config --host <antigravity|claude-code|codex|cursor|gemini-cli|opencode|generic>` for copy-paste setup in Windsurf, Cline, Roo Code, Zed, VS Code Copilot, etc.

## Dependencies and Coordination

- **Blocked by:** `T0001` (crate/CLI/config foundation), `T0004` (`hook session-start` delegates to `auto_read_all`).
- **Blocks:** `T0007` (E2E integration & live Antigravity verification), `T0008` (build/CI/docs).
- **Coordination risks:** Tool names in `plugins/hashline/mcp_config.json`, `agents/hashline.md`, and `hook.rs` must match `TOOL_NAMES` from `T0001` and `T0005`.

## Acceptance

- [ ] `plugins/hashline/` contains valid `plugin.json`, `mcp_config.json` (`"eager": true`), root `hooks.json` (`"enabled": false`), `agents/hashline.md` (`mainAgent: true`, `subagent: true`), `skills/hashline/SKILL.md`, `rules/AGENTS.md`, and `README.md`.
- [ ] Unit tests verify `hook pre-tool-use` denies native file/search tools with redirect reasons, blocks echoed `anchor│` content in write-echo guard mode, and allows `mcp_hashline_*` and control tools (`ask_question`, `update_steps`, `run_command`).
- [ ] Unit tests verify `hook session-start` returns `{}` when `autoReadAll: "off"` and returns valid `injectSteps` `systemMessage` JSON when `autoReadAll` is `"outline"` or `"full"`.
- [ ] Unit tests verify `install` and `uninstall` for `antigravity` (global/workspace/`--target-dir`/`--strict-hook`) leave a pre-existing mock `~/.gemini/config/config.json` completely untouched.
- [ ] Unit tests verify non-destructive JSON/TOML `install` and clean `uninstall` for `claude-code`, `codex` (preserving TOML comments/formatting), `cursor`, `gemini-cli`, and `opencode` (retaining unrelated servers/keys), plus valid output from `print-config --host generic`.
- [ ] `cargo test -p hashline-cli` passes with zero warnings.

## Out of Scope

- MCP Stdio transport implementation (`T0005`).
- End-to-end subprocess integration tests and live Antigravity smoke run (`T0007`).
