# In-Process Ripgrep-Core Anchored `grep` Engine

**Ticket ID:** T0003
**Source:** [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) (REQ-T08, REQ-T12, REQ-D02)
**Status:** Done

## Goal

Implement an in-process, zero-external-binary anchored `grep` engine using Rust's ripgrep core libraries (`grep-regex`, `grep-searcher`, `ignore`) that returns `.gitignore`-aware matches and context lines stamped with live session anchors (`lineNumber:│ anchor│content` / `lineNumber-│ anchor│content`) ready for immediate editing without a separate `read`.

## Affected Surfaces

- `crates/hashline-cli/Cargo.toml` (add `grep-regex`, `grep-searcher`, `ignore`, `globset` dependencies)
- `crates/hashline-cli/src/grep.rs` (search orchestration, glob filtering, timeout enforcement, line fragmenting, anchor allocation & served-row registration, structured `GrepResult`)
- `crates/hashline-cli/src/cli.rs`, `src/main.rs` (wire `hashline grep` CLI subcommand with `--json`)

## Approach

- Compile patterns with `grep-regex` (linear-time Rust regex engine; `literal: true` escapes pattern; `ignoreCase` sets case-insensitivity; backreferences/look-around or invalid glob fail cleanly with `[E_GREP_FAILED]`).
- Traverse directories with `ignore::WalkBuilder` respecting `.gitignore` (including parent directories), always skipping `.git`, searching hidden files, and silently skipping binary, image, and >100 MB / >1,353,139-line files; honor `--root` / `--restrict-root`.
- Enforce a 10-second wall-clock timeout (`[E_GREP_TIMEOUT]`) and output caps (`limit` matched lines default 100, max 2,000 rows, max 50 KB text) with explicit truncation notes and `details.truncation`.
- Format each file with `=== path ===`, hits as `lineNumber:│ anchor│content`, and context lines (`context: N`) as `lineNumber-│ anchor│content`. Fragment rows >500 bytes around the match (or head + `...` for context) while keeping the line's real anchor (hashed from first 500 bytes) and recording every returned row as served in `AnchorRegistry`.
- Surface unreadable paths as a `[grep: some paths could not be searched, so these results are partial: ...]` note rather than failing the whole search when other matches exist.

## Dependencies and Coordination

- **Blocked by:** `T0001` (requires `AnchorRegistry`, `fs_util` binary/size/root checks, and `error` / `structuredContent` types).
- **Blocks:** `T0005` (`hashline mcp` exposes `grep`), `T0007` (E2E grep-to-edit integration test).
- **Coordination risks:** Shares `Cargo.toml`, `src/lib.rs`, and `src/main.rs` with `T0002` and `T0004`; restrict changes to grep dependencies, `src/grep.rs`, and the `grep` CLI dispatch arm.

## Acceptance

- [ ] Unit tests verify `grep` works with zero external `rg` binary on `PATH`, respects `.gitignore`, skips `.git`/binary/oversized files, and formats hits (`lineNumber:│ anchor│content`) and context (`lineNumber-│ anchor│content`) with `=== path ===` headers.
- [ ] Unit tests verify `literal`, `ignoreCase`, `glob` (`*.rs`, `**/*.spec.ts`), `context`, and `limit` options, plus `[E_GREP_FAILED]` on invalid regex/look-around or invalid glob syntax.
- [ ] Unit tests verify long-line (>500 byte) match/context fragmenting preserves editable anchors, CRLF `^`/`$` matching works accurately, output caps (2,000 rows / 50 KB) report truncation metadata, and timeout enforcement returns `[E_GREP_TIMEOUT]`.
- [ ] Unit tests verify anchors returned by `grep` are recorded in `AnchorRegistry` as served and can be targeted directly by `replace` / `insert` without a prior `read`.
- [ ] `cargo test -p hashline-cli` passes with zero warnings.

## Out of Scope

- Tree-sitter `outline` (`T0004`) and MCP server wrapping (`T0005`).
