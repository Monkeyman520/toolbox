# Cross-Platform Build/Smoke Scripts, CI/Release Workflows & Documentation Parity

**Ticket ID:** T0008
**Source:** [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) (REQ-N03)
**Status:** Done

## Goal

Extend `toolbox`'s build scripts, smoke tests, GitHub Actions CI/Release pipelines, and documentation to ship, test, and document `hashline-cli` and `plugins/hashline/` across Linux, Windows, and macOS alongside `fsm-cli` and `codemode-cli`, including proper third-party MIT/Apache-2.0 notices.

## Affected Surfaces

- `scripts/build.sh`, `scripts/build.ps1` (support building and packaging `hashline` / `hashline.exe` release archives + `.sha256` checksums)
- `scripts/smoke-test.sh`, `scripts/smoke-test.ps1` (or dedicated `scripts/smoke-hashline.{sh,ps1}` invoked alongside existing smoke scripts)
- `.github/workflows/ci.yml` (workspace `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt --check`, and `hashline` smoke test across Linux, Windows, macOS)
- `.github/workflows/release.yml` (cross-platform release artifacts for `hashline` across the supported target matrix)
- `README.md` (add `crates/hashline-cli` & `plugins/hashline` to workspace table, quickstart, scripts, and documentation links)
- `crates/hashline-cli/README.md` (CLI reference, 11 MCP tools, anchor model, error/warning/hint codes, `HASHLINE_DIR`, multi-host `install`/`uninstall`/`print-config` recipes)
- `crates/hashline-cli/THIRD_PARTY_NOTICES.md` (MIT attribution for `pi-hashline-edit-pro` anchor table & RimuruW/YuGiMob, Apache-2.0/MIT attributions for embedded `tree-sitter` grammars and ripgrep/SQLite crates)
- `plugins/hashline/README.md` (Antigravity App, CLI `agy`, and IDE setup, hybrid vs. strict mode, Custom Agent, and opt-in hooks)

## Approach

- Inspect existing `scripts/build.{sh,ps1}` and `.github/workflows/{ci.yml,release.yml}` to follow the exact packaging layout (`dist/`) and target triples used for `fsm-cli` and `codemode-cli`.
- Verify that bundled `rusqlite` and `tree-sitter` C grammars compile cleanly across the CI matrix (Linux musl/gnu, Windows msvc, macOS x86_64/arm64), configuring any required C cross-compiler environment variables in CI workflows.
- Ensure every documented flag, subcommand, tool name, and config path in `README.md`, `crates/hashline-cli/README.md`, and `plugins/hashline/README.md` matches the finalized binary output (`hashline --help`).

## Dependencies and Coordination

- **Blocked by:** `T0005`, `T0006` (requires finalized CLI subcommands, flags, MCP tool surface, and plugin bundle files).
- **Blocks:** None.
- **Coordination risks:** Can run in parallel with `T0007`.

## Acceptance

- [ ] Host build script (`scripts/build.ps1` on Windows or `scripts/build.sh` on Unix) builds release `hashline` binary and generates packaged archive + `.sha256` under `dist/`.
- [ ] Smoke test script exercises standalone `read` → `replace` → `grep` → `outline` → `undo`, `mcp` handshake, and `print-config`, exiting 0.
- [ ] `.github/workflows/ci.yml` and `.github/workflows/release.yml` include `hashline-cli` validation and release matrix entries with valid YAML syntax.
- [ ] `README.md`, `crates/hashline-cli/README.md`, `plugins/hashline/README.md`, and `crates/hashline-cli/THIRD_PARTY_NOTICES.md` exist, accurately document all features and attributions, and contain no broken relative links.

## Out of Scope

- Core engine feature changes (`T0001`–`T0006`).
- Automated Rust integration test authoring (`T0007`).
