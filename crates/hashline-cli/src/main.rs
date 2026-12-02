use std::io::Read;

use clap::Parser;
use hashline_cli::HashlineEngine;
use hashline_cli::batch::{execute_batch_with_warnings, parse_batch_value};
use hashline_cli::cli::{Cli, Command, HookEvent};
use hashline_cli::copy_move::{CopyMoveRequest, execute_copy, execute_move};
use hashline_cli::edit::{InsertRequest, ReplaceRequest, execute_insert, execute_replace};
use hashline_cli::error::{ContentBlock, ErrorCode, HashlineError, ToolOutput};
use hashline_cli::grep::{GrepRequest, execute_grep};
use hashline_cli::hook::{run_pre_tool_use_stdio, run_session_start_stdio};
use hashline_cli::install::{render_print_config, run_install, run_uninstall};
use hashline_cli::mcp;
use hashline_cli::outline::{OutlineRequest, execute_outline};
use hashline_cli::read::{ReadRequest, execute_read};
use hashline_cli::replace_match::{ReplaceMatchRequest, execute_replace_match};
use hashline_cli::undo::{UndoRequest, execute_undo};
use hashline_cli::write::{WriteRequest, execute_write};

fn print_output(out: &ToolOutput, as_json: bool) {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&out.structured_content)
                .unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        for block in &out.content {
            match block {
                ContentBlock::Text { text } => println!("{text}"),
                ContentBlock::Image { mime_type, data } => {
                    println!("[image {mime_type}, {} base64 chars]", data.len());
                }
            }
        }
    }
}

