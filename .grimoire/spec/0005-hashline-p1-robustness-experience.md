# Hashline P1 Robustness, Cancellation & Budget Configurability

**Spec ID:** 0005
**Status:** Implemented
**Date:** 2026-12-01
**Sources:** User request (`/grimoire-refine` P1 batch) and Round 1 settled decisions (A1–A4); amends and refines [0003-hashline-edit-agent-tool.md](./0003-hashline-edit-agent-tool.md); aligned with updated [CONTEXT.md](../CONTEXT.md) and [ADR-0003](../adr/0003-rust-native-hashline-engine-and-mcp-batch-write-parity.md) (historical record; checksum width updated to xxHash64 per this spec and `CONTEXT.md`); verified against `crates/hashline-cli/Cargo.toml` and `crates/hashline-cli/src/{hasher.rs,store.rs,registry.rs,fs_util.rs,grep.rs,mcp.rs,config.rs,auto_read_all.rs,cli.rs,main.rs,lib.rs,error.rs,edit.rs,batch.rs,copy_move.rs,undo.rs}`.

## Requirements

### 1. Checksum Upgrade from xxHash32 to xxHash64 (`hasher.rs`, `store.rs`, `registry.rs`, `fs_util.rs`)
Amends [spec/0003](./0003-hashline-edit-agent-tool.md) **REQ-A02** and **REQ-A05**.

- **REQ-P11 (64-Bit Canonicalized Line & Content Checksums):**
  - Switch `crates/hashline-cli/Cargo.toml` `xxhash-rust` feature from `xxh32` to `xxh64`.
  - Upgrade `hasher::line_checksum(&str) -> u64` and `hasher::content_checksum(&[u8]) -> u64` to compute 64-bit `xxh64` (seed `0u64`), preserving the exact line canonicalization contract (strip `\r`, trim trailing whitespace, truncate to at most `LINE_HASH_WINDOW_BYTES = 500` bytes on a UTF-8 char boundary).
  - Switch session anchor-cursor seeding in `registry.rs` (`AnchorRegistry::new`) to `xxh64` so `xxh32` can be removed cleanly.
  - Propagate `u64` checksum types across `FileFingerprint.content_hash`, `FileSnapshotRecord.{content_hash, checksums}`, `UndoRecord.{pre_checksums, post_hash}`, `FileAnchorState.{checksums, served}`, `SidecarEvent::Allocate.checksums`, and all callers (`fs_util.rs`, `registry.rs`, `store.rs`, `edit.rs`, `batch.rs`, `copy_move.rs`, `undo.rs`, `read.rs`, `outline.rs`, `grep.rs`, `auto_read_all.rs`).
- **REQ-P12 (Seamless SQLite & Session Sidecar Migration):**
  - Bump SQLite `STORE_VERSION` in `store.rs` from `"7"` to `"8"` (stored in `meta` under `key = 'version'`). Opening an existing store whose stored version differs from `"8"` MUST automatically clear `snapshots` and `undo_history` and persist `version = '8'`, rebuilding cache seamlessly without errors or stale 32-bit rows.
  - Persist and load `u64` hashes in SQLite `INTEGER` columns (`snapshots.content_hash`, `undo_history.post_hash`) using lossless bit-preserving `as i64` / `as u64` casts so arbitrary 64-bit values (including values with bit 63 set, `> i64::MAX`) roundtrip identically without `rusqlite` range errors.
  - Serialize and deserialize `checksums_json` and `pre_checksums_json` as JSON `Vec<u64>`.
  - Version `SidecarEvent::Allocate` in `sessions/<safe_name>.registry.jsonl` (e.g., `hashBits: 64` or schema version `8`) so legacy unversioned 32-bit sidecar entries are ignored during replay instead of being replayed as mismatched 64-bit checksums.

### 2. Configurable `grep` Timeout Protection & MCP Cancellation (`grep.rs`, `mcp.rs`, `config.rs`, `cli.rs`)
Refines [spec/0003](./0003-hashline-edit-agent-tool.md) **REQ-T08** and **REQ-M01**.

