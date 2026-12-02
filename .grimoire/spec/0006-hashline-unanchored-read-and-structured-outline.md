# Hashline Unanchored Read/Outline Mode & Structured Data Outlines

**Spec ID:** 0006
**Status:** Implemented
**Date:** 2026-12-02
**Sources:** User request (`/grimoire-refine` for codemode-friendly unanchored `read`/`outline` and `outline.rs` language expansion) and Round 1 settled decisions (A1–A4); amends and refines [0003-hashline-edit-agent-tool.md](./0003-hashline-edit-agent-tool.md); aligned with [CONTEXT.md](../CONTEXT.md), [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md), and [ADR-0003](../adr/0003-rust-native-hashline-engine-and-mcp-batch-write-parity.md); verified against `crates/hashline-cli/src/{config.rs,lib.rs,cli.rs,main.rs,read.rs,outline.rs,mcp.rs,auto_read_all.rs}` and `crates/codemode-cli/Cargo.toml`.

## Requirements

### 1. Optional Unanchored Mode (`anchors: false`) for `read` and `outline`
Refines [spec/0003](./0003-hashline-edit-agent-tool.md) `read`, `outline`, configuration, CLI, and MCP tool contracts.

- **REQ-U01 (Precedence Across Per-Call Parameter & Persistent Config):**
  - `hashline-cli` MUST support configuring whether `read` and `outline` emit anchors through **both** persistent configuration (`config.json` / `hashline config --set`) and per-call invocation arguments (MCP tool arguments and CLI flags).
  - Resolution precedence MUST be: **per-call parameter (`anchors`) > persistent config (`defaultAnchors`) > built-in default (`true`)**.
  - Legacy `config.json` files that omit `defaultAnchors` MUST deserialize cleanly as `true`, preserving backward compatibility for all existing anchored workflows.
  - Both `anchors: true` and `anchors: false` MUST be explicitly passable at call time so callers can override either config default (for example, `defaultAnchors: false` in `config.json` overridden by `anchors: true` on a single `read`/`outline` call before editing).
- **REQ-U02 (Unanchored `read` Behavior & Zero-Allocation Read-Only Guarantee):**
  - When effective `anchors` resolves to `false` on a text file `read`:
    - Output text lines MUST be emitted as raw file content without the 6-byte `anchor│` prefix (eliminating per-line prefix overhead and avoiding anchor prefix pollution in read-only or `codemode` `tools.bash` workflows).
    - Execution MUST skip session anchor allocation (`ensure_file_anchors`), `mark_served`, and SQLite anchor/snapshot writes — consuming zero session anchor quota and never triggering `[W_ANCHOR_RECLAIMED]`.
    - Pagination `nextOffset` and the truncation continuation notice MUST use the 1-based line number (e.g., `"2001"` / `Use offset=2001 to continue.`) so callers can continue paginating without anchors.
    - Existing long-line protection (`MAX_READ_BYTES` / 50 KiB marker), `MAX_READ_LINES` (2,000), invalid-UTF-8 notice, and out-of-range offset friendly notice (from [spec/0004](./0004-hashline-p0-usability-fidelity.md)) MUST continue to work without anchor prefixes.
    - Image file reads remain unchanged (image content block + metadata note).
    - If a caller supplies a 1-based integer `offset`, it resolves directly without touching the registry. If a caller supplies a 5-character served anchor as `offset` while `anchors: false`, it may still resolve read-only against existing session registry state (or return `[E_STALE_ANCHOR]` if unknown).
- **REQ-U03 (Unanchored `outline` Behavior with 1-Based Line Navigation):**
  - When effective `anchors` resolves to `false` on single-file, directory, or glob `outline`:
    - Each emitted outline row MUST be prefixed with its 1-based line number as `<line>: <content>` (e.g., `42: pub fn execute_read(...)`), rather than `anchor│<content>`, so readers can jump directly to `read(offset=42, anchors=false)` without anchor pollution.
    - Structural metadata (`=== <path> (<lang>) — <N> lines ===`, `  [limit N]`, `  [N nested]`, ellipsis `...` in head/tail fallback, and 200-char line clipping) MUST be preserved.
    - Execution MUST skip session anchor allocation (`ensure_file_anchors`), `mark_served`, and SQLite anchor writes — consuming zero session anchor quota and never triggering `[W_ANCHOR_RECLAIMED]`.
- **REQ-U04 (`autoReadAll` SessionStart Preservation & Crate Decoupling):**
  - The `SessionStart` `autoReadAll` hook (`auto_read_all.rs`) MUST always run in anchored mode regardless of `config.defaultAnchors`, because its sole purpose is pre-populating editable session anchors.
  - `crates/codemode-cli` MUST remain decoupled from `crates/hashline-cli` (no new crate dependency and no new QuickJS `tools.*` primitives in `codemode-cli`), honoring [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md).

