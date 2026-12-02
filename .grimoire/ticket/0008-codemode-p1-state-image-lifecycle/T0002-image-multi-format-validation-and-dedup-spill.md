# Multi-Format `image()`, Magic-Byte Validation & Deduped Temp Spill

**Ticket ID:** T0002
**Source:** [0008-codemode-p1-state-image-lifecycle.md](../../spec/0008-codemode-p1-state-image-lifecycle.md) (`REQ-P1-05`, `REQ-P1-06`, `REQ-P1-07`, `REQ-P1-08`)
**Status:** Done

## Goal

Upgrade `image()` in `codemode-cli` to accept all 5 canonical input formats plus the legacy 2-argument `(base64, mimeType)` form, enforce strict base64 decoding and byte-level magic-header MIME identification (`PNG`/`JPEG`/`GIF`/`WebP`, ignoring spoofed MIME and rejecting `http(s)://` with JS `TypeError`), spill all emitted images to content-deduped SHA-256 temporary files with graceful degradation, and emit `[Image saved to <path> (<mime>, <size>)]` immediately before each MCP image block.

## Affected Surfaces

- `crates/codemode-cli/Cargo.toml`: Add `sha2.workspace = true`.
- `crates/codemode-cli/src/sandbox.rs`: Upgrade `OutputBlock::Image` metadata (`saved_path`, `save_error`, `byte_length`), rewrite `handle_emit_image` for all 6 input forms + magic-byte validation + SHA-256 content-addressed temp spill, and return `TypeError` envelopes on invalid inputs.
- `crates/codemode-cli/src/host_tools.rs`: Reuse `detect_image_mime` (and add a helper for MIME-to-extension mapping if helpful).
- `crates/codemode-cli/src/mcp.rs`: Emit `[Image saved to <path> (<mime>, <human-size>)]` (or `[Image could not be saved: <reason>]`) text block immediately before each `{ "type": "image", "data", "mimeType" }` content block.
- `crates/codemode-cli/src/lib.rs`: Update plain-text `codemode exec` image output line to display saved path (or save error) and byte size alongside MIME type.

## Approach

- Dispatch `handle_emit_image` across:
  1. String starting with `http://` or `https://` (case-insensitive) → reject with `TypeError` ("remote image URLs are not supported").
  2. String starting with `data:` (case-insensitive) → parse `data:<meta>;base64,<payload>` (reject non-base64 `data:` URIs with `TypeError`).
  3. Object containing `image_url` string → apply the exact same `data:` URI parsing and `http(s)://` / non-data rejection (`TypeError`).
  4. Object `{ type: "image", data, mimeType? }` → extract `data` string.
  5. Object `{ kind: "image", data_base64, mime_type? }` (or legacy `{ data_base64, mime_type? }`) → extract `data_base64` string.
  6. Legacy 2-argument call `(string, mimeType)` when `mimeType` is provided and input is not a `data:`/`http(s)://` URL → treat string as base64 payload (ignoring declared `mimeType`).
  7. Any other string (without 2nd arg) → load local file via `host_tools::read_file` (preserving `--restrict-root` containment); convert non-image / invalid file errors into `TypeError` (or preserve I/O / root-restriction errors clearly).
- For every base64 payload: strip ASCII whitespace (`' '`, `'\t'`, `'\r'`, `'\n'`), decode strictly via `BASE64_STANDARD`, verify magic bytes via `host_tools::detect_image_mime(&bytes)` (`image/png`, `image/jpeg`, `image/gif`, `image/webp`), reject anything else with `TypeError`, and canonicalize output base64 to whitespace-free standard encoding.
- For every validated image byte slice (including local file paths per Decision A2): compute SHA-256 hex digest, derive deterministic path `<temp_dir>/codemode-image-<sha256[..16]>.<ext>`, skip write if the file already exists (dedup), otherwise write atomically (temp file + rename or `create_new` avoiding race errors on concurrent identical writes). On write failure, record `save_error` and keep the image block intact.
- Format human-readable byte size (`B`, `KiB`, `MiB`) cleanly for `[Image saved to <path> (<mime>, <size>)]`.

## Dependencies and Coordination

- **Blocked by:** `T0001` (uses the typed `TypeError` host-bridge envelope introduced in `T0001`).
- **Blocks:** `T0004` (syncs expanded `image()` type signature in `dts.rs`/plugin docs and adds subprocess MCP E2E verification).
- **Coordination risks:** Shared edits in `sandbox.rs`, `mcp.rs`, and `lib.rs` with `T0003`; keep changes scoped to `OutputBlock::Image`, `handle_emit_image`, and MCP/CLI image rendering.

## Acceptance

- [ ] `image()` succeeds for all 6 input forms: `data:image/png;base64,...`, `{ image_url: "data:..." }`, `{ type: "image", data, mimeType }`, `ReadResult` image object, local file path, and legacy `image(base64, mimeType)`.
- [ ] Base64 strings with embedded newlines/spaces decode cleanly; real MIME is detected from bytes (`PNG`/`JPEG`/`GIF`/`WebP`) even when declared MIME is spoofed (e.g., `data:image/jpeg;base64,<png>` emits `image/png`).
- [ ] Passing `http://...`, `https://...`, `{ image_url: "https://..." }`, corrupt base64, or base64-encoded non-image bytes throws a genuine JS `TypeError` (`err instanceof TypeError`).
- [ ] All emitted images (including local path inputs) are written to OS temp dir with SHA-256 deduplication (emitting identical bytes twice reuses the same path without duplicate files).
- [ ] MCP `tools/call` responses place `[Image saved to <path> (<mime>, <size>)]` immediately before each `{ "type": "image", "data", "mimeType" }` block; when temp spill fails (simulated via unwritable spill dir in unit tests), MCP emits `[Image could not be saved: <reason>]` and still preserves the `{ "type": "image", ... }` block.
- [ ] `cargo test -p codemode-cli` passes with unit tests covering all input forms, magic-byte formats, spoofing rejection, dedup, and spill failure degradation.

## Out of Scope

- Fetching remote images over `http://` or `https://`.
- Supporting non-PNG/JPEG/GIF/WebP formats (SVG, BMP, TIFF, HEIC).
- `.d.ts` / plugin docs updates and full MCP subprocess E2E suite (`T0004`).