- **REQ-P13 (Configurable `grep` Timeout Across Config, MCP, and CLI):**
  - Add `grepTimeoutMs` (`grep_timeout_ms: u64`, default `10_000`) to `Config` in `config.rs`, clamped to `500..=300_000` ms in `Config::clamp()`, and configurable via `config.json` and `hashline config --set grepTimeoutMs=<ms>`.
  - Expose optional per-call `timeoutMs` (`integer`, `minimum: 500`, `maximum: 300000`) in MCP `tools/list` schema for `grep` and wire it in `mcp.rs::parse_grep_args`.
  - Expose optional `--timeout-ms <MS>` flag in CLI `hashline grep` (`cli.rs` / `main.rs`).
  - Effective timeout precedence: per-call `timeoutMs` / `--timeout-ms` if supplied, otherwise `config.grep_timeout_ms` (default `10_000` ms); user-supplied MCP/CLI values MUST be clamped to `500..=300_000` ms (while the internal Rust `GrepRequest.timeout_ms` honors any explicit `Duration` so unit tests can verify fast timeouts deterministically).
- **REQ-P14 (Fine-Grained Timeout & Cooperative Cancellation in `grep.rs`):**
  - Support an optional cooperative cancellation flag (`AtomicBool`) during `execute_grep` (e.g., via `execute_grep_with_cancel` or a non-breaking field/parameter).
  - Check BOTH `Instant::now() > deadline` and the cancellation flag across every potentially long-running loop:
    1. Directory traversal (`WalkBuilder` entry loop).
    2. Per-file iteration loop (`for file_path in candidate_files`).
    3. Single-file `grep-searcher` `Sink` callbacks (`HitCollector::matched` / `HitCollector::context`), returning `Ok(false)` to abort `grep-searcher` immediately on timeout or cancellation (checked periodically to avoid hot-loop overhead while interrupting broad patterns like `.*` promptly).
    4. Post-search line re-verification (`tf.lines` regex scan) and row-rendering loops.
  - On timeout, return `Err(HashlineError::new(ErrorCode::GrepTimeout, ...))` with a clear duration label (displaying ms or fractional seconds cleanly so sub-second timeouts never format as `"0 seconds"`).
  - On cancellation, return `Err(HashlineError::new(ErrorCode::OpAborted, ...))` immediately without marking partial rows from the aborted file as served.
- **REQ-P15 (Non-Blocking MCP Stdio Loop & `notifications/cancelled` Compliance):**
  - Refactor `mcp.rs::run_stdio` so reading from `stdin` never blocks on in-flight tool execution:
    - Track active requests in a concurrent map keyed by canonical JSON-RPC `id` (supporting both integer and string IDs) → `Arc<AtomicBool>` cancellation token.
    - Dispatch `tools/call` execution onto `tokio::task::spawn_blocking` (passing the cancellation token to `grep`) and serialize JSON-RPC responses to `stdout` cleanly (newline-delimited, never interleaved).
    - Keep control messages (`notifications/cancelled`, `ping`) responsive while a heavy `grep` is running.
    - When `method == "notifications/cancelled"` arrives with `params.requestId`, look up the matching active request, set its `AtomicBool` to `true`, and log the cancellation (plus optional `params.reason`) via `log_diag`. Unknown or already-completed `requestId`s MUST be ignored cleanly without emitting an error or stdout output.
    - Per MCP 2025-03-26 specification: when an in-flight request has been cancelled via `notifications/cancelled`, log the internal `E_OP_ABORTED` outcome via `log_diag` and **suppress** writing any JSON-RPC response for that `requestId` to `stdout`.
    - Always remove completed/timed-out/cancelled request IDs from the active cancellation map so memory does not grow over long sessions.

### 3. Configurable `autoReadAll` Byte Budget (`config.rs`, `auto_read_all.rs`, `lib.rs`)
Refines [spec/0003](./0003-hashline-edit-agent-tool.md) **REQ-H02**.

- **REQ-P16 (`autoReadAllMaxBytes` Config Field & Mode Budget Scaling):**
  - Add `autoReadAllMaxBytes` (`auto_read_all_max_bytes: Option<usize>`, default `None`) to `Config` in `config.rs` with `#[serde(default)]`.
  - In `Config::clamp()`, when `auto_read_all_max_bytes` is `Some(bytes)`, clamp `bytes` to `[204_800, 2_097_152]` (`200 * 1024..=2 * 1024 * 1024`, i.e., 200 KiB – 2 MiB).
  - Support updating via `hashline config --set autoReadAllMaxBytes=<bytes>` and clearing back to mode defaults via `hashline config --set autoReadAllMaxBytes=default` (also accepting `none`, `null`, or empty value) in `lib.rs::apply_config_setting`.
  - In `auto_read_all.rs::build_auto_read_all_injection`:
    - When `auto_read_all_max_bytes` is `None`, preserve backward-compatible defaults: `DEFAULT_OUTLINE_BUDGET_BYTES` (`512 KiB`) for `AutoReadAllMode::Outline` and `FULL_MODE_MAX_BYTES` (`2 MiB`) for `AutoReadAllMode::Full`.
    - When `auto_read_all_max_bytes` is `Some(bytes)`, use the clamped `bytes` value as `total_budget` for BOTH `Outline` and `Full` modes.
    - Derive `per_dir_cap = (total_budget * 2) / 5` (40% top-level directory fairness cap) from the effective `total_budget`.

