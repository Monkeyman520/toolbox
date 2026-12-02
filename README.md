# toolbox

`toolbox` is a Rust Cargo Workspace for standalone, zero-runtime-dependency, cross-platform operational CLI utilities.

## Workspace Crates

| Crate | Binary | Description |
| --- | --- | --- |
| [`crates/fsm-cli`](crates/fsm-cli/README.md) | `fsm-cli` | High-throughput large file split, verify, and fault-tolerant merge CLI with `raw` (`meta.json`) and self-describing `embedded` (`FSM1` + Protobuf) formats |
| [`crates/codemode-cli`](crates/codemode-cli/README.md) | `codemode` | Standalone Pi-style isolated QuickJS + TypeScript CodeMode CLI, Stdio MCP server, and native Google Antigravity plugin installer ([`plugins/codemode`](plugins/codemode/README.md)) |
| [`crates/hashline-cli`](crates/hashline-cli/README.md) | `hashline` | `pi-hashline-edit-pro` v7.2.1-parity 5-char hash-anchored CLI, Stdio MCP server (11 tools incl. in-process ripgrep, tree-sitter outline, atomic batch, persistent SQLite undo), multi-host agent installer, and native Antigravity App/CLI/IDE plugin ([`plugins/hashline`](plugins/hashline/README.md)) |

## Install via `mise`

`toolbox` publishes both **suite bundles** (`v<X.Y.Z>`, marked `latest` on GitHub Releases) and **independent single-tool releases** (`fsm-v<X.Y.Z>`, `codemode-v<X.Y.Z>`, `hashline-v<X.Y.Z>`).

### Suite Bundle (All 3 CLIs, Zero-Config)

Each stable `v*` release publishes a single flat `toolbox-v<suite>-<target>` archive per platform containing `fsm-cli`, `codemode`, and `hashline`:

```bash
# Install all 3 tools globally (tracks stable v* releases)
mise use -g github:Monkeyman520/toolbox@latest

# Upgrade to the newest suite release
mise upgrade github:Monkeyman520/toolbox

# Pin or roll back to a specific suite version
mise use -g github:Monkeyman520/toolbox@0.1.0
```

### Independent Per-Tool Tracking & Pinning

To subscribe to or pin individual tools on separate release cadences, configure `[tool_alias]` and `version_prefix` in `~/.config/mise/config.toml` (or a project `mise.toml`):

```toml
[tool_alias]
fsm-cli  = "github:Monkeyman520/toolbox"
codemode = "github:Monkeyman520/toolbox"
hashline = "github:Monkeyman520/toolbox"

[tools]
fsm-cli  = { version = "0.1.0", version_prefix = "fsm-v" }
codemode = { version = "latest", version_prefix = "codemode-v" }
hashline = { version = "latest", version_prefix = "hashline-v" }
```

```bash
# Apply configuration / upgrade a single tool
mise install
mise upgrade hashline
```

### Agent Plugin Binding Across `mise upgrade`

When `codemode install` or `hashline install` runs from a `mise`-managed binary, default `--binary-mode auto` detects `$MISE_DATA_DIR/installs/...` and binds host configs to the stable `mise` shim path (`$MISE_DATA_DIR/shims/...`). Routine binary updates take effect automatically after `mise upgrade`; re-run `codemode install` / `hashline install` only when embedded plugin templates (`SKILL.md`, `AGENTS.md`, `agents/*.md`, `hooks.json`) change (or trigger it via `mise` `postinstall`).

## Local Source Install & Quickstart

No external `protoc` or JS/TS runtime installation is required — `fsm-cli` compiles Protobuf with `protoc-bin-vendored`, and `codemode` embeds QuickJS and in-process TypeScript stripping directly in the binary.

```bash
# Install locally from source via `cargo install --path` (defaults to $CARGO_HOME/bin)
./scripts/install.sh                                                        # Linux / macOS (all 3 tools)
./scripts/install.sh --package codemode-cli,hashline-cli --install-dir "$HOME/.local" --setup-plugin

# Windows PowerShell
./scripts/install.ps1
./scripts/install.ps1 -Package codemode-cli,hashline-cli -InstallDir D:\tools\toolbox -SetupPlugin

# Run all workspace unit & end-to-end integration tests
cargo test --workspace

# Inspect CLI usage
cargo run -p fsm-cli -- --help
cargo run -p codemode-cli -- --help
cargo run -p hashline-cli -- --help
```

## Scripts

