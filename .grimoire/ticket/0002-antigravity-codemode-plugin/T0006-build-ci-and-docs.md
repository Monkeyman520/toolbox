# Build/Packaging Scripts, CI/Release Workflows & Documentation

**Ticket ID:** T0006
**Source:** [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md) (REQ-D01, REQ-D03, REQ-N04)
**Status:** Done

## Goal

Extend `toolbox`'s build scripts, GitHub Actions CI/Release pipelines, and documentation so `codemode` (`crates/codemode-cli`) and the `plugins/codemode/` bundle build, test, package, and document cleanly alongside `fsm-cli` across Linux, Windows, and macOS.

## Affected Surfaces

- `README.md` (add `codemode-cli` / `codemode` and `plugins/codemode/` to Workspace Crates and Docs tables)
- `crates/codemode-cli/README.md` (CLI flags, `exec`/`mcp`/`hook`/`install` recipes, `.d.ts` API reference)
- `plugins/codemode/README.md` (user-facing Antigravity plugin guide: installation, hybrid vs strict Custom Agent vs opt-in `hooks.json`)
- `scripts/build.sh` & `scripts/build.ps1` (support building/packaging `codemode` binaries and plugin archive or selectable package target while keeping `fsm-cli` default behavior intact)
- `.github/workflows/ci.yml` & `.github/workflows/release.yml` (add `codemode-cli` format/clippy/test jobs and multi-platform release artifacts across Linux/Windows/macOS)

## Approach

- Inspect existing `scripts/build.{sh,ps1}` and `.github/workflows/{ci.yml,release.yml}` so existing `fsm-cli` packaging and CI jobs remain 100% backward compatible.
- Ensure CI verifies `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` on Linux, Windows, and macOS (explicitly verifying embedded QuickJS compiles cleanly on all three OSes).
- Document exact CLI flags and examples verified against `codemode --help`, plus clear instructions for Antigravity App, CLI (`agy`), and IDE plugin installation and enabling/disabling strict `hooks.json`.

## Dependencies and Coordination

- **Blocked by:** `T0003` (`codemode mcp` flags), `T0004` (`install`/`uninstall`/`hook` flags and `plugins/codemode/` layout).
- **Blocks:** None.
- **Coordination risks:** Coordinate with `T0005` if live Antigravity verification updates any Custom Agent or hook guidance so `plugins/codemode/README.md` stays accurate.

## Acceptance

- [ ] `README.md`, `crates/codemode-cli/README.md`, and `plugins/codemode/README.md` accurately document all `codemode` subcommands, `.d.ts` APIs, and Antigravity installation/strict-mode toggles (verified against `codemode --help`).
- [ ] `scripts/build.ps1` (on Windows) / `scripts/build.sh` (on Unix) builds release `codemode` cleanly without breaking existing `fsm-cli` packaging.
- [ ] `.github/workflows/ci.yml` and `.github/workflows/release.yml` include `codemode-cli` test/lint checks and multi-platform release packaging with valid YAML syntax.
- [ ] `cargo test --workspace` passes after all documentation and script updates.

## Out of Scope

- New runtime features beyond `0002-antigravity-codemode-plugin.md`.
- Publishing to the public Antigravity Marketplace (manual user/team release step).
