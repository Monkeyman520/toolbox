use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "hashline",
    version,
    about = "Hash-anchored agent file reading, searching, outlining, and editing tool (pi-hashline-edit-pro parity + Antigravity & multi-host MCP)"
)]
pub struct Cli {
    /// Override working directory for relative paths.
    #[arg(long, global = true)]
    pub cwd: Option<PathBuf>,

    /// Optional workspace root boundary when `--restrict-root` is set.
    #[arg(long, global = true)]
    pub root: Option<PathBuf>,

    /// Reject file paths that escape `--root` (or `--cwd` if `--root` is omitted).
    #[arg(long, global = true)]
    pub restrict_root: bool,

    /// Explicit absolute state directory (overrides HASHLINE_DIR).
    #[arg(long, global = true)]
    pub state_dir: Option<PathBuf>,

    /// Session identifier for CLI anchor continuity across commands.
    #[arg(long, global = true, default_value = "cli-default")]
    pub session: String,

    /// Emit machine-readable JSON output for CLI commands.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Read a text file (with 5-char anchors) or supported image.
    Read(ReadArgs),
    /// Return a tree-sitter structural outline of a file, directory, or glob.
    Outline(OutlineArgs),
    /// Replace an anchor-bounded range of lines.
    Replace(ReplaceArgs),
    /// Replace isolated substring matches within an anchor-bounded range.
    ReplaceMatch(ReplaceMatchArgs),
    /// Insert lines before or after an existing anchor line.
    Insert(InsertArgs),
    /// Duplicate an anchor-bounded line range to another anchor (same or cross-file).
    Copy(CopyMoveArgs),
    /// Relocate an anchor-bounded line range to another anchor (same or cross-file).
    Move(CopyMoveArgs),
    /// Ripgrep-core anchored search returning directly editable rows.
    Grep(GrepArgs),
    /// Write a file with hash-echo protection and configurable auto-read anchors.
    Write(WriteArgs),
    /// Execute an atomic batch of anchored edits from JSON (inline or stdin).
    Batch(BatchArgs),
    /// Revert the most recent anchored edit on a file.
    Undo(UndoArgs),
    /// View or update persistent hashline configuration (`config.json`).
    Config(ConfigArgs),
    /// Clear the current session's allocated anchor claims.
    ClearAnchors,
    /// Run as a standard MCP Stdio JSON-RPC server.
    Mcp(McpArgs),
    /// Run as a Google Antigravity lifecycle hook (`PreToolUse` or `SessionStart`).
    Hook(HookCommand),
    /// Install hashline into Antigravity (App/CLI/IDE) or mainstream coding agents.
    Install(InstallArgs),
    /// Uninstall hashline from Antigravity or mainstream coding agents.
    Uninstall(UninstallArgs),
    /// Print ready-to-paste MCP configuration snippets for any host.
    PrintConfig(PrintConfigArgs),
}

#[derive(Debug, Args)]
pub struct ReadArgs {
    pub path: String,
    #[arg(long)]
    pub offset: Option<String>,
    #[arg(long)]
    pub limit: Option<usize>,
    /// Emit 5-char anchors (overrides config `defaultAnchors`; accepts optional `=true|false`).
    #[arg(
        long,
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true,
        conflicts_with = "no_anchors"
    )]
    pub anchors: Option<bool>,
    /// Omit 5-char anchors and skip anchor allocation (overrides config `defaultAnchors`).
    #[arg(long = "no-anchors", conflicts_with = "anchors")]
    pub no_anchors: bool,
}

impl ReadArgs {
    pub fn effective_anchors_override(&self) -> Option<bool> {
        if self.no_anchors {
            Some(false)
        } else {
            self.anchors
        }
    }
}

#[derive(Debug, Args)]
pub struct OutlineArgs {
    pub path: String,
    #[arg(long, default_value_t = 2)]
    pub depth: usize,
    /// Emit 5-char anchors (overrides config `defaultAnchors`; accepts optional `=true|false`).
    #[arg(
        long,
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true,
        conflicts_with = "no_anchors"
    )]
    pub anchors: Option<bool>,
    /// Omit 5-char anchors and emit `<line>: <content>` rows without allocating anchors (overrides config `defaultAnchors`).
    #[arg(long = "no-anchors", conflicts_with = "anchors")]
    pub no_anchors: bool,
}

