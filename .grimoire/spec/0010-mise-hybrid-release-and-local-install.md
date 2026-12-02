# Hybrid Release Tag Pipeline, `mise` Distribution, and Local `cargo install` Support

**Spec ID:** 0010
**Status:** Implemented
**Date:** 2026-12-02
**Sources:** User specification request ("基于 `mise` 与混合 Release Tag 的稳定发布与更新体系（方案 C）" + local `cargo install --path` requirement) and settled decisions in this `grimoire-refine` session; [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md), [ADR-0004](../adr/0004-multi-host-agent-distribution-and-antigravity-surface-parity.md), [ADR-0006](../adr/0006-hybrid-release-tags-and-mise-shim-binding.md).

## Requirements

### 1. Decoupled Versioning & Hybrid Tag Contract (REQ-V)
- **REQ-V01 (Suite vs. crate version separation):**
  - Root [Cargo.toml](../../Cargo.toml) `[workspace.package].version` represents the **suite version** (used for `v<X.Y.Z>` aggregate releases), starting at `0.1.0`.
  - Each workspace member crate ([crates/fsm-cli/Cargo.toml](../../crates/fsm-cli/Cargo.toml), [crates/codemode-cli/Cargo.toml](../../crates/codemode-cli/Cargo.toml), [crates/hashline-cli/Cargo.toml](../../crates/hashline-cli/Cargo.toml)) declares its own explicit `version = "0.1.0"` rather than `version.workspace = true`, allowing independent release cadences.
- **REQ-V02 (Hybrid tag grammar):**
  - **Suite tag:** `v<MAJOR>.<MINOR>.<PATCH>` (with optional SemVer prerelease suffix such as `v0.2.0-rc.1`).
  - **Single-tool tags:**
    - `fsm-v<X.Y.Z>` → crate `fsm-cli` (binary `fsm-cli`)
    - `codemode-v<X.Y.Z>` → crate `codemode-cli` (binary `codemode`)
    - `hashline-v<X.Y.Z>` → crate `hashline-cli` (binary `hashline`)
    - Prerelease suffixes (e.g., `hashline-v0.3.0-beta.1`) are supported identically.
- **REQ-V03 (Fail-fast tag-to-manifest consistency check):**
  - On `v<VER>`, CI must verify root `Cargo.toml` `[workspace.package].version == <VER>`.
  - On `<tool>-v<VER>`, CI must verify the corresponding member crate's `[package].version == <VER>`.
  - Any mismatch immediately fails the pipeline before launching the 6-platform build matrix.

### 2. Shared Local & CI Build Scripts (REQ-B)
Both [scripts/build.ps1](../../scripts/build.ps1) and [scripts/build.sh](../../scripts/build.sh) must provide identical semantics:
- **REQ-B01 (Single, subset multi-select, and full builds):**
  - PowerShell `-Package` accepts a single package, comma-separated list, string array, or `all` (e.g., `-Package codemode-cli,hashline-cli`, `-Package hashline-cli`, `-Package all`).
  - Bash `--package` accepts a single package, comma-separated list, repeated `--package` flags, or `all` (e.g., `--package codemode-cli,hashline-cli`, `--package codemode-cli --package hashline-cli`, `--package all`).
  - Multi-package builds compile all selected crates in a **single** `cargo build --release -p ...` invocation to maximize Cargo parallelism and shared dependency compilation.
  - Omitting `-Package`/`--package` preserves existing default behavior (`fsm-cli`).
- **REQ-B02 (Flat `toolbox` suite bundle & per-crate archives):**
  - Add `-Bundle` (PowerShell) / `--bundle` (Bash) to produce the repository-named flat bundle archive `toolbox-v<suite-version>-<target>.(zip|tar.gz)` with `fsm-cli(.exe)`, `codemode(.exe)`, and `hashline(.exe)` placed directly at the archive root (no nested top-level directory).
  - Requesting `-Bundle`/`--bundle` when the selected package set does not contain all 3 crates must fail fast with a descriptive error.
  - Support emitting only the suite bundle (e.g., `-BundleOnly` / `--bundle-only`) so `v*` CI releases publish strictly one archive per platform, while individual archives continue to be named `<bin>-v<crate-version>-<target>.(zip|tar.gz)` using each crate's own `[package].version`.
