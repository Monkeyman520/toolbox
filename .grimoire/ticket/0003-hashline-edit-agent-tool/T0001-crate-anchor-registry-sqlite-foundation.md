# `hashline-cli` Workspace Crate, Anchor Table, Session Registry & Embedded SQLite Store

**Ticket ID:** T0001
**Source:** [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) (REQ-D01, REQ-D02 schema/admin, REQ-A01..A06, REQ-N01, REQ-N02)
**Status:** Done

## Goal

Register `crates/hashline-cli` (binary `hashline`) in the `toolbox` Cargo workspace and build the foundational anchor-allocation, checksum, SQLite persistence, configuration, safe filesystem, and CLI dispatch layers so all 11 hashline tools and host adapters share one verified, zero-runtime-dependency Rust core.

## Affected Surfaces

- `Cargo.toml` (add `crates/hashline-cli` to `[workspace].members`)
- `crates/hashline-cli/Cargo.toml`
- `crates/hashline-cli/assets/` (compressed 1,353,139-entry 5-char lowercase anchor table sourced from MIT-licensed `pi-hashline-edit-pro` v7.2.1)
- `crates/hashline-cli/src/anchor_table.rs` (lazy decompression, `ANCHOR_COUNT = 1_353_139`, `HASH_LEN = 5`, `HASH_PROBE_STRIDE = 836_286`, `anchor_at(idx)`, validation regex/checks)
- `crates/hashline-cli/src/hasher.rs` (line canonicalization—strip `\r`, trim trailing whitespace, first 500 bytes—and `xxh32` checksums)
- `crates/hashline-cli/src/store.rs` (bundled `rusqlite` SQLite store `hash-store.sqlite`: WAL, `secure_delete`, `busy_timeout`, per-file anchor snapshots, single-level undo table, corruption auto-quarantine, retention pruning, POSIX `0700`/`0600` permissions)
- `crates/hashline-cli/src/registry.rs` (session-scoped exclusive anchor allocation, per-session seed, fresh-first probing, positional survival across edit spans, served-row ledger, LRU eviction with `[W_ANCHOR_RECLAIMED]`, `sessions/<key>.registry.jsonl` sidecar logs & GC)
- `crates/hashline-cli/src/config.rs` (`HASHLINE_DIR` validation with `[E_CONFIG]` on relative paths, XDG/home resolution, `config.json` read/write & corrupt-reset handling)
- `crates/hashline-cli/src/fs_util.rs` (path resolution with optional `--root` / `--restrict-root` guardrail, line-ending `\n`/`\r\n`/`\r` & BOM detection/preservation, binary/UTF-16/UTF-32/image format detection, path-identity check `[E_PATH_CHANGED]`, atomic temp-file write with best-effort POSIX mode preservation, 1,353,139-line / 100 MB caps)
- `crates/hashline-cli/src/error.rs` (all `E_*`, `W_*`, `H_*` codes, `ToolResult` / `structuredContent` envelope, canonical `TOOL_NAMES` constants)
- `crates/hashline-cli/src/cli.rs`, `src/lib.rs`, `src/main.rs` (clap CLI schema for all subcommands, working `config` and `clear-anchors` commands, dispatch stubs for Wave 2/3)

## Approach

- Compress the MIT-licensed 1,353,139 × 5-byte anchor table (~6.77 MB raw) into `crates/hashline-cli/assets/` (e.g., zstd/deflate via `flate2` or similar lightweight crate) and embed via `include_bytes!`, verifying exact entry count (`1,353,139`) and lowercase 5-char invariant in tests.
- Use `rusqlite` with `features = ["bundled"]` and `xxhash-rust` (`xxh32`) so zero system SQLite or external runtime libraries are needed on Linux, Windows, or macOS.
- Keep `AnchorRegistry` and `HashStore` behind clean `HashlineEngine` APIs (`Send + Sync` / mutex-guarded) supporting both long-lived MCP sessions and `--session <key>` CLI invocations.
- Expose working `hashline config` and `hashline clear-anchors` subcommands immediately while keeping clean module/dispatch stubs for `read`/`edit`/`grep`/`outline`/`mcp`/`hook`/`install` so Wave 2 tickets (`T0002`, `T0003`, `T0004`) can proceed in parallel without merge conflicts.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** `T0002`, `T0003`, `T0004` (all tool engines build on `HashlineEngine`, `AnchorRegistry`, `HashStore`, `fs_util`, and `error`), `T0006` (hooks and installer wire into CLI/config).
- **Coordination risks:** First wave; freeze canonical `TOOL_NAMES`, `HashlineError` codes, and `StructuredEnvelope` types here so `T0002`–`T0006` align cleanly.

## Acceptance

- [ ] `cargo build -p hashline-cli` compiles cleanly on the host platform and produces `hashline` (`hashline.exe` on Windows) without breaking `fsm-cli` or `codemode-cli` tests.
- [ ] `hashline --help` lists `read`, `outline`, `replace`, `replace-match`, `insert`, `copy`, `move`, `grep`, `write`, `batch`, `undo`, `config`, `clear-anchors`, `mcp`, `hook`, `install`, `uninstall`, and `print-config`.
- [ ] Unit tests verify: decoded anchor table has exact count `1,353,139` unique 5-char lowercase entries; stride `836,286` allocation never assigns duplicate anchors to identical lines; cross-session anchors fail with `[E_STALE_ANCHOR]`; positional survival preserves untouched anchors across edits; LRU eviction frees least-recently-used files with `[W_ANCHOR_RECLAIMED]`.
- [ ] Unit tests verify: `HASHLINE_DIR` relative path returns `[E_CONFIG]`; SQLite WAL + `secure_delete` persists snapshots and undo across store reopen; corrupt SQLite file is quarantined to `hash-store.sqlite.corrupt-*` and rebuilt; expired undo records prune per `undoRetentionDays`.
- [ ] Unit tests verify: `fs_util` rejects NUL binary, UTF-16/UTF-32 BOM, directories, >100 MB / >1,353,139-line files, path escapes under `--restrict-root`, and swapped target paths (`[E_PATH_CHANGED]`), while preserving BOM and `\r\n`/`\n`/`\r` endings.
- [ ] `cargo test -p hashline-cli --lib` and `cargo clippy --workspace --all-targets -- -D warnings` pass with zero warnings.

## Out of Scope

- Tool operation implementations (`T0002`, `T0003`, `T0004`).
- MCP JSON-RPC server (`T0005`).
- Antigravity plugin bundle, hooks, and multi-host installer (`T0006`).