fn read_stdin_to_string() -> Result<String, HashlineError> {
    let mut buf = String::new();
    std::io::stdin()
        .read_to_string(&mut buf)
        .map_err(|e| HashlineError::new(ErrorCode::Access, format!("Failed to read stdin: {e}")))?;
    Ok(buf)
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    let open_engine = |session_override: Option<String>| {
        HashlineEngine::open(
            cli.cwd.clone(),
            cli.root.clone(),
            cli.restrict_root,
            cli.state_dir.as_deref(),
            session_override.unwrap_or_else(|| cli.session.clone()),
        )
    };

    let res: Result<Option<ToolOutput>, HashlineError> = match cli.command {
        Command::Config(args) => open_engine(None)
            .and_then(|eng| eng.update_config_kv(&args.sets, args.reset))
            .map(|cfg| {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&cfg).unwrap_or_else(|_| "{}".to_string())
                );
                None
            }),
        Command::ClearAnchors => open_engine(None)
            .and_then(|eng| eng.clear_anchors())
            .map(|()| {
                Some(ToolOutput::ok_text(
                    "Cleared session anchor claims.".to_string(),
                    serde_json::json!({ "kind": "clear_anchors" }),
                ))
            }),
        Command::Read(args) => open_engine(None).and_then(|eng| {
            let anchors = args.effective_anchors_override();
            execute_read(
                &eng,
                &ReadRequest {
                    path: args.path,
                    offset: args.offset,
                    limit: args.limit,
                    anchors,
                },
            )
            .map(Some)
        }),
        Command::Outline(args) => open_engine(None).and_then(|eng| {
            let anchors = args.effective_anchors_override();
            execute_outline(
                &eng,
                &OutlineRequest {
                    path: args.path,
                    depth: args.depth,
                    anchors,
                },
            )
            .map(Some)
        }),
        Command::Replace(args) => open_engine(None).and_then(|eng| {
            execute_replace(
                &eng,
                &ReplaceRequest {
                    remove_from: args.remove_from,
                    remove_to: args.remove_to,
                    text: args.text,
                    path: args.path,
                },
            )
            .map(Some)
        }),
        Command::ReplaceMatch(args) => open_engine(None).and_then(|eng| {
            execute_replace_match(
                &eng,
                &ReplaceMatchRequest {
                    replace_from: args.replace_from,
                    replace_to: args.replace_to,
                    needle: args.needle,
                    replacement: args.replacement,
                    allow_embedded_match: args.allow_embedded_match,
                    path: args.path,
                },
            )
            .map(Some)
        }),
        Command::Insert(args) => open_engine(None).and_then(|eng| {
            execute_insert(
                &eng,
                &InsertRequest {
                    anchor: args.anchor,
                    direction: args.direction.as_str().to_string(),
                    text: args.text,
                    path: args.path,
                },
            )
            .map(Some)
        }),
        Command::Copy(args) => open_engine(None).and_then(|eng| {
            execute_copy(
                &eng,
                &CopyMoveRequest {
                    source_from: args.source_from,
                    source_to: args.source_to,
                    anchor: args.anchor,
                    direction: args.direction.as_str().to_string(),
                    path: args.path,
                },
            )
            .map(Some)
        }),
        Command::Move(args) => open_engine(None).and_then(|eng| {
            execute_move(
                &eng,
                &CopyMoveRequest {
                    source_from: args.source_from,
                    source_to: args.source_to,
                    anchor: args.anchor,
                    direction: args.direction.as_str().to_string(),
                    path: args.path,
                },
            )
            .map(Some)
        }),
        Command::Grep(args) => open_engine(None).and_then(|eng| {
            let effective_timeout_ms = args
                .timeout_ms
                .map(hashline_cli::config::clamp_grep_timeout_ms)
                .unwrap_or_else(|| {
                    eng.config
                        .lock()
                        .map(|c| c.grep_timeout_ms)
                        .unwrap_or(hashline_cli::config::DEFAULT_GREP_TIMEOUT_MS)
                });
            execute_grep(
                &eng,
                &GrepRequest {
                    pattern: args.pattern,
                    path: args.path,
                    glob: args.glob,
                    ignore_case: args.ignore_case,
                    literal: args.literal,
                    context: args.context,
                    limit: args.limit,
                    timeout_ms: Some(effective_timeout_ms),
                },
            )
            .map(Some)
        }),
        Command::Write(args) => open_engine(None).and_then(|eng| {
            let content = match args.content {
                Some(c) => c,
                None => read_stdin_to_string()?,
            };
            execute_write(
                &eng,
                &WriteRequest {
                    path: args.path,
                    content,
                },
            )
            .map(Some)
        }),
        Command::Batch(args) => open_engine(None).and_then(|eng| {
            let raw = match args.input {
                Some(s) => s,
                None => read_stdin_to_string()?,
            };
            let val: serde_json::Value = serde_json::from_str(&raw).map_err(|_| {
                HashlineError::new(
                    ErrorCode::BadShape,
                    "Batch input must be JSON `{ \"operations\": [...] }` or a JSON array of operations.",
                )
            })?;
            let strict_input = eng.config.lock().map(|c| c.strict_input).unwrap_or(false);
            let (req, op_warnings) = parse_batch_value(&val, strict_input, true)?;
            execute_batch_with_warnings(&eng, &req, &op_warnings).map(Some)
        }),
        Command::Undo(args) => open_engine(None)
            .and_then(|eng| execute_undo(&eng, &UndoRequest { path: args.path }).map(Some)),
        Command::Mcp(args) => {
            let mcp_session = if cli.session == "cli-default" {
                format!("mcp-{}", std::process::id())
            } else {
                cli.session.clone()
            };
            match open_engine(Some(mcp_session)) {
                Ok(eng) => match mcp::run_stdio(eng, args.log_file).await {
                    Ok(()) => Ok(None),
                    Err(err) => Err(HashlineError::new(
                        ErrorCode::Access,
                        format!("MCP server I/O error: {err}"),
                    )),
                },
                Err(err) => Err(err),
            }
        }
        Command::Hook(cmd) => match cmd.event {
            HookEvent::PreToolUse { echo_guard_only } => {
                run_pre_tool_use_stdio(echo_guard_only).map(|()| None)
            }
            HookEvent::SessionStart => {
                run_session_start_stdio(cli.state_dir.as_deref()).map(|()| None)
            }
        },
        Command::Install(args) => run_install(&args).map(|reports| {
            if cli.json {
                let items: Vec<_> = reports
                    .iter()
                    .map(|r| {
                        serde_json::json!({
                            "host": r.host,
                            "path": r.path,
                            "action": r.action,
                            "notes": r.notes
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&items).unwrap());
            } else {
                for r in &reports {
                    println!("{} [{}]: {}", r.action, r.host, r.path.display());
                    for note in &r.notes {
                        println!("  {note}");
                    }
                }
            }
            None
        }),
        Command::Uninstall(args) => run_uninstall(&args).map(|reports| {
            if cli.json {
                let items: Vec<_> = reports
                    .iter()
                    .map(|r| {
                        serde_json::json!({
                            "host": r.host,
                            "path": r.path,
                            "action": r.action,
                            "notes": r.notes
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&items).unwrap());
            } else {
                for r in &reports {
                    println!("{} [{}]: {}", r.action, r.host, r.path.display());
                    for note in &r.notes {
                        println!("  {note}");
                    }
                }
            }
            None
        }),
        Command::PrintConfig(args) => render_print_config(&args).map(|snippet| {
            println!("{snippet}");
            None
        }),
    };

    match res {
        Ok(Some(out)) => print_output(&out, cli.json),
        Ok(None) => {}
        Err(err) => {
            let out = ToolOutput::from_error(&err);
            if cli.json {
                print_output(&out, true);
            } else {
                eprintln!("{}", err.formatted_text());
            }
            std::process::exit(1);
        }
    }
}
