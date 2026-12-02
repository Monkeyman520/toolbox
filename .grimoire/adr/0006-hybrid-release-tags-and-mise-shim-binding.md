# Hybrid Release Tags, `latest` Isolation, and `mise` Shim-Stable Plugin Binding

**Status:** Testing
**Date:** 2026-12-02

## Context

`toolbox` (`https://github.com/Monkeyman520/toolbox.git`) is a Cargo Workspace containing three independent standalone Rust CLIs (`fsm-cli`, `codemode`, `hashline`) that evolve at different cadences and are distributed directly via GitHub Releases for `mise` (`github:` backend) and local source installs.

The initial uniform `v*` release pipeline and plugin installers exposed four structural conflicts:
1. **`mise` multi-asset ambiguity on `v*` releases:** `mise`'s `github:` backend auto-detects release assets by scoring OS, architecture, libc, and archive format—not by matching the repository name. Uploading multiple per-platform archives (one per binary) in a single `v*` release prevents deterministic zero-config `mise use -g github:Monkeyman520/toolbox@latest`.
2. **Coupled workspace versioning:** All three crates inherited `[workspace.package].version`, preventing independent per-tool releases without bumping unrelated binaries, and CI lacked tag-to-`Cargo.toml` version verification.
3. **`latest` release hijacking risk:** Adding single-tool tags (`<tool>-v*`) without controlling GitHub's `make_latest` flag would allow a single-tool release to overwrite the repository's `latest` pointer and break suite-level `mise` tracking.
4. **Fragile versioned binary paths in host plugin configs:** `codemode install` and `hashline install` persisted `std::env::current_exe()` directly into `mcp_config.json`, `hooks.json`, and multi-host MCP configs. When binaries are managed by `mise`, `current_exe()` points into a versioned `installs/<tool>/<ver>/` directory that is deleted on `mise upgrade` + prune, breaking registered MCP servers and hooks.

Known alternatives considered:
- **Upload both the `toolbox` bundle and individual tool archives in `v*` releases:** Rejected because each platform still has four competing archives in `v*`, breaking zero-config `mise use -g github:Monkeyman520/toolbox@latest` unless every user supplies `matching = "toolbox-"`.
- **Always write bare command names (`codemode` / `hashline`) into host configs:** Rejected because GUI agent hosts (such as Antigravity App or Cursor) may launch MCP servers with a restricted `PATH` that omits locally built binaries outside `mise` shims.
- **Distribute via crates.io, Homebrew, Scoop, or `mise-registry`:** Deferred to keep distribution zero-review and self-contained on GitHub Releases.

## Decision

1. **Decoupled crate versions & hybrid tag contract:**
   - Root `Cargo.toml` `[workspace.package].version` tracks the **suite version** for `v<MAJOR>.<MINOR>.<PATCH>` (plus optional prerelease `-...`) releases.
   - Each member crate (`crates/fsm-cli/Cargo.toml`, `crates/codemode-cli/Cargo.toml`, `crates/hashline-cli/Cargo.toml`) declares its own independent `version = "X.Y.Z"` for single-tool tags: `fsm-v<X.Y.Z>`, `codemode-v<X.Y.Z>`, and `hashline-v<X.Y.Z>`.
   - CI enforces a fail-fast `prepare` check verifying that the pushed tag version exactly matches the target `Cargo.toml` version before starting the 6-platform build matrix.
2. **Per-platform asset uniqueness & `make_latest` isolation:**
   - Stable `v*` suite releases compile all three binaries and upload **only** the flat repo-named bundle `toolbox-v<suite>-<target>.(zip|tar.gz)` (containing `fsm-cli(.exe)`, `codemode(.exe)`, `hashline(.exe)` at archive root) plus per-archive `.sha256` and aggregated `SHA256SUMS.txt`, setting `make_latest: true` and `prerelease: false`.
   - Single-tool `<tool>-v*` releases compile and upload only that single tool's archive (`<bin>-v<crate>-<target>.(zip|tar.gz)` + `.sha256` + `SHA256SUMS.txt`) and **force `make_latest: false`**.
   - Any prerelease tag (version containing `-`) sets `prerelease: true` and `make_latest: false`.
3. **Upgrade-resilient binary binding (`--binary-mode`) & dynamic plugin manifest versioning:**
   - `codemode install`, `hashline install`, and `hashline print-config` support `--binary-mode <auto|shim|command|exact>` (default `auto`), while explicit `--binary <path>` retains highest precedence.
   - In `auto` mode, if `current_exe()` is inside `mise`'s versioned installs directory (`$MISE_DATA_DIR/installs/...` or OS default: `%LOCALAPPDATA%\mise\installs\...` on Windows, `~/.local/share/mise/installs/...` on Unix), installers resolve and write the stable `mise` shim path (`<shims>/<bin>.exe` → `<shims>/<bin>.cmd` → `<shims>/<bin>` on Windows; `<shims>/<bin>` on Unix); otherwise they preserve `current_exe()`.
   - Installed Antigravity `plugin.json` manifests populate `"version"` from `env!("CARGO_PKG_VERSION")` rather than a static hardcoded string, while preserving [ADR-0002](./0002-antigravity-plugin-coexistence-and-host-boundaries.md)'s boundary prohibiting edits to `~/.gemini/config/config.json`.
4. **Dedicated local source installer scripts:**
   - Provide `scripts/install.ps1` and `scripts/install.sh` wrapping `cargo install --path crates/<pkg> [--root <dir>] --force` (defaulting to `$CARGO_HOME/bin` when no destination is specified) with multi-package selection and optional plugin setup linkage.

## Consequences

- Enables zero-config suite installation (`mise use -g github:Monkeyman520/toolbox@latest`) alongside independent per-tool subscriptions (`[tool_alias]` + `version_prefix`) from a single repository.
- Keeps registered Antigravity and multi-host MCP servers/hooks working transparently across `mise upgrade` and old-version pruning; re-running `<tool> install` is only required when embedded plugin templates change.
- Requires maintainers to keep `Cargo.toml` versions aligned with pushed tags and to use `<tool>-v*` tags when distributing standalone single-tool GitHub Release archives.
- Requires `codemode` and `hashline` installers to detect `mise` data/shims paths cross-platform and report the resolved binary mode, path, and crate version clearly.
