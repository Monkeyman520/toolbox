# Hashline P0 Usability, Alias Recovery & Fidelity Precision

**Source:** [0004-hashline-p0-usability-fidelity.md](../../spec/0004-hashline-p0-usability-fidelity.md) (amending/refining [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md))
**Ticket folder:** `.grimoire/ticket/0004-hashline-p0-usability-fidelity/`

## Overview

Deliver four high-leverage P0 usability and fidelity improvements in `crates/hashline-cli` with zero new Cargo dependencies:
1. Coalesce multiple same-anchor, same-direction `InsertEdge` operations in `batch` (`REQ-P01`).
2. Normalize swapped anchor-range parameter aliases (`remove_from`/`remove_to` ↔ `replace_from`/`replace_to`) with `[W_BAD_SHAPE]` under `strictInput=false`, enforce strict/conflict rejections, and redirect misdirected `replace` calls to `replace_match` across both top-level MCP tools and `batch.operations` (`REQ-P02`, `REQ-P03`).
3. Upgrade `fidelity.rs` with `OnceLock`-cached regexes, diff+similarity line pairing (via existing `similar = "2"`), expanded Unicode/invisible character coverage with intentional-fix filtering, and `[H_LITERAL_ESCAPE]` noise suppression (`REQ-P04`–`REQ-P07`).
4. Convert out-of-range numeric `read` offsets (`offset > total_lines`) into a friendly non-error pagination notice (`REQ-P08`).

Key constraints carried from [spec/0004](../../spec/0004-hashline-p0-usability-fidelity.md) and [ADR-0003](../../adr/0003-rust-native-hashline-engine-and-mcp-batch-write-parity.md):
- Zero new runtime or Cargo dependencies; preserve standalone single-binary distribution and strict `stdout` JSON-RPC framing.
- Preserve strict zero-fuzzy-matching anchor verification (`[E_STALE_ANCHOR]`, `[E_RANGE_STALE]`) and atomic pre-validated `batch` commits (`[E_BATCH_OVERLAP]` on real range conflicts).
- Keep canonical MCP `tools/list` schemas unchanged; do not alter `CONTEXT.md` or existing ADRs.

## Delivery Surfaces

- **Batch Engine:** `crates/hashline-cli/src/batch.rs`
- **MCP / CLI Input Normalization & Warning Passthrough:** `crates/hashline-cli/src/fidelity.rs`, `src/mcp.rs`, `src/edit.rs`, `src/replace_match.rs`, `src/batch.rs`, `src/main.rs`
- **Edit-Fidelity Analyzer:** `crates/hashline-cli/src/fidelity.rs`
- **Read Pagination Engine:** `crates/hashline-cli/src/read.rs`
- **Automated Verification:** Unit tests in `crates/hashline-cli/src/{batch.rs,fidelity.rs,mcp.rs,read.rs}` and E2E tests in `crates/hashline-cli/tests/{mcp_e2e.rs,cli_and_install_e2e.rs}`

## Coordination

All four tickets are semantically independent (no blocking dependency edges), so any ticket can be implemented and verified on its own. Shared-file merge coordination is needed only for the pairs below:

| Tickets | Risk | Strategy |
| --- | --- | --- |
| T0001, T0002 | Both touch `crates/hashline-cli/src/batch.rs` | `T0001` owns Step 2/3 validation & `InsertEdge` segment coalescing; `T0002` owns `BatchOp` JSON alias/conflict/misdirected parsing and pre-warning attachment. Sequence `T0001` → `T0002` or merge disjoint sections carefully. |
| T0002, T0003 | Both touch `crates/hashline-cli/src/fidelity.rs` | `T0002` adds parameter-shape normalization helpers; `T0003` refactors `collect_edit_hints` and Unicode/diff/escape diagnostics. Keep helper sections separate or sequence `T0002` → `T0003`. |
| T0001–T0004 | All append integration tests in `crates/hashline-cli/tests/mcp_e2e.rs` | Add self-contained test functions at the end of `mcp_e2e.rs` so merges remain trivial. |

## Recommended Order

Because there are no semantic blockers, `T0004` (`read.rs`) can execute in parallel with any other ticket immediately. For sequential or low-conflict execution:

1. **`T0004`** (isolated to `read.rs`, smallest surface, zero overlap) — parallelizable anytime.
2. **`T0001`** (`batch.rs` Step 2/3 coalescing).
3. **`T0002`** (`fidelity.rs` alias helpers + `mcp.rs` / `edit.rs` / `replace_match.rs` / `batch.rs` / `main.rs`).
4. **`T0003`** (`fidelity.rs` `collect_edit_hints` diff-pairing, Unicode taxonomy, intentional-fix & literal-escape filtering).

## Ticket Index

| Ticket | File | Outcome |
| --- | --- | --- |
| T0001 | [T0001-batch-same-anchor-insert-coalescing.md](./T0001-batch-same-anchor-insert-coalescing.md) | Coalesce multiple same-anchor, same-direction `InsertEdge` operations in `batch` in array order (`REQ-P01`) |
| T0002 | [T0002-param-alias-normalization-and-misdirected-guidance.md](./T0002-param-alias-normalization-and-misdirected-guidance.md) | Auto-normalize swapped range aliases with `[W_BAD_SHAPE]`, enforce strict/conflict checks, and guide misdirected `replace` calls to `replace_match` across MCP & `batch` (`REQ-P02`, `REQ-P03`) |
| T0003 | [T0003-fidelity-diff-pairing-unicode-and-escape-filtering.md](./T0003-fidelity-diff-pairing-unicode-and-escape-filtering.md) | Cache regexes, align lines via diff+similarity, expand Unicode/invisible coverage with intentional-fix filtering, and suppress `[H_LITERAL_ESCAPE]` noise (`REQ-P04`–`REQ-P07`) |
| T0004 | [T0004-read-out-of-range-offset-friendly-notice.md](./T0004-read-out-of-range-offset-friendly-notice.md) | Return a friendly non-error pagination notice (`totalLines`, `offset=1` / `offset=<total_lines>`) when `read` offset exceeds file length (`REQ-P08`) |
