# toolbox

`toolbox` is a Rust Cargo Workspace for standalone, zero-runtime-dependency, cross-platform operational CLI utilities.

## Workspace Crates

| Crate | Binary | Description |
| --- | --- | --- |
| [`crates/fsm-cli`](crates/fsm-cli/README.md) | `fsm-cli` | High-throughput large file split, verify, and fault-tolerant merge CLI with `raw` (`meta.json`) and self-describing `embedded` (`FSM1` + Protobuf) formats |
| [`crates/codemode-cli`](crates/codemode-cli/README.md) | `codemode` | Standalone Pi-style isolated QuickJS + TypeScript CodeMode CLI, Stdio MCP server, and native Google Antigravity plugin installer ([`plugins/codemode`](plugins/codemode/README.md)) |
| [`crates/hashline-cli`](crates/hashline-cli/README.md) | `hashline` | `pi-hashline-edit-pro` v7.2.1-parity 5-char hash-anchored CLI, Stdio MCP server (11 tools incl. in-process ripgrep, tree-sitter outline, atomic batch, persistent SQLite undo), multi-host agent installer, and native Antigravity App/CLI/IDE plugin ([`plugins/hashline`](plugins/hashline/README.md)) |

## Quickstart

No external `protoc` or JS/TS runtime installation is required — `fsm-cli` compiles Protobuf with `protoc-bin-vendored`, and `codemode` embeds QuickJS and in-process TypeScript stripping directly in the binary.

```bash
# Run all workspace unit & end-to-end integration tests
cargo test --workspace

# Build release binaries
cargo build --release -p fsm-cli -p codemode-cli -p hashline-cli

# Inspect CLI usage
cargo run -p fsm-cli -- --help
cargo run -p codemode-cli -- --help
cargo run -p hashline-cli -- --help
```

## Scripts

| Script | Platform | Purpose |
| --- | --- | --- |
| `scripts/build.sh` | Linux / macOS | Build release `fsm-cli` for host or `--target <triple>` and package `.tar.gz` + `.sha256` under `dist/` |
| `scripts/build.ps1` | Windows (PowerShell) | Build release `fsm-cli.exe` for host or `-Target <triple>` and package `.zip` + `.sha256` under `dist/` |
| `scripts/smoke-test.sh` | Linux / macOS | Run end-to-end CLI smoke tests covering both formats, hard caps, sparse merge, `--patch`, and `--resume` |
| `scripts/smoke-test.ps1` | Windows (PowerShell) | Windows equivalent of the end-to-end CLI smoke test suite |

## Supported Release Matrix

| Platform | Target Triple | Binary |
| --- | --- | --- |
| Linux x86_64 (static) | `x86_64-unknown-linux-musl` | `fsm-cli` |
| Linux ARM64 (static) | `aarch64-unknown-linux-musl` | `fsm-cli` |
| Windows x86_64 | `x86_64-pc-windows-msvc` | `fsm-cli.exe` |
| Windows ARM64 | `aarch64-pc-windows-msvc` | `fsm-cli.exe` |
| macOS x86_64 | `x86_64-apple-darwin` | `fsm-cli` |
| macOS Apple Silicon | `aarch64-apple-darwin` | `fsm-cli` |

## Documentation

- [`crates/fsm-cli/README.md`](crates/fsm-cli/README.md) — `fsm-cli` overview, flags, and common recipes
- [`crates/codemode-cli/README.md`](crates/codemode-cli/README.md) — `codemode` CLI, embedded QuickJS `.d.ts` API, and MCP server guide
- [`plugins/codemode/README.md`](plugins/codemode/README.md) — Native Google Antigravity CodeMode plugin installation, hybrid vs. strict mode, and hook configuration
- [`crates/hashline-cli/README.md`](crates/hashline-cli/README.md) — `hashline` CLI, 11-tool MCP server, anchor model, and multi-host agent installer guide
- [`plugins/hashline/README.md`](plugins/hashline/README.md) — Native Google Antigravity (App/CLI/IDE) Hashline plugin installation, Custom Agent, and hooks
- [`docs/protocol.md`](docs/protocol.md) — `raw` JSON metadata, `embedded` `FSM1` binary frame, Protobuf schema, and checkpoint state specification
- [`docs/usage.md`](docs/usage.md) — Operational guide for hard size caps, corruption recovery, sparse holes, resumable merges, and in-place patching
