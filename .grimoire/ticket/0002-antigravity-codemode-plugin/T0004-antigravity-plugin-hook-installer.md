# Antigravity Plugin Bundle, `PreToolUse` Strict Hook & `codemode install`/`uninstall`

**Ticket ID:** T0004
**Source:** [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md) (REQ-D02 `hook`/`install`/`uninstall`, REQ-D03, REQ-M01..M03, REQ-N03)
**Status:** Done

## Goal

Author the native Antigravity plugin bundle (`plugins/codemode/`) supporting dual-mode coexistence (default hybrid rules/skill + strict `agents/codemode.md` Custom Agent + opt-in root `hooks.json`), and implement `codemode hook pre-tool-use` and `codemode install` / `codemode uninstall` inside the Rust binary.

## Affected Surfaces

- `plugins/codemode/plugin.json` (valid Antigravity manifest using only supported top-level fields)
- `plugins/codemode/mcp_config.json` (Stdio server `"codemode"` with `"tools": { "codemode": { "eager": true } }`)
- `plugins/codemode/hooks.json` (root-level `PreToolUse` hook invoking `codemode hook pre-tool-use`, shipped `"enabled": false` by default)
- `plugins/codemode/agents/codemode.md` (`mainAgent: true`, `subagent: true`, strict tool allowlist + embedded `.d.ts` system prompt)
- `plugins/codemode/skills/codemode/SKILL.md` (on-demand `/codemode` runbook + `.d.ts` contract)
- `plugins/codemode/rules/AGENTS.md` (default hybrid-mode behavioral guidance)
- `crates/codemode-cli/src/hook.rs` (`PreToolUse` protojson stdin/stdout evaluator)
- `crates/codemode-cli/src/install.rs` (`install` / `uninstall` subcommands materializing the plugin bundle into `~/.gemini/config/plugins/codemode/` or `.agents/plugins/codemode/` or `--target-dir`)
- `crates/codemode-cli/src/lib.rs` & `crates/codemode-cli/src/main.rs` (wire `hook`, `install`, `uninstall` branches)

## Approach

- Keep `plugins/codemode/` compliant with Antigravity native plugin rules:
  - `plugin.json`: only valid top-level keys (`name`, `displayName`, `description`, `version`, `suggestedPrompts`).
  - `hooks.json` directly at the plugin root (not under `hooks/`), defaulting `"enabled": false` for hybrid safety.
  - `mcp_config.json`: server key `"codemode"`, `"tools": { "codemode": { "eager": true } }`, configurable command path rewritten cleanly by `codemode install` to the resolved `codemode` executable path.
- In `hook.rs` (`codemode hook pre-tool-use`):
  - Read Antigravity's camelCase protojson `stdin` payload (`toolCall.name`, `toolCall.args`, `hookEventName`, `cwd`).
  - Deny direct native file/shell tools (`read_file`, `view_file`, `write_file`, `create_file`, `edit_file`, `replace_file_content`, `multi_replace_file_content`, `run_command`, `grep_search`, `find_by_name`, `list_dir`) with `{"decision": "deny", "reason": "..."}` instructing the agent to use `codemode`.
  - Allow `codemode` (`mcp_codemode_codemode` / `codemode`), `call_mcp_tool` when targeting `codemode`, and control/UI tools (`ask_question`, `update_steps`, `update_focus`, `finish`, etc.) with `{"decision": "allow"}`.
  - Support optional `--allow <tool>` overrides via CLI flags or env var for extensibility.
- In `install.rs`:
  - Support `--scope global` (`~/.gemini/config/plugins/codemode/`), `--scope workspace` (`.agents/plugins/codemode/`), or `--target-dir <path>` (for safe isolated testing), plus `--strict-hook` (sets `"enabled": true` in installed `hooks.json`) and `--binary <path>` (defaults to `std::env::current_exe()`).
  - Embed plugin template assets (via `include_str!`) so a standalone downloaded `codemode` binary can run `codemode install` without needing the git repo checked out.
  - **Never** read or modify `~/.gemini/config/config.json`; print post-install guidance including Antigravity's Customizations toggle note.

## Dependencies and Coordination

- **Blocked by:** `T0001` (needs `crates/codemode-cli` workspace crate and CLI scaffold).
- **Blocks:** `T0005` (E2E install + hook tests and live Antigravity verification), `T0006` (packaging & docs).
- **Coordination risks:** Shares `lib.rs` and `main.rs` with `T0002`; edit only `hook` and `install`/`uninstall` branches. Keep `.d.ts` snippets in `agents/codemode.md` and `skills/codemode/SKILL.md` synchronized with `T0002`'s canonical `.d.ts` contract.

## Acceptance

- [ ] `plugins/codemode/` contains valid JSON/Markdown files matching Antigravity native plugin structure (`plugin.json`, `mcp_config.json` with `eager: true`, root `hooks.json` with `"enabled": false`, `agents/codemode.md`, `skills/codemode/SKILL.md`, `rules/AGENTS.md`).
- [ ] `codemode install --target-dir <tmp>` creates a complete, self-contained plugin directory referencing the resolved binary path, never touches `~/.gemini/config/config.json`, and `codemode install --target-dir <tmp> --strict-hook` sets `hooks.json` `"enabled": true`.
- [ ] `codemode uninstall --target-dir <tmp>` cleanly removes the installed plugin directory without affecting sibling directories.
- [ ] Unit tests in `hook.rs` verify `PreToolUse` JSON output denies `read_file`, `write_file`, `edit_file`, `run_command` with a redirect reason and allows `mcp_codemode_codemode`, `ask_question`, and `finish`.
- [ ] `cargo test -p codemode-cli --lib` and `cargo clippy --workspace --all-targets -- -D warnings` pass with zero warnings.

## Out of Scope

- Live Antigravity App/CLI smoke verification (`T0005`).
- Release packaging scripts and workspace-level documentation (`T0006`).
