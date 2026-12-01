# Rust + Embedded QuickJS Dual Distribution for `codemode`

**Status:** Testing
**Date:** 2026-12-01

## Context

`toolbox` is a Rust Cargo Workspace for standalone, zero-runtime-dependency, cross-platform operational CLI utilities (`Cargo.toml`). We are adding a Pi-style CodeMode capability usable both as a standalone binary (`codemode`) and as an installable Google Antigravity plugin/extension across Antigravity App, CLI, and IDE.

A key constraint check was whether Antigravity plugins require the Antigravity Python SDK. Verification against Antigravity's customization documentation (`mcp_servers.md`, `hooks.md`) confirmed that Antigravity plugins launch any local executable over Stdio MCP (`mcp_config.json`) and invoke any executable for lifecycle hooks (`hooks.json`), with no Python SDK requirement.

Known alternatives considered:
- **TypeScript + Bun/Node standalone plugin directory:** Fastest initial iteration, but introduces an external JS runtime dependency (or Bun single-file executable packaging outside the Rust workspace).
- **Python runtime / Antigravity Python SDK:** Only required if Antigravity mandated Python SDK for plugins; otherwise adds Python runtime dependencies and diverges from `toolbox`'s Rust workspace model.

## Decision

Implement `codemode` as a Rust Cargo Workspace member crate (`crates/codemode-cli`, binary `codemode` / `codemode.exe`) that embeds QuickJS directly into the compiled binary and performs in-process TypeScript type stripping before evaluation. Distribute the Antigravity plugin bundle (`plugins/codemode/`) alongside the binary, and compile `exec`, `mcp`, `hook pre-tool-use`, and `install`/`uninstall` subcommands into the same native executable.

## Consequences

- Preserves `toolbox`'s single-binary, zero-external-runtime-dependency distribution across Linux, Windows, and macOS (no Node, Bun, Deno, Python, or shell script prerequisites for MCP execution or hooks).
- Enables identical behavior whether invoked standalone (`codemode exec`) or installed as an Antigravity plugin (`codemode mcp` + `codemode hook pre-tool-use`).
- Requires maintaining a Rust QuickJS binding and in-process TS-stripping pipeline in CI across Linux, Windows, and macOS, and limits sandbox scripts to ES/QuickJS capabilities plus injected host globals rather than arbitrary Node/npm libraries.
