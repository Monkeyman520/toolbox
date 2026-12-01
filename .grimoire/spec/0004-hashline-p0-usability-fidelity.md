# Hashline P0 Usability, Alias Recovery & Fidelity Precision

**Spec ID:** 0004
**Status:** Implemented
**Date:** 2026-12-01
**Sources:** User request (`/grimoire-refine` P0 batch) and Round 1 settled decisions (A1–A3); amends and refines [0003-hashline-edit-agent-tool.md](./0003-hashline-edit-agent-tool.md); aligned with [ADR-0003](../adr/0003-rust-native-hashline-engine-and-mcp-batch-write-parity.md); verified against `crates/hashline-cli/src/{batch.rs,mcp.rs,fidelity.rs,read.rs,edit.rs,replace_match.rs,main.rs}` and `crates/hashline-cli/Cargo.toml`.

## Requirements

### 1. Same-Anchor, Same-Direction `batch` Insert Coalescing (`batch.rs`)
Amends [spec/0003](./0003-hashline-edit-agent-tool.md) **REQ-T11** (which previously allowed at most one `before` and one `after` insertion on the same anchor line).

- **REQ-P01 (Coalesced `InsertEdge` Execution):**
  - When a `batch` request contains two or more `InsertEdge` operations (`insert`, `copy`, or `move`) targeting the same destination file, the same `anchor_idx`, and the same direction (`is_before`), the engine MUST coalesce them by concatenating their payloads (`lines` and explicit `eols`) in `operations` array order rather than failing with `[E_BATCH_OVERLAP]`.
  - Coalescing MUST preserve every constituent operation's warnings and hints, commit atomically as a single per-file edit with one combined post-edit diff (carrying fresh anchors), and record one single-level undo entry per modified destination file.
  - When coalesced insertions target an empty file's synthetic empty row (`anchor_idx == 0`), the merged insertion MUST replace the synthetic row `(0, 1)` exactly once without producing overlapping edit spans.
  - Existing overlap guards MUST remain enforced without disk mutation (`[E_BATCH_OVERLAP]`):
    - Overlapping `ReplaceRange` spans within a file.
    - Any `InsertEdge` whose `anchor_idx` falls inside a `ReplaceRange` in the same file.
    - Any cross-file `move` whose source file also receives destination edits in the same batch.

### 2. Parameter Alias Auto-Normalization, `[W_BAD_SHAPE]`, and Misdirected-Call Guidance (`mcp.rs`, `fidelity.rs`, `batch.rs`)
Refines [spec/0003](./0003-hashline-edit-agent-tool.md) **REQ-T03**, **REQ-T04**, and **REQ-T11**.

- **REQ-P02 (Uniform Alias Recovery Across Top-Level Tools and `batch`):**
  - Normalization applies uniformly to top-level MCP `replace` and `replace_match` calls AND to `op: "replace"` / `op: "replace_match"` entries inside `batch.operations` (for both MCP `batch` and CLI `hashline batch` JSON input).
  - When `strictInput = false`:
    - In `replace`: if canonical `remove_from` and/or `remove_to` is absent and `replace_from` and/or `replace_to` is supplied, normalize the alias field(s) to `remove_from`/`remove_to`, execute normally, and emit a `[W_BAD_SHAPE]` warning naming the substituted field(s).
    - In `replace_match`: if canonical `replace_from` and/or `replace_to` is absent and `remove_from` and/or `remove_to` is supplied, normalize the alias field(s) to `replace_from`/`replace_to`, execute normally, and emit a `[W_BAD_SHAPE]` warning naming the substituted field(s).
  - Emitted `[W_BAD_SHAPE]` warnings MUST appear in both model-visible text output and `structuredContent.warnings` (and be counted in `structuredContent.metrics.warnings`), consistent with existing `[W_*]` warnings.
- **REQ-P03 (Strict Mode, Field Conflicts, and Misdirected-Call Errors):**
  - When `strictInput = true`, any aliased parameter name (`replace_from`/`replace_to` on `replace`, or `remove_from`/`remove_to` on `replace_match`) MUST be rejected with `[E_BAD_SHAPE]` without modifying disk.
  - When BOTH a canonical field and its alias are provided in the same call or batch operation (e.g., `remove_from` and `replace_from` together), reject with `[E_BAD_SHAPE]` regardless of `strictInput`.
  - When `replace` (top-level or inside `batch.operations`) receives any of `match`, `replacement`, `old_string`, or `new_string`—whether `text` is absent or present alongside them—reject immediately with `[E_BAD_SHAPE]` and an actionable message explicitly guiding the caller to invoke `replace_match` (`replace_from`, `replace_to`, `match`, `replacement`) for substring replacement or `replace` (`remove_from`, `remove_to`, `text`) for full-line replacement.
  - Canonical `tools/list` JSON schemas in `mcp.rs` MUST remain canonical (do not advertise aliases as primary schema properties).

