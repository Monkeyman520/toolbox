# Project Context

## Concepts

### CodeMode
- **Definition:** A Pi-parity (`pi.dev` / `@earendil-works/pi-codemode`) execution paradigm where an LLM invokes a single primary tool (`codemode`) by submitting a JavaScript or TypeScript script evaluated inside an isolated, per-call embedded QuickJS sandbox. Scripts have no raw OS, filesystem, network, or Node/Bun standard library access and interact with the host solely through injected async local primitives (`tools.read`, `tools.write`, `tools.edit`, `tools.bash`) and output helpers (`text`, `image`), keeping intermediate payloads inside sandbox memory ("no context tax").
- **Synonyms:** Pi CodeMode, `codemode`
- **Relationships:**
  - belongs to `toolbox`
  - communicates with AntigravityPlugin

### AntigravityPlugin
- **Definition:** A native Google Antigravity customization bundle stored under `plugins/<name>/` (or installed to `~/.gemini/config/plugins/<name>/` or `.agents/plugins/<name>/`) containing a root `plugin.json` manifest, `mcp_config.json` (Stdio MCP server), root-level `hooks.json` (lifecycle hooks), `agents/*.md` (Custom Agents), `skills/*/SKILL.md` (progressive-disclosure skills), and `rules/AGENTS.md` (always-on guidance).
- **Synonyms:** Antigravity Extension
- **Relationships:**
  - belongs to `toolbox`
  - depends on CodeMode
