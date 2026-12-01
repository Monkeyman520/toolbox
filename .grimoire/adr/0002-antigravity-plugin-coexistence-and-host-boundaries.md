# Pure Pi-Style Local Tool Surface, Dual-Mode Coexistence & Antigravity Plugin Boundaries

**Status:** Testing
**Date:** 2026-12-01

## Context

Google Antigravity (App, CLI, IDE) uses native structured JSON tool calling rather than a built-in global CodeMode loop, and Antigravity plugins cannot replace the host planner loop or invoke host-private built-in tools from an external MCP process. Furthermore, Antigravity's native plugin loader enforces strict packaging constraints:
- Native plugins (`plugin.json`) discover `hooks.json` strictly at the plugin root (`<plugin_dir>/hooks.json`), not under `hooks/hooks.json`.
- `~/.gemini/config/config.json` is owned atomically by the Antigravity Language Server and must never be hand-edited by external installers.
- MCP tools marked `"eager": true` in `mcp_config.json` are registered directly as `mcp_<serverName>_<toolName>` without lazy schema-read round-trips.

Known alternatives considered:
- **Super CodeMode with external MCP aggregation/proxying:** Wraps third-party MCP servers into typed code APIs inside the sandbox, increasing protocol surface and auth/lifecycle complexity.
- **Global mandatory hook takeover by default:** Enables a `PreToolUse` deny hook immediately upon plugin installation, risking disruption to unrelated Antigravity conversations.
- **Stateful persistent cross-call REPL:** Retains JS variables across tool calls, diverging from Pi Codemode's isolated per-execution QuickJS sandbox model.

## Decision

1. **Pure Pi-style minimalist local toolset:** Expose a single primary MCP tool (`codemode`, registered with `"eager": true`) backed by a fresh, isolated per-call QuickJS context with only Pi's 4 local host primitives (`tools.read`, `tools.write`, `tools.edit`, `tools.bash`), `text()`/`image()` helpers, and `// @options:` resource budgets. Explicitly exclude external MCP proxying and persistent cross-call REPL state.
2. **Dual-mode coexistence in Antigravity:**
   - Default to **hybrid mode** via `rules/AGENTS.md` and `skills/codemode/SKILL.md`, keeping `hooks.json` shipped with `"enabled": false`.
   - Provide **strict Pi mode** through a bundled Custom Agent (`agents/codemode.md`, `mainAgent: true`, `subagent: true`) restricted to the `codemode` tool, plus an opt-in `PreToolUse` hook (`codemode hook pre-tool-use`) that redirects native file/shell tool calls to `codemode` when enabled.
3. **Host boundary compliance:** Place `hooks.json` directly at `plugins/codemode/hooks.json`, keep `codemode mcp` `stdout` strictly reserved for MCP JSON-RPC frames, and forbid `codemode install`/`uninstall` from reading or modifying `~/.gemini/config/config.json`.

## Consequences

- Keeps the MCP tool schema and prompt footprint minimal while matching verified Pi Codemode semantics (`pi.dev`).
- Allows safe installation into everyday Antigravity environments without breaking unrelated chats, while still supporting strict single-tool CodeMode via Custom Agent selection or opt-in hook activation.
- Defers external MCP proxying and cross-call REPL persistence to future opt-in extensions if later needed.
- Requires live Antigravity smoke validation of `agents/codemode.md`'s `tools:` allowlist (`mcp_codemode_codemode`), since Antigravity documents that mismatched custom agent tool names can hang execution.
