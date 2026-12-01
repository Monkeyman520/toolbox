# `codemode-cli` Workspace Crate Scaffold & Pi-Parity Local Host Primitives

**Ticket ID:** T0001
**Source:** [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md) (REQ-D01, REQ-D02 schema, REQ-T02..T05, REQ-N01, REQ-N03)
**Status:** Done

## Goal

Register `crates/codemode-cli` (binary `codemode`) inside the `toolbox` Cargo workspace, establish the CLI subcommand schema and dispatch stubs, and implement the 4 Pi-parity local host primitives (`read`, `write`, `edit`, `bash`) with optional workspace root containment so the sandbox and Antigravity plugin layers can build against one verified Rust contract.

## Affected Surfaces

- `Cargo.toml` (add `crates/codemode-cli` to `[workspace].members` and any shared workspace deps)
- `crates/codemode-cli/Cargo.toml`
- `crates/codemode-cli/src/cli.rs` (clap CLI definition for `exec`, `mcp`, `hook`, `install`, `uninstall`)
- `crates/codemode-cli/src/host_tools.rs` (`read`, `write`, `edit`, path resolution, `--restrict-root` guardrail, atomic write, image MIME detection)
- `crates/codemode-cli/src/shell.rs` (cross-platform `bash` command execution, timeout enforcement, process-tree termination, output truncation metadata)
- `crates/codemode-cli/src/lib.rs` (error types, shared config/context structs, module exports, dispatch stubs)
- `crates/codemode-cli/src/main.rs` (binary entrypoint and exit codes)

## Approach

- Follow `toolbox` workspace conventions (`edition = "2024"`, `clap`, `serde`, `serde_json`, `thiserror`, `anyhow`, `tempfile`).
- Define `HostContext` holding `cwd: PathBuf`, optional `root: Option<PathBuf>` (`--root` / `--restrict-root`), and default command timeout/output limits.
- Implement path resolution that resolves relative paths against `cwd` and, when `root` is enabled, canonicalizes existing ancestors to reject `..` / symlink escapes outside `root`.
- Implement the 4 Pi-parity primitives:
  - `read({ path, offset?, limit? })`: detect image magic bytes/extensions (PNG, JPEG, WebP, GIF) returning typed image bytes + MIME type; otherwise read UTF-8 text with optional 1-based line `offset` and `limit`.
  - `write({ path, content })`: create missing parent directories and write atomically via same-directory `tempfile::NamedTempFile::persist`.
  - `edit({ path, oldText, newText })`: count exact occurrences of `oldText`; reject with clear error on `0` matches or `> 1` matches without touching the file; otherwise persist atomically.
  - `bash({ command, cwd?, timeout_ms? })`: run via `sh -c` on Unix and PowerShell/`cmd` (configurable) on Windows; return `{ output, exit_code, truncated, wall_time_seconds }`; enforce timeout with process-group/job cleanup so timed-out commands leave no orphan children.
- Keep `main.rs` and `lib.rs` dispatch stubs cleanly separated by subcommand (`exec`, `mcp`, `hook`, `install`, `uninstall`) so Wave 2 tickets (`T0002`, `T0004`) do not collide.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** `T0002` (sandbox binds to `host_tools` and `exec` CLI), `T0004` (`hook`/`install`/`uninstall` wire into CLI crate).
- **Coordination risks:** First wave; keep `HostContext` and `host_tools` public signatures clean and `Send + Sync` (async-friendly) for Tokio + QuickJS integration in `T0002`.

## Acceptance

- [ ] `cargo build -p codemode-cli` compiles cleanly on the host platform and produces `codemode` (`codemode.exe` on Windows) without breaking `cargo test -p fsm-cli`.
- [ ] `codemode --help` lists `exec`, `mcp`, `hook`, `install`, and `uninstall` subcommands.
- [ ] Unit tests in `host_tools.rs` verify: UTF-8 `read` with `offset`/`limit`, image detection (PNG/JPEG/WebP/GIF), `write` parent-directory creation + atomic overwrite, `edit` exact unique replacement, `edit` rejection on 0 matches and duplicate matches (leaving file unchanged), and `--restrict-root` traversal rejection.
- [ ] Unit tests in `shell.rs` verify `bash` returns accurate `{ output, exit_code, truncated, wall_time_seconds }`, respects `cwd`, and terminates a sleeping command promptly when `timeout_ms` expires.
- [ ] `cargo test -p codemode-cli --lib` and `cargo clippy --workspace --all-targets -- -D warnings` pass with zero warnings.

## Out of Scope

- QuickJS sandbox and TypeScript stripping (`T0002`).
- MCP Stdio server (`T0003`).
- Antigravity plugin files, `PreToolUse` hook logic, and installer logic (`T0004`).
