# JSON, YAML & TOML Structural Outlines (`outline.rs`)

**Ticket ID:** T0002
**Source:** [0006-hashline-unanchored-read-and-structured-outline.md](../../spec/0006-hashline-unanchored-read-and-structured-outline.md) (`REQ-O01`, `REQ-O02`, `REQ-O03`)
**Status:** Done

## Goal

Extend `crates/hashline-cli/src/outline.rs` so `.json`, `.yaml`/`.yml`, and `.toml` files produce accurate, `depth`-aware structural outlines (top-level and nested keys/tables with inclusive line spans) across single-file, directory/glob, and `autoReadAll` outline invocations, with graceful fallback on empty or malformed files.

## Affected Surfaces

- `crates/hashline-cli/src/outline.rs` — add `OutlineLang::{Json, Yaml, Toml}`, labels (`"JSON"`, `"YAML"`, `"TOML"`), `detect_language` extension mappings, line-preserving hierarchical extractors returning `(Vec<OutlineSymbol>, bool)`, and unit tests.
- `crates/hashline-cli/Cargo.toml` — only if a lightweight parser crate is chosen (prefer reusing existing workspace dependencies such as `toml_edit` or lean line-preserving native parsers to keep the single binary small and build fast).
- `crates/hashline-cli/src/auto_read_all.rs` — verify/test that `Cargo.toml` and `package.json` receive structural outlines in `autoReadAll=outline` mode while lockfiles remain excluded.
- `crates/hashline-cli/tests/{mcp_e2e.rs,cli_and_install_e2e.rs}` — E2E coverage for structured outlines (including anchored editing of a TOML/JSON/YAML outline row).

## Approach

- Extend `OutlineLang` with `Json`, `Yaml`, and `Toml` variants and map extensions in `detect_language`:
  - `"json"` → `OutlineLang::Json` (`"JSON"`)
  - `"yaml" | "yml"` → `OutlineLang::Yaml` (`"YAML"`)
  - `"toml"` → `OutlineLang::Toml` (`"TOML"`)
- Build line-preserving hierarchical `OutlineSymbol { start_line, end_line, children }` extractors that plug into the existing `emit_symbols` / `depth` / budget (`MAX_OUTLINE_ROWS`, `MAX_OUTLINE_BYTES`) pipeline:
  - **JSON:** Track object/array nesting with exact 0-based line numbers; emit object property keys as `OutlineSymbol` nodes whose `end_line` spans the full value (including multi-line object/array values), with nested object keys (and object elements inside arrays where present) populated as `children`. Detect unclosed/malformed syntax and report `has_syntax_errors = true` without crashing.
  - **YAML:** Parse indentation-based mapping keys (supporting multi-document `---` separators, block mappings, sequence-of-mapping items like `- name: ...`, comments `#`, and block scalars `|` / `>` whose indented body lines are not mistaken for sibling keys). Compute accurate inclusive `end_line` for each mapping key block and attach nested keys as `children`.
  - **TOML:** Extract top-level keys, `[table]` / `[a.b]` headers, and `[[array.of.tables]]` headers with their member keys as `children` (with each table header's `end_line` spanning through the last non-blank/member line of that section before the next table header). Ignore comments and multi-line strings (`"""` / `'''`) so lines inside string literals are not misparsed as headers or keys.
- Preserve existing fallback behavior: empty files or documents with zero structural symbols (e.g., bare JSON primitive or comment-only YAML/TOML) trigger the standard head/tail preview with an informative `Note:`; syntax errors emit the existing syntax-error notice without aborting directory/glob outlines.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** `T0003` (combined E2E and documentation depend on JSON/YAML/TOML outline behavior).
- **Coordination risks:** Shared edits in `crates/hashline-cli/src/outline.rs` with `T0001`. `T0002` stays scoped to `OutlineLang`, `detect_language`, language extractors, and outline dispatch arms without altering `T0001`'s rendering or request/CLI/MCP signatures.

## Acceptance

- [ ] `detect_language` recognizes `.json` (`JSON`), `.yaml`/`.yml` (`YAML`), and `.toml` (`TOML`) case-insensitively.
- [ ] JSON outlines emit top-level and nested object keys honoring `depth` (`0`, `1`, `2`, ...), with accurate `[limit N]` multi-line spans and `[N nested]` summaries when nested children exceed `depth`.
- [ ] YAML outlines emit top-level and nested mapping keys honoring `depth`, handle multi-document `---` files and sequence-of-mapping entries (e.g., GitHub Actions `jobs` / `steps`), and ignore comments and block scalar bodies (`|` / `>`).
- [ ] TOML outlines emit top-level keys, `[table]` headers, `[[array.of.tables]]` headers, and nested keys under each table honoring `depth` with accurate section spans, while ignoring comments and multi-line string interiors.
- [ ] Directory/glob `outline` includes `.json`, `.yaml`/`.yml`, and `.toml` files while still skipping excluded lockfiles (`package-lock.json`, `Cargo.lock`, `yarn.lock`, etc.).
- [ ] Anchored `outline` on JSON/YAML/TOML emits live 5-character anchors that are directly accepted by `replace` / `insert`.
- [ ] Empty, scalar-only, and malformed JSON/YAML/TOML inputs fall back cleanly or emit a syntax-error notice without aborting single-file or directory outlines.
- [ ] `cargo test -p hashline-cli` and `cargo clippy -p hashline-cli --all-targets` pass cleanly.

## Out of Scope

- CSS, SCSS, Solidity, or Blade outline support (explicitly deferred/excluded by Spec 0006).
- `anchors: false` rendering or `defaultAnchors` config (owned by `T0001`).
- Modifying `crates/codemode-cli`.