### 3. Edit-Fidelity Detection Precision & False-Positive Suppression (`fidelity.rs`)
Refines [spec/0003](./0003-hashline-edit-agent-tool.md) **REQ-T03** and **REQ-T05** (`[H_*]` hints).

- **REQ-P04 (Regex Caching):**
  - Every regular expression used inside `collect_edit_hints` (including literal-escape detection) MUST be compiled once via `OnceLock<Regex>`, eliminating per-call `Regex::new(...)` overhead.
- **REQ-P05 (Diff- and Similarity-Aligned Line Pairing):**
  - Replace naive index-based `old_lines.iter().zip(new_lines.iter())` with diff-based alignment (using the workspace's existing `similar` crate) that excludes unchanged lines and pairs modified old/new lines within each changed hunk by similarity threshold.
  - Adding, removing, or reordering lines inside a replaced block MUST NOT misalign unrelated rows or trigger spurious `[H_UNICODE_LOST]`, `[H_UNICODE_SWAPPED]`, or `[H_TRAILING_WHITESPACE]` hints.
- **REQ-P06 (Expanded Unicode & Invisible-Character Classification with Intentional-Fix Filtering):**
  - Expand special-character detection beyond the existing 13 characters to cover:
    - Fullwidth space (`U+3000`) and typographic/thin spaces (`U+2000..=U+200A`, `U+202F`, `U+205F`, `U+00A0`, `U+1680`).
    - Math minus (`U+2212`) and non-ASCII hyphens/dashes (`U+2010..=U+2015`, `U+00AD`).
    - Typographic quotes and confusable punctuation (`U+2018`, `U+2019`, `U+201C`, `U+201D`, `U+2026`, `U+3002`, etc.).
    - Invisible, zero-width, and bidi format control characters (`U+200B..=U+200F`, `U+202A..=U+202E`, `U+2060..=U+206F`, `U+FEFF`, `U+034F`, `U+061C`).
  - **Intentional-fix filtering (Unicode):** When removing or normalizing the affected special/invisible character(s) makes the paired `old` and `new` lines equal (i.e., fixing/removing that character is the sole change on the line), classify the edit as an intentional fix and suppress `[H_UNICODE_LOST]` / `[H_UNICODE_SWAPPED]`. Emit hints only when the special character is lost or swapped collaterally alongside other changes on the paired line.
  - **Intentional-fix filtering (Trailing whitespace):** Suppress `[H_TRAILING_WHITESPACE]` when trailing whitespace is removed (`new_tw == 0`). Emit `[H_TRAILING_WHITESPACE]` only when non-zero trailing whitespace is introduced or altered (`new_tw > 0 && new_tw != old_tw`) on a paired line.
- **REQ-P07 (`[H_LITERAL_ESCAPE]` Noise Suppression):**
  - Suppress `[H_LITERAL_ESCAPE]` when a detected escape sequence (`\n`, `\t`, `\r`, `\"`, `\uXXXX`) either:
    1. Already appears in the paired `old` line (for `replace`) or `reference_line` (for `insert`), OR
    2. Occurs inside a normal source-code string literal (`"..."` or `'...'`).
  - Continue emitting `[H_LITERAL_ESCAPE]` for newly introduced literal escapes likely caused by double-escaped tool arguments (e.g., unquoted `\n`, `\t`, `\r`, `\"`, or `\uXXXX` absent from the paired/reference line).

### 4. Friendly Out-of-Range `read` Offset Notice (`read.rs`)
Refines [spec/0003](./0003-hashline-edit-agent-tool.md) **REQ-T01**.

- **REQ-P08 (Non-Error EOF Pagination Notice):**
  - When `read` receives a valid 1-based numeric `offset` strictly greater than `total_lines` (`start_idx >= total_lines`), return a normal success `ToolOutput` (`isError: false`, `structuredContent.ok: true`) instead of returning `[E_BAD_SHAPE]`.
  - The model-visible text output MUST state the requested offset, file path, total line count (`total_lines`), and actionable suggestions for `offset=1` and `offset=<total_lines>` (or only `offset=1` when `total_lines == 1`).
  - `structuredContent` MUST preserve the `kind: "read"` contract with `lines: []`, `text: ""`, `totalLines`, `startLine`, `nextOffset: null`, `truncated: false`, `snapshotId`, and `notices` containing the friendly message (alongside any applicable UTF-8 or anchor-reclamation notices).
  - Invalid offsets (`offset = 0`, unparseable strings that are neither positive integers nor 5-char anchors, and stale or foreign-file anchors) MUST continue returning errors (`[E_BAD_SHAPE]`, `[E_BAD_REF]`, `[E_STALE_ANCHOR]`).

## Solution

All four improvements remain localized inside `crates/hashline-cli/src/` with zero new Cargo dependencies:

1. **`batch.rs` InsertEdge Coalescing:**
   - Remove the single-slot `edge_slots` rejection for identical `(anchor_idx, is_before)` keys while preserving `ReplaceRange` overlap checks, `InsertEdge`-inside-`ReplaceRange` checks, and cross-file move source conflict checks.
   - In Step 3 segment assembly, group `InsertEdge` operations targeting the same `(anchor_idx, is_before)` (and, for empty files at `anchor_idx == 0`, coalesce into a single `(0, 1)` replacement segment) in ascending `op_index` order, concatenating `lines` and `eols` and keeping deterministic segment ordering before invoking `commit_single_file_edit`.
2. **`fidelity.rs` / `mcp.rs` / `edit.rs` / `replace_match.rs` / `batch.rs` / `main.rs` Alias & Misdirected-Call Layer:**
   - Add a shared input-shape normalization helper (in `fidelity.rs`) for `replace` and `replace_match` JSON objects that enforces conflict detection, `replace` misdirected-key detection (`match`, `replacement`, `old_string`, `new_string`), `strictInput` enforcement, and `[W_BAD_SHAPE]` warning generation.
   - Pass pre-execution shape warnings through `ReplaceRequest`, `ReplaceMatchRequest`, and parsed `BatchOp` items so they flow uniformly into `commit_single_file_edit` text output, `structuredContent.warnings`, and `metrics.warnings`.
   - Route both `mcp.rs` (`parse_batch_args`) and `main.rs` (`Command::Batch`) through the shared batch JSON parser/normalizer so MCP and CLI `batch` share identical alias and misdirected-call semantics.
3. **`fidelity.rs` Diff-Aligned Fidelity Engine:**
   - Move the literal-escape regex to a `static OnceLock<Regex>`.
   - Use `similar::TextDiff::from_slices` to isolate changed hunks between `old_lines` and `new_lines`, then greedily pair old/new rows within each hunk above a similarity threshold before running character-level Unicode and trailing-whitespace comparisons.
   - Expand the Unicode/invisible character taxonomy with canonical-replacement equivalence checks so single-purpose cleanup edits are recognized as intentional fixes, and gate `[H_LITERAL_ESCAPE]` with paired/reference-line presence and basic string-literal context checks.
4. **`read.rs` Friendly Out-of-Range Return:**
   - Replace the `start_idx >= total_lines` error return with an early `Ok(ToolOutput::ok_text(...))` branch that builds the `totalLines` + `offset=1` / `offset=<total_lines>` notice and returns the standard `kind: "read"` structured payload without mutating served-line tracking.

### Seams

| Seam | Connects | Expects | Provides |
| --- | --- | --- | --- |
| Input-Shape Normalizer | `mcp.rs` & `batch.rs` / `main.rs` → `fidelity.rs` | Raw JSON object, tool/op kind (`replace` / `replace_match`), `strict_input` flag | Normalized canonical field values + `Vec<String>` `[W_BAD_SHAPE]` warnings, or `[E_BAD_SHAPE]` with conflict / `replace_match` redirect guidance |
| Warning Passthrough | `mcp.rs` / `batch.rs` → `edit.rs` (`ReplaceRequest`) & `replace_match.rs` (`ReplaceMatchRequest`) | Optional `extra_warnings: Vec<String>` (default empty for direct Rust/CLI callers) | Unified emission in model-visible output, `structuredContent.warnings`, and `metrics.warnings` |
| Batch Edge Coalescer | `batch.rs` validation → `batch.rs` segment composer | Validated `Vec<PlannedEdit>` preserving `op_index` | Sorted, disjoint `Segment` list where same-`(anchor_idx, is_before)` edges are concatenated in `operations` order |
| Fidelity Analyzer | `edit.rs` (`execute_replace`, `execute_insert`) → `fidelity.rs` (`collect_edit_hints`) | `field_name`, `old_lines`, `new_lines`, `new_anchors`, `reference_line` | Diff-paired, intentional-fix-filtered `[H_*]` hints with cached regexes |
| Out-of-Range Read Response | `read.rs` (`execute_read`) → MCP / CLI caller | Valid 1-based numeric `offset > total_lines` | `isError: false` `ToolOutput` (`ok: true`, `lines: []`, `totalLines`, `offset=1` / `offset=<total_lines>` guidance) |

## End-to-End Tests

### 1. Coalesced Same-Anchor Same-Direction `batch` Inserts & Preserved Overlap Guard
- **Given:** A file served via `read` with anchors `a1`, `a2`, `a3`.
- **When:** (a) `batch` submits two `insert` ops and one `copy` op all targeting `anchor: a1, direction: "after"` in a single call; (b) another `batch` combines an `insert` at `a2` with a `replace` covering `a2`.
- **Then:** (a) Succeeds atomically with all three blocks inserted immediately after line 1 in `operations` array order, emitting one combined diff and one undo entry (verifiable via `undo_last_change`); (b) fails with `[E_BATCH_OVERLAP]` leaving disk untouched.

### 2. MCP & `batch` Parameter Alias Normalization, Strict Rejection, and Misdirected-Call Redirect
- **Given:** `hashline mcp` running with `strictInput: false` (default) and later `strictInput: true`.
- **When:**
  - (a) `strictInput: false`: `replace` is called with `replace_from`/`replace_to`/`text`, `replace_match` is called with `remove_from`/`remove_to`/`match`/`replacement`, and `batch` submits both aliased ops.
  - (b) `strictInput: true`: the same aliased `replace` call is retried.
  - (c) `replace` (top-level and inside `batch`) is called with `match`/`replacement` or `old_string`/`new_string`, or with conflicting `remove_from` + `replace_from`.
- **Then:**
  - (a) All edits succeed and include `[W_BAD_SHAPE]` in both text output and `structuredContent.warnings`.
  - (b) Fails with `[E_BAD_SHAPE]` without modifying disk.
  - (c) Fails with `[E_BAD_SHAPE]`, leaving disk untouched; misdirected calls explicitly name `replace_match` and its canonical fields in the error message.

### 3. Diff-Aligned Fidelity Checks & False-Positive Suppression
- **Given:** A source file containing lines with Unicode characters (`\u{3000}`, `\u{2009}`, `\u{2212}`, `\u{200B}`, `—`, `’`) and trailing spaces.
- **When:**
  - (a) `replace` expands 2 lines into 5 lines (shifting indices) while preserving the Unicode characters on the unchanged/retained lines.
  - (b) `replace` modifies a single line solely to replace `\u{00A0}` with ASCII space or delete `\u{200B}`, and strips trailing whitespace to 0.
  - (c) `replace` edits another token on a line while accidentally dropping `\u{3000}` or turning `\u{2212}` into `-`, or adds trailing spaces.
  - (d) `replace` / `insert` writes normal Rust/JS string literals containing `"\n"` and `\"` vs unquoted double-escaped `foo\nbar`.
- **Then:** (a) and (b) emit zero false `[H_UNICODE_*]` / `[H_TRAILING_WHITESPACE]` hints; (c) emits the expected `[H_UNICODE_LOST]` / `[H_UNICODE_SWAPPED]` / `[H_TRAILING_WHITESPACE]` hints; (d) suppresses `[H_LITERAL_ESCAPE]` for normal quoted string escapes and existing escapes while still warning on unquoted double-escaped text.

### 4. Paginating `read` Past End of File
- **Given:** A 10-line file and a 1-line file in a temporary workspace.
- **When:** `hashline mcp` invokes `read` with `offset: 11` on the 10-line file, `offset: 2` on the 1-line file, and `offset: 0` on the 10-line file.
- **Then:** `offset: 11` returns `isError: false`, `structuredContent.ok: true`, `lines: []`, `totalLines: 10`, and text mentioning `10` lines plus `offset=1` and `offset=10`; `offset: 2` on the 1-line file returns `isError: false` suggesting `offset=1`; `offset: 0` still returns `isError: true` with `E_BAD_SHAPE`.

## Decisions

- **Choice:** Apply parameter alias normalization (`remove_from`/`remove_to` ↔ `replace_from`/`replace_to`), `[W_BAD_SHAPE]`, conflict rejection, and `replace`→`replace_match` misdirected-call guidance uniformly across both top-level MCP tools and `batch.operations` (rejecting conflicts and misdirected keys with `[E_BAD_SHAPE]` even if `text` is also present).
  - **Reason/source:** User selection (Round 1 A1). Prevents models from failing mid-batch after learning alias tolerance on single-op tools, and prevents silent data loss if a model supplies both `text` and `match`/`old_string` on `replace`.
- **Choice:** Define intentional-fix filtering as: (1) Unicode loss/swap is suppressed only when normalizing/removing the special char(s) makes the paired `old` and `new` lines identical; (2) trailing whitespace hints fire only when `new_tw > 0 && new_tw != old_tw` (cleaning to 0 is intentional); (3) `[H_LITERAL_ESCAPE]` suppresses escapes already present in the paired/reference line or occurring inside normal string literals (`"..."`/`'...'`).
  - **Reason/source:** User selection (Round 1 A2). Minimizes noisy hints on routine code edits and intentional cleanups while preserving warnings for collateral Unicode corruption and double-escaped tool inputs.
- **Choice:** Publish this P0 set as an incremental spec (`0004-hashline-p0-usability-fidelity.md`) referencing `0003` and slice into 4 independent verifiable tickets.
  - **Reason/source:** User selection (Round 1 A3). Preserves `spec/0003` as the implemented v7.2.1 baseline while making the REQ-T11 amendment and P0 acceptance contracts independently traceable and executable.

### Explicit Assumptions (Reversible)
- **Existing `batch` cross-file move source conflict:** Merging multiple cross-file `move` removals from the same source file is unchanged and remains out of scope for P0-1.
- **`read` invalid offsets:** Only positive 1-based line offsets past EOF (`offset > total_lines`) convert to a non-error friendly notice; `offset = 0`, non-anchor invalid syntax, and stale/wrong-file anchors remain errors.
- **Standalone CLI `replace` / `replace-match` flags:** Clap CLI flags (`--remove-from`, `--replace-from`) remain strictly typed; alias recovery targets JSON payloads in MCP (`replace`, `replace_match`, `batch`) and CLI `hashline batch`.
- **Array `text` coercion in `mcp.rs`:** Existing silent array-to-newline joining for `text` in `parse_replace_args` / `parse_insert_args` is left unchanged unless separately requested.

## Test Plan

- **Unit tests (`crates/hashline-cli/src/`):**
  - `batch.rs`: multiple `insert`/`copy`/`move` on same `(anchor_idx, is_before)` for both `before` and `after`, empty-file coalesced seeding, preserved `[E_BATCH_OVERLAP]` against `ReplaceRange`, and `BatchOp` alias/conflict/misdirected parsing.
  - `fidelity.rs`: `OnceLock` regex reuse, diff/similarity line pairing across length-changing hunks, expanded Unicode/invisible/confusable categories, intentional-fix suppression vs collateral loss/swap, trailing whitespace add vs cleanup, `[H_LITERAL_ESCAPE]` suppression inside quotes / matched old lines vs unquoted double-escape detection, and alias normalization helper tests.
  - `read.rs`: out-of-range offset on multi-line and 1-line files (`isError: false`, structured fields, suggestions) vs `offset=0` / bad ref / stale anchor errors.
  - `mcp.rs`: aliased `replace` / `replace_match` / `batch` under `strictInput=false` and `strictInput=true`, conflict rejection, and `match`/`replacement`/`old_string`/`new_string` redirect message assertions.
- **Integration tests (`crates/hashline-cli/tests/mcp_e2e.rs`, `cli_and_install_e2e.rs`):** End-to-end JSON-RPC and CLI verification covering all four scenarios above, plus `cargo test -p hashline-cli` and `cargo clippy -p hashline-cli --all-targets`.

## Out of Scope

- Changing `CONTEXT.md` domain definitions or existing ADRs (`ADR-0001`..`ADR-0004`).
- Modifying `tools/list` JSON schemas to expose aliased field names as first-class properties.
- Cross-file `move` multi-source merging when multiple `move` ops remove disjoint spans from the same source file in a single `batch`.
- Adding `replace_match`→`replace` redirect hints when `text` is passed to `replace_match` (not selected in Round 1 A1).
- Post-commit anchor plumbing into `collect_edit_hints` (replacing `"new"` placeholder anchors in `edit.rs`) unless required for a specific fidelity hint.
