# Native Tree-Sitter Structural `outline` & `autoReadAll` Engine

**Ticket ID:** T0004
**Source:** [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) (REQ-T02, REQ-T12, REQ-AG03 core logic, REQ-D02)
**Status:** Done

## Goal

Implement the native compiled `tree-sitter` structural `outline` tool (for single files, directories, and globs) with graceful head-and-tail fallback, plus the `autoReadAll` discovery, filtering, ranking, and budget-bounded injection engine used by Antigravity's `SessionStart` hook.

## Affected Surfaces

- `crates/hashline-cli/Cargo.toml` (add `tree-sitter` and core language grammar crates: `tree-sitter-javascript`, `tree-sitter-typescript`, `tree-sitter-python`, `tree-sitter-go`, `tree-sitter-rust`, `tree-sitter-java`, `tree-sitter-php`, `tree-sitter-c`, `tree-sitter-cpp`)
- `crates/hashline-cli/src/outline.rs` (language detection, AST symbol extraction for top-level declarations and type/module members excluding function-body locals and leading decorators/annotations, Markdown heading extractor, `[limit N]` and `[N nested]` rendering, 400-row / 50 KB shared budget, 200 KB per-file / 400,000 source-line caps, >200-char clipping without serving, head-and-tail preview fallback with reason notes, `complete`/`truncated` metadata)
- `crates/hashline-cli/src/auto_read_all.rs` (git-tracked/untracked or walk file discovery, `autoReadAllRequireGit`, vendored/generated segment & filename/glob filters + `autoReadAllIgnore`, ranking—dirty/working-tree changes first, manifests/entry files, dominant source tree, 40% top-level directory fairness—and `outline`/`full` budget assembly up to 500 files, 200 KB/file, 2 MB cap in `full`)
- `crates/hashline-cli/src/cli.rs`, `src/main.rs` (wire `hashline outline` CLI subcommand with `--json`)

## Approach

- Map each language grammar to a concise AST walker emitting `OutlineSymbol { name, kind, start_line, end_line, children }` where `start_line` points to the actual declaration line (skipping leading decorators/attributes/doc comments) and recursion stops at function/method bodies.
- For unsupported languages or symbol-less files, reuse one shared head-and-tail preview renderer (appending the reason note and marking `complete: false` if lines were omitted); on syntax errors (`tree.root_node().has_error()`), append the partial-parse warning note.
- Allocate and serve declaration anchors through `AnchorRegistry` (skipping served-row registration for rows clipped at >200 chars so agents must `read` them before editing).
- Keep `auto_read_all::build_injection(engine, cwd, config)` independent of Antigravity JSON framing so `T0006`'s `hook session-start` simply wraps its returned text in `injectSteps`.

## Dependencies and Coordination

- **Blocked by:** `T0001` (requires `AnchorRegistry`, `config`, `fs_util`, and `error` types).
- **Blocks:** `T0005` (`hashline mcp` exposes `outline`), `T0006` (`hook session-start` delegates to `auto_read_all`), `T0007` (E2E outline-to-edit test).
- **Coordination risks:** Shares `Cargo.toml`, `src/lib.rs`, and `src/main.rs` with `T0002` and `T0003`; keep tree-sitter dependencies and `outline`/`auto_read_all` modules cleanly isolated. Note CI cross-compilation (Linux musl / Windows msvc / macOS) requires C compiler compatibility for tree-sitter crates (`cc` crate).

## Acceptance

- [ ] Unit tests verify `outline` extracts top-level and nested symbols with `[limit N]` spans and `[N nested]` depth hiding (depth 0–10, default 2) across Rust, TypeScript/TSX, JavaScript, Python, Go, Java, PHP, C/C++, and Markdown, excluding local declarations inside function bodies and leading decorators/attributes.
- [ ] Unit tests verify `outline` returns directly editable `anchor│content` rows (registered as served), clips >200-char lines without registering them as served, enforces shared 400-row / 50 KB budgets, 200 KB file cap, and 400,000-line cap on directories/globs, and falls back to head-and-tail previews with reason notes for unsupported/symbol-less/syntax-error files.
- [ ] Unit tests verify existing literal paths containing `[...]` (e.g., `app/[id].ts`) are treated as literal files rather than globs, unmatched globs return `[E_NOT_FOUND]`, and invalid globs return `[E_BAD_SHAPE]`.
- [ ] Unit tests verify `auto_read_all` filters symlinks, images/binaries, >200 KB files, vendored/generated patterns, and `autoReadAllIgnore`, respects `autoReadAllRequireGit`, applies ranking & 40% directory cap, and produces valid `outline` and `full` anchor attachments within budget.
- [ ] `cargo test -p hashline-cli` passes with zero warnings.

## Out of Scope

- Antigravity `SessionStart` hook JSON serialization (`T0006`) and MCP transport (`T0005`).
- Non-core optional grammars (Solidity, SCSS, Sass, Blade — deferred to Future Evolution, handled via head-and-tail fallback).
