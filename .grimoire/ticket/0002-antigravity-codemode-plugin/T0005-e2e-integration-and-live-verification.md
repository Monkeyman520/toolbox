# End-to-End Integration Test Suite & Live Antigravity Verification

**Ticket ID:** T0005
**Source:** [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md) (End-to-End Tests 1–4, Test Plan, Explicit Assumptions)
**Status:** Todo

## Goal

Deliver an automated Rust integration test suite exercising the compiled `codemode` binary end-to-end across `exec`, `mcp`, `hook`, and `install`/`uninstall` flows, and verify live plugin discovery and Custom Agent execution in Antigravity App/CLI.

## Affected Surfaces

- `crates/codemode-cli/tests/integration.rs` (automated CLI + MCP Stdio + Hook + Installer E2E tests)
- `plugins/codemode/agents/codemode.md` (only if live Antigravity verification requires adjusting the exact eager MCP tool name in `tools:`)

## Approach

- Implement automated subprocess tests in `crates/codemode-cli/tests/integration.rs` invoking `env!("CARGO_BIN_EXE_codemode")`:
  1. **Scenario 1 (Parallel Read + Filter + Edit + Bash — No Context Tax):** Create 10 temp files (2 matching target token), run one TypeScript script via both `codemode exec` and `codemode mcp` (`tools/call`) using `Promise.all` + `tools.read` + `tools.edit` + `tools.bash`, verify both target files changed, command exit code is `0`, and returned payload omits the 10 raw file contents.
  2. **Scenario 2 (Sandbox Isolation & Timeout):** Verify scripts invoking `require("fs")`, `process.exit`, or `fetch(...)` fail cleanly; verify `// @options: {"timeout_ms": 200}` interrupts `while (true) {}` promptly and returns a timeout error without hanging.
  3. **Scenario 3 (Ambiguous `edit` & Output Budget Truncation):** Verify `tools.edit` rejects duplicate `oldText` matches without modifying the file; verify `// @options: {"max_output_tokens": 200}` truncates 200 KB output with a truncation notice; verify `tools.read` + `image()` produces an MCP `image` content block.
  4. **Scenario 4 (Plugin Install, Uninstall & `PreToolUse` Hook):** Run `codemode install --target-dir <tmp>` (default and `--strict-hook`), validate all emitted JSON files (`plugin.json`, `mcp_config.json`, root `hooks.json`), pipe Antigravity `PreToolUse` protojson payloads into `codemode hook pre-tool-use`, assert `deny` vs `allow` decisions, and verify `codemode uninstall`.
  5. **Root Guardrail Test:** Run `codemode exec --restrict-root --root <tmp>` attempting to read `../outside.txt` and verify rejection.
- Execute a live local Antigravity verification pass (documented in test report/PR): install into `~/.gemini/config/plugins/codemode/`, verify plugin discovery in Antigravity App and/or CLI, confirm eager registration of `mcp_codemode_codemode`, and verify `agents/codemode.md` invokes `codemode` without hanging on `tools:` validation.

## Dependencies and Coordination

- **Blocked by:** `T0003` (`codemode mcp` implementation), `T0004` (`plugins/codemode/`, `hook`, `install`/`uninstall`).
- **Blocks:** None.
- **Coordination risks:** If live Antigravity verification reveals a host-specific tool naming nuance in `agents/codemode.md` `tools:`, update `plugins/codemode/agents/codemode.md` (and embedded template in `install.rs`) and re-run tests.

## Acceptance

- [ ] `cargo test -p codemode-cli --test integration` passes completely on the host OS covering Scenarios 1–4 plus `--restrict-root`.
- [ ] MCP subprocess test confirms zero stray bytes on `stdout` before/between JSON-RPC messages and clean server exit on `stdin` EOF.
- [ ] Live Antigravity verification confirms plugin discovery, eager `codemode` tool invocation, and `agents/codemode.md` execution without tool-allowlist hangs.
- [ ] `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` pass cleanly.

## Out of Scope

- Cross-platform release packaging scripts and GitHub Actions workflows (`T0006`).