## Solution

All three enhancements stay inside `crates/hashline-cli` with zero new external crates (reusing existing `xxhash-rust`, `tokio`, `rusqlite`, and `grep-searcher`):

1. **64-Bit xxHash64 & Store v8 Upgrade (`hasher.rs`, `store.rs`, `registry.rs`, `fs_util.rs`):**
   - Switch `xxhash-rust` feature to `["xxh64"]`, change checksum signatures to `u64`, cast `as i64`/`as u64` across SQLite `INTEGER` bindings, bump `STORE_VERSION` to `"8"`, and add a `hash_bits: Option<u8>` (expecting `Some(64)`) version tag to `SidecarEvent::Allocate` so legacy 32-bit sidecars are skipped safely on replay.
2. **Cancel-Aware `grep` & Async-Dispatched MCP Stdio (`grep.rs`, `mcp.rs`, `config.rs`, `cli.rs`, `main.rs`):**
   - Extend `HitCollector` with deadline + `Option<&AtomicBool>` abort checks (returning `Ok(false)` and recording abort reason so `execute_grep` translates it directly into `ErrorCode::GrepTimeout` or `ErrorCode::OpAborted`), plus checks in directory walk, file loop, and `tf.lines` re-verification.
   - Wrap `McpServer` in `Arc<McpServer>` inside `run_stdio`, maintain an `Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>` in-flight map (canonicalizing JSON-RPC `id` keys), send outgoing JSON-RPC frames over an `mpsc` writer task so `stdout` framing stays atomic, and run blocking tool invocations on `spawn_blocking` (keeping `handle_raw_message` available for synchronous unit tests while exposing async/stdio cancellation support cleanly).
3. **Configurable `autoReadAll` Budget (`config.rs`, `lib.rs`, `auto_read_all.rs`):**
   - Add `auto_read_all_max_bytes: Option<usize>` (clamped to `200 KiB..=2 MiB`) and `grep_timeout_ms: u64` (default `10_000`, clamped to `500..=300_000`) to `Config`, wire both into `apply_config_setting`, and resolve `total_budget` in `build_auto_read_all_injection` from `auto_read_all_max_bytes.unwrap_or(mode_default)`.

### Seams

| Seam | Connects | Expects | Provides |
| --- | --- | --- | --- |
| 64-Bit Checksum Contract | `hasher.rs` → `fs_util.rs`, `registry.rs`, `store.rs`, `edit.rs`, `batch.rs`, `copy_move.rs`, `undo.rs` | Canonicalized UTF-8 line or raw file bytes | Deterministic `u64` xxHash64 checksums persisted bit-exact in SQLite v8 (`as i64`/`as u64`) and versioned JSONL sidecars |
| Grep Timeout & Cancel Boundary | `mcp.rs` / `main.rs` → `grep.rs` | `GrepRequest` (effective `timeout_ms`) + optional `Arc<AtomicBool>` cancel flag | Bounded search across walk, `Sink`, file, and re-verify loops returning `Ok(ToolOutput)`, `Err(GrepTimeout)`, or `Err(OpAborted)` |
| MCP Async Request & Cancellation Registry | `mcp.rs::run_stdio` stdin reader ↔ `spawn_blocking` tool workers & stdout writer | JSON-RPC requests (`tools/call`, `ping`, etc.) and `notifications/cancelled` (`params.requestId`) | Immediate cancel propagation to in-flight workers, atomic single-line JSON-RPC stdout writes, and MCP 2025-03-26 response suppression for cancelled requests |
| Config Budget & Timeout Contract | `config.rs` / `lib.rs` (`config.json` & `hashline config --set`) → `auto_read_all.rs`, `mcp.rs`, `main.rs` | `grepTimeoutMs` (`500..=300_000`, default `10_000`) and `autoReadAllMaxBytes` (`Option<usize>`, clamped `200 KiB..=2 MiB`) | Validated, clamped runtime limits with backward-compatible defaults when omitted |

## End-to-End Tests

