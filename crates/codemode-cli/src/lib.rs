pub mod cli;
pub mod declarations;
pub mod dts;
pub mod hook;
pub mod host_tools;
pub mod install;
pub mod mcp;
pub mod options;
pub mod sandbox;
pub mod shell;
pub mod store;
pub mod tool_registry;
pub mod tool_search;
pub mod transpile;
pub mod upstream_mcp;

use std::fs;
use std::io::{self, Read};
use std::process::ExitCode;

use anyhow::{Context, Result};

use crate::cli::{Cli, Command, ExecArgs, HookCommand};
use crate::host_tools::HostContext;
use crate::options::BudgetCeilings;
use crate::sandbox::{
    ExecuteRequest, OutputBlock, format_execution_result, format_image_save_note,
};
use crate::store::{StoreBackend, resolve_store_file};
use crate::tool_registry::{ToolFilterPolicy, ToolRegistry};
use crate::upstream_mcp::{McpServersConfig, resolve_mcp_config_path};

pub async fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Command::Exec(args) => run_exec(args).await,
        Command::Mcp(args) => {
            mcp::run_stdio(args).await?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Hook(hook_args) => match hook_args.command {
            HookCommand::PreToolUse(args) => {
                hook::run_pre_tool_use(&args)?;
                Ok(ExitCode::SUCCESS)
            }
        },
        Command::Install(args) => {
            install::run_install(&args)?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Uninstall(args) => {
            install::run_uninstall(&args)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

pub fn build_host_context(
    cwd: Option<std::path::PathBuf>,
    root: Option<std::path::PathBuf>,
    restrict_root: bool,
) -> Result<HostContext> {
    let effective_cwd = match cwd {
        Some(path) => path,
        None => std::env::current_dir().context("failed to determine current directory")?,
    };
    let effective_root = if restrict_root {
        Some(root.unwrap_or_else(|| effective_cwd.clone()))
    } else {
        None
    };
    Ok(HostContext::new(effective_cwd, effective_root)?)
}

/// Constructs the session [`ToolRegistry`] from CLI flags and environment configuration without
/// blocking on upstream MCP connections.
pub fn build_tool_registry(
    mcp_config: Option<std::path::PathBuf>,
    no_builtin_tools: bool,
    allow_tools: &[String],
) -> Result<std::sync::Arc<ToolRegistry>> {
    let config = match resolve_mcp_config_path(mcp_config) {
        Some(path) => Some(McpServersConfig::load_from_path(&path)?),
        None => None,
    };
    let policy = ToolFilterPolicy::from_cli(no_builtin_tools, allow_tools);
    Ok(std::sync::Arc::new(ToolRegistry::new(config, policy)))
}

async fn run_exec(args: ExecArgs) -> Result<ExitCode> {
    let code = if let Some(inline) = args.code {
        inline
    } else if let Some(script_path) = args.script {
        fs::read_to_string(&script_path)
            .with_context(|| format!("failed to read script `{}`", script_path.display()))?
    } else {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .context("failed to read script from stdin")?;
        buf
    };

    let host_ctx = build_host_context(args.cwd, args.root, args.restrict_root)?;
    let store_path = resolve_store_file(args.store_file);
    let store = StoreBackend::open(store_path)?;
    let registry = build_tool_registry(args.mcp_config, args.no_builtin_tools, &args.allow_tools)?;
    let ceilings = BudgetCeilings::default();
    let result = sandbox::execute(
        host_ctx,
        ExecuteRequest {
            code,
            explicit_timeout_ms: args.timeout_ms,
            explicit_max_output_tokens: args.max_output_tokens,
            ceilings,
            cancel: None,
            store: Some(store),
            registry: Some(std::sync::Arc::clone(&registry)),
        },
    )
    .await;
    registry.shutdown().await;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!("{}", format_execution_result(&result));
        for block in &result.blocks {
            if let OutputBlock::Image {
                mime_type,
                data,
                byte_length,
                saved_path,
                save_error,
            } = block
            {
                if let Some(note) = format_image_save_note(
                    mime_type,
                    *byte_length,
                    saved_path.as_deref(),
                    save_error.as_deref(),
                ) {
                    println!("{note}");
                }
                println!("[image {mime_type}, {} base64 chars]", data.len());
            }
        }
    }

    if result.ok {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}
