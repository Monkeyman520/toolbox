# `mise` Shim-Stable Plugin Installers for `codemode` & `hashline`

**Ticket ID:** T0004
**Source:** [0010-mise-hybrid-release-and-local-install.md](../../spec/0010-mise-hybrid-release-and-local-install.md) (REQ-I01, REQ-I02), [ADR-0002](../../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md), [ADR-0006](../../adr/0006-hybrid-release-tags-and-mise-shim-binding.md)
**Status:** Done

## Goal

Make `codemode install`, `hashline install`, and `hashline print-config` resilient to `mise upgrade` by adding `--binary-mode <auto|shim|command|exact>` (default `auto`), dynamically stamping installed `plugin.json` `"version"` from `env!("CARGO_PKG_VERSION")`, and emitting transparent install output with template-refresh guidance.

## Affected Surfaces

- `crates/codemode-cli/src/cli.rs` (`BinaryMode` enum & `--binary-mode` on `InstallArgs`)
- `crates/codemode-cli/src/install.rs` (pure binary resolution helper, `plugin.json` version injection, install stdout report, unit tests)
- `crates/hashline-cli/src/cli.rs` (`BinaryMode` enum & `--binary-mode` on `InstallArgs` and `PrintConfigArgs`)
- `crates/hashline-cli/src/install.rs` (pure binary resolution helper, `plugin.json` version injection, install stdout/report updates, unit tests)

## Approach

- Define `BinaryMode` (`Auto`, `Shim`, `Command`, `Exact`, default `Auto`) via `clap::ValueEnum` in both crates.
- Implement a pure, environment-injectable resolution helper accepting `(explicit_binary, mode, current_exe, bin_stem, env_snapshot, is_windows)` so all OS path rules are unit-testable on any host:
  - Explicit `--binary <path>` always wins (reported mode label `explicit`).
  - `command` returns bare `bin_stem` (`codemode` / `hashline`).
  - `exact` returns `current_exe`.
  - `mise` root detection: check `MISE_DATA_DIR`, else OS default (`%LOCALAPPDATA%\mise` on Windows; `$XDG_DATA_HOME/mise` or `~/.local/share/mise` on Unix). Detect whether normalized `current_exe` is under `<mise_data>/installs/` (case-insensitive on Windows).
  - Shim probe order under `<mise_data>/shims`: `<bin>.exe` → `<bin>.cmd` → `<bin>` on Windows; `<bin>` on Unix.
  - `auto`: if `current_exe` is under `<mise_data>/installs/` and a shim exists, return the shim path; if no shim exists yet, emit a visible warning advising `mise reshim` + re-install and fall back to `current_exe`; if outside `mise/installs/`, return `current_exe` unchanged.
  - `shim`: require an existing shim file under `<mise_data>/shims`; return an actionable error mentioning `mise reshim` if none is found.
- When writing `plugin.json` in Antigravity installs, parse/render the template JSON with `"version"` set to `env!("CARGO_PKG_VERSION")`.
- Print the effective binary mode, final binary path, current tool version (`env!("CARGO_PKG_VERSION")`), and a concise note explaining that normal upgrades take effect automatically via `mise upgrade`, while template updates require re-running `<tool> install` (or `mise` `postinstall`).
- Preserve [ADR-0002](../../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md): never touch `~/.gemini/config/config.json`.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** T0005 (READMEs document `--binary-mode` flags and output).
- **Coordination risks:** Keep CLI flag names, enum values, and stdout messaging consistent across both `codemode-cli` and `hashline-cli`.

## Acceptance

- [ ] `codemode install`, `hashline install`, and `hashline print-config` accept `--binary-mode <auto|shim|command|exact>` (default `auto`), with `--binary <path>` taking highest precedence.
- [ ] Unit tests in both crates cover simulated `mise/installs/...` paths for `auto`, `shim` (found & missing-with-`mise reshim`-error), `command`, `exact`, `--binary` override, Windows `.exe` > `.cmd` > bare shim priority, Unix bare shim, and non-mise fallback.
- [ ] Installed `plugin.json` contains `"version": env!("CARGO_PKG_VERSION")` rather than a hardcoded string.
- [ ] Install output clearly prints resolved binary mode, written binary path, crate version, and template-refresh guidance.
- [ ] `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo fmt --all -- --check` all pass with zero regressions.

## Out of Scope

- Changing runtime MCP protocol or hook evaluation behavior.
- Automatically registering `mise` `postinstall` hooks in user `~/.config/mise/config.toml`.
