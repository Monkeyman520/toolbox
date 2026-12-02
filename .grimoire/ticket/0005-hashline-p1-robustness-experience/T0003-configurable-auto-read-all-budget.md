# Make `autoReadAll` Byte Budget Configurable via `autoReadAllMaxBytes`

**Ticket ID:** T0003
**Source:** [0005-hashline-p1-robustness-experience.md](../../spec/0005-hashline-p1-robustness-experience.md) (`REQ-P16`; refining [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) `REQ-H02`)
**Status:** Done

## Goal

Allow users to tune the `autoReadAll` `SessionStart` injection budget per host model or repository via `autoReadAllMaxBytes` in `config.json` and `hashline config --set`, clamping explicit values to `200 KiB–2 MiB` while preserving backward-compatible mode defaults (`512 KiB` for `outline`, `2 MiB` for `full`) when unset.

## Affected Surfaces

- `crates/hashline-cli/src/config.rs` (`auto_read_all_max_bytes: Option<usize>` / `autoReadAllMaxBytes`, `Config::clamp()` bounds `204_800..=2_097_152`)
- `crates/hashline-cli/src/lib.rs` (`apply_config_setting` support for `autoReadAllMaxBytes=<bytes|default|none|null|>`)
- `crates/hashline-cli/src/auto_read_all.rs` (`build_auto_read_all_injection` budget resolution & proportional 40% `per_dir_cap` scaling)
- `crates/hashline-cli/tests/cli_and_install_e2e.rs` (CLI `hashline config --set autoReadAllMaxBytes=...` roundtrip verification)

## Approach

- Define exported constants for the configurable budget bounds (`MIN_AUTO_READ_ALL_MAX_BYTES = 200 * 1024`, `MAX_AUTO_READ_ALL_MAX_BYTES = 2 * 1024 * 1024`) and add `#[serde(default)] pub auto_read_all_max_bytes: Option<usize>` (default `None`) to `Config` in `config.rs`.
- In `Config::clamp()`, clamp `Some(bytes)` into `MIN_AUTO_READ_ALL_MAX_BYTES..=MAX_AUTO_READ_ALL_MAX_BYTES` (`204_800..=2_097_152`).
- In `lib.rs::apply_config_setting`, handle `"autoReadAllMaxBytes"`:
  - Empty string, `"default"`, `"none"`, or `"null"` (case-insensitive) sets `cfg.auto_read_all_max_bytes = None`.
  - Positive integer parses as `usize` and sets `Some(val)` (clamped by `cfg.clamp()` before persistence); non-integer values return `ErrorCode::Config`.
- In `auto_read_all.rs::build_auto_read_all_injection`:
  - Read `c.auto_read_all_max_bytes` alongside `auto_read_all`, `auto_read_all_require_git`, and `auto_read_all_ignore`.
  - Resolve `total_budget` as:
    - `AutoReadAllMode::Off => return Ok(None)`,
    - `AutoReadAllMode::Full => max_bytes.unwrap_or(FULL_MODE_MAX_BYTES)`,
    - `AutoReadAllMode::Outline => max_bytes.unwrap_or(DEFAULT_OUTLINE_BUDGET_BYTES)`.
  - Keep `per_dir_cap = (total_budget * 2) / 5` derived from the resolved `total_budget`.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** None.
- **Coordination risks:** Shares `crates/hashline-cli/src/config.rs` and `crates/hashline-cli/src/lib.rs` with `T0002` (which adds `grepTimeoutMs`). Struct fields and match arms are disjoint and trivial to merge.

## Acceptance

- [ ] Loading a legacy `config.json` without `autoReadAllMaxBytes` deserializes cleanly with `auto_read_all_max_bytes == None`, preserving `512 KiB` (`outline`) and `2 MiB` (`full`) budgets.
- [ ] Setting `autoReadAllMaxBytes` in `config.json` or via `hashline config --set autoReadAllMaxBytes=204800` overrides `total_budget` for both `outline` and `full` modes and scales the 40% `per_dir_cap` accordingly (`81_920` bytes for `204_800`).
- [ ] Values below `204_800` clamp to `204_800` (200 KiB) and values above `2_097_152` clamp to `2_097_152` (2 MiB); invalid strings fail with `ErrorCode::Config`.
- [ ] Running `hashline config --set autoReadAllMaxBytes=default` (or `none` / `null`) resets `auto_read_all_max_bytes` back to `None`.
- [ ] Overflow files beyond the configured budget are omitted from attachment and listed in `[Not attached due to budget: ...]` as before.
- [ ] `cargo test -p hashline-cli` and `cargo clippy -p hashline-cli --all-targets` pass with zero warnings.

## Out of Scope

- Dynamic host context-window auto-detection over MCP.
- Changing per-file size cap (`MAX_AUTO_READ_FILE_BYTES = 200 KiB`), max file count (`MAX_AUTO_READ_FILES = 500`), or built-in vendored/generated ignore rules.
