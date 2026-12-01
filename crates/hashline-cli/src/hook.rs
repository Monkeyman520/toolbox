use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::HashlineEngine;
use crate::auto_read_all::build_auto_read_all_injection;
use crate::error::{ErrorCode, HashlineError, HashlineResult};
use crate::fidelity::detect_write_hash_echo;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreToolUseInput {
    tool_call: Option<ToolCallPayload>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolCallPayload {
    name: String,
    #[serde(default)]
    args: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionStartInput {
    conversation_id: Option<String>,
    cwd: Option<String>,
    #[serde(default)]
    workspace_paths: Vec<String>,
}

/// Evaluate Antigravity `PreToolUse` camelCase protojson payload.
pub fn evaluate_pre_tool_use(raw_json: &str, echo_guard_only: bool) -> HashlineResult<Value> {
    let parsed: PreToolUseInput = serde_json::from_str(raw_json).map_err(|err| {
        HashlineError::new(
            ErrorCode::BadShape,
            format!("Invalid PreToolUse hook payload: {err}"),
        )
    })?;

    let Some(call) = parsed.tool_call else {
        return Ok(json!({ "decision": "allow" }));
    };

    let name = call.name.as_str();

    // Always allow hashline MCP tools themselves.
    if name.starts_with("mcp_hashline_") || name == "hashline" {
        return Ok(json!({ "decision": "allow" }));
    }

    // Check write-echo guard for native write tools even in echo-guard-only mode.
    if matches!(name, "write_file" | "create_file" | "write_to_file") {
        let content = call
            .args
            .get("Content")
            .or_else(|| call.args.get("content"))
            .or_else(|| call.args.get("CodeContent"))
            .and_then(Value::as_str);
        if let Some(body) = content
            && let Some((line_no, preview)) = detect_write_hash_echo(body)
        {
            return Ok(json!({
                "decision": "deny",
                "reason": format!(
                    "[E_WRITE_HASH_ECHO] Native `{name}` content echoes a served anchor/diff/grep row at line {line_no} (`{preview}`). Strip copied `anchor│` prefixes or use `mcp_hashline_write`."
                )
            }));
        }
        if echo_guard_only {
            return Ok(json!({ "decision": "allow" }));
        }
    }

    if echo_guard_only {
        return Ok(json!({ "decision": "allow" }));
    }

    let redirect = match name {
        "read_file" | "view_file" => Some("mcp_hashline_read"),
        "edit_file" | "replace_file_content" => {
            Some("mcp_hashline_replace / mcp_hashline_replace_match / mcp_hashline_insert")
        }
        "multi_replace_file_content" => Some("mcp_hashline_batch"),
        "write_file" | "create_file" | "write_to_file" => Some("mcp_hashline_write"),
        "grep_search" => Some("mcp_hashline_grep"),
        _ => None,
    };

    if let Some(target) = redirect {
        Ok(json!({
            "decision": "deny",
            "reason": format!(
                "Strict hashline hook is active: use `{target}` instead of native `{name}` so edits remain anchor-verified and undoable."
            )
        }))
    } else {
        Ok(json!({ "decision": "allow" }))
    }
}

/// Evaluate Antigravity `SessionStart` camelCase protojson payload for optional `autoReadAll` injection.
pub fn evaluate_session_start(
    raw_json: &str,
    explicit_state_dir: Option<&Path>,
) -> HashlineResult<Value> {
    let parsed: SessionStartInput = serde_json::from_str(raw_json).unwrap_or(SessionStartInput {
        conversation_id: None,
        cwd: None,
        workspace_paths: Vec::new(),
    });

    let cwd = parsed
        .cwd
        .filter(|s| !s.trim().is_empty())
        .or_else(|| parsed.workspace_paths.first().cloned())
        .map(PathBuf::from);
    let session = parsed
        .conversation_id
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "antigravity-session".to_string());

    let engine = HashlineEngine::open(cwd, None, false, explicit_state_dir, session)?;
    match build_auto_read_all_injection(&engine)? {
        Some(text) => Ok(json!({
            "injectSteps": [
                {
                    "systemMessage": {
                        "systemMessage": text
                    }
                }
            ]
        })),
        None => Ok(json!({})),
    }
}

pub fn run_pre_tool_use_stdio(echo_guard_only: bool) -> HashlineResult<()> {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .map_err(|e| HashlineError::new(ErrorCode::Access, format!("Failed to read stdin: {e}")))?;
    let out = evaluate_pre_tool_use(&input, echo_guard_only)?;
    println!(
        "{}",
        serde_json::to_string(&out).unwrap_or_else(|_| r#"{"decision":"allow"}"#.to_string())
    );
    Ok(())
}

pub fn run_session_start_stdio(explicit_state_dir: Option<&Path>) -> HashlineResult<()> {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .map_err(|e| HashlineError::new(ErrorCode::Access, format!("Failed to read stdin: {e}")))?;
    let out = evaluate_session_start(&input, explicit_state_dir)?;
    println!(
        "{}",
        serde_json::to_string(&out).unwrap_or_else(|_| "{}".to_string())
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn pre_tool_use_redirects_native_tools_and_allows_hashline_and_control_tools() {
        let deny_read = evaluate_pre_tool_use(
            r#"{"toolCall":{"id":"1","name":"read_file","args":{"Path":"a.rs"}}}"#,
            false,
        )
        .unwrap();
        assert_eq!(deny_read["decision"], "deny");
        assert!(
            deny_read["reason"]
                .as_str()
                .unwrap()
                .contains("mcp_hashline_read")
        );

        let allow_hl = evaluate_pre_tool_use(
            r#"{"toolCall":{"id":"2","name":"mcp_hashline_read","args":{"path":"a.rs"}}}"#,
            false,
        )
        .unwrap();
        assert_eq!(allow_hl["decision"], "allow");

        let allow_ctrl = evaluate_pre_tool_use(
            r#"{"toolCall":{"id":"3","name":"ask_question","args":{}}}"#,
            false,
        )
        .unwrap();
        assert_eq!(allow_ctrl["decision"], "allow");

        let echo_deny = evaluate_pre_tool_use(
            r#"{"toolCall":{"id":"4","name":"write_file","args":{"Content":"dafox│hello\n"}}}"#,
            true,
        )
        .unwrap();
        assert_eq!(echo_deny["decision"], "deny");
        assert!(
            echo_deny["reason"]
                .as_str()
                .unwrap()
                .contains("E_WRITE_HASH_ECHO")
        );
    }

    #[test]
    fn session_start_injects_only_when_auto_read_all_enabled() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::create_dir(ws.path().join(".git")).unwrap();
        fs::write(ws.path().join("app.rs"), "pub fn run() {}\n").unwrap();

        let payload = json!({
            "conversationId": "conv-1",
            "cwd": ws.path().to_string_lossy(),
        })
        .to_string();

        // Off by default -> `{}`
        let empty = evaluate_session_start(&payload, Some(state.path())).unwrap();
        assert_eq!(empty, json!({}));

        // Enable outline mode -> returns injectSteps
        let eng = HashlineEngine::open(None, None, false, Some(state.path()), "cfg").unwrap();
        eng.update_config_kv(&["autoReadAll=outline".into()], false)
            .unwrap();
        let injected = evaluate_session_start(&payload, Some(state.path())).unwrap();
        let msg = injected["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .unwrap();
        assert!(msg.contains("app.rs"));
    }
}
