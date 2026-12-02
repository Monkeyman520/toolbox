# `tools.bash` 1 MiB Head+Tail Streaming Spill & Cancellation Process-Tree Kill

**Ticket ID:** T0002
**Source:** [0007-codemode-p0-correctness-sandbox-hardening.md](../../spec/0007-codemode-p0-correctness-sandbox-hardening.md) (`REQ-C03`, `REQ-C06`; amends [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md) `REQ-T05`)
**Status:** Done

## Goal

Upgrade `tools.bash` (`host_tools.rs` and `shell.rs`) to:
- Raise the default bash output capture limit from `256 KiB` to `1 MiB` (`1_048_576` bytes) using Head + Tail capture (`512 KiB` head + `512 KiB` tail) in bounded memory;
- Stream complete output to an OS temp file (`codemode-bash-<id>.txt`) when output exceeds the limit, exposing `full_output_path` and `full_output_error` on `BashOutput` (and `BashResult` in `dts.rs`);
- Accept an optional cooperative cancellation flag (`Option<Arc<AtomicBool>>`) in `shell::run_bash` so cancelled executions terminate the child process tree promptly without waiting for `timeout_ms`.

## Affected Surfaces

- `crates/codemode-cli/src/host_tools.rs` (`DEFAULT_MAX_BASH_OUTPUT_BYTES = 1024 * 1024`, optional `HostToolError::CommandAborted` or cancelled error variant)
- `crates/codemode-cli/src/shell.rs` (`BashOutput` fields `full_output_path` / `full_output_error`, bounded head+tail streaming reader + temp-file spill, cancel-aware wait & process-tree kill)
- `crates/codemode-cli/src/dts.rs` (`BashResult` optional `full_output_path?: string` and `full_output_error?: string`)
- `crates/codemode-cli/src/sandbox.rs` (minimal compatibility update only if `run_bash` signature gains an optional cancel argument before `T0003`)

## Approach

- Update `DEFAULT_MAX_BASH_OUTPUT_BYTES` in `host_tools.rs` to `1024 * 1024` (1 MiB) and add a dedicated `CommandAborted` variant to `HostToolError`.
- In `shell.rs`:
  - Extend `BashOutput` with:
    - `#[serde(skip_serializing_if = "Option::is_none")] pub full_output_path: Option<String>`
    - `#[serde(skip_serializing_if = "Option::is_none")] pub full_output_error: Option<String>`
  - Replace head-only `read_bounded` with a bounded-memory Head+Tail + streaming-spill collector over combined `stdout`/`stderr` (preserving UTF-8 char boundaries when slicing):
    - Keep up to `head_cap = max_bytes / 2` (`512 KiB` default) bytes for the head and a `tail_cap = max_bytes - head_cap` (`512 KiB` default) ring buffer for the tail.
    - Below `max_bytes`, hold output in memory with no temp file created (`truncated: false`, `full_output_path: None`, `full_output_error: None`).
    - As soon as total bytes exceed `max_bytes`, lazily create a unique spill file (`codemode-bash-<id>.txt` in `std::env::temp_dir()`), flush already-buffered bytes, and stream all subsequent chunks directly to disk while updating only the bounded tail ring buffer in RAM.
    - If spill-file creation or writing fails, record `full_output_error` and continue draining the child stream with Head+Tail in RAM so the child never deadlocks on a full pipe and the main result is preserved.
    - Assemble truncated `output` as `<head>\n…<N> bytes truncated…\n<tail>` (respecting UTF-8 boundaries).
  - Add cancel-aware execution (`run_bash_with_cancel` or `cancel: Option<Arc<AtomicBool>>` parameter) that races `child.wait()` against both `timeout_ms` and periodic/notified cancel-flag checks; on cancellation, invoke `kill_process_tree`, join readers cleanly, and return `Err(HostToolError::CommandAborted)`.
- Update `BashResult` in `dts.rs` to declare `full_output_path?: string` and `full_output_error?: string`.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** `T0003` (wires sandbox cancel token into `shell::run_bash`; transitively required for `T0005` E2E bash spill and MCP cancel verification).
- **Coordination risks:** Zero file overlap with `T0001`; can run in parallel with `T0001`. Keep `sandbox.rs` call-site change minimal (e.g., preserve `run_bash` delegating to `run_bash_with_cancel(..., None)` so `sandbox.rs` stays untouched until `T0003`).

## Acceptance

- [ ] `DEFAULT_MAX_BASH_OUTPUT_BYTES` equals `1_048_576` (1 MiB).
- [ ] A `tools.bash` command emitting `<= 1 MiB` returns `truncated: false`, `full_output_path: None`, `full_output_error: None`, and exact combined output without creating any temp file.
- [ ] A `tools.bash` command emitting `> 1 MiB` (e.g., `1.5 MiB` with distinct `HEAD_MARKER` and `TAIL_MARKER`) returns `truncated: true`, `output` containing both `HEAD_MARKER` and `TAIL_MARKER` with a middle truncation marker, and `full_output_path: Some(path)` pointing to an existing file whose contents match the complete untruncated output.
- [ ] Spill write failures populate `full_output_error` without panicking or discarding the Head+Tail `output`.
- [ ] Setting the cooperative cancel flag while a long-running command is executing terminates the child process tree promptly (well before `timeout_ms`) and returns `HostToolError::CommandAborted`.
- [ ] `BashResult` in `dts.rs` documents `full_output_path?: string` and `full_output_error?: string`.
- [ ] `cargo test -p codemode-cli` and `cargo clippy -p codemode-cli --all-targets` pass with zero warnings (cross-platform Windows & Unix compatible).

## Out of Scope

- Script-level `max_output_tokens` Head+Tail spill (`T0001`, `T0003`).
- MCP `notifications/cancelled` wiring (`T0005`) and Antigravity plugin doc sync (`T0005`).
