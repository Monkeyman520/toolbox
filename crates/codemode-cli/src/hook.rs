use std::io::{self, Read};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cli::PreToolUseArgs;

const BLOCKED_NATIVE_TOOLS: &[&str] = &[
    "read_file",
    "view_file",
    "view_file_outline",
    "view_code_item",
    "write_file",
    "create_file",
    "write_to_file",
    "edit_file",
    "replace_file_content",
    "multi_replace_file_content",
    "run_command",
    "grep_search",
    "find_by_name",
    "list_dir",
    "list_directory",
    "search_directory",
    "find_file",
];

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreToolUseInput {
    pub tool_call: Option<HookToolCall>,
    pub hook_event_name: Option<String>,
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookToolCall {
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreToolUseDecision {
    pub decision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub fn evaluate_pre_tool_use(
    input: &PreToolUseInput,
    extra_allow: &[String],
) -> PreToolUseDecision {
    let Some(tool_call) = &input.tool_call else {
        return allow();
    };

    let tool_name = tool_call.name.trim();
    if tool_name.is_empty() {
        return allow();
    }

    if is_explicitly_allowed(tool_name, extra_allow) {
        return allow();
    }

    if tool_name == "codemode" || tool_name == "mcp_codemode_codemode" {
        return allow();
    }

    if tool_name == "call_mcp_tool" {
        let server = tool_call
            .args
            .get("ServerName")
            .or_else(|| tool_call.args.get("serverName"))
            .and_then(Value::as_str);
        if server == Some("codemode") {
            return allow();
        }
    }

    if BLOCKED_NATIVE_TOOLS.contains(&tool_name) {
        return PreToolUseDecision {
            decision: "deny".to_string(),
            reason: Some(format!(
                "Strict CodeMode is enabled: use the `codemode` tool (`tools.read`, `tools.write`, `tools.edit`, `tools.bash`) instead of calling `{tool_name}` directly."
            )),
        };
    }

    allow()
}

pub fn run_pre_tool_use(args: &PreToolUseArgs) -> Result<()> {
    let mut raw = String::new();
    io::stdin()
        .read_to_string(&mut raw)
        .context("failed to read PreToolUse JSON from stdin")?;

    let input: PreToolUseInput = if raw.trim().is_empty() {
        PreToolUseInput::default()
    } else {
        serde_json::from_str(&raw).context("failed to parse PreToolUse protojson payload")?
    };

    let mut allow_list = args.allow.clone();
    if let Ok(env_allow) = std::env::var("CODEMODE_HOOK_ALLOW") {
        for item in env_allow
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            allow_list.push(item.to_string());
        }
    }

    let decision = evaluate_pre_tool_use(&input, &allow_list);
    println!("{}", serde_json::to_string(&decision)?);
    Ok(())
}

fn allow() -> PreToolUseDecision {
    PreToolUseDecision {
        decision: "allow".to_string(),
        reason: None,
    }
}

fn is_explicitly_allowed(tool_name: &str, extra_allow: &[String]) -> bool {
    extra_allow.iter().any(|entry| entry == tool_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn denies_native_file_and_shell_tools_with_redirect() {
        for name in ["read_file", "write_file", "edit_file", "run_command"] {
            let input: PreToolUseInput = serde_json::from_value(json!({
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "id": "call_1",
                    "name": name,
                    "args": {}
                }
            }))
            .unwrap();
            let decision = evaluate_pre_tool_use(&input, &[]);
            assert_eq!(decision.decision, "deny", "expected deny for {name}");
            assert!(
                decision
                    .reason
                    .as_deref()
                    .unwrap_or("")
                    .contains("codemode"),
                "expected redirect reason mentioning codemode for {name}"
            );
        }
    }

    #[test]
    fn allows_codemode_and_control_tools() {
        for name in [
            "mcp_codemode_codemode",
            "codemode",
            "ask_question",
            "update_steps",
            "finish",
        ] {
            let input: PreToolUseInput = serde_json::from_value(json!({
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "id": "call_2",
                    "name": name,
                    "args": {}
                }
            }))
            .unwrap();
            let decision = evaluate_pre_tool_use(&input, &[]);
            assert_eq!(decision.decision, "allow", "expected allow for {name}");
            assert!(decision.reason.is_none());
        }
    }

    #[test]
    fn honors_extra_allow_override() {
        let input: PreToolUseInput = serde_json::from_value(json!({
            "toolCall": {
                "name": "read_file",
                "args": {}
            }
        }))
        .unwrap();
        let decision = evaluate_pre_tool_use(&input, &["read_file".to_string()]);
        assert_eq!(decision.decision, "allow");
    }
}