- **REQ-B03 (Standard SHA-256 checksums):**
  - Every generated archive produces a matching `<archive>.sha256` file.
  - The build scripts also generate/update a deterministic `SHA256SUMS.txt` (`<sha256>  <filename>`) in the output directory covering the generated archives.

### 3. Local `cargo install --path` Installation Scripts (REQ-L)
- **REQ-L01 (Cross-platform local source installer):**
  - Add dedicated `scripts/install.ps1` (Windows PowerShell) and `scripts/install.sh` (Linux/macOS Bash).
  - Support selecting one tool, a subset (comma-separated or array/repeated flag), or `all` (`fsm-cli`, `codemode-cli`, `hashline-cli`).
  - Install each selected crate via `cargo install --path crates/<crate> --force` (defaulting to `$CARGO_HOME/bin` when no destination is specified).
  - Support specifying an installation root path (`-InstallDir <dir>` / `--install-dir <dir>`), passed to `cargo install --root <dir>` (Cargo standard `<dir>/bin/<bin>(.exe)` layout).
  - Support an optional plugin setup flag (`-SetupPlugin` / `--setup-plugin`) that invokes the newly installed `codemode install` and/or `hashline install` for selected plugin-capable tools (passing through optional scope/strict-hook or defaulting to each tool's defaults) without ever editing `~/.gemini/config/config.json` ([ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md)).
  - Print the resolved destination `bin` directory, installed binary paths, and a `PATH` reminder if a custom `--root` bin directory is not currently on `PATH`.

### 4. GitHub Actions Hybrid Release Pipeline (REQ-R)
Upgrade [.github/workflows/release.yml](../../.github/workflows/release.yml):
- **REQ-R01 (Dual-mode tag routing & fail-fast `prepare` job):**
  - Trigger on `push.tags`: `v*`, `fsm-v*`, `codemode-v*`, `hashline-v*`.
  - Pre-matrix `prepare` job parses the tag:
    - `v*` → `mode=suite`, `packages=all`, `bundle_only=true` (compiles all 3 tools, emits only `toolbox-v<suite>-<target>` bundle).
    - `<tool>-v*` → `mode=single`, compiles and packages **only** the targeted 1 crate (`<bin>-v<crate>-<target>`).
    - Detects prerelease whenever the version string contains `-`.
    - Executes REQ-V03 version consistency validation before the build matrix starts.
- **REQ-R02 (`latest` Release isolation & per-platform asset uniqueness):**
  - Stable `v*` suite release: `prerelease: false`, `make_latest: true`, uploads **only** the 6-platform `toolbox-v<suite>-<target>.(zip|tar.gz)` bundles + `.sha256` + unified `SHA256SUMS.txt`.
  - Single-tool `<tool>-v*` release: **forced `make_latest: false`** (`prerelease` follows `-` detection), uploads only that tool's 6-platform `<bin>-v<crate>-<target>.(zip|tar.gz)` archives + `.sha256` + unified `SHA256SUMS.txt`.
  - Any prerelease `v*-*` release: `prerelease: true`, `make_latest: false`.
- **REQ-R03 (Manual `workflow_dispatch` dry-run):**
  - Support optional `workflow_dispatch` inputs (`packages`, `bundle`) to run the 6-platform build matrix and upload workflow artifacts without creating a GitHub Release.
- **REQ-R04 (Matrix, aggregated checksums, and release notes):**
  - Maintain the 6-platform target matrix (`x86_64`/`aarch64` × `linux-musl`/`windows-msvc`/`apple-darwin`).
  - `publish` job downloads all platform artifacts, generates one sorted `SHA256SUMS.txt` across all uploaded archives, and publishes Release notes including copyable `mise` install/upgrade snippets for `Monkeyman520/toolbox` tailored to the release mode (`v*` vs `<tool>-v*`).

### 5. `mise`-Resilient Plugin Installation (REQ-I)
Update [crates/codemode-cli/src/install.rs](../../crates/codemode-cli/src/install.rs), [crates/codemode-cli/src/cli.rs](../../crates/codemode-cli/src/cli.rs), [crates/hashline-cli/src/install.rs](../../crates/hashline-cli/src/install.rs), and [crates/hashline-cli/src/cli.rs](../../crates/hashline-cli/src/cli.rs):
- **REQ-I01 (`--binary-mode <auto|shim|command|exact>`):**
  - Add `--binary-mode <auto|shim|command|exact>` (default `auto`) to `codemode install`, `hashline install`, and `hashline print-config`.
  - Explicit `--binary <path>` retains highest precedence over `--binary-mode`.
  - Semantics:
    - `auto` (default): Detect whether `std::env::current_exe()` resides inside `mise`'s versioned installs directory (`$MISE_DATA_DIR/installs/...`, or OS default `%LOCALAPPDATA%\mise\installs\...` on Windows / `~/.local/share/mise/installs/...` on Unix).
      - If yes: resolve the `mise` shims directory (`$MISE_DATA_DIR/shims` or OS default shims dir) and probe candidates in priority order (`<shims>/<bin>.exe` → `<shims>/<bin>.cmd` → `<shims>/<bin>` on Windows; `<shims>/<bin>` on Unix). If a shim exists, persist that stable shim path; if no shim file exists yet, fall back to `current_exe()` with a visible warning instructing the user to run `mise reshim` and re-run `<tool> install` (explicit assumption below).
      - If no: fall back to `std::env::current_exe()` with zero behavior change for local/manual installs.
    - `shim`: Strictly resolve the `mise` shim path using the same candidate probe order; fail with an actionable error instructing the user to run `mise reshim` if no shim file exists.
    - `command`: Write the bare executable name (`codemode` / `hashline`) so the host resolves it via `PATH`.
    - `exact`: Always write the absolute `std::env::current_exe()` path.
  - Dynamically populate `"version"` in installed Antigravity `plugin.json` manifests from `env!("CARGO_PKG_VERSION")`.
- **REQ-I02 (Transparent install output & template-refresh guidance):**
  - Print the resolved binary mode, final binary path written into configs, and current crate version (`env!("CARGO_PKG_VERSION")`).
  - Include concise post-install guidance: routine binary fixes apply automatically after `mise upgrade`, while embedded plugin template updates (`SKILL.md`, `AGENTS.md`, `agents/*.md`, `hooks.json`) are applied by re-running `<tool> install` (optionally automated via `mise` `postinstall`).

### 6. User Documentation & Release SOP (REQ-D)
- **REQ-D01 (Repository and tool/plugin docs):**
  - Update [README.md](../../README.md) and tool/plugin READMEs ([crates/fsm-cli/README.md](../../crates/fsm-cli/README.md), [crates/codemode-cli/README.md](../../crates/codemode-cli/README.md), [crates/hashline-cli/README.md](../../crates/hashline-cli/README.md), [plugins/codemode/README.md](../../plugins/codemode/README.md), [plugins/hashline/README.md](../../plugins/hashline/README.md)) with:
    - Zero-config suite `mise` installation, upgrade, and rollback commands (`github:Monkeyman520/toolbox@latest`).
    - Per-tool `[tool_alias]` + `version_prefix` (`fsm-v`, `codemode-v`, `hashline-v`) configuration for independent subscription and version pinning.
    - Local source installation via `scripts/install.ps1` / `scripts/install.sh` (`cargo install --path ... --root ...`) and multi-package/bundle build script usage.
    - Maintainer Release SOP covering version bumps, local pre-build verification, and tagging (`v*` vs `<tool>-v*`).

## Solution

### Seams

| Seam | Connects | Expects | Provides |
| --- | --- | --- | --- |
| Workspace & Crate Manifests | Root `Cargo.toml` + 3 crate `Cargo.toml`s → Build scripts & CI `prepare` | Explicit `[workspace.package].version` (suite) and explicit per-crate `[package].version` | Authoritative version source for tag validation, archive naming, `--version`, and installed `plugin.json` |
| Build & Packaging CLI | CI matrix / Developer → `scripts/build.{ps1,sh}` | Package list (`fsm-cli`, `codemode-cli`, `hashline-cli`, `all`), optional `--target`, `--out-dir`, `--bundle`, `--bundle-only` | Single merged `cargo build --release -p ...`, `.zip`/`.tar.gz` archives (flat `toolbox` bundle or per-crate archives), per-archive `.sha256`, and `SHA256SUMS.txt` |
| Local Source Install CLI | Developer → `scripts/install.{ps1,sh}` → `cargo install` & `<tool> install` | Package list, optional `--install-dir` (`--root`), optional `--setup-plugin` | Installed binaries in `<install-dir>/bin` (or `$CARGO_HOME/bin`), optional plugin registration, and PATH feedback |
| Release Workflow Routing | Git Tag / `workflow_dispatch` → `prepare` → `build` (6 targets) → `publish` | Tag matching `v*` or `(fsm\|codemode\|hashline)-v*` matching `Cargo.toml` | Mode outputs (`suite` vs `single`, `packages`, `bundle_only`, `prerelease`, `make_latest`), 6-target artifacts, unified `SHA256SUMS.txt`, and GitHub Release with `mise` notes |
| Installer Binary Resolver | `codemode`/`hashline` CLI (`install`, `print-config`) → Pure resolution helper → Host configs | Optional `--binary`, `--binary-mode`, `current_exe()`, env (`MISE_DATA_DIR`, `LOCALAPPDATA`, `HOME`/`USERPROFILE`), filesystem shim probe | Resolved binary string, effective mode label, optional warning, or actionable `mise reshim` error |

## End-to-End Tests

### Suite `v*` release produces zero-config `mise` bundle
- **Given:** Root `Cargo.toml` has `[workspace.package].version = "0.1.0"` and all 3 crates compile.
- **When:** `build.ps1 -Package all -Bundle -BundleOnly` (and `build.sh --package all --bundle --bundle-only`) runs, and `prepare` evaluates tag `v0.1.0`.
- **Then:** `prepare` passes version validation and sets `mode=suite`, `prerelease=false`, `make_latest=true`; only `toolbox-v0.1.0-<target>.(zip|tar.gz)`, its `.sha256`, and `SHA256SUMS.txt` are produced; extracting the archive yields `fsm-cli(.exe)`, `codemode(.exe)`, and `hashline(.exe)` directly at archive root.

### Single-tool `<tool>-v*` release builds only that tool and isolates `latest`
- **Given:** `crates/hashline-cli/Cargo.toml` has `version = "0.2.0"` while root `Cargo.toml` remains `0.1.0`.
- **When:** `prepare` evaluates tag `hashline-v0.2.0` and invokes the build script for `hashline-cli`.
- **Then:** `prepare` passes validation and sets `mode=single`, `packages=hashline-cli`, `make_latest=false`; only `hashline-v0.2.0-<target>.(zip|tar.gz)` + `.sha256` + `SHA256SUMS.txt` are produced without compiling `fsm-cli` or `codemode-cli`.

### Version mismatch fails fast before matrix
- **Given:** `crates/codemode-cli/Cargo.toml` has `version = "0.1.0"`.
- **When:** Tag `codemode-v0.1.1` is pushed.
- **Then:** `prepare` exits non-zero explaining expected vs. actual version, and neither the 6-platform build matrix nor `publish` executes.

### `mise`-managed plugin survives `mise upgrade`
- **Given:** `codemode` or `hashline` executable is located at simulated `$MISE_DATA_DIR/installs/codemode/0.1.0/codemode(.exe)` and a shim exists at `$MISE_DATA_DIR/shims/codemode(.exe|.cmd)`.
- **When:** `<tool> install` runs with default `--binary-mode auto`.
- **Then:** Generated `mcp_config.json`, `hooks.json`, and multi-host configs record the stable `$MISE_DATA_DIR/shims/...` path (not the `0.1.0` path), `plugin.json` records `env!("CARGO_PKG_VERSION")`, and stdout prints the resolved mode, binary path, version, and template-refresh note.

### Local `cargo install --path` with custom destination root
- **Given:** Local workspace checkout on Windows or Unix.
- **When:** `./scripts/install.ps1 -Package codemode-cli,hashline-cli -InstallDir <temp_root>` (or `./scripts/install.sh --package codemode-cli,hashline-cli --install-dir <temp_root>`) runs.
- **Then:** `cargo install --path crates/codemode-cli --root <temp_root> --force` and `cargo install --path crates/hashline-cli --root <temp_root> --force` succeed and place `codemode(.exe)` and `hashline(.exe)` under `<temp_root>/bin/`.

## Decisions

- **Choice:** `v*` suite GitHub Releases upload **only** the `toolbox-v<suite>-<target>` bundle (per platform) rather than also uploading 3 individual tool archives alongside it.
  - **Reason/source:** Verified against `mise` `github:` backend asset scoring (which does not prioritize repo name). Uploading 1 archive per platform guarantees deterministic zero-config `mise use -g github:Monkeyman520/toolbox@latest`; single-tool archives are served cleanly by `<tool>-v*` releases ([ADR-0006](../adr/0006-hybrid-release-tags-and-mise-shim-binding.md)).
- **Choice:** Local source installation is encapsulated in dedicated `scripts/install.ps1` and `scripts/install.sh` scripts wrapping `cargo install --path crates/<pkg> [--root <dir>] --force` with optional `--setup-plugin`.
  - **Reason/source:** User confirmed dedicated install scripts over overloading `build.{ps1,sh}`, separating release archive packaging from local binary installation ([ADR-0006](../adr/0006-hybrid-release-tags-and-mise-shim-binding.md)).
- **Choice:** `hashline print-config` shares `--binary-mode` with `hashline install`, and `plugin.json` `"version"` is stamped dynamically from `env!("CARGO_PKG_VERSION")`.
  - **Reason/source:** Explicit low-risk assumptions accepted during `grimoire-refine` clarification; prevents drift between `install`, `print-config`, and independent crate releases while preserving [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md).
- **Choice (explicit assumption):** In `--binary-mode auto`, if `current_exe()` is inside `mise/installs/...` but no shim file exists on disk yet, warn visibly (advising `mise reshim` + re-install) and fall back to `current_exe()`, whereas `--binary-mode shim` strictly errors.
  - **Reason/source:** Preserves a clear operational distinction between forgiving `auto` mode and strict `shim` mode; easily tightened to hard error if preferred.

## Test Plan

- **Unit tests (Rust):** Pure testable binary-resolution helpers in `codemode-cli` and `hashline-cli` tested with injected `current_exe`, `MISE_DATA_DIR`, platform home/local-app-data, and temp shim files covering:
  - `--binary <path>` override precedence over every `--binary-mode`
  - `auto` inside `mise/installs/...` (Windows `.exe` > `.cmd` > bare precedence; Unix bare shim; missing shim fallback + warning)
  - `auto` outside `mise/installs/...` (preserves `current_exe()`)
  - `shim` mode success and missing-shim error mentioning `mise reshim`
  - `command` mode emitting bare binary name (`codemode` / `hashline`)
  - `exact` mode emitting absolute `current_exe()` even when inside `mise/installs/...`
  - `hashline print-config --binary-mode ...` and dynamic `plugin.json` `"version"` stamping
- **Script verification (PowerShell & Bash):**
  - `build.ps1` / `build.sh`: single, subset multi-select, `all`, `-Bundle`/`--bundle`, `-BundleOnly`/`--bundle-only`, invalid subset+bundle rejection, archive root layout inspection, `.sha256` + `SHA256SUMS.txt` verification.
  - `install.ps1` / `install.sh`: custom `-InstallDir`/`--install-dir` temp root installation via `cargo install --path ... --root ...`, verifying binaries execute `--version`, and optional `-SetupPlugin`/`--setup-plugin` against isolated target dir / dry check.
- **Workflow validation:** Validate `.github/workflows/release.yml` YAML structure and shell/PowerShell tag-parsing + version-check logic against `v0.1.0`, `v0.2.0-rc.1`, `fsm-v0.1.0`, `codemode-v0.1.0`, `hashline-v0.2.0-beta.1`, and mismatch cases.
- **Regression suite:** `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --all -- --check`.

## Out of Scope

- Publishing to `crates.io`, Homebrew, Scoop, or the official `mise-registry`.
- Modifying `~/.gemini/config/config.json` automatically (forbidden by [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md)).
- Changing any runtime CLI subcommand behavior or MCP JSON-RPC protocol of `fsm-cli`, `codemode`, or `hashline`.
- Flat-copy installation bypassing Cargo's `<root>/bin/` directory layout for `scripts/install.{ps1,sh}` (standard `cargo install --root` layout is used).