### 2. Structured Data Language Support in `outline.rs` (JSON, YAML, TOML)
Refines [spec/0003](./0003-hashline-edit-agent-tool.md) `outline` language coverage.

- **REQ-O01 (Language Detection & Labels):**
  - `outline::detect_language` MUST recognize:
    - **JSON** (`.json`) with language label `"JSON"`
    - **YAML** (`.yaml`, `.yml`) with language label `"YAML"`
    - **TOML** (`.toml`) with language label `"TOML"`
  - Directory and glob `outline` calls MUST include matching JSON/YAML/TOML files (subject to existing ignore rules and `auto_read_all::is_excluded_path`, which already excludes lockfiles such as `package-lock.json` and `Cargo.lock`).
- **REQ-O02 (Depth-Aware Structural Extraction):**
  - JSON, YAML, and TOML outlines MUST produce hierarchical `OutlineSymbol` trees (`start_line`, inclusive `end_line`, `children`) honoring the `depth` parameter (`0..=10`, default `2`) identically to code languages:
    - **JSON:** Object keys (top-level and nested objects/arrays of objects); multi-line object/array values carry accurate inclusive `end_line` spans so `  [limit N]` reflects the entry's span.
    - **YAML:** Mapping keys (top-level and nested mappings, including multi-document `---` streams and sequence-of-mapping entries where keys begin nested structures), respecting indentation/nesting hierarchy and ignoring comments/blank lines.
    - **TOML:** Top-level keys, `[table]` / `[a.b]` standard tables, `[[array.of.tables]]` headers, and keys nested under each table (with table sections spanning through their final member line before the next sibling table header).
  - Emitted rows MUST work identically in both `anchors: true` (directly editable declaration anchors, subject to existing 200-char clipping rules) and `anchors: false` (`<line>: <content>`).
- **REQ-O03 (Graceful Fallback & Malformed Input Resilience):**
  - Empty files or valid files with no outlineable keys/tables (e.g., a bare JSON scalar or empty YAML/TOML comment file) MUST fall back to the existing head/tail preview with an informative `Note:` rather than failing.
  - Files with syntax errors MUST NOT abort directory/glob outlines; when partial symbols can be extracted they MUST be emitted with the existing syntax-error notice (`Note: parser reported syntax errors in ...`), or fall back cleanly to head/tail preview if unparseable.

## Solution

Extend `crates/hashline-cli` cleanly along existing engine boundaries without coupling `codemode-cli`:

1. **Configuration (`config.rs`, `lib.rs`):**
   - Add `#[serde(default = "default_true")] pub default_anchors: bool` (`defaultAnchors` in camelCase JSON) to `Config`.
   - Support `defaultAnchors=<bool>` in `apply_config_setting` (`hashline config --set defaultAnchors=false|true`).
2. **Engine Requests & Rendering (`read.rs`, `outline.rs`, `auto_read_all.rs`):**
   - Add `pub anchors: Option<bool>` to `ReadRequest` and `OutlineRequest`. Resolve effective mode as `req.anchors.unwrap_or(config.default_anchors)`.
   - In `execute_read`: branch on effective `anchors`. When `false`, skip `ensure_file_anchors` / `mark_served`, render raw lines without `format_anchor_row`, set `nextOffset` to `(idx + 1).to_string()`, and expose `"anchors": false` in `structured_content` (with empty `anchor: ""` or unanchored row entries consistent with `lines` schema).
   - In `outline_single_file` / `outline_many`: thread `with_anchors: bool` (`auto_read_all.rs` always passes `true`). When `false`, skip `ensure_file_anchors` / `mark_served`, render rows as `format!("{}: {line}", idx + 1)` (preserving 200-char clipping with `... [clipped]` without edit-anchor notice), and expose `"anchors": false` in `structured_content`.
3. **CLI & MCP Surfaces (`cli.rs`, `main.rs`, `mcp.rs`):**
   - **MCP `tools/list` & arg parsers:** Add optional `"anchors": { "type": "boolean", "description": "..." }` to `read` and `outline` tool schemas (`additionalProperties: false` remains enforced). Reject non-boolean non-null `anchors` values with `[E_BAD_SHAPE]`.
   - **CLI `hashline read` / `hashline outline`:** Expose explicit per-call override flags so both `true` and `false` can override `config.json` (e.g., `--anchors <true|false>` or mutually exclusive `--anchors` / `--no-anchors`).