| Script | Platform | Purpose |
| --- | --- | --- |
| `scripts/build.sh` | Linux / macOS | Single, subset (`--package a,b` or repeatable), or `all` release build in one `cargo build`, optional `--bundle` / `--bundle-only` flat `toolbox` archive, per-archive `.sha256`, and `SHA256SUMS.txt` |
| `scripts/build.ps1` | Windows (PowerShell) | Windows equivalent of `build.sh` (`-Package`, `-Bundle`, `-BundleOnly`, `-Target`, `-OutDir`) |
| `scripts/install.sh` | Linux / macOS | Install one, a subset, or `all` CLIs locally via `cargo install --path crates/<pkg> [--root <dir>] --force`, with optional `--setup-plugin` |
| `scripts/install.ps1` | Windows (PowerShell) | Windows equivalent of `install.sh` (`-Package`, `-InstallDir`, `-SetupPlugin`) |
| `scripts/smoke-test.sh` | Linux / macOS | Run end-to-end `fsm-cli` smoke tests covering both formats, hard caps, sparse merge, `--patch`, and `--resume` |
| `scripts/smoke-test.ps1` | Windows (PowerShell) | Windows equivalent of the `fsm-cli` smoke test suite |
| `scripts/smoke-hashline.sh` | Linux / macOS | Run end-to-end `hashline` CLI/MCP smoke checks |
| `scripts/smoke-hashline.ps1` | Windows (PowerShell) | Windows equivalent of the `hashline` smoke checks |

## Supported Release Matrix

| Platform | Target Triple | Archive Format | Included Binaries (`v*` bundle / `<tool>-v*` single) |
| --- | --- | --- | --- |
| Linux x86_64 (static) | `x86_64-unknown-linux-musl` | `.tar.gz` | `fsm-cli`, `codemode`, `hashline` |
| Linux ARM64 (static) | `aarch64-unknown-linux-musl` | `.tar.gz` | `fsm-cli`, `codemode`, `hashline` |
| Windows x86_64 | `x86_64-pc-windows-msvc` | `.zip` | `fsm-cli.exe`, `codemode.exe`, `hashline.exe` |
| Windows ARM64 | `aarch64-pc-windows-msvc` | `.zip` | `fsm-cli.exe`, `codemode.exe`, `hashline.exe` |
| macOS x86_64 | `x86_64-apple-darwin` | `.tar.gz` | `fsm-cli`, `codemode`, `hashline` |
| macOS Apple Silicon | `aarch64-apple-darwin` | `.tar.gz` | `fsm-cli`, `codemode`, `hashline` |

## Release SOP

GitHub Actions (`.github/workflows/release.yml`) enforces tag-to-`Cargo.toml` version equality in a pre-matrix `prepare` job before starting the 6-platform build matrix.

1. **Choose release scope and bump version:**
   - **Suite release (`v<X.Y.Z>`):** Update `[workspace.package].version` in root `Cargo.toml` (and any member crate versions you want included). Stable `v*` releases upload only `toolbox-v<suite>-<target>` bundles + `.sha256` + `SHA256SUMS.txt` and set `make_latest: true`.
   - **Single-tool release (`fsm-v<X.Y.Z>`, `codemode-v<X.Y.Z>`, `hashline-v<X.Y.Z>`):** Update `[package].version` in the matching `crates/<crate>/Cargo.toml`. Single-tool releases compile and upload only that tool and **always set `make_latest: false`** so suite `latest` is never hijacked.
   - **Prereleases (e.g., `v0.2.0-rc.1`, `hashline-v0.3.0-beta.1`):** Any tag whose version contains `-` sets `prerelease: true` and `make_latest: false`.
2. **Verify locally before tagging:**
   ```bash
   cargo test --workspace
   cargo clippy --workspace --all-targets -- -D warnings
   cargo fmt --all -- --check
   ./scripts/build.sh --package all --bundle-only   # or ./scripts/build.ps1 -Package all -BundleOnly
   ```
   Optionally trigger the **Release** workflow manually (`workflow_dispatch`) with `packages` and `bundle` inputs to dry-run the 6-platform build without publishing a GitHub Release.
3. **Commit and push the matching tag:**
   ```bash
   git tag v0.1.0 && git push origin v0.1.0
   # or single tool:
   git tag hashline-v0.1.0 && git push origin hashline-v0.1.0
   ```

## Documentation

- [`crates/fsm-cli/README.md`](crates/fsm-cli/README.md) — `fsm-cli` overview, flags, and common recipes
- [`crates/codemode-cli/README.md`](crates/codemode-cli/README.md) — `codemode` CLI, embedded QuickJS `.d.ts` API, and MCP server guide
- [`plugins/codemode/README.md`](plugins/codemode/README.md) — Native Google Antigravity CodeMode plugin installation, hybrid vs. strict mode, and hook configuration
- [`crates/hashline-cli/README.md`](crates/hashline-cli/README.md) — `hashline` CLI, 11-tool MCP server, anchor model, and multi-host agent installer guide
- [`plugins/hashline/README.md`](plugins/hashline/README.md) — Native Google Antigravity (App/CLI/IDE) Hashline plugin installation, Custom Agent, and hooks
- [`docs/protocol.md`](docs/protocol.md) — `raw` JSON metadata, `embedded` `FSM1` binary frame, Protobuf schema, and checkpoint state specification
- [`docs/usage.md`](docs/usage.md) — Operational guide for hard size caps, corruption recovery, sparse holes, resumable merges, and in-place patching
