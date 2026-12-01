use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::cli::McpArgs;
use crate::dts::CODEMODE_DTS;
use crate::host_tools::HostContext;
use crate::options::BudgetCeilings;
use crate::sandbox::{self, ExecuteRequest, OutputBlock};

const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";

#[derive(Debug, Clone)]
pub struct McpServerConfig {
    pub host_ctx: HostContext,
    pub ceilings: BudgetCeilings,
    pub log_file: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i64,
    message: String,
}

#[derive(Debug, Deserialize)]
struct ToolCallParams {
    name: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Debug, Deserialize)]
struct CodemodeToolArgs {
    code: String,
    cwd: Option<String>,
    timeout_ms: Option<u64>,
    max_output_tokens: Option<usize>,
}

pub async fn run_stdio(args: McpArgs) -> Result<()> {
    let host_ctx = crate::build_host_context(args.cwd, args.root, args.restrict_root)?;
    let mut ceilings = BudgetCeilings::default();
    if let Some(max_timeout) = args.max_timeout_ms {
        ceilings.max_timeout_ms = max_timeout.max(1);
        ceilings.default_timeout_ms = ceilings.default_timeout_ms.min(ceilings.max_timeout_ms);
    }
    if let Some(max_tokens) = args.max_output_tokens {
        ceilings.max_output_tokens_ceiling = max_tokens.max(1);
        ceilings.default_max_output_tokens = ceilings
            .default_max_output_tokens
            .min(ceilings.max_output_tokens_ceiling);
    }

    let config = McpServerConfig {
        host_ctx,
        ceilings,
        log_file: args.log_file,
    };

    log_diag(&config, "codemode mcp stdio server starting");

    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut reader = BufReader::new(stdin);
    let mut line = String::new();

    loop {
        line.clear();
        let bytes = reader.read_line(&mut line).await?;
        if bytes == 0 {
            log_diag(&config, "stdin closed; shutting down cleanly");
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some(response) = handle_raw_message(&config, trimmed).await {
            let encoded = serde_json::to_string(&response)?;
            stdout.write_all(encoded.as_bytes()).await?;
            stdout.write_all(b"\n").await?;
            stdout.flush().await?;
        }
    }

    Ok(())
}

pub async fn handle_raw_message(config: &McpServerConfig, raw: &str) -> Option<Value> {
    let req: JsonRpcRequest = match serde_json::from_str(raw) {
        Ok(req) => req,
        Err(err) => {
            log_diag(config, &format!("malformed JSON-RPC request: {err}"));
            return Some(error_response(
                Value::Null,
                -32700,
                format!("Parse error: {err}"),
            ));
        }
    };

    // JSON-RPC notifications omit `id` and must not receive a response.
    let id = req.id?;

    let resp = match req.method.as_str() {
        "initialize" => handle_initialize(id, &req.params),
        "ping" => ok_response(id, json!({})),
        "tools/list" => handle_tools_list(id),
        "tools/call" => handle_tools_call(config, id, req.params).await,
        other => error_response(id, -32601, format!("Method not found: {other}")),
    };

    Some(resp)
}

fn handle_initialize(id: Value, params: &Value) -> Value {
    let protocol_version = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_PROTOCOL_VERSION);

    ok_response(
        id,
        json!({
            "protocolVersion": protocol_version,
            "capabilities": {
                "tools": {
                    "listChanged": false
                }
            },
            "serverInfo": {
                "name": "codemode",
                "version": env!("CARGO_PKG_VERSION")
            },
            "instructions": "Pi-style isolated QuickJS CodeMode server. Batch file reads, filtering, surgical edits, and shell commands into one TypeScript/JavaScript script executed via the `codemode` tool."
        }),
    )
}

fn handle_tools_list(id: Value) -> Value {
    let description = format!(
        "Execute a JavaScript or TypeScript script inside an isolated per-call QuickJS sandbox with Pi-style local tools (`tools.read`, `tools.write`, `tools.edit`, `tools.bash`) and output helpers (`text`, `image`). Batch parallel reads, filtering, edits, and command checks in one call so intermediate payloads never bloat LLM context.\n\n```ts\n{CODEMODE_DTS}```"
    );

    ok_response(
        id,
        json!({
            "tools": [
                {
                    "name": "codemode",
                    "description": description,
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "code": {
                                "type": "string",
                                "description": "JavaScript or TypeScript async script body. Supports top-level `await`, `return`, `text(...)`, `image(...)`, and optional first-line `// @options: {\"timeout_ms\": ..., \"max_output_tokens\": ...}`."
                            },
                            "cwd": {
                                "type": "string",
                                "description": "Optional working directory override for relative paths and shell commands."
                            },
                            "timeout_ms": {
                                "type": "integer",
                                "minimum": 1,
                                "description": "Optional execution timeout in milliseconds (clamped to server ceiling)."
                            },
                            "max_output_tokens": {
                                "type": "integer",
                                "minimum": 1,
                                "description": "Optional output token budget (clamped to server ceiling)."
                            }
                        },
                        "required": ["code"],
                        "additionalProperties": false
                    }
                }
            ]
        }),
    )
}

