# Configurable Unanchored `read` and `outline` Mode (`anchors: false`)

**Ticket ID:** T0001
**Source:** [0006-hashline-unanchored-read-and-structured-outline.md](../../spec/0006-hashline-unanchored-read-and-structured-outline.md) (`REQ-U01`, `REQ-U02`, `REQ-U03`, `REQ-U04`)
**Status:** Done

## Goal

Allow callers of `hashline` (`read` and `outline` via MCP or CLI, including `codemode` `tools.bash` pipelines) to suppress 5-character `anchor│` prefixes via either a persistent `config.json` setting (`defaultAnchors`) or an explicit per-call `anchors` override (per-call takes priority), skipping anchor allocation and SQLite writes completely when `anchors: false` while keeping `SessionStart` `autoReadAll` anchored.

## Affected Surfaces

- `crates/hashline-cli/src/config.rs` — add `default_anchors: bool` (`defaultAnchors`, default `true`) to `Config`.
- `crates/hashline-cli/src/lib.rs` — handle `defaultAnchors=<bool>` in `apply_config_setting`.
- `crates/hashline-cli/src/read.rs` — add `anchors: Option<bool>` to `ReadRequest`; resolve effective mode; skip `ensure_file_anchors` / `mark_served` when `false`; output raw lines and 1-based numeric `nextOffset` / continuation hint.
- `crates/hashline-cli/src/outline.rs` — add `anchors: Option<bool>` to `OutlineRequest`; thread `with_anchors: bool` through `outline_single_file` and `outline_many`; skip anchor allocation/`mark_served` when `false`; render `<line>: <content>` rows with preserved `[limit N]`, `[N nested]`, head/tail fallback, and 200-char clipping.
- `crates/hashline-cli/src/auto_read_all.rs` — always invoke `outline_single_file` with `with_anchors = true` regardless of `config.default_anchors`.
- `crates/hashline-cli/src/cli.rs` & `crates/hashline-cli/src/main.rs` — add explicit per-call `anchors` override flags on `hashline read` and `hashline outline` (supporting both forcing `true` and forcing `false` over config, while omitting leaves `None`).
- `crates/hashline-cli/src/mcp.rs` — add optional `anchors: boolean` property to `read` and `outline` tool schemas in `tools/list`; parse and validate boolean (rejecting non-boolean non-null values with `[E_BAD_SHAPE]`).
- `crates/hashline-cli/tests/{mcp_e2e.rs,cli_and_install_e2e.rs}` — CLI and MCP E2E coverage.

## Approach

- Resolve `let with_anchors = req.anchors.unwrap_or_else(|| engine.config.lock().map(|c| c.default_anchors).unwrap_or(true));` inside `execute_read` and `execute_outline`.
- In `execute_read` when `!with_anchors`:
  - Skip calling `reg.ensure_file_anchors` and `reg.mark_served`; keep `reclaimed` empty so `[W_ANCHOR_RECLAIMED]` is never emitted.
  - Render each line directly as `raw_line` (or the existing >50 KiB long-line marker without an anchor prefix).
  - Set `next_offset` to `Some((idx + 1).to_string())` when truncated so the continuation notice reads `Use offset=<N> to continue.`.
  - Keep `resolve_read_offset` working for 1-based integer offsets without touching the registry (and read-only resolution if a caller passes a 5-char served anchor).
  - Include `"anchors": with_anchors` in `structured_content` and preserve `text`, `totalLines`, `startLine`, `nextOffset`, `truncated`, `snapshotId`, `notices`.
- In `outline.rs` when `!with_anchors`:
  - Skip `reg.ensure_file_anchors` and `reg.mark_served`.
  - Render outline rows as `format!("{}: {line}", idx + 1)` (clipping at `MAX_OUTLINE_LINE_CHARS` with `... [clipped]` without edit-anchor guidance).
  - Include `"anchors": with_anchors` in single-file and multi-file `structured_content`.
- In CLI (`clap`), ensure omitted flag maps to `Option<bool>::None` while explicit `true` and `false` overrides are both ergonomic (e.g., `--anchors <true|false>` or mutually exclusive `--anchors` / `--no-anchors`).

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** `T0003` (combined E2E and documentation depend on CLI/MCP/config `anchors` contract).
- **Coordination risks:** Shared edits in `crates/hashline-cli/src/outline.rs` with `T0002`. `T0001` owns `OutlineRequest`, `outline_single_file` signature/rendering, and `outline_many` threading; `T0002` owns `OutlineLang`, `detect_language`, and language extractors.

## Acceptance

- [ ] `Config::default().default_anchors == true`; legacy `config.json` without `defaultAnchors` deserializes with `default_anchors == true`; `hashline config --set defaultAnchors=false` and `=true` persist and reload cleanly (invalid booleans return `[E_CONFIG]`).
- [ ] Precedence verified across both `read` and `outline` (engine, CLI, and MCP): per-call `anchors: false` overrides `defaultAnchors: true`; per-call `anchors: true` overrides `defaultAnchors: false`; omitted `anchors` inherits `defaultAnchors`.
- [ ] `read` with effective `anchors == false` outputs raw text lines with zero `anchor│` prefixes, paginates with 1-based numeric `nextOffset`, preserves out-of-range offset notice and >50 KiB long-line protection, and leaves session anchor registry claims completely unchanged (zero allocations, no `[W_ANCHOR_RECLAIMED]`).
- [ ] `outline` with effective `anchors == false` outputs `<line>: <content>` rows with `[limit N]` and `[N nested]` metadata across single-file, directory, glob, and fallback head/tail previews, and allocates zero session anchors.
- [ ] `autoReadAll` (`build_auto_read_all_injection`) continues emitting anchored rows even when `config.defaultAnchors == false`.
- [ ] MCP `tools/list` advertises `anchors` (`type: "boolean"`) on `read` and `outline`, and passing a non-boolean `anchors` (e.g., `"false"` or `1`) returns `[E_BAD_SHAPE]`.
- [ ] `crates/codemode-cli` is untouched.
- [ ] `cargo test -p hashline-cli` and `cargo clippy -p hashline-cli --all-targets` pass cleanly.

## Out of Scope

- Adding `anchors: false` to `grep` or mutating tools (`replace`, `replace_match`, `insert`, `copy`, `move`, `write`, `batch`, `undo_last_change`).
- Modifying `crates/codemode-cli`.
- Adding new languages to `outline.rs` (owned by `T0002`).
