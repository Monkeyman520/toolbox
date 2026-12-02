# Hashline Edit Guidance (Hybrid Mode)

The `hashline` MCP server is available with allocation-based 5-character line anchors (`anchor│content`) matching `pi-hashline-edit-pro` v7.2.1.

- Prefer `mcp_hashline_read`, `mcp_hashline_grep`, and `mcp_hashline_outline` when inspecting files you plan to edit so you immediately receive live anchors.
- For pure read-only analysis of large files (or invoking `hashline` CLI from `codemode`), pass `anchors: false` / `--no-anchors` on `read` and `outline` (or set `defaultAnchors=false`, overridable per call) to avoid `anchor│` prefix overhead and preserve session anchor quota; `outline` also supports JSON, YAML, and TOML.
- Prefer `mcp_hashline_replace`, `mcp_hashline_replace_match`, `mcp_hashline_insert`, `mcp_hashline_copy`, `mcp_hashline_move`, and `mcp_hashline_batch` over exact-text edits whenever modifying existing files, especially multi-hunk or repeated-line edits.
- Use `mcp_hashline_write` for full-file creation/overwrites to benefit from `[E_WRITE_HASH_ECHO]` protection and immediate post-write anchors, and `mcp_hashline_undo_last_change` to cleanly revert the last anchored edit.
- For strict anchor-only sessions, select the bundled `hashline` Custom Agent or enable the opt-in `PreToolUse` hook (`hashline install --host antigravity --strict-hook`).
