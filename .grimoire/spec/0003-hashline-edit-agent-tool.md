# Hash-Anchored Agent Editing Tool & Multi-Host / Antigravity Plugin (`hashline`)

**Spec ID:** 0003
**Status:** Implemented (amended/refined by [0004-hashline-p0-usability-fidelity.md](./0004-hashline-p0-usability-fidelity.md))
**Date:** 2026-12-01
**Sources:** User request (`/grimoire-refine`) and settled decisions (Round 1 A1–A4); [ADR-0001](../adr/0001-rust-embedded-quickjs-codemode-distribution.md), [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md), [ADR-0003](../adr/0003-rust-native-hashline-engine-and-mcp-batch-write-parity.md), [ADR-0004](../adr/0004-multi-host-agent-distribution-and-antigravity-surface-parity.md); `npm:pi-hashline-edit-pro@7.2.1` verified package specification; Antigravity official docs (`antigravity.google/docs/{plugins,mcp,hooks}.md`, `agy-customizations/docs/{plugins,mcp_servers,hooks}.md`); `d:\work\toolbox\Cargo.toml`.

## Requirements

### 1. Workspace Integration & Standalone CLI
- **REQ-D01 (Zero-Dependency Rust Workspace Member):** Add a new Rust crate `crates/hashline-cli` to the `d:\work\toolbox` Cargo Workspace (root `Cargo.toml`), producing a standalone, zero-runtime-dependency cross-platform binary `hashline` (`hashline.exe` on Windows) targeting Linux, Windows, and macOS ([ADR-0003](../adr/0003-rust-native-hashline-engine-and-mcp-batch-write-parity.md)). No external Node.js, Bun, Python, system SQLite, or external `rg` binary may be required at runtime.
- **REQ-D02 (Standalone CLI Mode):** The `hashline` binary MUST expose ergonomic CLI subcommands usable directly from shells, scripts, and non-MCP agents:
  - Core operations: `read`, `outline`, `replace`, `replace-match`, `insert`, `copy`, `move`, `grep`, `write`, `batch`, `undo` (supporting `--json` structured output and `--session <key>` for deterministic CLI anchor sessions).
  - Administration & state: `config` (inspect/set persistent settings), `clear-anchors` (clear a session's anchor ownership).
  - Agent host integration: `mcp` (Stdio MCP server), `hook pre-tool-use`, `hook session-start`, `install`, `uninstall`, and `print-config`.

### 2. Anchor Identity, Checksums & Persistent State (`pi-hashline-edit-pro` v7.2.1 Parity)
- **REQ-A01 (Allocated 5-Char Tokenizer-Friendly Anchors):** Embed the curated MIT-licensed 1,353,139-entry 5-character lowercase anchor table (compressed inside the binary). Anchors MUST be allocated exclusively per line per session via coprime stride (`836,286`) table walks seeded per session/process—never derived from line content—so byte-identical lines never share an anchor and cross-session anchors are rejected with `[E_STALE_ANCHOR]`.
- **REQ-A02 (Canonicalized Line Checksums):** Compute per-line content checksums using xxHash32 over the first 500 bytes of each line after stripping carriage returns (`\r`) and trimming trailing whitespace, ensuring stability across trailing-whitespace/CRLF save cycles.
- **REQ-A03 (Positional Survival Across Edits):** Across any edit span, lines outside the edited range keep their allocated anchors unconditionally; unchanged lines inside the span preserve anchors positionally; removed lines free their anchors; genuinely new lines receive freshly minted anchors. A no-op edit leaves the file and all anchors untouched.
- **REQ-A04 (Strict Verification & Zero Fuzzy Matching):** Track served `anchor│content` rows per session (from `read`, `outline`, `grep`, `write` auto-read, post-edit diffs, and `[E_RANGE_STALE]` feedback). Before writing any edit:
  - Unknown, freed, or foreign-session anchors MUST fail with `[E_STALE_ANCHOR]`.
  - Any line in a replaced range whose content changed on disk or was never served MUST fail with `[E_RANGE_STALE]` and return the current range with fresh anchors (capped at 100 lines) for immediate retry without a separate `read` (pure deletions verify only boundary anchors).
  - Never apply fuzzy matching or silent line-number fallbacks.
- **REQ-A05 (Embedded SQLite Store & Sidecar Logs):** Persist per-file anchor snapshots and single-level per-file undo history (including full pre/post-edit content, BOM, and line endings) in an embedded SQLite database (`hash-store.sqlite`, WAL mode, `secure_delete`, `busy_timeout`), with per-session ownership logs under `sessions/<key>.registry.jsonl` and settings in `config.json`.
  - Honor `HASHLINE_DIR` when set (absolute path required; non-empty relative path fails with `[E_CONFIG]`); otherwise use `$XDG_CONFIG_HOME/hashline` (non-Windows) or `~/.config/hashline`.
  - Automatically quarantine corrupt databases (`hash-store.sqlite.corrupt-<timestamp>`) and rebuild cleanly; prune expired undo records older than `undoRetentionDays` (default 30; `0` keeps forever) and stale sidecars on startup.
  - Restrict directory permissions to `0700` and SQLite files to `0600` on POSIX platforms.
- **REQ-A06 (Session Quota & File Limits):** Enforce the 1,353,139-line per-file cap and 100 MB file-size cap (`[E_FILE_TOO_LARGE]`). When the session's 1,353,139-anchor quota is exhausted, reclaim all anchors from the least recently read/edited files and surface `[W_ANCHOR_RECLAIMED]`.

### 3. Full v7.2.1 9-Tool Parity + MCP-Native `write` & `batch`
- **REQ-T01 (`read`):** Accepts `{ path, offset?, limit? }` where `offset` is a 1-based line number or a served 5-char anchor.
  - Returns `anchor│content` rows capped at 2,000 lines and 50 KB with continuation hint (`[Showing lines X-Y of Z. Use offset=<anchor> to continue.]`).
  - Replaces any single row exceeding 50 KB with an anchor-preserving marker (`anchor│[Line N is ... exceeds 50.0KB; content not shown...]`) that remains editable.
  - Returns supported images (JPEG, PNG, GIF, WebP, BMP) as MCP image content blocks; rejects directories, binary files (NUL byte), unsupported image formats, and UTF-16/UTF-32 BOM files with `[E_NOT_TEXT]`.
  - Represents an empty file as a single empty row (`anchor│`); strips BOM for display while preserving it on write; replaces invalid UTF-8 bytes with `U+FFFD` accompanied by a warning.
- **REQ-T02 (`outline`):** Accepts `{ path, depth? }` (`path` may be a file, directory, or glob; `depth` 0–10, default 2).
  - Uses compiled native `tree-sitter` grammars to emit `=== path (language) — N lines ===` headers and editable declaration `anchor│content` rows with `[limit N]` spans and `[N nested]` markers (excluding declarations inside function bodies and excluding leading decorators/annotations from the declaration anchor line).
  - Enforces shared 400-row / 50 KB output budget across files, 200 KB per-file cap, and 400,000 source-line scan cap for directories/globs; clips rows over 200 chars without serving them as editable; falls back to head-and-tail previews with reason notes for unsupported languages, symbol-less files, or syntax errors.
  - Respects `.gitignore` inside git work trees and excludes vendored/generated paths plus `autoReadAllIgnore`.
- **REQ-T03 (`replace`):** Accepts `{ remove_from, remove_to, text, path? }`.
  - Resolves target file from anchor ownership alone (`path` optional unless `requirePath: true`; if supplied, mismatched `path` is rejected).
  - Rejects NUL bytes (`U+0000`) with `[E_BAD_SHAPE]`; preserves edge blank lines on pure deletions (`text: ""`); preserves BOM and original line endings (`\r\n`/`\n`/`\r`).
  - Auto-fixes recoverable input slips with warnings (`[W_BAD_REF]`, `[W_ANCHOR_CASE]`, `[W_INVALID_PATCH]`, `[W_BARE_HASH_PREFIX]`, `[W_BAD_SHAPE]`), or rejects them with `[E_BAD_SHAPE]` when `strictInput: true`.
  - Emits non-blocking informational hints (`[H_RANGE_REVERSED]`, `[H_LITERAL_ESCAPE]`, `[H_UNICODE_LOST]`, `[H_UNICODE_SWAPPED]`, `[H_TRAILING_WHITESPACE]`, `[H_INDENT_MISMATCH]`, `[H_SEPARATOR_MOVED]`, `[H_SEPARATOR_LOST]`).
  - Returns post-edit diff with fresh anchors (`+anchor│` / ` anchor│` live; `-anchor│` dead; default `diffContextLines: 1`, 50 KB / 2,000-line cap) and unified `patch` metadata (skipped when pre+post > 1 MB with `patchTruncated: true`).
- **REQ-T04 (`replace_match`):** Accepts `{ replace_from, replace_to, match, replacement, allowEmbeddedMatch?, path? }`.
  - Replaces every non-overlapping occurrence of single-line `match` within the anchor-bounded range without modifying surrounding characters (`replacement` may span lines and inherits file line endings).
  - Enforces identifier-isolation guard (`[E_MATCH_NOT_ISOLATED]` with line/column, offending rows, and enclosing identifiers; treats Han/Hiragana/Katakana/Hangul as prose) unless `allowEmbeddedMatch: true`.
  - Refuses missing matches with `[E_SUBSTRING_NOT_FOUND]` and returns current `anchor│content` rows (naming the first mismatch column when `match` resembles a single-line rewrite).
- **REQ-T05 (`insert`):** Accepts `{ anchor, direction: "before" | "after", text, path? }`.
  - Inserts lines without removing or altering the anchor line (`text: ""` inserts one blank line); supports seeding an empty file via its empty-line anchor; returns post-edit diff with fresh anchors and saves single-level undo.
- **REQ-T06 (`copy`):** Accepts `{ source_from, source_to, anchor, direction, path? }`.
  - Duplicates a line range within the same file (destination must fall outside the source range, with adjacent self-duplication allowed) or across files; seeds empty destinations; preserves source line endings and destination EOF newline state; verifies boundary anchors while copying interior verbatim; records undo on destination.
- **REQ-T07 (`move`):** Accepts `{ source_from, source_to, anchor, direction, path? }`.
  - Relocates a line range within the same file or across files; rejects in-range same-file destinations; reports `No changes made` for no-op moves; records one undo entry per modified file (two for cross-file moves).
- **REQ-T08 (`grep`):** Accepts `{ pattern, path?, glob?, ignoreCase?, literal?, context?, limit? }` (default `limit: 100`, `context: 0`).
  - Runs in-process via Rust ripgrep-core crates (`grep-regex`, `grep-searcher`, `ignore`), respecting `.gitignore` and always skipping `.git`, binary, image, and oversized files.
  - Emits `=== path ===` headers with `lineNumber:│ anchor│content` hits and `lineNumber-│ anchor│content` context rows that are immediately editable without a separate `read`.
  - Enforces linear-time Rust regex safety (`[E_GREP_FAILED]` on unsupported syntax or invalid glob), 10-second timeout (`[E_GREP_TIMEOUT]`), 2,000-row / 50 KB output cap, 500-byte line fragments preserving anchors, and partial-results notes on unreadable paths.
- **REQ-T09 (`undo_last_change`):** Accepts `{ path }`.
  - Reverts the most recent `replace`, `replace_match`, `insert`, `copy`, `move`, or `batch` on `path`, restoring exact pre-edit bytes (including BOM and line endings) and prior anchors, returning the undo diff.
  - Persists across process/session restarts; refuses externally modified files with `[E_UNDO_STALE]` while retaining the undo record; restores deleted files from pre-edit content; returns `[E_UNDO_NONE]` / `[E_NOT_FOUND]` when no record exists.
- **REQ-T10 (MCP-Native `write`):** Accepts `{ path, content }` ([ADR-0003](../adr/0003-rust-native-hashline-engine-and-mcp-batch-write-parity.md)).
  - Rejects `content` containing copied served rows (`anchor│`, `+anchor│`/`-anchor│`/` anchor│`, or `lineNumber:│ anchor│content`) with `[E_WRITE_HASH_ECHO]` without touching disk.
  - Creates missing parent directories, writes atomically with path-identity check (`[E_PATH_CHANGED]`), clears per-file undo history on success, and appends configurable `autoReadWrite` output (`full` default, `summary`, or `off`).
- **REQ-T11 (MCP-Native Atomic `batch`):** Accepts `{ operations: Array<BatchOp> }` where each op is `replace`, `replace_match`, `insert`, `copy`, or `move` ([ADR-0003](../adr/0003-rust-native-hashline-engine-and-mcp-batch-write-parity.md)).
  - Validates every operation against the pre-batch file state before writing any bytes.
  - Enforces disjoint ranges per file (`[E_BATCH_OVERLAP]`), permitting one `before` + one `after` insertion/copy/cross-file move on the same anchor line (amended by [0004-hashline-p0-usability-fidelity.md](./0004-hashline-p0-usability-fidelity.md) **REQ-P01** to coalesce multiple same-anchor, same-direction `InsertEdge` operations in `operations` array order).
  - Commits atomically per destination file with one combined post-edit diff (carrying fresh anchors) and one single-level undo entry per modified file; aborts unwritten (`[E_OP_ABORTED]`) on file drift or commit failure.
- **REQ-T12 (Structured Result & Error Code Contract):** Every tool returns both concise model-visible text `content` and machine-readable `structuredContent` (`{ ok: true, kind, ... }` or `{ ok: false, kind: "error", error: { code, message } }`, with `isError: true` on failure), preserving upstream `E_*`, `W_*`, and `H_*` diagnostic codes.

### 4. Complete Support for Antigravity App, CLI, and IDE
- **REQ-AG01 (Unified Native Antigravity Plugin Bundle):** Provide `plugins/hashline/` compatible across **Antigravity App**, **Antigravity CLI (`agy`)**, and **Antigravity IDE** ([ADR-0004](../adr/0004-multi-host-agent-distribution-and-antigravity-surface-parity.md)), installable to `~/.gemini/config/plugins/hashline/` (global) or `<workspace>/.agents/plugins/hashline/` (workspace):
  - `plugin.json` (manifest using only supported top-level fields: `name`, `displayName`, `description`, `version`, `suggestedPrompts`).
  - `mcp_config.json` (Stdio MCP server `"hashline"` running `hashline mcp`, with `"eager": true` for core tools so models call them without lazy schema-read round-trips).
  - `hooks.json` strictly at the plugin root (per [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md)), shipped with `"enabled": false` by default.
  - `agents/hashline.md` (strict Custom Agent with `mainAgent: true` and `subagent: true`, tool allowlist pinned to `mcp_hashline_*` tools).
  - `skills/hashline/SKILL.md` (progressive-disclosure `/hashline` runbook, anchor workflow, and error-recovery guide).
  - `rules/AGENTS.md` (default hybrid guidance instructing preference for hashline tools over fragile exact-string edits).
- **REQ-AG02 (Dual-Mode Coexistence & Opt-In Strict Hook):** Default installation runs in **hybrid mode** (`hooks.json` disabled; native Antigravity tools remain usable). Enabling `--strict-hook` activates `hashline hook pre-tool-use`, which reads Antigravity's camelCase protojson `stdin` payload (`toolCall.name`, `toolCall.args`, `cwd`):
  - Denies native file/search tools (`read_file`, `view_file`, `edit_file`, `replace_file_content`, `multi_replace_file_content`, `write_file`, `create_file`, `grep_search`) with a clear redirect `reason` pointing to `mcp_hashline_*`.
  - Allows `mcp_hashline_*` tools and non-file/control tools (`ask_question`, `update_steps`, `update_focus`, `run_command`, `finish`, etc.).
  - Supports a write-echo-guard mode checking native `write_file` arguments for echoed `anchor│` prefixes (`[E_WRITE_HASH_ECHO]`).
- **REQ-AG03 (Optional `SessionStart` Auto-Read-All Hook):** Provide `hashline hook session-start` reading Antigravity's `SessionStart` protojson payload. When `autoReadAll` is configured to `"outline"` or `"full"`, emit an `injectSteps` `systemMessage` attaching anchor-stamped file outlines or full contents respecting `autoReadAllRequireGit`, `autoReadAllIgnore`, vendored/generated filters, and budgets (500 files, 200 KB/file, 2 MB cap for `full`); emit `{}` when `autoReadAll` is `"off"` (default).
- **REQ-AG04 (Antigravity Config Boundary):** `hashline install` and `hashline uninstall` MUST NEVER read or modify `~/.gemini/config/config.json` ([ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md)).

### 5. Mainstream Agent Interoperability & Multi-Host Installer
- **REQ-MH01 (Standard MCP Stdio Transport):** `hashline mcp` implements MCP Stdio JSON-RPC (`initialize`, `tools/list`, `tools/call`) with `stdout` strictly reserved for JSON-RPC frames and all diagnostics routed to `stderr` or an optional log file, working out of the box with any MCP-compliant agent host.
- **REQ-MH02 (Automated Multi-Host Install & Uninstall):** `hashline install --host <target>` and `hashline uninstall --host <target>` support `--scope global|workspace`, `--target-dir <dir>`, `--config-path <file>`, `--binary <path>`, and `--strict-hook` across:
  - `antigravity`: `~/.gemini/config/plugins/hashline/` (global) or `.agents/plugins/hashline/` (workspace).
  - `claude-code`: `~/.claude.json` (global) or `.mcp.json` (workspace) under `mcpServers.hashline`.
  - `codex`: `~/.codex/config.toml` (global) or `.codex/config.toml` (workspace) under `[mcp_servers.hashline]`.
  - `cursor`: `~/.cursor/mcp.json` (global) or `.cursor/mcp.json` (workspace) under `mcpServers.hashline`.
  - `gemini-cli`: `~/.gemini/settings.json` (global) or `.gemini/settings.json` (workspace) under `mcpServers.hashline`.
  - `opencode`: `~/.config/opencode/opencode.json` (global) or `opencode.json` (workspace) under `mcp.hashline` (`type: "local"`, `command: [bin, "mcp"]`, `enabled: true`).
  - `all`: installs to detected/requested hosts.
  - All JSON and TOML config updates MUST perform non-destructive format-preserving merges (retaining unrelated keys/comments/servers) using atomic temp-file writes, and `uninstall` MUST remove only the `hashline` registration.
- **REQ-MH03 (Generic Host Export):** `hashline print-config --host <target|generic>` outputs ready-to-paste MCP configuration snippets (JSON or TOML) for any other host (Windsurf, Cline, Roo Code, Zed, VS Code Copilot, etc.).

### 6. Security, Portability & Repository Parity
- **REQ-N01 (Optional Workspace Root Guardrail):** Support `--root <dir>` / `--restrict-root` on `hashline mcp` and CLI subcommands to canonicalize paths and reject escapes outside the configured workspace root (defaulting to unconstrained working directory when unset).
- **REQ-N02 (Atomic & Safe File Writes):** Validate target path identity (`[E_PATH_CHANGED]`), persist via same-directory temp file + atomic rename, and apply best-effort POSIX mode preservation (ignoring unsupported `EPERM` on Windows/WSL mounts).
- **REQ-N03 (Build, CI & Documentation Parity):** Extend `scripts/build.{sh,ps1}`, `scripts/smoke-test.{sh,ps1}` (or dedicated smoke script), `.github/workflows/{ci.yml,release.yml}`, `README.md`, `crates/hashline-cli/README.md`, and `plugins/hashline/README.md` to cover `hashline-cli` alongside `fsm-cli` and `codemode-cli`, including MIT/Apache-2.0 attribution for the anchor table and tree-sitter grammars.

## Solution

Organize the implementation as a new Rust crate `crates/hashline-cli` in the `toolbox` workspace paired with a native Antigravity plugin template directory `plugins/hashline/`:

1. **Anchor Table, Registry & Persistence (`src/anchor_table.rs`, `src/hasher.rs`, `src/store.rs`, `src/registry.rs`, `src/config.rs`):**
   - Embed the 1,353,139-entry 5-char lowercase anchor table as a compressed binary asset (`include_bytes!`) decoded lazily on first use, paired with `xxhash-rust` (`xxh32`) line checksums.
   - Implement session-scoped exclusive anchor allocation (stride `836,286`, fresh-first probing, LRU file eviction with `[W_ANCHOR_RECLAIMED]`, served-row tracking) and per-session JSONL sidecar logs.
   - Implement embedded SQLite storage (`rusqlite` with `bundled` feature) storing per-file snapshots and single-level undo records with WAL, `secure_delete`, corruption quarantine, and retention pruning.
2. **Core Operations Engine (`src/read.rs`, `src/edit.rs`, `src/replace_match.rs`, `src/copy_move.rs`, `src/batch.rs`, `src/write.rs`, `src/undo.rs`, `src/diff.rs`, `src/fidelity.rs`):**
   - Shared line-ending (`\n`/`\r\n`/`\r`) & BOM parser/preserver, binary/UTF-16/image detector, input sanitizer (`W_*` auto-fixes vs `strictInput`), edit-fidelity analyzer (`H_*` hints), unified diff/patch generator, and atomic write-with-identity-check helper.
   - Implement `read`, `replace`, `replace_match` (Unicode identifier-isolation guard), `insert`, `copy`, `move`, `write` (`[E_WRITE_HASH_ECHO]` + `autoReadWrite`), `batch` (pre-batch validation, disjoint-range/composition checks, atomic commit, single undo), and `undo_last_change`.
3. **In-Process Grep & Tree-Sitter Outline (`src/grep.rs`, `src/outline.rs`, `src/auto_read_all.rs`):**
   - `grep.rs` embeds `grep-regex`, `grep-searcher`, and `ignore` crates to stream `.gitignore`-aware matches with 10 s timeout, 500-byte fragmenting, and session anchor allocation.
   - `outline.rs` embeds native `tree-sitter` grammars (TypeScript/TSX, JavaScript, Python, Go, Rust, Java, PHP, C/C++, plus Markdown heading extraction) with shared 400-row / 50 KB budgets and head-and-tail fallback.
   - `auto_read_all.rs` implements git/walk file discovery, vendor/generated filtering, ranking, and budget-bounded injection for `outline`/`full` modes.
4. **MCP Stdio Server & CLI (`src/mcp.rs`, `src/cli.rs`, `src/main.rs`):**
   - Stdio JSON-RPC server exposing the 11 tools (`read`, `outline`, `replace`, `replace_match`, `insert`, `copy`, `move`, `grep`, `write`, `batch`, `undo_last_change`) with JSON Schemas, `structuredContent`, and strict `stdout` framing hygiene.
   - CLI subcommands exposing all operations, config/session utilities, hooks, installer, and `print-config`.
5. **Antigravity Plugin, Hooks & Multi-Host Installer (`src/hook.rs`, `src/install.rs`, `plugins/hashline/`):**
   - `hook.rs` handles Antigravity `PreToolUse` and `SessionStart` camelCase protojson contracts.
   - `install.rs` embeds `plugins/hashline/` templates (`include_str!`) and implements non-destructive JSON (`serde_json`) / TOML (`toml_edit`) config mergers for `antigravity`, `claude-code`, `codex`, `cursor`, `gemini-cli`, and `opencode`.

### Seams

| Seam | Connects | Expects | Provides |
| --- | --- | --- | --- |
| MCP Stdio Transport | Any MCP Host (Antigravity App/CLI/IDE, Claude Code, Codex, Cursor, Gemini CLI, OpenCode) → `hashline mcp` | JSON-RPC over `stdin` (`initialize`, `tools/list`, `tools/call`) | Strict JSON-RPC on `stdout`; 11 tool schemas; `content` (text/image) + `structuredContent` + `isError` |
| Anchor Registry ↔ SQLite Store | In-memory Session Registry → `store.rs` (`hash-store.sqlite` & `sessions/*.jsonl`) | File canonical path, line checksums, edit pre/post snapshots, session key | Exclusive 5-char anchor allocations, positional survival mapping, persistent single-level undo, corruption recovery |
| Operations ↔ Filesystem | Edit/Write/Undo engines → Host FS | Canonical path (validated against optional `--root`), expected file fingerprint, BOM/EOL metadata | Path-identity check (`[E_PATH_CHANGED]`), atomic temp-file rename, best-effort POSIX mode preservation |
| Antigravity Lifecycle Hooks | Antigravity Hook Runner (App/CLI/IDE) → `hashline hook {pre-tool-use,session-start}` | CamelCase protojson on `stdin` (`toolCall.name`, `toolCall.args`, `cwd`, `hookEventName`) | `PreToolUse` `{ decision, reason }` or `SessionStart` `{ injectSteps }` JSON on `stdout` |
| Multi-Host Installer | `hashline install/uninstall` → Host Customization Roots & Config Files | Target host, scope (`global`/`workspace`), resolved binary path, optional `--strict-hook` | Native Antigravity plugin dir (never touching `config.json`) or non-destructive atomic JSON/TOML merge/removal for mainstream hosts |

## End-to-End Tests

### 1. Anchored Read → Chained Edits (`replace`, `replace_match`, `insert`) → Persistent Undo
- **Given:** A temporary workspace containing a multi-line TypeScript file with duplicate blank/identical lines and CRLF line endings.
- **When:** `hashline mcp` serves `read`, followed by `replace` (single-line), `replace_match` (verifying `[E_MATCH_NOT_ISOLATED]` rejection on an embedded identifier and success on an isolated token), `insert`, and then a **restarted** `hashline` process invokes `undo_last_change`.
- **Then:** Identical lines receive distinct 5-char anchors; untouched lines keep their anchors across edits; CRLF endings survive; stale/drifted edits fail with `[E_RANGE_STALE]` returning fresh anchors without modifying disk; and the restarted process cleanly reverts the last edit with exact byte fidelity.

### 2. Atomic Multi-Edit `batch`, Cross-File `copy`/`move`, and Hash-Echo `write` Guard
- **Given:** Two source files `a.rs` and `b.rs` already read in the session.
- **When:** (a) `batch` submits two disjoint edits + one `before`/`after` pair on `a.rs`; (b) a second `batch` includes an overlapping range; (c) `write` is called with content containing a copied `anchor│` prefix; (d) cross-file `copy` and `move` transfer blocks from `a.rs` to `b.rs`.
- **Then:** (a) Commits atomically with one combined diff and one undo entry; (b) rejects with `[E_BATCH_OVERLAP]` leaving `a.rs` untouched; (c) rejects with `[E_WRITE_HASH_ECHO]` leaving disk untouched while clean `write` succeeds and appends `autoReadWrite` anchors; (d) duplicates/relocates blocks with preserved line endings and independent undo records.

### 3. In-Process Anchored `grep` & Tree-Sitter `outline` Directly Editable Without Re-Read
- **Given:** A git repository containing Rust, TypeScript, Python, and binary/gitignored files.
- **When:** `grep` searches for a symbol with `context: 1`, and `outline` inspects the directory; the returned anchors are passed directly to `replace` and `insert` without calling `read`.
- **Then:** `.gitignore` and binary files are skipped; `grep` returns `lineNumber:│ anchor│content` rows and `outline` returns declaration anchors + `[limit N]`; follow-up edits using those anchors succeed deterministically.

### 4. Antigravity Plugin Install, Dual-Mode Hooks & Multi-Host Config Merge/Uninstall
- **Given:** Temporary mock home/workspace directories containing pre-existing unrelated MCP servers and comments in `.mcp.json`, `config.toml`, `.cursor/mcp.json`, `settings.json`, and `opencode.json`, plus a mock `~/.gemini/config/config.json`.
- **When:** Running `hashline install --host <each>` (and `--strict-hook` for Antigravity), piping Antigravity `PreToolUse` payloads into `hashline hook pre-tool-use`, and then running `hashline uninstall --host <each>`.
- **Then:** Antigravity plugin directory contains valid `plugin.json`, root `hooks.json`, `mcp_config.json` (`"eager": true`), `agents/hashline.md`, `skills/hashline/SKILL.md`, and `rules/AGENTS.md` while `~/.gemini/config/config.json` is byte-identical; `PreToolUse` denies `read_file`/`edit_file`/`write_file`/`grep_search` and allows `mcp_hashline_read` and `ask_question`; all 5 mainstream host configs merge cleanly without clobbering existing entries and uninstall cleanly back to prior entries.

## Decisions

- **Choice:** Full `pi-hashline-edit-pro` v7.2.1 9-tool parity (`read`, `outline`, `replace`, `replace_match`, `insert`, `copy`, `move`, `grep`, `undo_last_change`) plus MCP-native `write` and atomic `batch`, built in Rust with embedded anchor table, bundled SQLite, in-process ripgrep core, and native `tree-sitter` grammars.
  - **Reason/source:** User selection (Round 1 A1) and [ADR-0003](../adr/0003-rust-native-hashline-engine-and-mcp-batch-write-parity.md). Preserves `toolbox`'s zero-runtime-dependency single-binary model ([ADR-0001](../adr/0001-rust-embedded-quickjs-codemode-distribution.md)) while faithfully translating Pi-specific hooks (`write` interception, same-message batching) to standard MCP.
- **Choice:** Unified native Antigravity plugin (`plugins/hashline/`) across App, CLI, and IDE plus automated non-destructive multi-host installer for Claude Code, Codex CLI, Cursor, Gemini CLI, and OpenCode, plus `print-config`.
  - **Reason/source:** User selection (Round 1 A2) and [ADR-0004](../adr/0004-multi-host-agent-distribution-and-antigravity-surface-parity.md). Verified via Antigravity official docs (`plugins.md`, `mcp.md`, `hooks.md`) that App, CLI, and IDE share `~/.gemini/config/plugins/` and `.agents/plugins/`.
- **Choice:** ADR-0002 dual-mode coexistence in Antigravity (hybrid rules/skill by default with root `hooks.json` `"enabled": false`, strict `agents/hashline.md` Custom Agent, and opt-in `--strict-hook`), never touching `~/.gemini/config/config.json`.
  - **Reason/source:** User selection (Round 1 A3), [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md), and [ADR-0004](../adr/0004-multi-host-agent-distribution-and-antigravity-surface-parity.md).

### Explicit Assumptions (Reversible)
- **Naming:** Crate at `crates/hashline-cli`, binary `hashline` (`hashline.exe`), plugin directory and manifest `name` set to `hashline`, state override env var `HASHLINE_DIR` (with `PI_HASHLINE_DIR` optionally honored as fallback if unset).
- **Default MCP tool visibility:** All 11 tools are exposed in `tools/list` by default (with config toggles in `config.json` to disable `outline`, `copy`/`move`, `replace_match`, or `grep` if a host prefers a smaller schema footprint).
- **Initial native `tree-sitter` grammar set:** Include core grammars covering mainstream repos (JavaScript, TypeScript, TSX, Python, Go, Rust, Java, PHP, C, C++, plus Markdown heading extraction); less common vendored upstream grammars (Solidity, SCSS, Sass, Blade) fall back cleanly to head-and-tail previews unless added later.
- **Antigravity Custom Agent tool names:** `agents/hashline.md` lists eager MCP tool names (`mcp_hashline_read`, `mcp_hashline_replace`, etc.); exact host tool naming must be live-verified in Antigravity App/CLI/IDE during plugin verification per [ADR-0002](../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md).

## Test Plan

- **Unit tests (`crates/hashline-cli/src/`):** Anchor table decoding & stride allocation uniqueness, xxHash32 canonicalization, positional anchor survival across edits, stale/drifted rejection, SQLite corruption quarantine & retention pruning, line-ending/BOM preservation, `replace_match` Unicode/CJK identifier isolation, input auto-fix warnings vs `strictInput`, `H_*` fidelity hints, `batch` overlap & `before`+`after` composition, `write` hash-echo detection, `grep` regex/timeout/fragmentation, `outline` tree-sitter extraction & fallback, hook protojson parsing, and JSON/TOML non-destructive config merging.
- **Integration tests (`crates/hashline-cli/tests/`):** Subprocess `hashline mcp` JSON-RPC lifecycle (`initialize` → `tools/list` → `tools/call` across all 11 tools including restart persistence), CLI subcommand E2E suite, and multi-host `install`/`uninstall`/`print-config` tests across all 6 hosts.
- **Live Antigravity smoke verification (manual/interactive):** Install via `hashline install --host antigravity`, run `agy plugin validate plugins/hashline`, verify discovery & eager tool invocation across Antigravity App, Antigravity CLI (`agy`), and Antigravity IDE, verify `agents/hashline.md` tool allowlist without hanging, and test opt-in `--strict-hook` and `SessionStart` hooks.

## Out of Scope

- Replacing or integrating inside `crates/codemode-cli`'s QuickJS sandbox (`tools.read(..., { anchors: true })` bridge is deferred to Future Evolution).
- Interactive terminal configuration UI (`/hashline-config` TUI) or Pi-specific `disableOnModels` model-gating hooks (replaced by `config.json` + `hashline config` CLI).
- Editing binary files, UTF-16/UTF-32 files, or files exceeding 1,353,139 lines / 100 MB (explicitly rejected per upstream `pi-hashline-edit-pro` safety contract).
- Modifying `~/.gemini/config/config.json` or Antigravity host-internal planner loops.

## Future Evolution

- **`codemode` + `hashline` Integration:** Expose anchored `read`/`replace`/`replace_match`/`insert`/`grep`/`outline` inside `codemode`'s QuickJS sandbox once `hashline-cli` is stable as an independent library crate.
- **Additional `tree-sitter` Grammars:** Add optional Cargo feature flags for Solidity, SCSS/Sass, Blade, C#, Ruby, Swift, and Kotlin grammars in `outline`.
- **Interactive Diff Preview / MCP Apps UI:** Optionally serve an Antigravity MCP App (`ui://`) visual anchor-diff inspector for Antigravity App while keeping plain-text MCP `content` unchanged for CLI/IDE and other hosts.
