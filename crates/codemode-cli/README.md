# `codemode` (`crates/codemode-cli`)

Standalone, zero-runtime-dependency Pi-style CodeMode CLI, embedded QuickJS + TypeScript sandbox, Antigravity Stdio MCP server, and `PreToolUse` hook filter.

## Installation

### Via `mise`

```bash
# Suite bundle (installs fsm-cli, codemode, and hashline)
mise use -g github:Monkeyman520/toolbox@latest
```

Or track `codemode` independently in `mise.toml`:

```toml
[tool_alias]
codemode = "github:Monkeyman520/toolbox"

[tools]
codemode = { version = "latest", version_prefix = "codemode-v" }
```

### Local Source Install (`cargo install --path`)

```bash
# Linux / macOS
./scripts/install.sh --package codemode-cli --install-dir "$HOME/.local" --setup-plugin

# Windows PowerShell
./scripts/install.ps1 -Package codemode-cli -InstallDir D:\tools\toolbox -SetupPlugin
```

## Subcommands

```bash
# Execute an inline TypeScript/JavaScript CodeMode script
codemode exec --code 'const r = await tools.read({ path: "Cargo.toml" }); return r.kind === "text" ? r.total_lines : 0;'

# Execute a script file or stdin with JSON output and workspace root containment
codemode exec --json --restrict-root --root . ./script.ts

# Run the Stdio MCP server (stdout is strictly reserved for JSON-RPC frames)
codemode mcp --cwd .

# Evaluate Antigravity PreToolUse protojson from stdin
codemode hook pre-tool-use

# Install / uninstall the native Antigravity plugin bundle
# `--binary-mode auto` (default) binds to stable `mise` shims when installed via `mise`
codemode install --scope global
codemode install --scope global --binary-mode shim
codemode install --scope workspace --strict-hook
codemode uninstall --scope global
```

## Sandbox Contract (`.d.ts`)

Each invocation runs in a fresh, isolated QuickJS context with **no** Node/Bun/OS globals (`require`, `process`, `fetch`, raw `fs` are absent). Only the following globals are injected:

```ts
// Optional first-line pragma:
// @options: {"timeout_ms": 30000, "max_output_tokens": 4000}

declare const tools: {
  read(args: { path: string; offset?: number; limit?: number }): Promise<
    | { kind: "text"; path: string; content: string; total_lines: number; start_line: number; end_line: number; truncated: boolean }
    | { kind: "image"; path: string; mime_type: string; data_base64: string; byte_length: number }
  >;
  write(args: { path: string; content: string }): Promise<{ path: string; bytes_written: number }>;
  edit(args: { path: string; oldText: string; newText: string }): Promise<{ path: string; replaced: boolean; bytes_written: number }>;
  bash(args: { command: string; cwd?: string; timeout_ms?: number }): Promise<{ output: string; exit_code: number; truncated: boolean; wall_time_seconds: number }>;
};

declare function text(value: unknown): void;
declare function image(
  dataOrPath: string | { data_base64: string; mime_type: string },
  mimeType?: string,
): void;
```

## Environment Variables

| Variable | Purpose |
| --- | --- |
| `CODEMODE_TIMEOUT_MS` | Default script execution timeout in milliseconds (default `30000`) |
| `CODEMODE_MAX_TIMEOUT_MS` | Hard ceiling for script timeouts (default `120000`) |
| `CODEMODE_MAX_OUTPUT_TOKENS` | Default output token budget (default `4000`) |
| `CODEMODE_MAX_OUTPUT_TOKENS_CEILING` | Hard ceiling for output token budget (default `32000`) |
| `CODEMODE_MEMORY_LIMIT_MB` | QuickJS heap memory cap in MiB (default `64`) |
| `CODEMODE_SHELL` | Override shell executable used by `tools.bash` |
| `CODEMODE_HOOK_ALLOW` | Comma-separated extra tool names allowed by `codemode hook pre-tool-use` |
