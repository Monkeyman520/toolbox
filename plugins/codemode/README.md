# Pi CodeMode Plugin for Google Antigravity

A native Antigravity plugin bundle delivering Pi-style (`pi.dev`) isolated QuickJS CodeMode across **Antigravity App**, **Antigravity CLI (`agy`)**, and **Antigravity IDE**.

## What This Plugin Provides

- **Single eager MCP tool (`codemode`):** Registered via `mcp_config.json` with `"eager": true` so the model calls it directly without lazy schema-read round-trips.
- **Zero-dependency embedded runtime:** Backed by the compiled Rust `codemode` binary with embedded QuickJS and in-process TypeScript type stripping (no Node, Bun, Deno, or Python required).
- **Pi-parity local primitives:** `tools.read`, `tools.write`, `tools.edit` (exact unique match), `tools.bash`, plus `text()`, `image()`, and first-line `// @options:` budgets.
- **Dual-mode coexistence:**
  - **Hybrid mode (default):** `rules/AGENTS.md` and `/codemode` (`skills/codemode/SKILL.md`) guide the agent to batch multi-file reads, filtering, edits, and checks in `codemode` while keeping native tools available.
  - **Strict Custom Agent (`agents/codemode.md`):** Switch to the `codemode` agent (`mainAgent: true`) to operate strictly through the `codemode` tool.
  - **Optional Global Strict Hook (`hooks.json`):** Ships `"enabled": false` at the plugin root. Set `"enabled": true` (or install with `codemode install --strict-hook`) to deny direct native file/shell tool calls and redirect the agent to `codemode`.

## Installation

Install directly from the `codemode` binary (recommended — automatically resolves the binary path without modifying `~/.gemini/config/config.json`):

```bash
# User-global plugin (~/.gemini/config/plugins/codemode/)
codemode install --scope global

# Workspace-scoped plugin (.agents/plugins/codemode/)
codemode install --scope workspace

# Enable the strict PreToolUse hook immediately
codemode install --scope global --strict-hook

# Control binary path resolution (`auto` | `shim` | `command` | `exact`; `--binary <path>` overrides)
codemode install --scope global --binary-mode auto
```

### `mise` Upgrade Resilience

When `codemode` is installed via `mise` (`github:Monkeyman520/toolbox`), default `--binary-mode auto` detects `$MISE_DATA_DIR/installs/...` and writes the stable `mise` shim path into `mcp_config.json` and `hooks.json`. Routine code updates apply automatically after `mise upgrade`. If a release updates embedded plugin templates (`SKILL.md`, `AGENTS.md`, `agents/codemode.md`, `hooks.json`), re-run `codemode install` (or hook it into `mise` `postinstall`) to refresh them.

Uninstall cleanly:

```bash
codemode uninstall --scope global
```

Enable or disable the plugin in Antigravity Customizations UI or via `agy plugin`.
