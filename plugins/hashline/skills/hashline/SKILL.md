---
name: hashline
description: Hash-anchored file reading, searching, outlining, surgical editing, atomic batching, and persistent single-level undo (`pi-hashline-edit-pro` v7.2.1 parity).
---

# Hashline Edit Pro Skill

Use the `hashline` MCP tools (`read`, `outline`, `grep`, `replace`, `replace_match`, `insert`, `copy`, `move`, `write`, `batch`, `undo_last_change`) for deterministic, drift-safe file editing without fragile exact-string matching or shifting line numbers.

## Workflow

1. **Discover & Read**
   - Use `outline` on a file, directory, or glob (code languages + Markdown, JSON, YAML, TOML) to get declaration anchors and `[limit N]` spans. Pass `anchors: false` for `<line>: <content>` read-only navigation without allocating anchors.
   - Use `grep` to find matching lines (`lineNumber:│ anchor│content`) with optional `context` — hits and context rows are immediately editable.
   - Use `read` (`offset` accepts a 1-based line number or a served anchor) to view lines as `anchor│content`. Pass `anchors: false` (or configure `defaultAnchors=false`; per-call `anchors` always wins) for clean unanchored text without consuming anchor quota.
2. **Edit by Anchor**
   - `replace({ remove_from, remove_to, text })`: replace an inclusive anchor range (`text: ""` deletes the range while keeping edge blank lines).
   - `replace_match({ replace_from, replace_to, match, replacement, allowEmbeddedMatch? })`: replace every occurrence of a single-line substring within the anchor range with identifier-isolation protection.
   - `insert({ anchor, direction: "before" | "after", text })`: insert lines relative to `anchor` without modifying the anchor line.
   - `copy` / `move`: duplicate or relocate anchor ranges within a file or across files.
   - `batch({ operations: [...] })`: validate and commit multiple disjoint operations atomically with one combined diff and one undo entry per file.
   - `write({ path, content })`: create or overwrite a file with `[E_WRITE_HASH_ECHO]` protection and automatic post-write anchor output.
3. **Undo & Error Recovery**
   - `[E_RANGE_STALE]`: target lines changed on disk or were never shown — retry immediately with the fresh anchors returned in the error.
   - `[E_STALE_ANCHOR]`: anchor was never served, edited, or reclaimed — call `read` for fresh anchors.
   - `[E_MATCH_NOT_ISOLATED]`: `match` sat inside a larger identifier — include the full identifier, narrow the range, or pass `allowEmbeddedMatch: true` if deliberate.
   - `[E_WRITE_HASH_ECHO]`: strip copied `anchor│` prefixes before calling `write`.
   - `undo_last_change({ path })`: revert the most recent anchored edit on `path` (persists across restarts).
