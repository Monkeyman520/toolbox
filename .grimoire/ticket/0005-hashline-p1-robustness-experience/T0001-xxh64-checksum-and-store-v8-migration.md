# Upgrade Checksums from xxHash32 to xxHash64 & SQLite Store v8 Migration

**Ticket ID:** T0001
**Source:** [0005-hashline-p1-robustness-experience.md](../../spec/0005-hashline-p1-robustness-experience.md) (`REQ-P11`, `REQ-P12`; amending [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) `REQ-A02`, `REQ-A05`)
**Status:** Done

## Goal

Eliminate 32-bit checksum collision risk in large repositories and long sessions by upgrading `line_checksum` and `content_checksum` (plus session cursor seeding) from `xxh32` (`u32`) to `xxh64` (`u64`), backed by a lossless SQLite `STORE_VERSION` `"7"` → `"8"` auto-rebuild and versioned session sidecar replay.

## Affected Surfaces

- `crates/hashline-cli/Cargo.toml` (`xxhash-rust` feature `xxh32` → `xxh64`)
- `crates/hashline-cli/src/hasher.rs` (`line_checksum -> u64`, `content_checksum -> u64`)
- `crates/hashline-cli/src/store.rs` (`STORE_VERSION = "8"`, `u64` snapshot/undo records, bit-preserving `as i64`/`as u64` SQLite `INTEGER` roundtrip, JSON `Vec<u64>`)
- `crates/hashline-cli/src/registry.rs` (`xxh64` cursor seed, `u64` checksums/served map, versioned `SidecarEvent::Allocate`)
- `crates/hashline-cli/src/fs_util.rs` (`FileFingerprint.content_hash: u64`) and callers (`edit.rs`, `batch.rs`, `copy_move.rs`, `undo.rs`) where checksum types flow

## Approach

- Update `crates/hashline-cli/Cargo.toml` to enable `xxhash-rust = { version = "0.8", features = ["xxh64"] }`.
- In `hasher.rs`, switch to `xxhash_rust::xxh64::xxh64` with `XXH64_SEED: u64 = 0`, returning `u64` from `line_checksum` and `content_checksum` while keeping `canonicalize_line` and `hash_source` (`LINE_HASH_WINDOW_BYTES = 500`) identical.
- In `fs_util.rs`, `store.rs`, and `registry.rs`, widen `content_hash`, `post_hash`, `checksums`, `pre_checksums`, `served`, and method signatures (`ensure_file_anchors`, `commit_edited_spans`, `restore_anchors`, `is_line_served_with_checksum`, `save_snapshot`) from `u32` to `u64`.
- In `store.rs`, bump `STORE_VERSION` from `"7"` to `"8"`. Ensure `content_hash` and `post_hash` bind via `as i64` and read back via `as u64` so full 64-bit hashes (including values `> i64::MAX`) never trigger `rusqlite` integer-overflow errors.
- In `registry.rs`:
  - Replace the `xxh32` cursor seed call in `AnchorRegistry::new` with `xxh64`.
  - Add a version marker (e.g., `hash_bits: Option<u8>` serialized as `Some(64)`) to `SidecarEvent::Allocate`, and skip any replayed `Allocate` event whose `hash_bits != Some(64)` so legacy 32-bit sidecars do not poison upgraded sessions.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** None.
- **Coordination risks:** No source-file overlap with `T0003`, and minimal/no source-file overlap with `T0002` (callers in `grep.rs` and `auto_read_all.rs` pass `tf.fingerprint.content_hash` directly via type inference). Append any E2E migration tests at the end of `crates/hashline-cli/tests/mcp_e2e.rs`.

## Acceptance

- [ ] `crates/hashline-cli/Cargo.toml` uses `xxhash-rust` feature `xxh64` (with `xxh32` removed) and compiles cleanly with zero unused-import warnings.
- [ ] `hasher::line_checksum` and `hasher::content_checksum` return `u64` `xxh64` digests while preserving `\r` stripping, trailing-whitespace trimming, and 500-byte UTF-8 boundary truncation.
- [ ] Opening an existing SQLite v7 store (`meta.version = '7'`) containing populated `snapshots` and `undo_history` automatically clears both tables and upgrades `meta.version` to `'8'`.
- [ ] Saving and reloading `FileSnapshotRecord` and `UndoRecord` with high-bit `u64` values (e.g. `u64::MAX`, `0xF000_0000_0000_0001`) succeeds and roundtrips bit-identically.
- [ ] Replaying a legacy unversioned `sessions/<key>.registry.jsonl` containing 32-bit `Allocate` entries ignores the stale entries cleanly, while newly written 64-bit sidecar entries replay faithfully across restarts.
- [ ] `cargo test -p hashline-cli` and `cargo clippy -p hashline-cli --all-targets` pass with zero warnings.

## Out of Scope

- Changing the 5-character anchor table, allocation stride (`836,286`), or `LINE_HASH_WINDOW_BYTES` (500 bytes).
- Editing `ADR-0003` (historical record; `CONTEXT.md` is already updated).