### 1. Seamless Upgrade from SQLite v7 (xxHash32) to v8 (xxHash64)
- **Given:** A state directory containing a legacy SQLite `hash-store.sqlite` with `meta(key='version', value='7')`, populated `snapshots` and `undo_history` tables (32-bit hashes), plus a legacy unversioned `sessions/cli-default.registry.jsonl` containing 32-bit `checksums`.
- **When:** `HashlineEngine::open` initializes against that state directory, executes `read`, `replace`, and `undo_last_change`, and persists high-bit `u64` checksums (`> i64::MAX`).
- **Then:** `meta.version` upgrades to `"8"`, legacy v7 snapshots/undo rows are cleared automatically, legacy unversioned sidecar events are ignored safely, high-bit `u64` hashes roundtrip identically through SQLite, and subsequent `read` / `replace` / `undo_last_change` operations succeed cleanly across restart.

### 2. Configurable `grep` Timeout via Config, MCP, and CLI
- **Given:** A workspace populated with enough files/lines to exceed a short timeout (or a slow regex scan).
- **When:** (a) `hashline config --set grepTimeoutMs=500` is persisted and `grep` runs without per-call override; (b) MCP `tools/call` `grep` supplies `timeoutMs: 500` (and out-of-range values like `10` or `999999`); (c) CLI `hashline grep --timeout-ms 500` runs; (d) unit/integration test executes `grep` with a tight deadline hitting both walk and in-file `Sink` checks.
- **Then:** Config values and MCP/CLI overrides clamp cleanly to `500..=300_000` ms, per-call override takes precedence over `config.json`, timed-out searches terminate promptly with `isError: true` and `E_GREP_TIMEOUT` (with non-zero duration formatting), and the MCP stdio session remains healthy for subsequent requests.

### 3. Live MCP `notifications/cancelled` Aborts In-Flight `grep` Without Stalling Stdio
- **Given:** A running `hashline mcp` subprocess pointed at a workspace with a heavy search workload.
- **When:** Client sends a `tools/call` `grep` request (`id: 42`), immediately followed by `{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":42,"reason":"user cancelled"}}` and a follow-up `{"jsonrpc":"2.0","id":43,"method":"ping"}`.
- **Then:** The server does not block reading stdin, signals cancellation to the running `grep` (aborted internally with `E_OP_ABORTED` and recorded in diagnostic log), suppresses any stdout JSON-RPC response for `id: 42` per MCP 2025-03-26, and promptly returns `{}` for `ping` (`id: 43`).

### 4. Configurable `autoReadAllMaxBytes` Across `outline` and `full` Modes
- **Given:** A git-initialized workspace with multiple top-level directories and source files totaling > 300 KiB.
- **When:** `build_auto_read_all_injection` runs with: (a) `autoReadAllMaxBytes` unset (`None`) in `outline` and `full` modes; (b) `hashline config --set autoReadAllMaxBytes=204800` (200 KiB) in both modes; (c) out-of-bounds values (`1024` and `10_000_000`); (d) `hashline config --set autoReadAllMaxBytes=default`.
- **Then:** (a) Unset preserves `512 KiB` (`outline`) and `2 MiB` (`full`) budgets; (b) explicit `204800` caps total attached output to 200 KiB and scales per-directory cap to 40% (`81_920` bytes) with overflow listed under `[Not attached due to budget: ...]`; (c) out-of-bounds values clamp to `204_800` and `2_097_152`; (d) `default` restores `None`.

## Decisions

- **Choice:** Expose `grep` timeout via BOTH `config.json` (`grepTimeoutMs`, default `10_000`, clamped `500..=300_000`) AND optional per-call MCP `grep` parameter `timeoutMs` / CLI `--timeout-ms` (per-call overrides config).
  - **Reason/source:** User selection (Round 1 A1). Allows persistent workspace/host tuning while letting models or scripts tighten or relax individual heavy queries without editing global config.
- **Choice:** On MCP `notifications/cancelled`, suppress the stdout JSON-RPC response for the cancelled `requestId` per MCP 2025-03-26 while returning `ErrorCode::OpAborted` internally from `execute_grep` and logging the abort via `log_diag`.
  - **Reason/source:** User selection (Round 1 A2). Complies with MCP 2025-03-26 transport expectations (preventing protocol warnings on clients that drop cancelled request IDs) while exercising `ErrorCode::OpAborted` cleanly inside the Rust engine and diagnostics.
