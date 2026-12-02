# Hashline Unanchored Read/Outline Mode & Structured Data Outlines

**Source:** [0006-hashline-unanchored-read-and-structured-outline.md](../../spec/0006-hashline-unanchored-read-and-structured-outline.md) (amending/refining [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md))
**Ticket folder:** `.grimoire/ticket/0006-hashline-unanchored-read-and-structured-outline/`

## Overview

Deliver two cohesive read-only inspection upgrades in `crates/hashline-cli` while keeping `crates/codemode-cli` fully decoupled ([ADR-0002](../../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md)):
1. Optional unanchored mode (`anchors: false`) on `read` and `outline` across persistent config (`defaultAnchors`), MCP schemas, and CLI flags — with per-call parameter overriding config, zero session anchor allocation, numeric `nextOffset` on `read`, `<line>: <content>` navigation rows on `outline`, and anchored `SessionStart` `autoReadAll` preservation (`REQ-U01`–`REQ-U04`).
2. Depth-aware structural outlining for JSON (`.json`), YAML (`.yaml`, `.yml`), and TOML (`.toml`) in `outline.rs`, with graceful fallback on empty or malformed inputs (`REQ-O01`–`REQ-O03`).
3. Cross-feature E2E verification (`outline` on JSON/YAML/TOML with `anchors: false` → `read(offset=<line>, anchors=false)`) and plugin/README documentation alignment.

Key constraints carried from [spec/0006](../../spec/0006-hashline-unanchored-read-and-structured-outline.md), [CONTEXT.md](../../CONTEXT.md), [ADR-0002](../../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md), and [ADR-0003](../../adr/0003-rust-native-hashline-engine-and-mcp-batch-write-parity.md):
- Do not add dependencies or QuickJS `tools.*` primitives to `crates/codemode-cli`.
- Precedence is strictly **per-call `anchors` > `config.defaultAnchors` > built-in default `true`**.
- `anchors: false` must never consume anchor quota, write SQLite anchor rows, or emit `[W_ANCHOR_RECLAIMED]`.
- CSS/SCSS, Solidity, and Blade are explicitly out of scope.

## Delivery Surfaces

- **Unanchored Mode & Config:** `crates/hashline-cli/src/{config.rs,lib.rs,cli.rs,main.rs,read.rs,outline.rs,mcp.rs,auto_read_all.rs}`
- **Structured Data Outliners:** `crates/hashline-cli/src/outline.rs` (plus `crates/hashline-cli/Cargo.toml` only if an additional lightweight parser crate is chosen)
- **Automated Verification:** Unit tests in `crates/hashline-cli/src/{config.rs,read.rs,outline.rs,auto_read_all.rs,mcp.rs}` and E2E tests in `crates/hashline-cli/tests/{mcp_e2e.rs,cli_and_install_e2e.rs}`
- **User & Agent Guidance:** `crates/hashline-cli/README.md`, `plugins/hashline/skills/hashline/SKILL.md`, `plugins/hashline/rules/AGENTS.md`

## Dependencies

| Producer | Consumer | Why consumer cannot proceed first |
| --- | --- | --- |
| T0001 | T0003 | Combined E2E workflow and docs require unanchored `read`/`outline` CLI flags, MCP `anchors` parameter, and `defaultAnchors` config to exist and pass verification |
| T0002 | T0003 | Combined E2E workflow and docs require JSON/YAML/TOML outline detection and depth-aware extraction to exist and pass verification |

## Coordination

| Tickets | Risk | Strategy |
| --- | --- | --- |
| T0001, T0002 | Both modify `crates/hashline-cli/src/outline.rs` (`T0001` threads `with_anchors: bool` through rendering & request/MCP/CLI; `T0002` adds `OutlineLang::{Json, Yaml, Toml}`, `detect_language`, and symbol extractors) | Keep rendering (`render_outline_row`, `outline_single_file` signature) owned by `T0001` and language detection/extraction (`OutlineLang`, `detect_language`, `extract_*`) owned by `T0002`. Can run in parallel with clean merge or sequentially `T0001` → `T0002`. |
| T0001, T0002, T0003 | Append tests to `crates/hashline-cli/tests/{mcp_e2e.rs,cli_and_install_e2e.rs}` | Append self-contained test functions at the end of each file to keep merges conflict-free. |

## Recommended Order

`T0001` and `T0002` have no semantic blocking edge and may run in parallel (coordinating disjoint sections of `outline.rs`). For lowest-conflict sequential execution:

1. **`T0001`** — Config `defaultAnchors` + unanchored `read` & `outline` across engine, CLI, MCP, and `autoReadAll` preservation.
2. **`T0002`** — JSON, YAML, and TOML structural outline support in `outline.rs` (immediately inherits both anchored and unanchored rendering from `T0001`).
3. **`T0003`** — Cross-feature E2E verification (`outline(json/yaml/toml, anchors=false)` → `read(offset=<line>, anchors=false)`) and plugin/README documentation updates.

## Ticket Index

| Ticket | File | Outcome |
| --- | --- | --- |
| T0001 | [T0001-configurable-unanchored-read-and-outline.md](./T0001-configurable-unanchored-read-and-outline.md) | Configurable & per-call `anchors: false` mode for `read` and `outline` (CLI, MCP, `config.json`) with zero anchor allocation and preserved `autoReadAll` |
| T0002 | [T0002-json-yaml-toml-structural-outlines.md](./T0002-json-yaml-toml-structural-outlines.md) | Depth-aware JSON, YAML, and TOML structural outlines in `outline.rs` with graceful fallback and directory/glob support |
| T0003 | [T0003-combined-unanchored-structured-e2e-and-docs.md](./T0003-combined-unanchored-structured-e2e-and-docs.md) | End-to-end verification of unanchored structured-outline jump workflows and aligned `hashline` README/plugin docs |
