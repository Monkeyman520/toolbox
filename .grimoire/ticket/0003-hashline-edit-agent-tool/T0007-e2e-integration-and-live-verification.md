# End-to-End Integration Suite & Cross-Surface Live Verification

**Ticket ID:** T0007
**Source:** [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) (End-to-End Tests 1–4, Test Plan)
**Status:** Done

## Goal

Verify the complete `hashline` binary and `plugins/hashline/` bundle end-to-end through automated subprocess integration tests covering all four Spec 0003 scenarios, plus live validation against Google Antigravity (App, CLI `agy`, and IDE).

## Affected Surfaces

- `crates/hashline-cli/tests/mcp_e2e.rs` (subprocess `hashline mcp` JSON-RPC flows covering E2E Scenarios 1, 2, and 3, including process restart + persistent undo)
- `crates/hashline-cli/tests/cli_and_install_e2e.rs` (subprocess CLI workflow + E2E Scenario 4 covering Antigravity plugin install, `PreToolUse`/`SessionStart` hooks, `config.json` boundary invariant, and multi-host JSON/TOML install/uninstall across all 6 hosts)

## Approach

- Spawn the compiled `hashline` binary (`CARGO_BIN_EXE_hashline`) with an isolated temporary `HASHLINE_DIR` in every test so tests never touch the developer's home directory or collide in parallel.
- Cover all four Spec 0003 E2E scenarios deterministically:
  1. **Scenario 1:** `read` CRLF file with duplicate lines → `replace` → `replace_match` (embedded rejection `[E_MATCH_NOT_ISOLATED]` + isolated replacement) → `insert` → stale drift `[E_RANGE_STALE]` retry with returned fresh anchors → kill and restart `hashline mcp` → `undo_last_change` restores exact pre-edit bytes/CRLF.
  2. **Scenario 2:** `batch` disjoint edits + `before`/`after` composition → single atomic diff & undo; overlapping `batch` rejected `[E_BATCH_OVERLAP]` unwritten; `write` with copied `anchor│` rejected `[E_WRITE_HASH_ECHO]` unwritten while clean `write` succeeds with `autoReadWrite` anchors; cross-file `copy` and `move` preserve line endings and record proper undo entries.
  3. **Scenario 3:** Git repo with Rust, TypeScript, Python, binary, and `.gitignore`d files → `grep` with `context: 1` and `outline` on directory → edit directly with returned anchors without calling `read`.
  4. **Scenario 4:** Install & uninstall across mock `antigravity`, `claude-code`, `codex`, `cursor`, `gemini-cli`, and `opencode` roots containing pre-existing entries/comments and mock `~/.gemini/config/config.json`; verify `PreToolUse` and `SessionStart` hook subprocesses and `config.json` byte-identity.
- Execute live Antigravity verification where available (`agy plugin validate --strict plugins/hashline`, install to local Antigravity plugin root, verify discovery and eager tool invocation in Antigravity App, CLI `agy`, and IDE, and verify `agents/hashline.md` tool allowlist does not hang).

## Dependencies and Coordination

- **Blocked by:** `T0005` (`hashline mcp`), `T0006` (`plugins/hashline/`, hooks, and multi-host installer).
- **Blocks:** None.
- **Coordination risks:** Can run in parallel with `T0008` once `T0005` and `T0006` are complete.

## Acceptance

- [ ] `cargo test -p hashline-cli --tests` passes 100% of subprocess E2E integration tests across Scenarios 1–4 with zero warnings and no stray files left outside temp dirs.
- [ ] `cargo test --workspace` passes across `fsm-cli`, `codemode-cli`, and `hashline-cli`.
- [ ] `agy plugin validate plugins/hashline` (when `agy` is installed in the verification environment) reports zero errors, and live Antigravity App/CLI/IDE smoke checks confirm eager tool loading, `agents/hashline.md` execution without hanging, and opt-in strict hook redirect behavior (or any environment-specific limitation is explicitly documented in verification notes).

## Out of Scope

- CI workflow changes and release packaging scripts (`T0008`).
