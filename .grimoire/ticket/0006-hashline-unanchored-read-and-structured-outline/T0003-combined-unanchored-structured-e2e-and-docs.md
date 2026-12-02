# Cross-Feature Unanchored Structured-Outline E2E & Plugin/Docs Alignment

**Ticket ID:** T0003
**Source:** [0006-hashline-unanchored-read-and-structured-outline.md](../../spec/0006-hashline-unanchored-read-and-structured-outline.md) (E2E Scenarios 1–4, `REQ-U01`–`REQ-U04`, `REQ-O01`–`REQ-O03`)
**Status:** Done

## Goal

Verify the end-to-end unanchored inspection workflow combining `outline(..., anchors=false)` on JSON/YAML/TOML files with `read(offset=<line>, anchors=false)` jump-to-read navigation (both MCP and CLI / `codemode` bash-pipe usage), and align `hashline` user/agent documentation with the new capabilities.

## Affected Surfaces

- `crates/hashline-cli/tests/mcp_e2e.rs` — cross-feature MCP E2E test covering `outline(json/yaml/toml, anchors=false)` → `read(offset=<line>, limit=<span_limit>, anchors=false)`, config precedence roundtrip, and anchored `autoReadAll` preservation.
- `crates/hashline-cli/tests/cli_and_install_e2e.rs` — CLI E2E test simulating `codemode` `tools.bash` invocation (`hashline outline --no-anchors` + `hashline read --no-anchors --offset <N>`) confirming clean stdout with zero `anchor│` prefixes and accurate line jumping.
- `crates/hashline-cli/README.md` — document `defaultAnchors` config key, CLI/MCP `anchors` override (including precedence), and JSON/YAML/TOML outline support.
- `plugins/hashline/skills/hashline/SKILL.md` & `plugins/hashline/rules/AGENTS.md` — document optional `anchors: false` read-only mode (and when to use it for pure read/analysis or `codemode` scripts vs anchored editing) plus JSON/YAML/TOML outline coverage.

## Approach

- Add focused end-to-end scenarios in `tests/mcp_e2e.rs` and `tests/cli_and_install_e2e.rs` exercising a realistic mini-workspace (`Cargo.toml`, `package.json`, `.github/workflows/ci.yml`, `Cargo.lock`) across:
  1. Directory `outline` with `anchors: false` confirming all three structured formats appear with `<line>: <content>` rows while `Cargo.lock` is skipped.
  2. Extracting a reported line number and `[limit N]` span from the unanchored outline and calling `read(offset=<line>, limit=<N>, anchors=false)` to verify clean raw text with zero `anchor│` prefix and zero anchor claims in the session.
  3. Switching to `anchors: true` (even when `defaultAnchors=false`) to verify live editable anchors still work seamlessly with `replace`.
- Update `crates/hashline-cli/README.md`, `plugins/hashline/skills/hashline/SKILL.md`, and `plugins/hashline/rules/AGENTS.md` concisely without inventing undocumented flags or altering `codemode` plugin files.

## Dependencies and Coordination

- **Blocked by:** `T0001` (needs `defaultAnchors` config and `anchors: false` across `read`/`outline` CLI and MCP) and `T0002` (needs JSON/YAML/TOML outline extraction).
- **Blocks:** None.
- **Coordination risks:** Appends new test functions to `crates/hashline-cli/tests/{mcp_e2e.rs,cli_and_install_e2e.rs}`; keep tests self-contained at the bottom of each file.

## Acceptance

- [ ] MCP E2E test verifies `outline` (`anchors: false`) on JSON, YAML, and TOML → `read(offset=<line>, anchors=false)` jump flow and confirms zero anchor pollution and zero quota consumption.
- [ ] CLI E2E test verifies `hashline outline --no-anchors` and `hashline read --no-anchors` (including `--json` and plain stdout) work cleanly for shell/`codemode` consumption, and `--anchors` overrides `defaultAnchors=false`.
- [ ] `crates/hashline-cli/README.md`, `plugins/hashline/skills/hashline/SKILL.md`, and `plugins/hashline/rules/AGENTS.md` accurately document `anchors` parameter, `defaultAnchors` config precedence, `<line>: <content>` unanchored outline format, and JSON/YAML/TOML outline support.
- [ ] Full workspace check `cargo test -p hashline-cli` and `cargo clippy -p hashline-cli --all-targets` pass cleanly.

## Out of Scope

- Updating `.grimoire/CONTEXT.md` or creating new ADRs (requires separate explicit recording authorization).
- Changing `plugins/codemode/` or `crates/codemode-cli/`.