4. **JSON / YAML / TOML Outliners (`outline.rs`):**
   - Extend `OutlineLang` with `Json`, `Yaml`, `Toml` variants and `detect_language` extension mappings.
   - Implement line-preserving hierarchical `OutlineSymbol` extractors for JSON, YAML, and TOML that feed directly into the existing `emit_symbols` / budget (`MAX_OUTLINE_ROWS`, `MAX_OUTLINE_BYTES`) / anchor-or-line-number rendering pipeline.

### Seams

| Seam | Connects | Expects | Provides |
| --- | --- | --- | --- |
| `Config.default_anchors` | `config.json` / `hashline config --set` → `read.rs`, `outline.rs` | Boolean `defaultAnchors` (defaults to `true` when omitted) | Persistent default for `read` and `outline`; ignored by `autoReadAll` |
| MCP `read` / `outline` schema | MCP client → `mcp.rs` → `ReadRequest` / `OutlineRequest` | Optional `anchors: boolean` (non-boolean rejected with `E_BAD_SHAPE`) | Per-call `Option<bool>` overriding `Config.default_anchors` |
| CLI `read` / `outline` args | Shell / `codemode` `tools.bash` → `cli.rs` / `main.rs` → Engine | Optional explicit true/false override flag (omitted = `None`) | Clean unanchored stdout (`read` raw lines, `outline` `<line>: <content>`) or anchored stdout |
| `outline_single_file` | `outline.rs` / `auto_read_all.rs` → language extractors & renderer | `(engine, path, depth, max_rows, max_bytes, with_anchors)` | `SingleFileOutline` with either live served anchors (`with_anchors=true`) or zero-allocation line-numbered rows (`with_anchors=false`) |
| `OutlineLang` extractor dispatch | `detect_language` → `parse_*` → `emit_symbols` | `TextFile` lines for `.json` / `.yaml` / `.yml` / `.toml` | `(Vec<OutlineSymbol>, has_syntax_errors)` with 0-based `start_line`/`end_line` and nested `children` |

## End-to-End Tests

### 1. Precedence Between Per-Call `anchors` and Persistent `defaultAnchors`
- **Given:** A workspace with a multi-line file and `hashline` initialized with default config (`defaultAnchors: true`).
- **When:**
  1. Caller invokes `read` / `outline` with no `anchors` param → output includes `anchor│` prefixes and allocates session anchors.
  2. Caller invokes `read` / `outline` with `anchors: false` → output omits `anchor│` prefixes (`read` emits raw lines; `outline` emits `<line>: <content>`) and allocates no anchors.
  3. Caller sets `hashline config --set defaultAnchors=false`, then invokes `read` / `outline` with no `anchors` param → output is unanchored.
  4. With `defaultAnchors=false` still set, caller invokes `read` / `outline` with `anchors: true` → output includes live `anchor│` prefixes that are immediately accepted by `replace`.
- **Then:** Per-call parameter overrides persistent config in both directions (`true` over `false`, `false` over `true`), and config overrides the built-in default `true`.

### 2. Unanchored Pagination & Zero Quota Side Effects
- **Given:** A file exceeding `limit` (e.g., 50 lines read with `limit: 10`) in a fresh session (or a session holding anchors for another file).
- **When:** Caller reads page 1 with `anchors: false, limit: 10`, then reads page 2 using the returned `nextOffset` and `anchors: false`.
- **Then:**
  - Page 1 output contains raw lines 1–10 with zero `anchor│` prefixes, `nextOffset` is `"11"`, and the notice instructs `Use offset=11 to continue.`.
  - Page 2 returns raw lines 11–20 cleanly.
  - The session anchor registry holds zero claims for the unanchored file (and existing claims for other files are untouched/unreclaimed).

### 3. Unanchored `outline` Jump-to-`read` on Structured Data (JSON / YAML / TOML)
- **Given:** A workspace containing `Cargo.toml` (with `[package]`, `[dependencies]`, `[[bin]]`), `package.json` (nested objects like `"scripts"`, `"dependencies"`), and `.github/workflows/ci.yml` (nested `jobs` / `steps`).
- **When:** Caller runs `outline` on each file (and on the directory) with `anchors: false` and varying `depth` (`0`, `1`, `2`), then invokes `read(offset=<line>, limit=<span_limit>, anchors=false)` using a line number from the outline output.
- **Then:**
  - Each file is detected with the correct label (`TOML`, `JSON`, `YAML`), emits `<line>: <content>` rows with accurate `[limit N]` spans and `[N nested]` summaries when truncated by `depth`.
  - Directory `outline` includes these files while continuing to skip lockfiles (`Cargo.lock`, `package-lock.json`).
  - Jumping to `read(offset=<line>, anchors=false)` lands on the exact target key/section line with clean unanchored text.

