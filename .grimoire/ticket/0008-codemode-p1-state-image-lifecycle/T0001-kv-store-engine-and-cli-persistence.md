# KV Store Engine, Typed Bridge Errors & Atomic JSON Persistence

**Ticket ID:** T0001
**Source:** [0008-codemode-p1-state-image-lifecycle.md](../../spec/0008-codemode-p1-state-image-lifecycle.md) (`REQ-P1-01`, `REQ-P1-02`, `REQ-P1-03`, `REQ-P1-04`, `REQ-P1-07`)
**Status:** Done

## Goal

Provide synchronous cross-call `store(key, value)` / `load(key)` state inside QuickJS with copy-on-read semantics, Pi-parity size caps (`262_144` single value / `1_048_576` total chars throwing `RangeError`), typed host-bridge JS errors (`TypeError` / `RangeError` / `Error`), atomic commit-on-success with concurrent delta merge, and optional single-file atomic JSON persistence across `codemode mcp` and `codemode exec`.

## Affected Surfaces

- `crates/codemode-cli/src/store.rs` (new): `StoreBackend`, `StoreSession`, `StoreWrites`, size enforcement, delta merge, and atomic JSON file load/save.
- `crates/codemode-cli/src/sandbox.rs`: Typed host-bridge error envelope (`errorType`), synchronous `__cm_store_get`/`__cm_store_set`/`__cm_store_delete` bindings, locked-down `globalThis.store` & `globalThis.load`, `ExecuteRequest.store`, and atomic commit strictly on `ok == true`.
- `crates/codemode-cli/src/cli.rs`: `--store-file <path>` flag on `ExecArgs` and `McpArgs` (with `CODEMODE_STORE_FILE` fallback).
- `crates/codemode-cli/src/lib.rs`: Expose `pub mod store;` and wire `--store-file` / `CODEMODE_STORE_FILE` into `run_exec`.
- `crates/codemode-cli/src/mcp.rs`: Hold `Arc<StoreBackend>` in `McpServerConfig` (in-memory by default, JSON-file-backed when configured) and pass it into each `sandbox::execute` request.

## Approach

- Implement `StoreBackend` around an `Arc<Mutex<BTreeMap<String, String>>>` plus optional `PathBuf`. Store canonical JSON strings per key so character-count accounting (`key.encode_utf16().count() + value_json.encode_utf16().count()`) matches JS `.length` and Pi limits exactly.
- Provide `StoreBackend::open(path: Option<PathBuf>)` (loading existing JSON file if present, failing explicitly on corrupt/unreadable JSON, and initializing empty when missing) and `StoreBackend::snapshot() -> StoreSession`.
- Track per-execution mutations in `StoreSession` (`snapshot` + `writes: { set, delete }`) so `load()` sees prior `store()` calls within the same script immediately while leaving `StoreBackend` untouched until commit.
- On `StoreBackend::commit(writes)`: acquire the backend mutex; if file-backed, reload current on-disk JSON (if present) and merge the `{ set, delete }` delta (last-writer-wins per key); re-verify total size ≤ `1_048_576` chars before mutating memory or atomically writing a sibling temp file + renaming into place (creating missing parent dirs on first write).
- Extend `err_envelope` in `sandbox.rs` to support `error_type: "Error" | "TypeError" | "RangeError"`, mapping in the JS prelude to captured `_Error` / `_TypeError` / `_RangeError` intrinsics.
- Implement `globalThis.store(key, value)` and `globalThis.load(key)` in the JS prelude using captured `_jsonStringify` / `_jsonParse`:
  - Reject non-string `key` with `_TypeError`.
  - If `value === undefined`, call `_storeDelete(key)`.
  - Otherwise stringify with `_jsonStringify(value)`; if `JSON.stringify` throws (circular/`BigInt`) or returns `undefined` (top-level `function`/`symbol`), throw `_TypeError`; otherwise call `_storeSet(key, json)`.
  - `load(key)` calls `_storeGet(key)` and parses via `_jsonParse` so every caller gets an isolated clone.
- Commit staged writes in `sandbox::execute` only when `ok == true` (including clean `exit()`). If post-merge commit fails (e.g., concurrent 1 MiB overflow or file write error), mark `ok = false` with the appropriate `StructuredError` (`RangeError` / `Sandbox`) and leave the persisted store untouched.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** `T0002` (consumes typed host-bridge error envelope for `TypeError` rejections), `T0004` (documents `store`/`load` and runs concurrent MCP E2E tests).
- **Coordination risks:** `sandbox.rs` and `mcp.rs` are also touched by `T0002` and `T0003`; keep `ExecuteRequest` and `McpServerConfig` field additions clean and well-typed.

## Acceptance

- [ ] Calling `store("cursor", { page: 2 })` in call 1 and `load("cursor")` in call 2 (both in-memory MCP and `codemode exec --store-file`) returns `{ page: 2 }`, and mutating the object returned by `load("cursor")` does not mutate subsequent `load("cursor")` results.
- [ ] `store("cursor", undefined)` removes the key (immediately observable within the same script and persisted on success).
- [ ] A script that calls `store("bad", 1)` and then throws, times out, or is aborted leaves the existing store completely untouched (`load("bad") === undefined`).
- [ ] A script that calls `store("ok_exit", 42); exit();` commits `"ok_exit"` atomically.
- [ ] Exceeding `262_144` chars for a single JSON value or `1_048_576` chars total throws a JS `RangeError` (`err instanceof RangeError`) advising against storing large data/images, leaving staged keys intact.
- [ ] Non-string keys, circular objects, `BigInt`, and top-level functions/symbols throw JS `TypeError` (`err instanceof TypeError`) without deleting existing keys.
- [ ] Concurrent delta commits preserve disjoint keys written by sibling scripts and reject merges that would exceed `1_048_576` chars without corrupting the store.
- [ ] `--store-file <path>` takes precedence over `CODEMODE_STORE_FILE`; atomic temp+rename writes survive process restart, and malformed store files surface an explicit error rather than silently wiping data.
- [ ] `cargo test -p codemode-cli` passes with unit tests covering all store invariants.

## Out of Scope

- SQLite storage backend (`rusqlite`).
- `image()` multi-format parsing/spill (`T0002`), cancellation reaping (`T0003`), FIFO concurrency admission (`T0004`), and plugin `.d.ts`/`SKILL.md` updates (`T0004`).
