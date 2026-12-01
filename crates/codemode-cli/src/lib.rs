pub mod cli;
pub mod dts;
pub mod hook;
pub mod host_tools;
pub mod install;
pub mod mcp;
pub mod options;
pub mod sandbox;
pub mod shell;
pub mod transpile;

use std::fs;
use std::io::{self, Read};

use anyhow::{Context, Result};

use crate::cli::{Cli, Command, ExecArgs, HookCommand};
use crate::host_tools::HostContext;
use crate::options::BudgetCeilings;
use crate::sandbox::{ExecuteRequest, OutputBlock};

pub async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Exec(args) => run_exec(args).await,
        Command::Mcp(args) => mcp::run_stdio(args).await,
        Command::Hook(hook_args) => match hook_args.command {
            HookCommand::PreToolUse(args) => hook::run_pre_tool_use(&args),
        },
        Command::Install(args) => {
            install::run_install(&args)?;
            Ok(())
        }
        Command::Uninstall(args) => {
            install::run_uninstall(&args)?;
            Ok(())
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

async fn run_exec(args: ExecArgs) -> Result<()> {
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
    let ceilings = BudgetCeilings::default();
    let result = sandbox::execute(
        host_ctx,
        ExecuteRequest {
            code,
            explicit_timeout_ms: args.timeout_ms,
            explicit_max_output_tokens: args.max_output_tokens,
            ceilings,
        },
    )
    .await?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        for block in &result.blocks {
            match block {
                OutputBlock::Text { text } => println!("{text}"),
                OutputBlock::Image { mime_type, data } => {
                    println!("[image {mime_type}, {} base64 chars]", data.len());
                }
            }
        }
    }

    Ok(())
}