- **Choice:** Expose `autoReadAllMaxBytes` as `Option<usize>` (default `None` → preserves `outline` `512 KiB` / `full` `2 MiB` defaults; when set, clamped to `200 KiB..=2 MiB` and applied uniformly to both modes with 40% per-directory fairness scaling).
  - **Reason/source:** User selection (Round 1 A3). Preserves 100% backward compatibility for existing `config.json` files while giving users direct byte-budget control across model context sizes.
- **Choice:** Publish as incremental spec `0005` + 3 independent tickets, and update `CONTEXT.md` (`HashlineEdit` concept: `xxHash32` → `xxHash64`) while leaving `ADR-0003` untouched as historical record.
  - **Reason/source:** User selection (Round 1 A4). Matches the incremental P0 precedent (`spec/0004`) and keeps project glossary accurate without rewriting historical ADR text.

### Explicit Assumptions (Reversible)
- **Session seed hash:** `registry.rs::AnchorRegistry::new` switches its initial cursor hash from `xxh32` to `xxh64` so the `xxh32` crate feature can be removed cleanly without keeping dual hash implementations.
- **Sidecar backward compatibility:** Legacy unversioned `SidecarEvent::Allocate` lines in `sessions/*.registry.jsonl` are skipped on replay once `hash_bits: 64` is required; because SQLite v8 also clears snapshots on upgrade, active sessions smoothly re-mint fresh anchors on next `read`.
- **MCP concurrency for mutating tools:** While `run_stdio` dispatches `tools/call` onto `spawn_blocking` so `stdin` stays non-blocking for `notifications/cancelled` and `ping`, mutating edit tools remain serialized or guarded by engine locks so concurrent tool calls cannot interleave file/registry mutations unpredictably.
- **Per-call `timeoutMs` test hook:** Clamping (`500..=300_000` ms) is enforced at the `Config::clamp()`, MCP parser, and CLI parser boundaries; internal Rust `GrepRequest.timeout_ms` accepts arbitrary `u64` durations so unit tests can assert `GrepTimeout` in milliseconds without slow sleeps.

## Test Plan

- **Unit tests (`crates/hashline-cli/src/`):**
  - `hasher.rs`: 64-bit `line_checksum` and `content_checksum` determinism, canonicalization invariants, and 500-byte UTF-8 truncation boundary.
  - `store.rs`: v7→v8 auto-migration clearing `snapshots` and `undo_history`, high-bit `u64` (`u64::MAX`, `1u64 << 63 | ...`) lossless roundtrip through SQLite `INTEGER` and JSON arrays.
  - `registry.rs`: legacy unversioned sidecar `Allocate` event skipped cleanly; v8 (`hash_bits: 64`) sidecar replayed faithfully.
  - `grep.rs`: inner `HitCollector::matched` timeout (`E_GREP_TIMEOUT`), sub-second duration formatting, and cooperative `AtomicBool` cancellation (`E_OP_ABORTED`) across walk and in-file scan loops.
  - `config.rs` & `lib.rs`: `grepTimeoutMs` and `autoReadAllMaxBytes` serde defaults, clamping (`500..=300_000` and `204_800..=2_097_152`), and `update_config_kv` (`=default`/`=none`/`=null` clearing).
  - `auto_read_all.rs`: unset mode defaults (`512 KiB` vs `2 MiB`), explicit `autoReadAllMaxBytes` override in both `outline` and `full` modes, and proportional 40% `per_dir_cap` scaling.
- **Integration tests (`crates/hashline-cli/tests/mcp_e2e.rs`, `cli_and_install_e2e.rs`):**
  - End-to-end `hashline mcp` subprocess tests for `grep` `timeoutMs` schema & timeout error, live `notifications/cancelled` suppressing stdout response while keeping `ping` responsive, and CLI `hashline grep --timeout-ms` / `hashline config --set`.
  - Full crate verification: `cargo test -p hashline-cli` and `cargo clippy -p hashline-cli --all-targets`.

## Out of Scope

- Rewriting or superseding historical text in [ADR-0003](../adr/0003-rust-native-hashline-engine-and-mcp-batch-write-parity.md) (authorized update is scoped to `CONTEXT.md` only).
- Adding cancellation tokens to non-`grep` fast file operations (`read`, `replace`, `insert`, `batch`, `write`, `undo_last_change`) beyond checking whether a request was cancelled before emitting a response.
- Dynamic host context-window auto-detection over MCP (explicitly replaced by configurable `autoReadAllMaxBytes`).
- Changing the 5-character anchor table format, allocation stride (`836,286`), or `LINE_HASH_WINDOW_BYTES` (500 bytes).
