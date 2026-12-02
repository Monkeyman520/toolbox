# Hybrid Release Tag Pipeline, `mise` Distribution, and Local `cargo install` Support

**Source:** [0010-mise-hybrid-release-and-local-install.md](../../spec/0010-mise-hybrid-release-and-local-install.md), [ADR-0006](../../adr/0006-hybrid-release-tags-and-mise-shim-binding.md)
**Ticket folder:** `.grimoire/ticket/0010-mise-hybrid-release-and-local-install/`

## Overview

Establish a hybrid release and installation system for `toolbox` (`Monkeyman520/toolbox`) supporting:
1. Decoupled suite (`v*`) vs. per-crate (`fsm-v*`, `codemode-v*`, `hashline-v*`) versioning with fail-fast CI tag consistency checks.
2. Zero-config `mise` suite installs via flat `toolbox-v<suite>-<target>` bundles (unique per-platform asset on `v*` with `make_latest: true`) alongside independent single-tool releases (`make_latest: false`).
3. Cross-platform local `cargo install --path` scripts (`scripts/install.ps1`, `scripts/install.sh`) supporting custom `--root` install directories and optional plugin setup.
4. Upgrade-resilient `mise` shim binding (`--binary-mode <auto|shim|command|exact>`) and dynamic `plugin.json` versioning in `codemode` and `hashline` installers, preserving [ADR-0002](../../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md).
5. End-to-end user documentation and maintainer Release SOP.

## Delivery Surfaces

- Workspace & crate manifests: `Cargo.toml`, `crates/fsm-cli/Cargo.toml`, `crates/codemode-cli/Cargo.toml`, `crates/hashline-cli/Cargo.toml`
- Build & local install scripts: `scripts/build.ps1`, `scripts/build.sh`, `scripts/install.ps1`, `scripts/install.sh`
- CI/CD release pipeline: `.github/workflows/release.yml`
- Rust CLI installers & tests: `crates/codemode-cli/src/{cli.rs,install.rs}`, `crates/hashline-cli/src/{cli.rs,install.rs}`
- Documentation: `README.md`, `crates/{fsm-cli,codemode-cli,hashline-cli}/README.md`, `plugins/{codemode,hashline}/README.md`

## Dependencies

| Producer | Consumer | Why consumer cannot proceed first |
| --- | --- | --- |
| T0001 | T0003 | `release.yml` relies on independent crate versions in `Cargo.toml` for tag validation and invokes `scripts/build.{ps1,sh}` multi-package & bundle-only flags |
| T0001 | T0005 | README and Release SOP document final build script flags and version layout |
| T0002 | T0005 | README documents exact `scripts/install.{ps1,sh}` flags and behavior |
| T0003 | T0005 | Release SOP documents exact GitHub Actions tag triggers, `workflow_dispatch` inputs, and `mise` snippets |
| T0004 | T0005 | Tool & plugin READMEs document exact `--binary-mode` flags, output behavior, and template-refresh guidance |

## Coordination

| Tickets | Risk | Strategy |
| --- | --- | --- |
| T0001, T0002 | Shared `scripts/` directory conventions (package selector syntax: single, comma-separated, array/repeatable, `all`) | Align parameter names and package tokens (`fsm-cli`, `codemode-cli`, `hashline-cli`, `all`) consistently across `build.*` and `install.*` |
| T0002, T0004 | `scripts/install.* -SetupPlugin/--setup-plugin` invokes installed `codemode install` / `hashline install` | Invoke default `<tool> install` (or pass through standard flags) so `install.*` works seamlessly both before and after `--binary-mode` is added in T0004 |

## Recommended Order

1. **Parallel Wave 1:** `T0001` (versioning + build scripts), `T0002` (local `cargo install` scripts), and `T0004` (`codemode`/`hashline` `--binary-mode` installers) have no blocking dependencies on one another and can be executed in parallel.
2. **Wave 2:** `T0003` (GitHub Actions hybrid release workflow) once `T0001` is verified.
3. **Wave 3:** `T0005` (READMEs & Release SOP) once `T0001`–`T0004` are verified.

## Ticket Index

| Ticket | File | Outcome |
| --- | --- | --- |
| T0001 | [T0001-versioning-and-build-scripts.md](./T0001-versioning-and-build-scripts.md) | Decoupled crate versions plus multi-package, flat `toolbox` bundle, and `SHA256SUMS.txt` support in `build.ps1` / `build.sh` |
| T0002 | [T0002-local-cargo-install-scripts.md](./T0002-local-cargo-install-scripts.md) | Cross-platform `scripts/install.ps1` and `scripts/install.sh` wrapping `cargo install --path` with optional `--root` dir and plugin setup |
| T0003 | [T0003-github-actions-hybrid-release.md](./T0003-github-actions-hybrid-release.md) | Dual-mode `v*` / `<tool>-v*` GitHub Actions release pipeline with fail-fast version checks, `make_latest` isolation, and `workflow_dispatch` dry-run |
| T0004 | [T0004-mise-shim-plugin-installers.md](./T0004-mise-shim-plugin-installers.md) | Upgrade-resilient `--binary-mode` resolution, dynamic `plugin.json` version stamping, and unit tests in `codemode-cli` and `hashline-cli` |
| T0005 | [T0005-mise-docs-and-release-sop.md](./T0005-mise-docs-and-release-sop.md) | Complete `mise` suite/per-tool install docs, local install guides, and maintainer Release SOP across workspace READMEs |