impl OutlineArgs {
    pub fn effective_anchors_override(&self) -> Option<bool> {
        if self.no_anchors {
            Some(false)
        } else {
            self.anchors
        }
    }
}

#[derive(Debug, Args)]
pub struct ReplaceArgs {
    #[arg(long)]
    pub remove_from: String,
    #[arg(long)]
    pub remove_to: String,
    #[arg(long)]
    pub text: String,
    #[arg(long)]
    pub path: Option<String>,
}

#[derive(Debug, Args)]
pub struct ReplaceMatchArgs {
    #[arg(long)]
    pub replace_from: String,
    #[arg(long)]
    pub replace_to: String,
    #[arg(long = "match")]
    pub needle: String,
    #[arg(long)]
    pub replacement: String,
    #[arg(long)]
    pub allow_embedded_match: bool,
    #[arg(long)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DirectionArg {
    Before,
    After,
}

impl DirectionArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Before => "before",
            Self::After => "after",
        }
    }
}

#[derive(Debug, Args)]
pub struct InsertArgs {
    #[arg(long)]
    pub anchor: String,
    #[arg(long, value_enum)]
    pub direction: DirectionArg,
    #[arg(long)]
    pub text: String,
    #[arg(long)]
    pub path: Option<String>,
}

#[derive(Debug, Args)]
pub struct CopyMoveArgs {
    #[arg(long)]
    pub source_from: String,
    #[arg(long)]
    pub source_to: String,
    #[arg(long)]
    pub anchor: String,
    #[arg(long, value_enum)]
    pub direction: DirectionArg,
    #[arg(long)]
    pub path: Option<String>,
}

