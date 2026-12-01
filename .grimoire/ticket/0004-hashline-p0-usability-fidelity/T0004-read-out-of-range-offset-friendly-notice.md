# Return Friendly Notice on Out-of-Range `read` Offset

**Ticket ID:** T0004
**Source:** [0004-hashline-p0-usability-fidelity.md](../../spec/0004-hashline-p0-usability-fidelity.md) (`REQ-P08`, refining [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) `REQ-T01`)
**Status:** Done

## Goal

Align `read` with `pi-hashline-edit-pro` when a caller paginates past the end of a file (`offset > total_lines`): return a normal, non-error `ToolOutput` (`isError: false`, `structuredContent.ok: true`) containing the file's total line count and actionable `offset=1` / `offset=<total_lines>` suggestions instead of throwing `[E_BAD_SHAPE]`.

## Affected Surfaces

- `crates/hashline-cli/src/read.rs` (`execute_read` out-of-range branch and unit tests)
- `crates/hashline-cli/tests/mcp_e2e.rs` (MCP JSON-RPC verification for multi-line, 1-line, and invalid `offset=0` cases)

## Approach

- In `execute_read` (`crates/hashline-cli/src/read.rs`), replace the `if start_idx >= total_lines { return Err(...) }` branch with a non-error `Ok(ToolOutput::ok_text(...))` return:
  - Format a clear, concise text notice naming the requested 1-based offset, display path, `total_lines`, and pagination suggestions (`Use offset=1 to read from the start or offset={total_lines} for the last line.` when `total_lines > 1`; `Use offset=1 to read from the start.` when `total_lines == 1`).
  - Include any applicable UTF-8 decode or `[W_ANCHOR_RECLAIMED]` notices in `notices` and rendered text.
  - Return the standard `kind: "read"` `structuredContent` payload with `ok: true`, `path`, `text: ""`, `lines: []`, `totalLines`, `startLine: start_idx + 1`, `nextOffset: null`, `truncated: false`, `blockedByLongLine: false`, `hadUtf8DecodeErrors`, `snapshotId`, and `notices`.
  - Do not mark any line indices as served.
- Leave `resolve_read_offset` error behavior untouched so `offset = 0` (`[E_BAD_SHAPE]`), invalid strings (`[E_BAD_REF]`), and stale/wrong-file anchors (`[E_STALE_ANCHOR]`) remain errors.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** None.
- **Coordination risks:** Fully isolated in `crates/hashline-cli/src/read.rs` (only appends a self-contained test to `crates/hashline-cli/tests/mcp_e2e.rs`); safe to run in parallel with `T0001`–`T0003`.

## Acceptance

- [ ] Calling `read` (both directly and via `hashline mcp`) with a 1-based numeric `offset > total_lines` on a multi-line file returns `isError: false` and `structuredContent.ok: true` with `lines: []`, `text: ""`, `totalLines`, `startLine`, `nextOffset: null`, and `truncated: false`.
- [ ] The model-visible text notice contains the total line count and suggests both `offset=1` and `offset=<total_lines>` (and on a 1-line file suggests `offset=1` without redundant `offset=1` duplication).
- [ ] Calling `read` with `offset = 0`, an invalid non-anchor string, or a stale/foreign-file anchor still returns `isError: true` with `[E_BAD_SHAPE]`, `[E_BAD_REF]`, or `[E_STALE_ANCHOR]` respectively.
- [ ] `cargo test -p hashline-cli` and `cargo clippy -p hashline-cli --all-targets` pass with zero warnings.

## Out of Scope

- Changing `read` pagination caps (2,000 lines / 50 KB), image handling, or anchor-offset semantics.
- Altering `offset = 0` or stale-anchor error handling.
