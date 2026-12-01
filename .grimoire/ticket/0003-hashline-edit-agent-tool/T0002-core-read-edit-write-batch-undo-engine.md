# Core Anchored `read`, `replace`, `replace_match`, `insert`, `copy`, `move`, `write`, `batch` & Persistent `undo`

**Ticket ID:** T0002
**Source:** [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) (REQ-T01, REQ-T03..T07, REQ-T09..T12, REQ-D02)
**Status:** Done

## Goal

Implement the complete hash-anchored file reading, surgical editing, cross-file copy/move, hash-echo-safe `write`, explicit atomic `batch`, and persistent single-level `undo_last_change` engine—matching `pi-hashline-edit-pro` v7.2.1 semantics, diff/patch formatting, input auto-fix warnings, and fidelity hints—and wire them to standalone CLI subcommands.

## Affected Surfaces

- `crates/hashline-cli/src/read.rs` (`read` with line/anchor `offset`, `limit`, 2,000-line/50 KB cap, continuation hint, >50 KB single-line anchor-preserving marker, JPEG/PNG/GIF/WebP/BMP image payloads, empty-file anchor, UTF-8 warning)
- `crates/hashline-cli/src/fidelity.rs` (input sanitizers for `[W_BAD_REF]`, `[W_ANCHOR_CASE]`, `[W_INVALID_PATCH]`, `[W_BARE_HASH_PREFIX]`, `[W_BAD_SHAPE]` vs `strictInput`, plus non-blocking `[H_RANGE_REVERSED]`, `[H_LITERAL_ESCAPE]`, `[H_UNICODE_LOST]`, `[H_UNICODE_SWAPPED]`, `[H_TRAILING_WHITESPACE]`, `[H_INDENT_MISMATCH]`, `[H_SEPARATOR_MOVED]`, `[H_SEPARATOR_LOST]` hints)
- `crates/hashline-cli/src/diff.rs` (post-edit anchor diff with configurable `diffContextLines` 0–10, blank-context expansion, 50 KB / 2,000-line cap, standard unified `patch` with 1 MB guard and `patchTruncated`)
- `crates/hashline-cli/src/edit.rs` (`replace` & `insert`, anchor-ownership target resolution, `requirePath` check, NUL rejection `[E_BAD_SHAPE]`, pure-deletion edge blank preservation, strict served-row verification returning `[E_RANGE_STALE]` with up to 100 fresh rows)
- `crates/hashline-cli/src/replace_match.rs` (`replace_match` single-line `match`, multi-line `replacement`, Unicode/CJK identifier-isolation guard `[E_MATCH_NOT_ISOLATED]`, `allowEmbeddedMatch`, `[E_SUBSTRING_NOT_FOUND]` first-mismatch column hint)
- `crates/hashline-cli/src/copy_move.rs` (same-file & cross-file `copy` and `move`, empty destination seeding, destination EOF newline preservation, no-op detection, dual undo for cross-file `move`)
- `crates/hashline-cli/src/write.rs` (MCP-native `write` enforcing `[E_WRITE_HASH_ECHO]`, clearing file undo history on success, and appending `autoReadWrite` `full`/`summary`/`off`)
- `crates/hashline-cli/src/batch.rs` (explicit atomic `batch`: pre-batch validation across all ops, disjoint-range enforcement `[E_BATCH_OVERLAP]` permitting one `before` + one `after` on same anchor line, atomic per-file commit, combined diff, single undo per file, `[E_OP_ABORTED]` on drift/commit error)
- `crates/hashline-cli/src/undo.rs` (`undo_last_change`: persistent single-level revert restoring exact bytes/BOM/EOL/anchors, `[E_UNDO_STALE]` guard, deleted-file restoration, `[E_UNDO_NONE]`/`[E_NOT_FOUND]`)
- `crates/hashline-cli/src/cli.rs`, `src/main.rs` (CLI wiring for `read`, `replace`, `replace-match`, `insert`, `copy`, `move`, `write`, `batch`, `undo` with `--json`)

## Approach

- Implement a shared `commit_edit` transaction helper that: (1) resolves anchor ownership and verifies optional/required `path`, (2) validates served rows against current disk content (pure deletions verifying boundary anchors only), (3) persists pre/post undo snapshot into SQLite before writing disk (restoring prior undo record if the atomic write fails), (4) updates positional anchor survival and served-row ledger, and (5) renders the capped post-edit diff and unified patch.
- Implement `replace_match` identifier isolation following Unicode identifier character semantics while treating Han, Hiragana, Katakana, and Hangul as prose characters so unspaced CJK text stays editable.
- Implement `batch` by grouping operations by destination file, validating all operations against pre-batch snapshots, checking range overlap with `before`+`after` composition on identical anchors, and applying in sorted reverse-offset order so line indices never shift mid-batch.

## Dependencies and Coordination

- **Blocked by:** `T0001` (requires `AnchorRegistry`, `HashStore`, `fs_util`, `config`, and `error` envelopes).
- **Blocks:** `T0005` (`mcp` server dispatches to these 9 tools), `T0007` (E2E integration suite).
- **Coordination risks:** Shares `src/lib.rs` / `src/main.rs` dispatch table with `T0003` and `T0004`; edit only this ticket's subcommand branches and module declarations.

## Acceptance

- [ ] Unit tests verify `read` pagination by line number and served anchor, 2,000-line/50 KB cap with continuation hint, >50 KB single-line anchor-preserving marker, image attachment detection (PNG/JPEG/GIF/WebP/BMP), empty-file anchor, and binary/UTF-16 rejection.
- [ ] Unit tests verify `replace` and `insert` positional anchor survival, BOM/CRLF/CR preservation, `[E_STALE_ANCHOR]` and `[E_RANGE_STALE]` (returning fresh anchors up to 100 lines without disk mutation), pure-deletion blank-line preservation, auto-fix warnings (`W_*`) vs `strictInput: true`, and fidelity hints (`H_*`).
- [ ] Unit tests verify `replace_match` replaces all non-overlapping matches, blocks embedded ASCII/Unicode identifiers with `[E_MATCH_NOT_ISOLATED]` (unless `allowEmbeddedMatch: true`), allows unspaced CJK prose matches, and returns `[E_SUBSTRING_NOT_FOUND]` with current rows and first mismatch column.
- [ ] Unit tests verify same-file and cross-file `copy` and `move` (including empty destination seeding, in-range rejection, no-op handling, and independent undo entries on cross-file `move`).
- [ ] Unit tests verify `write` rejects copied `anchor│`/`+anchor│`/`line:│ anchor│` rows with `[E_WRITE_HASH_ECHO]` leaving disk byte-identical, clears undo on clean write, and honors `autoReadWrite` (`full`/`summary`/`off`).
- [ ] Unit tests verify `batch` atomically commits disjoint edits + `before`/`after` pairs with one combined diff and one undo entry, and aborts completely unwritten on `[E_BATCH_OVERLAP]` or file drift.
- [ ] Unit tests verify `undo_last_change` survives store reload, restores deleted files, and refuses externally modified files with `[E_UNDO_STALE]` without discarding the undo record.
- [ ] `cargo test -p hashline-cli` passes with zero warnings.

## Out of Scope

- In-process `grep` (`T0003`) and tree-sitter `outline` / `autoReadAll` (`T0004`).
- MCP JSON-RPC framing (`T0005`) and Antigravity plugin/installer (`T0006`).