async fn handle_tools_call(config: &McpServerConfig, id: Value, params: Value) -> Value {
    let parsed: ToolCallParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(err) => {
            return error_response(id, -32602, format!("Invalid tools/call params: {err}"));
        }
    };

    if parsed.name != "codemode" {
        return error_response(id, -32602, format!("Unknown tool: {}", parsed.name));
    }

    let args: CodemodeToolArgs = match serde_json::from_value(parsed.arguments) {
        Ok(a) => a,
        Err(err) => {
            return error_response(id, -32602, format!("Invalid `codemode` arguments: {err}"));
        }
    };

    let mut effective_ctx = config.host_ctx.clone();
    if let Some(ref cwd_override) = args.cwd {
        match config.host_ctx.resolve_path(cwd_override) {
            Ok(resolved_cwd) => effective_ctx.cwd = resolved_cwd,
            Err(err) => {
                return ok_response(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": err.to_string() }],
                        "isError": true
                    }),
                );
            }
        }
    }

    let result = sandbox::execute(
        effective_ctx,
        ExecuteRequest {
            code: args.code,
            explicit_timeout_ms: args.timeout_ms,
            explicit_max_output_tokens: args.max_output_tokens,
            ceilings: config.ceilings,
        },
    )
    .await;

    match result {
        Ok(exec_res) => {
            let content: Vec<Value> = exec_res
                .blocks
                .into_iter()
                .map(|block| match block {
                    OutputBlock::Text { text } => json!({
                        "type": "text",
                        "text": text
                    }),
                    OutputBlock::Image { data, mime_type } => json!({
                        "type": "image",
                        "data": data,
                        "mimeType": mime_type
                    }),
                })
                .collect();

            ok_response(
                id,
                json!({
                    "content": content,
                    "isError": false
                }),
            )
        }
        Err(err) => {
            log_diag(config, &format!("codemode execution error: {err}"));
            ok_response(
                id,
                json!({
                    "content": [{ "type": "text", "text": err.to_string() }],
                    "isError": true
                }),
            )
        }
    }
}

fn ok_response(id: Value, result: Value) -> Value {
    serde_json::to_value(JsonRpcResponse {
        jsonrpc: "2.0",
        id,
        result: Some(result),
        error: None,
    })
    .expect("serializing JsonRpcResponse cannot fail")
}

fn error_response(id: Value, code: i64, message: String) -> Value {
    serde_json::to_value(JsonRpcResponse {
        jsonrpc: "2.0",
        id,
        result: None,
        error: Some(JsonRpcError { code, message }),
    })
    .expect("serializing JsonRpcResponse cannot fail")
}

fn log_diag(config: &McpServerConfig, message: &str) {
    if let Some(path) = &config.log_file {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "[codemode-mcp] {message}");
        }
    } else {
        eprintln!("[codemode-mcp] {message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn test_config(dir: &TempDir) -> McpServerConfig {
        McpServerConfig {
            host_ctx: HostContext::new(dir.path().to_path_buf(), None).unwrap(),
            ceilings: BudgetCeilings::default(),
            log_file: None,
        }
    }

    #[tokio::test]
    async fn handles_initialize_tools_list_and_call() {
        let dir = TempDir::new().unwrap();
        let cfg = test_config(&dir);

        let init = handle_raw_message(
            &cfg,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
        )
        .await
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "codemode");

        // Notification yields no response
        assert!(
            handle_raw_message(
                &cfg,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
            )
            .await
            .is_none()
        );

        let list = handle_raw_message(&cfg, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .await
            .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "codemode");
        assert!(
            tools[0]["description"]
                .as_str()
                .unwrap()
                .contains("tools.read")
        );

        let call = handle_raw_message(
            &cfg,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"codemode","arguments":{"code":"const x: number = 21 * 2; return x;"}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(call["result"]["isError"], false);
        assert_eq!(call["result"]["content"][0]["type"], "text");
        assert_eq!(call["result"]["content"][0]["text"], "42");
    }

    #[tokio::test]
    async fn handles_unknown_tool_and_malformed_json() {
        let dir = TempDir::new().unwrap();
        let cfg = test_config(&dir);

        let bad_json = handle_raw_message(&cfg, "{not valid json").await.unwrap();
        assert_eq!(bad_json["error"]["code"], -32700);

        let unknown_tool = handle_raw_message(
            &cfg,
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"other","arguments":{}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(unknown_tool["error"]["code"], -32602);
    }
}
