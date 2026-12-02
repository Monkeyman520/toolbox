# Project Context

## Concepts

### CodeMode
- **Definition:** A Pi-parity (`pi.dev` / `@earendil-works/pi-codemode`) execution and tool-orchestration paradigm where an LLM invokes a single primary tool (`codemode`) by submitting a JavaScript or TypeScript script evaluated inside an isolated, per-call embedded QuickJS sandbox. Scripts have no raw OS, filesystem, network, or Node/Bun standard library access and interact with the host solely through injected async tools—combining built-in local primitives (`tools.read`, `tools.write`, `tools.edit`, `tools.bash`, optionally disabled or filtered for pure-MCP mode) with aggregated upstream MCP servers (Stdio and pure-Rust Streamable HTTP via `--mcp-config` / `CODEMODE_MCP_CONFIG`, exposed under `<ns>__<tool>` identifiers)—plus dynamic JSON Schema-to-`.d.ts` generation with cross-namespace fair inline token budgeting, in-sandbox runtime tool discovery (`ALL_TOOLS`, `searchTools`, `describeTool`, `describeNamespace`), synchronous cross-call KV state (`store`, `load` with atomic commit-on-success and optional JSON file persistence), and output/control helpers (`text`, `image` with magic-byte verification and content-deduped temp spill, `exit`), keeping intermediate payloads and large upstream tool schemas out of LLM context ("no context tax") under FIFO concurrency admission and deterministic cancellation/subprocess reaping.
- **Synonyms:** Pi CodeMode, `codemode`
- **Relationships:**
  - belongs to `toolbox`
  - communicates with AntigravityPlugin

### AntigravityPlugin
- **Definition:** A native Google Antigravity customization bundle usable across Antigravity App, Antigravity CLI (`agy`), and Antigravity IDE, stored under `plugins/<name>/` (or installed to `~/.gemini/config/plugins/<name>/` or `.agents/plugins/<name>/`). Contains a root `plugin.json` manifest, `mcp_config.json` (Stdio MCP server), root-level `hooks.json` (lifecycle hooks), `agents/*.md` (Custom Agents), `skills/*/SKILL.md` (progressive-disclosure skills), and `rules/AGENTS.md` (always-on guidance).
- **Synonyms:** Antigravity Extension
- **Relationships:**
  - belongs to `toolbox`
  - communicates with CodeMode
  - communicates with HashlineEdit

### HashlineEdit
- **Definition:** A `pi-hashline-edit-pro` (v7.2.1)-parity hash-anchored file inspection and editing engine where every served line receives an exclusively allocated, session-scoped 5-character lowercase tokenizer-friendly anchor (`anchor│content`) backed by a curated 1,353,139-entry table, canonicalized xxHash64 line checksums, and SQLite-persisted snapshots and single-level undo. Stale or drifted anchors are strictly rejected with fresh-anchor feedback rather than fuzzy-matched. Exposes the 9 upstream operations (`read`, `outline`, `replace`, `replace_match`, `insert`, `copy`, `move`, `grep`, `undo_last_change`) plus MCP-native `write` (with hash-echo protection and auto-read) and explicit atomic `batch`.
- **Synonyms:** Hashline, `hashline`, `pi-hashline-edit-pro` parity
- **Relationships:**
  - belongs to `toolbox`
  - communicates with AntigravityPlugin

### HybridReleaseDistribution
- **Definition:** The `toolbox` release and installation architecture combining suite-wide `v<X.Y.Z>` releases (publishing one flat `toolbox-v<suite>-<target>` bundle per platform with `make_latest: true` for zero-config `mise` installation) with independent per-tool `<tool>-v<X.Y.Z>` releases (`fsm-v*`, `codemode-v*`, `hashline-v*`, forced `make_latest: false`), local `cargo install --path` scripts, and `mise`-aware shim-stable binary path binding (`--binary-mode`) for installed agent plugins.
- **Synonyms:** Scheme C Release, Hybrid Release Tags
- **Relationships:**
  - belongs to `toolbox`
  - references AntigravityPlugin

