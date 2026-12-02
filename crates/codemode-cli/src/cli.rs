use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "codemode",
    version,
    about = "Pi-style isolated QuickJS CodeMode runtime, MCP server, and Antigravity plugin"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Execute a JavaScript or TypeScript CodeMode script directly
    Exec(ExecArgs),
    /// Run the Stdio MCP server exposing the single `codemode` tool
    Mcp(McpArgs),
    /// Run Antigravity lifecycle hook filters
    Hook(HookArgs),
    /// Install the Antigravity CodeMode plugin bundle
    Install(InstallArgs),
    /// Remove an installed Antigravity CodeMode plugin bundle
    Uninstall(UninstallArgs),
}

#[derive(Debug, Clone, Args)]
pub struct ExecArgs {
    /// Inline JavaScript/TypeScript code to execute
    #[arg(short = 'e', long = "code", conflicts_with = "script")]
    pub code: Option<String>,

    /// Path to a JS/TS script file (reads stdin if neither --code nor script path is provided)
    pub script: Option<PathBuf>,

    /// Working directory for relative paths and shell commands
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Workspace root directory used when --restrict-root is enabled
    #[arg(long)]
    pub root: Option<PathBuf>,

    /// Restrict all file and shell cwd accesses to stay within --root (or --cwd)
    #[arg(long, default_value_t = false)]
    pub restrict_root: bool,

    /// Execution timeout in milliseconds
    #[arg(long)]
    pub timeout_ms: Option<u64>,

    /// Maximum output token budget
    #[arg(long)]
    pub max_output_tokens: Option<usize>,

    /// Optional JSON file path for persisting `store()` / `load()` state across runs (overrides CODEMODE_STORE_FILE)
    #[arg(long)]
    pub store_file: Option<PathBuf>,

    /// Optional path to an `mcpServers` JSON config file for upstream MCP tools (overrides CODEMODE_MCP_CONFIG)
    #[arg(long)]
    pub mcp_config: Option<PathBuf>,

    /// Disable built-in local tools (`read`, `write`, `edit`, `bash`) for pure-MCP orchestration mode
    #[arg(long, default_value_t = false)]
    pub no_builtin_tools: bool,

    /// Whitelist of exposed tools (repeatable or comma-separated exact names or `<ns>__*` prefixes)
    #[arg(long = "allow-tools")]
    pub allow_tools: Vec<String>,

    /// Print execution result as structured JSON
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct McpArgs {
    /// Default working directory for tool calls
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Workspace root directory used when --restrict-root is enabled
    #[arg(long)]
    pub root: Option<PathBuf>,

    /// Restrict all file and shell cwd accesses to stay within --root (or --cwd)
    #[arg(long, default_value_t = false)]
    pub restrict_root: bool,

    /// Hard ceiling for execution timeout in milliseconds
    #[arg(long)]
    pub max_timeout_ms: Option<u64>,

    /// Hard ceiling for output token budget
    #[arg(long)]
    pub max_output_tokens: Option<usize>,

    /// Optional file path for diagnostic logs (stdout is strictly reserved for MCP JSON-RPC)
    #[arg(long)]
    pub log_file: Option<PathBuf>,

    /// Optional JSON file path for persisting `store()` / `load()` state (overrides CODEMODE_STORE_FILE)
    #[arg(long)]
    pub store_file: Option<PathBuf>,

    /// Maximum concurrent script executions (overrides CODEMODE_MAX_CONCURRENT, default: 4)
    #[arg(long)]
    pub max_concurrent: Option<usize>,

    /// Optional path to an `mcpServers` JSON config file for upstream MCP tools (overrides CODEMODE_MCP_CONFIG)
    #[arg(long)]
    pub mcp_config: Option<PathBuf>,

    /// Disable built-in local tools (`read`, `write`, `edit`, `bash`) for pure-MCP orchestration mode
    #[arg(long, default_value_t = false)]
    pub no_builtin_tools: bool,

    /// Whitelist of exposed tools (repeatable or comma-separated exact names or `<ns>__*` prefixes)
    #[arg(long = "allow-tools")]
    pub allow_tools: Vec<String>,

    /// Estimated token budget for inlining tool declarations in `tools/list` (default: 3000)
    #[arg(long)]
    pub inline_budget: Option<usize>,
}

#[derive(Debug, Clone, Args)]
pub struct HookArgs {
    #[command(subcommand)]
    pub command: HookCommand,
}

#[derive(Debug, Clone, Subcommand)]
pub enum HookCommand {
    /// Evaluate Antigravity PreToolUse protojson from stdin and emit decision JSON on stdout
    PreToolUse(PreToolUseArgs),
}

#[derive(Debug, Clone, Args)]
pub struct PreToolUseArgs {
    /// Additional tool names to explicitly allow (repeatable)
    #[arg(long = "allow")]
    pub allow: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InstallScope {
    /// User-global Antigravity plugin directory (~/.gemini/config/plugins/codemode)
    Global,
    /// Workspace-scoped Antigravity plugin directory (.agents/plugins/codemode)
    Workspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum BinaryMode {
    /// Auto-detect `mise` installs and bind to stable shims; otherwise use current executable
    #[default]
    Auto,
    /// Strictly resolve and bind the `mise` shim path (errors with `mise reshim` hint if missing)
    Shim,
    /// Write the bare `codemode` command name so the host resolves it from PATH
    Command,
    /// Always write the absolute `current_exe()` path
    Exact,
}

#[derive(Debug, Clone, Args)]
pub struct InstallArgs {
    /// Target installation scope
    #[arg(long, value_enum, default_value_t = InstallScope::Global)]
    pub scope: InstallScope,

    /// Explicit target directory override (bypasses --scope; useful for isolated testing)
    #[arg(long)]
    pub target_dir: Option<PathBuf>,

    /// Explicit path to the `codemode` executable written into mcp_config.json and hooks.json (overrides --binary-mode)
    #[arg(long)]
    pub binary: Option<PathBuf>,

    /// Strategy used to resolve the `codemode` executable path written into plugin configs
    #[arg(long, value_enum, default_value_t = BinaryMode::Auto)]
    pub binary_mode: BinaryMode,

    /// Enable the strict PreToolUse hook immediately in hooks.json (default: disabled)
    #[arg(long, default_value_t = false)]
    pub strict_hook: bool,
}

#[derive(Debug, Clone, Args)]
pub struct UninstallArgs {
    /// Target installation scope
    #[arg(long, value_enum, default_value_t = InstallScope::Global)]
    pub scope: InstallScope,

    /// Explicit target directory override (bypasses --scope)
    #[arg(long)]
    pub target_dir: Option<PathBuf>,
}
