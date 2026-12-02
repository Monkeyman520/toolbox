# `mise` Distribution Guides, Local Install Docs, and Release SOP

**Ticket ID:** T0005
**Source:** [0010-mise-hybrid-release-and-local-install.md](../../spec/0010-mise-hybrid-release-and-local-install.md) (REQ-D01, REQ-I02)
**Status:** Done

## Goal

Update workspace, crate, and plugin READMEs so users can copy-paste `mise` suite install, independent per-tool subscription, upgrade, rollback, plugin binding, and local `cargo install --path` commands, and maintainers have a clear Release SOP for `v*` and `<tool>-v*` tags.

## Affected Surfaces

- `README.md`
- `crates/fsm-cli/README.md`
- `crates/codemode-cli/README.md`
- `crates/hashline-cli/README.md`
- `plugins/codemode/README.md`
- `plugins/hashline/README.md`

## Approach

- Update root `README.md` with:
  - Zero-config suite `mise` install, upgrade, and rollback commands for `github:Monkeyman520/toolbox@latest`.
  - Per-tool `[tool_alias]` + `version_prefix` (`fsm-v`, `codemode-v`, `hashline-v`) `mise.toml` template for independent pinning and upgrades.
  - Updated Scripts table covering `scripts/build.{ps1,sh}` (multi-select, `-Bundle`/`--bundle`, `SHA256SUMS.txt`) and `scripts/install.{ps1,sh}` (`cargo install --path ... [--root <dir>]`, `-SetupPlugin`/`--setup-plugin`), plus accurate Release Matrix listing all 3 tools / `toolbox` bundle.
  - Maintainer Release SOP: editing root or crate `Cargo.toml` version, local pre-build check, pushing `v<X.Y.Z>` (suite) or `<tool>-v<X.Y.Z>` (single tool), and how `make_latest` / prerelease tags behave.
- Update `crates/fsm-cli/README.md`, `crates/codemode-cli/README.md`, `crates/hashline-cli/README.md`, `plugins/codemode/README.md`, and `plugins/hashline/README.md` with:
  - Tool-specific `mise` install/pin snippet (`version_prefix`), local `scripts/install.{ps1,sh}` snippet, and (for `codemode` / `hashline`) `--binary-mode <auto|shim|command|exact>` usage plus `mise upgrade` vs template refresh (`<tool> install` / `postinstall`) instructions.

## Dependencies and Coordination

- **Blocked by:** T0001, T0002, T0003, T0004 (all documented flags, scripts, tag triggers, and `--binary-mode` behavior must match verified implementations).
- **Blocks:** None.
- **Coordination risks:** Ensure every repository URL and `mise` reference consistently uses `Monkeyman520/toolbox` (no leftover `<owner>` placeholders).

## Acceptance

- [ ] Root `README.md` contains copyable `mise` suite install/upgrade/rollback commands, per-tool `[tool_alias]` + `version_prefix` config, updated build/install scripts table, and complete Release SOP using `Monkeyman520/toolbox`.
- [ ] All 3 crate READMEs and both plugin READMEs document accurate `mise` installation, local `scripts/install.{ps1,sh}` usage, and (for `codemode` & `hashline`) `--binary-mode` plus `mise upgrade` / template refresh guidance.
- [ ] Zero unresolved `<owner>` placeholders remain in newly added documentation, and all referenced script/CLI flags match the implemented files.

## Out of Scope

- Translating existing documentation into additional languages beyond existing README style.
- Publishing external wiki or GitHub Pages sites.
