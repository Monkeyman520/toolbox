# Coalesce Same-Anchor, Same-Direction `batch` Insertions

**Ticket ID:** T0001
**Source:** [0004-hashline-p0-usability-fidelity.md](../../spec/0004-hashline-p0-usability-fidelity.md) (`REQ-P01`, amending [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) `REQ-T11`)
**Status:** Done

## Goal

Allow `batch` to accept two or more `InsertEdge` operations (`insert`, `copy`, `move`) targeting the same destination file, anchor line (`anchor_idx`), and direction (`is_before`) by concatenating their payloads in `operations` array order—preserving atomic commit, single combined diff, single undo entry, and all existing range-overlap guards (`[E_BATCH_OVERLAP]`).

## Affected Surfaces

- `crates/hashline-cli/src/batch.rs` (Step 2 validation `edge_slots` removal; Step 3 segment grouping/coalescing and deterministic ordering, including empty-file `anchor_idx == 0` seeding)
- `crates/hashline-cli/tests/mcp_e2e.rs` (end-to-end batch coalescing + undo + overlap-guard verification)

## Approach

- In Step 2 of `execute_batch`, drop the `edge_slots` duplicate rejection for identical `(anchor_idx, is_before)` keys while keeping:
  - `ReplaceRange` overlap checks,
  - `InsertEdge` vs `ReplaceRange` overlap checks (an insertion anchored on a replaced/deleted line still aborts with `[E_BATCH_OVERLAP]`), and
  - cross-file `move` source-vs-destination conflict checks.
- In Step 3 per-file segment assembly:
  - Preserve `op_index` order when combining `InsertEdge` operations that share `(anchor_idx, is_before)`, concatenating their `lines` and `eols` vectors into one `Segment` while aggregating all constituent `warnings` and `hints`.
  - Handle empty-file seeding (`tf.is_empty_file() && anchor_idx == 0`) so multiple insertions onto the synthetic empty line coalesce into a single `(0, 1)` replacement segment rather than generating overlapping `(0, 1)` spans.
  - Ensure deterministic ordering when distinct edges map to the same insertion boundary (e.g., `(idx, after)` and `(idx + 1, before)`).
- Keep `commit_single_file_edit` unchanged so coalesced edits automatically emit one combined diff with fresh anchors and one single-level undo record.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** None.
- **Coordination risks:** Shares `crates/hashline-cli/src/batch.rs` with `T0002` (which modifies `BatchOp` parsing/normalization) and appends tests to `crates/hashline-cli/tests/mcp_e2e.rs`. Keep changes scoped to Step 2/3 validation and segment assembly.

## Acceptance

- [ ] Multiple `insert` operations targeting the same anchor with `direction: "after"` (and separately `direction: "before"`) commit atomically in `operations` array order with one combined diff and one undo entry (`undo_last_change` reverts all of them in one step).
- [ ] Mixed `insert` + `copy` + same-file `move` operations targeting the same `(anchor_idx, is_before)` coalesce in `operations` array order without `[E_BATCH_OVERLAP]`, while preserving source deletion for `move` and preserving explicit line endings.
- [ ] Same-anchor `before` + `after` combined with multiple inserts on each side places all `before` inserts above the anchor and all `after` inserts below the anchor in array order.
- [ ] Multiple insertions targeting an empty file's synthetic row (`anchor_idx == 0`) succeed cleanly without duplicate/overlapping spans or corrupted line endings.
- [ ] Overlapping `ReplaceRange` ops, an `InsertEdge` targeting a line covered by a `ReplaceRange`, and a cross-file `move` whose source file also has destination edits still fail unwritten with `[E_BATCH_OVERLAP]`.
- [ ] `cargo test -p hashline-cli` and `cargo clippy -p hashline-cli --all-targets` pass with zero warnings.

## Out of Scope

- Parameter alias normalization or `BatchOp` deserialization changes (`T0002`).
- Merging multiple cross-file `move` removals from the same source file.
