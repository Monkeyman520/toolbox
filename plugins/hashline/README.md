# Hashline Edit Pro Plugin for Google Antigravity

A native Google Antigravity plugin bundle delivering full `npm:pi-hashline-edit-pro` (v7.2.1) parity plus MCP-native `write` and atomic `batch` across **Antigravity App**, **Antigravity CLI (`agy`)**, and **Antigravity IDE**.

## What This Plugin Provides

- **11 eager Stdio MCP tools (`mcp_hashline_*`):** `read`, `outline`, `replace`, `replace_match`, `insert`, `copy`, `move`, `grep`, `write`, `batch`, and `undo_last_change`, registered with `"eager": true` in `mcp_config.json`.
- **Zero-dependency native Rust engine:** Embeds the curated 1,353,139-entry 5-char lowercase anchor table, bundled SQLite (`rusqlite`), in-process ripgrep core (`grep-*`/`ignore`), and native `tree-sitter` grammars—no Node.js, Bun, Python, SQLite library, or external `rg` required.
- **Dual-mode coexistence across App, CLI, and IDE:**
  - **Hybrid mode (default):** `rules/AGENTS.md` and `/hashline` (`skills/hashline/SKILL.md`) prefer anchored tools while keeping native Antigravity tools functional. `hooks.json` ships at the plugin root with `"enabled": false`.
  - **Strict Custom Agent (`agents/hashline.md`):** Switch to the `hashline` agent (`mainAgent: true`, `subagent: true`) to operate exclusively through the 11 `mcp_hashline_*` tools.
  - **Optional Global Strict Hook (`hooks.json`):** Pass `--strict-hook` on install (or set `"enabled": true` in `hooks.json`) to intercept native `read_file`/`view_file`/`edit_file`/`replace_file_content`/`multi_replace_file_content`/`write_file`/`create_file`/`grep_search` via `PreToolUse` and redirect them to hashline tools, plus optionally run `SessionStart` `autoReadAll` injection when configured.

## Installation

Install directly from the `hashline` binary (automatically resolves the binary path and never touches `~/.gemini/config/config.json`):

```bash
# User-global plugin (~/.gemini/config/plugins/hashline/) — active in App, CLI, and IDE
hashline install --host antigravity --scope global

# Workspace-scoped plugin (.agents/plugins/hashline/)
hashline install --host antigravity --scope workspace

# Enable strict PreToolUse hook immediately
hashline install --host antigravity --scope global --strict-hook

# Control binary path resolution (`auto` | `shim` | `command` | `exact`; `--binary <path>` overrides)
hashline install --host antigravity --scope global --binary-mode auto
```

### `mise` Upgrade Resilience

When `hashline` is installed via `mise` (`github:Monkeyman520/toolbox`), default `--binary-mode auto` detects `$MISE_DATA_DIR/installs/...` and writes the stable `mise` shim path into `mcp_config.json`, `hooks.json`, and multi-host MCP configs. Routine code updates apply automatically after `mise upgrade`. If a release updates embedded plugin templates (`SKILL.md`, `AGENTS.md`, `agents/hashline.md`, `hooks.json`), re-run `hashline install` (or hook it into `mise` `postinstall`) to refresh them.

Uninstall cleanly:

```bash
hashline uninstall --host antigravity --scope global
```

Validate with Antigravity CLI:

```bash
agy plugin validate plugins/hashline
```

Manage plugin activation in Antigravity Customizations UI or via `agy plugin enable/disable hashline`.
