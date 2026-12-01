# Rust-Native Hashline Engine & MCP-Native `write`/`batch` Parity

**Status:** Completed
**Date:** 2026-12-01

## Context

`toolbox` is a Rust Cargo Workspace for standalone, zero-runtime-dependency, cross-platform CLI utilities ([ADR-0001](./0001-rust-embedded-quickjs-codemode-distribution.md)). We are adding a hash-anchored file reading, searching, outlining, and editing tool matching `npm:pi-hashline-edit-pro` (v7.2.1) for use both as a standalone CLI and as a mainstream Stdio MCP server.

Upstream `pi-hashline-edit-pro` v7.2.1 relies on:
- Node.js 22.19+ (`node:sqlite`) or Bun (`bun:sqlite`) for persistent snapshots and single-level undo.
- An external `rg` (ripgrep) executable for anchored `grep`.
- `web-tree-sitter` WASM grammars for structural `outline`.
- Pi host-internal hooks that do not exist in standard MCP: (1) inspecting an entire assistant message's tool-call queue in advance for implicit same-message batching, and (2) intercepting the host's built-in `write` tool to reject echoed anchors (`[E_WRITE_HASH_ECHO]`) and append auto-read anchor blocks.

Known alternatives considered:
- **Core editing subset without `outline` / tree-sitter:** Smaller binary and faster initial build, but drops v7.2.1 structural outline parity (`outline` and `autoReadAll: "outline"`).
- **Minimal 5–6 tool subset (omitting `replace_match`, `copy`, `move`, `outline`):** Lower implementation scope, but loses identifier-isolated substring editing and atomic cross-file copy/move parity.
- **TypeScript / Node runtime wrapper around upstream package:** Reuses upstream JS directly, but breaks `toolbox`'s single-binary, zero-external-runtime-dependency distribution across Linux, Windows, and macOS.

## Decision

1. **Zero-dependency Rust workspace crate (`crates/hashline-cli`):** Compile all core engines directly into a single native binary (`hashline` / `hashline.exe`):
   - Embed the curated MIT-licensed 1,353,139-entry 5-character lowercase tokenizer-friendly anchor table (compressed at build time/binary embed) with stride `836,286` allocation and canonicalized xxHash32 line checksums (first 500 bytes, CR stripped, trailing whitespace trimmed).
   - Bundle SQLite in-process (`rusqlite` with bundled SQLite, WAL mode, `secure_delete`, retention pruning) so no external database or Node/Bun runtime is required.
   - Embed Rust's ripgrep core libraries (`grep-regex`, `grep-searcher`, `ignore`) in-process so anchored `grep` has linear-time Rust regex safety and `.gitignore` compliance without requiring an external `rg` binary on `PATH`.
   - Embed native `tree-sitter` language grammars for structural `outline`, falling back gracefully to head-and-tail previews with reason notes for unsupported languages or symbol-less files.
2. **Full v7.2.1 9-tool parity plus MCP-native `write` and `batch`:**
   - Expose all 9 upstream operations: `read`, `outline`, `replace`, `replace_match`, `insert`, `copy`, `move`, `grep`, and `undo_last_change`.
   - Add MCP-native **`write`** enforcing `[E_WRITE_HASH_ECHO]` (refusing echoed served anchors/diff/grep rows), clearing per-file undo history on successful write, and returning configurable `autoReadWrite` (`full` / `summary` / `off`) anchor output.
   - Add explicit atomic **`batch`** executing a list of anchored operations (`replace`, `replace_match`, `insert`, `copy`, `move`) validated against pre-batch state, enforcing disjoint range checks (allowing `before`+`after` composition on the same anchor line), committing once atomically per file, and recording a single undo entry.

## Consequences

- Preserves `toolbox`'s zero-runtime-dependency single-binary guarantee across Linux, Windows, and macOS (no Node, Bun, Python, SQLite library, or `rg` binary required).
- Delivers deterministic atomic batching and hash-echo-safe `write` behavior over standard sequential MCP hosts without requiring host-internal extension APIs.
- Increases compiled binary size and Rust/C build surface in CI due to the embedded compressed anchor table, bundled SQLite, and compiled tree-sitter C grammars.
- Requires documenting MIT/Apache-2.0 attribution for the embedded anchor table (`pi-hashline-edit-pro`) and vendored tree-sitter grammars.