#[derive(Debug, Args)]
pub struct GrepArgs {
    pub pattern: String,
    #[arg(long)]
    pub path: Option<String>,
    #[arg(long)]
    pub glob: Option<String>,
    #[arg(long)]
    pub ignore_case: bool,
    #[arg(long)]
    pub literal: bool,
    #[arg(long, default_value_t = 0)]
    pub context: usize,
    #[arg(long, default_value_t = 100)]
    pub limit: usize,
    /// Search timeout in milliseconds (overrides config `grepTimeoutMs`; clamped to 500..=300000).
    #[arg(long)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Args)]
pub struct WriteArgs {
    pub path: String,
    /// Inline file content (reads stdin if omitted).
    #[arg(long)]
    pub content: Option<String>,
}

#[derive(Debug, Args)]
pub struct BatchArgs {
    /// JSON payload containing `{"operations":[...]}` or a JSON array of operations (reads stdin if omitted).
    #[arg(long)]
    pub input: Option<String>,
}

#[derive(Debug, Args)]
pub struct UndoArgs {
    pub path: String,
}

#[derive(Debug, Args)]
pub struct ConfigArgs {
    /// Optional key=value updates (e.g. `strictInput=true`, `autoReadAll=outline`).
    #[arg(long = "set")]
    pub sets: Vec<String>,
    /// Reset config.json to defaults.
    #[arg(long)]
    pub reset: bool,
}

#[derive(Debug, Args)]
pub struct McpArgs {
    /// Optional diagnostic log file (stdout is strictly reserved for JSON-RPC).
    #[arg(long)]
    pub log_file: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct HookCommand {
    #[command(subcommand)]
    pub event: HookEvent,
}

#[derive(Debug, Subcommand)]
pub enum HookEvent {
    /// Antigravity `PreToolUse` hook handler.
    PreToolUse {
        /// Only check native write calls for echoed anchors instead of redirecting all native file/search tools.
        #[arg(long)]
        echo_guard_only: bool,
    },
    /// Antigravity `SessionStart` hook handler for optional `autoReadAll` injection.
    SessionStart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum HostTarget {
    Antigravity,
    ClaudeCode,
    Codex,
    Cursor,
    GeminiCli,
    Opencode,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PrintHostTarget {
    Antigravity,
    ClaudeCode,
    Codex,
    Cursor,
    GeminiCli,
    Opencode,
    Generic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InstallScope {
    Global,
    Workspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum BinaryMode {
    /// Auto-detect `mise` installs and bind to stable shims; otherwise use current executable.
    #[default]
    Auto,
    /// Strictly resolve and bind the `mise` shim path (errors with `mise reshim` hint if missing).
    Shim,
    /// Write the bare `hashline` command name so the host resolves it from PATH.
    Command,
    /// Always write the absolute `current_exe()` path.
    Exact,
}

#[derive(Debug, Args)]
pub struct InstallArgs {
    #[arg(long, value_enum, default_value_t = HostTarget::Antigravity)]
    pub host: HostTarget,
    #[arg(long, value_enum, default_value_t = InstallScope::Global)]
    pub scope: InstallScope,
    /// Override target plugin directory (Antigravity).
    #[arg(long)]
    pub target_dir: Option<PathBuf>,
    /// Override config file path (non-Antigravity hosts).
    #[arg(long)]
    pub config_path: Option<PathBuf>,
    /// Explicit binary path to write into host configs (overrides --binary-mode).
    #[arg(long)]
    pub binary: Option<PathBuf>,
    /// Strategy used to resolve the `hashline` executable path written into host configs.
    #[arg(long, value_enum, default_value_t = BinaryMode::Auto)]
    pub binary_mode: BinaryMode,
    /// Enable Antigravity strict PreToolUse redirect hook in `hooks.json`.
    #[arg(long)]
    pub strict_hook: bool,
}

#[derive(Debug, Args)]
pub struct UninstallArgs {
    #[arg(long, value_enum, default_value_t = HostTarget::Antigravity)]
    pub host: HostTarget,
    #[arg(long, value_enum, default_value_t = InstallScope::Global)]
    pub scope: InstallScope,
    #[arg(long)]
    pub target_dir: Option<PathBuf>,
    #[arg(long)]
    pub config_path: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct PrintConfigArgs {
    #[arg(long, value_enum, default_value_t = PrintHostTarget::Generic)]
    pub host: PrintHostTarget,
    /// Explicit binary path to render (overrides --binary-mode).
    #[arg(long)]
    pub binary: Option<PathBuf>,
    /// Strategy used to resolve the `hashline` executable path in printed config snippets.
    #[arg(long, value_enum, default_value_t = BinaryMode::Auto)]
    pub binary_mode: BinaryMode,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_and_outline_anchors_flags_cover_omit_true_false_and_conflict() {
        let omit = Cli::try_parse_from(["hashline", "read", "foo.rs"]).unwrap();
        let Command::Read(r) = omit.command else {
            panic!("expected read");
        };
        assert_eq!(r.path, "foo.rs");
        assert_eq!(r.effective_anchors_override(), None);

        let no_before =
            Cli::try_parse_from(["hashline", "read", "--no-anchors", "foo.rs"]).unwrap();
        let Command::Read(r) = no_before.command else {
            panic!("expected read");
        };
        assert_eq!(r.path, "foo.rs");
        assert_eq!(r.effective_anchors_override(), Some(false));

        let no_after = Cli::try_parse_from(["hashline", "read", "foo.rs", "--no-anchors"]).unwrap();
        let Command::Read(r) = no_after.command else {
            panic!("expected read");
        };
        assert_eq!(r.effective_anchors_override(), Some(false));

        let bare_before = Cli::try_parse_from(["hashline", "read", "--anchors", "foo.rs"]).unwrap();
        let Command::Read(r) = bare_before.command else {
            panic!("expected read");
        };
        assert_eq!(r.path, "foo.rs");
        assert_eq!(r.effective_anchors_override(), Some(true));

        let eq_false =
            Cli::try_parse_from(["hashline", "read", "--anchors=false", "foo.rs"]).unwrap();
        let Command::Read(r) = eq_false.command else {
            panic!("expected read");
        };
        assert_eq!(r.effective_anchors_override(), Some(false));

        let eq_true =
            Cli::try_parse_from(["hashline", "outline", "--anchors=true", "src"]).unwrap();
        let Command::Outline(o) = eq_true.command else {
            panic!("expected outline");
        };
        assert_eq!(o.path, "src");
        assert_eq!(o.effective_anchors_override(), Some(true));

        let outline_no =
            Cli::try_parse_from(["hashline", "outline", "--no-anchors", "src"]).unwrap();
        let Command::Outline(o) = outline_no.command else {
            panic!("expected outline");
        };
        assert_eq!(o.effective_anchors_override(), Some(false));

        // Conflicting flags must fail cleanly.
        assert!(
            Cli::try_parse_from(["hashline", "read", "--anchors", "--no-anchors", "foo.rs"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["hashline", "outline", "--anchors", "--no-anchors", "src"])
                .is_err()
        );
    }
}
