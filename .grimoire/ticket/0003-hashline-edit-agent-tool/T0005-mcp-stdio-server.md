# Standard MCP Stdio JSON-RPC Server (`hashline mcp`)

**Ticket ID:** T0005
**Source:** [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) (REQ-MH01, REQ-T12, REQ-D02)
**Status:** Done

## Goal

Implement the standards-compliant MCP Stdio JSON-RPC server (`hashline mcp`) exposing all 11 hashline tools (`read`, `outline`, `replace`, `replace_match`, `insert`, `copy`, `move`, `grep`, `write`, `batch`, `undo_last_change`) with clear JSON Schemas, `structuredContent`, image content blocks, and strict `stdout` framing hygiene so any MCP host (Antigravity App/CLI/IDE, Claude Code, Codex CLI, Cursor, Gemini CLI, OpenCode, etc.) can invoke it reliably.

## Affected Surfaces

- `crates/hashline-cli/src/mcp.rs` (Stdio JSON-RPC framing loop supporting `initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`; tool JSON Schema definitions and concise model-facing descriptions; `content` + `structuredContent` + `isError` mapping; optional `--root` / `--restrict-root` and `--cwd` handling)
- `crates/hashline-cli/src/cli.rs`, `src/main.rs` (wire `hashline mcp` subcommand and ensure zero diagnostic output leaks to `stdout`)

## Approach

- Follow the MCP Stdio pattern already established in `crates/codemode-cli/src/mcp.rs` (newline-delimited JSON-RPC over `stdin`/`stdout`, routing all logging/errors strictly to `stderr` or optional `--log-file`).
- Initialize one session-scoped `HashlineEngine` per `hashline mcp` process (with configurable `--session` or process-unique key) so anchors served by `read`, `grep`, `outline`, `write`, or edit diffs remain live across the entire MCP connection and persist snapshots/undo via SQLite.
- Honor `config.json` tool-enable toggles (`outlineEnabled`, `copyMoveEnabled`, `replaceMatchEnabled`, `anchorGrepEnabled`, `requirePath`) when building `tools/list` schemas (exposing all 11 tools by default per Spec 0003 reversible assumption).
- Map `read` image outputs to MCP `{ "type": "image", "data": "<base64>", "mimeType": "<mime>" }` blocks alongside text notes, and attach `structuredContent` (`{ ok: true, kind, ... }` or `{ ok: false, kind: "error", error: { code, message } }`) on every `tools/call` response (setting `isError: true` on errors without crashing the server loop).

## Dependencies and Coordination

- **Blocked by:** `T0002`, `T0003`, `T0004` (`mcp.rs` dispatches `tools/call` across all 11 implemented engines).
- **Blocks:** `T0007` (subprocess MCP integration tests), `T0008` (final CLI/MCP documentation and smoke tests).
- **Coordination risks:** Tool names (`read`, `outline`, `replace`, `replace_match`, `insert`, `copy`, `move`, `grep`, `write`, `batch`, `undo_last_change`) must match `TOOL_NAMES` from `T0001` and Antigravity `mcp_config.json` / `agents/hashline.md` in `T0006`.

## Acceptance

- [ ] Subprocess JSON-RPC tests verify `initialize` → `tools/list` returns all 11 tool definitions with valid JSON Schemas and concise descriptions, and obeys config toggles when a tool is disabled or `requirePath: true` is set.
- [ ] Subprocess `tools/call` tests verify text + `structuredContent` responses for `read`, `outline`, `replace`, `replace_match`, `insert`, `copy`, `move`, `grep`, `write`, `batch`, and `undo_last_change`, plus MCP image content block emission when `read` opens a PNG/JPEG file.
- [ ] Tool errors return valid JSON-RPC results with `isError: true` and structured `{ ok: false, kind: "error", error: { code, message } }` while keeping the server alive for subsequent calls.
- [ ] `stdout` contains strictly valid JSON-RPC frames with zero extraneous log lines, warnings, or ANSI escapes.
- [ ] `cargo test -p hashline-cli` passes with zero warnings.

## Out of Scope

- Antigravity plugin packaging, hooks, and multi-host config installation (`T0006`).
- Streamable HTTP / remote MCP transport (Stdio only per spec).
