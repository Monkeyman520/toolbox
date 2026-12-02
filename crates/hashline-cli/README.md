# `hashline` (`crates/hashline-cli`)

Standalone, zero-runtime-dependency Rust CLI, standard MCP Stdio server, and multi-host / Google Antigravity plugin implementing full `npm:pi-hashline-edit-pro` (v7.2.1) hash-anchored editing parity plus MCP-native `write` and atomic `batch`.

## Highlights

- **Allocation-based 5-char lowercase anchors (`anchor│content`):** Embeds the curated 1,353,139-entry tokenizer-friendly anchor table with stride `836,286` session-scoped exclusive allocation and canonicalized xxHash32 line checksums. Identical lines never share anchors; stale or drifted edits are rejected (`[E_STALE_ANCHOR]`, `[E_RANGE_STALE]`)—never fuzzy-matched.
- **11-tool MCP & CLI surface:** `read`, `outline` (native `tree-sitter`), `replace`, `replace_match` (Unicode/CJK identifier isolation), `insert`, `copy`, `move`, `grep` (in-process ripgrep core), `write` (`[E_WRITE_HASH_ECHO]` + auto-read), `batch` (atomic multi-op commit & single undo), and `undo_last_change` (SQLite-persisted across restarts).
- **Zero external runtime dependencies:** Compiles SQLite (`rusqlite` bundled), ripgrep core (`grep-regex`, `grep-searcher`, `ignore`), native `tree-sitter` grammars (JS, TS, TSX, Python, Go, Rust, Java, PHP, C, C++), and built-in structural outliners for Markdown, JSON, YAML, and TOML directly into a single native binary.
- **Optional unanchored read-only mode (`anchors: false`):** Pass `anchors: false` (MCP) / `--no-anchors` (CLI) or set `defaultAnchors=false` in `config.json` (per-call argument takes priority) to read raw text or `<line>: <content>` outlines without 6-byte `anchor│` prefixes or session anchor quota consumption—ideal for `codemode` bash pipelines and pure read-only analysis.

## Installation

### Via `mise`

```bash
# Suite bundle (installs fsm-cli, codemode, and hashline)
mise use -g github:Monkeyman520/toolbox@latest
```

Or track `hashline` independently in `mise.toml`:

```toml
[tool_alias]
hashline = "github:Monkeyman520/toolbox"

[tools]
hashline = { version = "latest", version_prefix = "hashline-v" }
```

### Local Source Install (`cargo install --path`)

```bash
# Linux / macOS
./scripts/install.sh --package hashline-cli --install-dir "$HOME/.local" --setup-plugin

# Windows PowerShell
./scripts/install.ps1 -Package hashline-cli -InstallDir D:\tools\toolbox -SetupPlugin
```

## CLI Quickstart

```bash
# Read with 5-character anchors (or omit anchors for clean read-only / codemode output)
hashline read src/main.rs
hashline read --no-anchors src/main.rs --offset 1 --limit 200

# Structural outline of a file, directory, or glob (code + Markdown/JSON/YAML/TOML)
hashline outline src --depth 2
hashline outline --no-anchors Cargo.toml --depth 2

# Ripgrep-core anchored search (hits are directly editable)
hashline grep "TODO" --glob "*.rs" --context 1

# Edit by anchor
hashline replace --remove-from dafox --remove-to emnox --text "let x = 2;"
hashline replace-match --replace-from dafox --replace-to dafox --match "old_id" --replacement "new_id"
hashline insert --anchor dafox --direction after --text "// note"
hashline undo src/main.rs

# Run as a standard Stdio MCP server
hashline mcp
```

## Multi-Host Agent Installation

```bash
# Google Antigravity (App, CLI, IDE)
hashline install --host antigravity --scope global
hashline install --host antigravity --scope workspace --strict-hook

# Mainstream coding agents (non-destructive atomic JSON/TOML merge)
hashline install --host claude-code --scope workspace   # .mcp.json (or ~/.claude.json for global)
hashline install --host codex --scope global            # ~/.codex/config.toml
hashline install --host cursor --scope workspace        # .cursor/mcp.json
hashline install --host gemini-cli --scope global       # ~/.gemini/settings.json
hashline install --host opencode --scope workspace      # opencode.json

# Control how binary paths are written (`auto` binds `mise` shims, `shim` requires shim, `command` writes `hashline`, `exact` writes current_exe)
hashline install --host antigravity --scope global --binary-mode auto

# Print copy-paste snippets for Windsurf, Cline, Roo Code, Zed, VS Code Copilot, etc.
hashline print-config --host generic --binary-mode auto
```

## State & Configuration

- Default state directory: `~/.config/hashline` (`$XDG_CONFIG_HOME/hashline` on non-Windows when set).
- Override with `HASHLINE_DIR=/absolute/path` (relative paths are rejected with `[E_CONFIG]`).
- Manage settings via CLI:

```bash
hashline config --set strictInput=true --set diffContextLines=2
hashline config --set autoReadAll=outline
hashline config --set defaultAnchors=false   # per-call `--anchors` / `anchors: true` still overrides
hashline clear-anchors
```
