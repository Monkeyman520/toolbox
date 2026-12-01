# Parameter Alias Auto-Normalization, `[W_BAD_SHAPE]`, and Misdirected-Call Guidance

**Ticket ID:** T0002
**Source:** [0004-hashline-p0-usability-fidelity.md](../../spec/0004-hashline-p0-usability-fidelity.md) (`REQ-P02`, `REQ-P03`, refining [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) `REQ-T03`/`REQ-T04`/`REQ-T11`)
**Status:** Done

## Goal

Automatically recover swapped anchor-range parameter names (`remove_from`/`remove_to` ↔ `replace_from`/`replace_to`) with a `[W_BAD_SHAPE]` warning when `strictInput = false`, reject aliases when `strictInput = true`, reject canonical+alias conflicts with `[E_BAD_SHAPE]`, and guide misdirected `replace` calls containing `match`/`replacement`/`old_string`/`new_string` to `replace_match`—uniformly across top-level MCP tools and `batch.operations` (MCP and CLI JSON).

## Affected Surfaces

- `crates/hashline-cli/src/fidelity.rs` (shared JSON field-alias normalization, conflict detection, and `replace` misdirected-key helper)
- `crates/hashline-cli/src/edit.rs` (`ReplaceRequest` extra/pre-execution warnings passthrough into `execute_replace` → `commit_single_file_edit`)
- `crates/hashline-cli/src/replace_match.rs` (`ReplaceMatchRequest` extra/pre-execution warnings passthrough into `execute_replace_match` → `commit_single_file_edit`)
- `crates/hashline-cli/src/mcp.rs` (`handle_tools_call` reading `strict_input` for `parse_replace_args`, `parse_replace_match_args`, and `parse_batch_args`; keeping `tools/list` schemas canonical)
- `crates/hashline-cli/src/batch.rs` (`BatchOp` pre-warnings support and shared `parse_batch_value(&Value, strict_input)` parser)
- `crates/hashline-cli/src/main.rs` (`Command::Batch` routing through the shared batch JSON parser/normalizer using engine `strict_input`)
- `crates/hashline-cli/tests/mcp_e2e.rs` and `crates/hashline-cli/tests/cli_and_install_e2e.rs`

## Approach

- Implement a focused input-shape helper in `fidelity.rs` operating on `&serde_json::Value` objects:
  - **Misdirected `replace` check:** Before resolving fields on `replace`, check if any of `match`, `replacement`, `old_string`, or `new_string` is present (even if `text` is also supplied); if so, return `ErrorCode::BadShape` with an explicit message naming `replace_match` (`replace_from`, `replace_to`, `match`, `replacement`) vs `replace` (`remove_from`, `remove_to`, `text`).
  - **Range-pair normalization:** For `replace` (`remove_from`/`remove_to` canonical, `replace_from`/`replace_to` alias) and `replace_match` (`replace_from`/`replace_to` canonical, `remove_from`/`remove_to` alias):
    - If both a canonical key and its alias are present, return `ErrorCode::BadShape` unconditionally.
    - If a canonical key is absent and its alias is present: return `ErrorCode::BadShape` when `strict_input` is `true`; otherwise normalize to the canonical key and append a `[W_BAD_SHAPE]` warning naming the aliased key(s).
- Thread optional pre-execution warnings (`extra_warnings: Vec<String>`, defaulting to empty for direct Rust/CLI struct callers) into `ReplaceRequest`, `ReplaceMatchRequest`, and `BatchOp` variants so `[W_BAD_SHAPE]` surfaces cleanly in model-visible text, `structuredContent.warnings`, and `structuredContent.metrics.warnings`.
- Parse `batch` JSON payloads (`{ "operations": [...] }` or bare array in CLI) via a shared function in `batch.rs` so both `mcp.rs` and `main.rs` apply identical alias normalization, conflict checks, and misdirected-call errors (with clear per-operation indexing `Batch op #N: ...`).
- Leave `tools/list` JSON schemas in `mcp.rs` strictly canonical.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** None.
- **Coordination risks:**
  - Shares `crates/hashline-cli/src/batch.rs` with `T0001` (keep changes scoped to `BatchOp` parsing and pre-warning attachment; avoid altering Step 2/3 segment logic).
  - Shares `crates/hashline-cli/src/fidelity.rs` with `T0003` (add parameter-shape normalization helpers in their own section; avoid touching `collect_edit_hints`).

## Acceptance

- [ ] With `strictInput = false`, top-level MCP `replace` accepts `replace_from`/`replace_to` (one or both), applies the edit, and emits `[W_BAD_SHAPE]` in both text output and `structuredContent.warnings` (`metrics.warnings` incremented).
- [ ] With `strictInput = false`, top-level MCP `replace_match` accepts `remove_from`/`remove_to` (one or both), applies the edit, and emits `[W_BAD_SHAPE]` in both text output and `structuredContent.warnings`.
- [ ] With `strictInput = false`, `batch.operations` (both MCP `batch` and CLI `hashline batch`) applies the exact same alias normalization and emits `[W_BAD_SHAPE]` for aliased `op: "replace"` and `op: "replace_match"` items.
- [ ] With `strictInput = true`, aliased keys on `replace`, `replace_match`, or `batch.operations` fail with `[E_BAD_SHAPE]` without modifying disk.
- [ ] Providing both canonical and aliased keys (e.g., `remove_from` + `replace_from`) fails with `[E_BAD_SHAPE]` regardless of `strictInput`.
- [ ] Calling `replace` (top-level or inside `batch.operations`) with any of `match`, `replacement`, `old_string`, or `new_string`—both with and without `text`—fails with `[E_BAD_SHAPE]` and explicitly directs the caller to `replace_match` (`replace_from`, `replace_to`, `match`, `replacement`).
- [ ] `tools/list` schemas for `replace` and `replace_match` remain canonical (`remove_from`/`remove_to` and `replace_from`/`replace_to` respectively).
- [ ] `cargo test -p hashline-cli` and `cargo clippy -p hashline-cli --all-targets` pass with zero warnings.

## Out of Scope

- Adding `replace_match`→`replace` redirect guidance when `text` is passed to `replace_match`.
- Adding CLI clap flag aliases (`--replace-from` on `hashline replace`, etc.).
- Changing existing silent array-to-string coercion for `text` in `mcp.rs`.