### 4. Anchored Editing on JSON / YAML / TOML Outlines & `autoReadAll` Preservation
- **Given:** A git workspace containing `Cargo.toml` and `package.json` with `defaultAnchors: false` and `autoReadAll: outline` configured.
- **When:**
  1. Caller runs `outline` on `Cargo.toml` with `anchors: true` and uses a returned declaration anchor in `replace` / `insert`.
  2. `SessionStart` hook (`build_auto_read_all_injection`) runs.
- **Then:**
  - Anchored `outline` returns live 5-char anchors accepted by `replace` / `insert`.
  - `autoReadAll` output remains anchored (with `anchor│` prefixes) despite `defaultAnchors: false`.

## Decisions

- **Choice:** Keep `crates/codemode-cli` decoupled; implement unanchored mode exclusively in `crates/hashline-cli` (`read`/`outline` CLI, MCP, and `config.json`).
  - **Reason/source:** Settled in Round 1 (A1). Preserves lean `codemode` binary size without pulling in `tree-sitter`/`rusqlite` and aligns with [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md).
- **Choice:** Prefix unanchored `outline` rows with `<1-based line>: ` (e.g., `42: fn foo()`).
  - **Reason/source:** Settled in Round 1 (A2). Eliminates anchor prefix pollution while preserving direct jump-to-read navigation via `read(offset=42, anchors=false)`.
- **Choice:** Add JSON, YAML, and TOML to `outline.rs` with full `depth`-aware nesting; defer CSS/SCSS and Solidity; exclude Blade.
  - **Reason/source:** Settled in Round 1 (A3). Maximizes cross-repo utility for manifests, configs, and CI files.
- **Explicit Assumptions (reversibly settled unless overridden):**
  - Config key is `defaultAnchors` (camelCase, default `true`), matching existing `config.rs` naming conventions (`outlineEnabled`, `grepTimeoutMs`).
  - `anchors: false` skips all registry allocation, `mark_served`, and SQLite writes to guarantee zero quota pressure.
  - `autoReadAll` (`SessionStart`) ignores `defaultAnchors: false` and always emits live anchors.

## Test Plan

- **Unit tests:**
  - `config.rs` / `lib.rs`: `defaultAnchors` default `true`, legacy JSON deserialization without the key, `hashline config --set defaultAnchors=false|true`, invalid boolean rejection.
  - `read.rs`: unanchored raw output, numeric `nextOffset`, zero registry allocation, out-of-range offset notice without anchors, long-line marker without anchor prefix, per-call override over config in both directions.
  - `outline.rs`: unanchored `<line>: <content>` formatting (single file, directory/glob, fallback head/tail preview, 200-char clipping, zero registry allocation); JSON/YAML/TOML detection, nesting/depth/span accuracy, multi-document YAML, TOML `[table]` / `[[array]]` / dotted keys, empty & malformed input resilience.
  - `auto_read_all.rs`: `autoReadAll` stays anchored when `defaultAnchors: false` and outlines `Cargo.toml` / `package.json` structurally instead of head/tail fallback.
- **Integration / E2E tests (`crates/hashline-cli/tests/{mcp_e2e.rs,cli_and_install_e2e.rs}`):**
  - MCP `tools/list` exposes `anchors` on `read` and `outline`; invalid non-boolean `anchors` returns `[E_BAD_SHAPE]`.
  - CLI `hashline read --no-anchors` / `--anchors` and `hashline outline --no-anchors` / `--anchors` roundtrip cleanly (both human stdout and `--json` mode).
  - Verification gate: `cargo test -p hashline-cli` and `cargo clippy -p hashline-cli --all-targets`.

## Out of Scope

- Modifying `crates/codemode-cli` (no new QuickJS `tools.*` primitives and no `hashline-cli` dependency).
- Adding CSS, SCSS, Solidity, or Blade support to `outline.rs` (deferred / excluded per A3).
- Adding `anchors: false` to `grep` or edit/write operations (only `read` and `outline` are in scope).
- Updating `.grimoire/CONTEXT.md` or creating a new ADR (no recording authorization requested; `CONTEXT.md` wording refinement remains optional/pending).

## Future Evolution

- If frontend styling or smart-contract repositories become a frequent workflow, CSS/SCSS and Solidity can be added as additional `OutlineLang` variants reusing the exact same `outline.rs` dispatch seam.
- If `codemode` scripts frequently shell out to `hashline outline --no-anchors`, a lightweight subprocess-backed `tools.outline` helper in `codemode-cli` can be reconsidered later without breaking the crate boundary.
