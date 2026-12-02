use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::HashlineEngine;
use crate::batch::{BatchRequest, execute_batch_with_warnings, parse_batch_value};
use crate::config::{DEFAULT_GREP_TIMEOUT_MS, clamp_grep_timeout_ms};
use crate::copy_move::{CopyMoveRequest, execute_copy, execute_move};
use crate::edit::{InsertRequest, ReplaceRequest, execute_insert, execute_replace_with_warnings};
use crate::error::{ContentBlock, ErrorCode, HashlineError, ToolOutput};
use crate::fidelity::{RangeAliasTool, normalize_range_pair_args};
use crate::grep::{GrepRequest, execute_grep_with_cancel};
use crate::outline::{OutlineRequest, execute_outline};
use crate::read::{ReadRequest, execute_read};
use crate::replace_match::{ReplaceMatchRequest, execute_replace_match_with_warnings};
use crate::undo::{UndoRequest, execute_undo};
use crate::write::{WriteRequest, execute_write};

const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";

pub struct McpServer {
    pub engine: HashlineEngine,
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

fn request_id_key(id: &Value) -> Option<String> {
    match id {
        Value::Number(_) | Value::String(_) => serde_json::to_string(id).ok(),
        _ => None,
    }
}

fn handle_cancelled_notification(
    server: &McpServer,
    in_flight: &Mutex<HashMap<String, Arc<AtomicBool>>>,
    params: &Value,
) {
    let Some(req_id) = params.get("requestId") else {
        log_diag(
            server,
            "received notifications/cancelled without params.requestId; ignoring",
        );
        return;
    };
    let Some(key) = request_id_key(req_id) else {
        log_diag(
            server,
            &format!(
                "received notifications/cancelled with non-scalar requestId {req_id}; ignoring"
            ),
        );
        return;
    };
    let reason = params
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("unspecified");
    if let Ok(map) = in_flight.lock()
        && let Some(flag) = map.get(&key)
    {
        flag.store(true, Ordering::Release);
        log_diag(
            server,
            &format!(
                "notifications/cancelled signalled in-flight request {key} (reason: {reason})"
            ),
        );
    } else {
        log_diag(
            server,
            &format!(
                "notifications/cancelled for unknown/completed request {key} (reason: {reason}); ignoring"
            ),
        );
    }
}

pub async fn run_stdio(engine: HashlineEngine, log_file: Option<PathBuf>) -> anyhow::Result<()> {
    let server = Arc::new(McpServer { engine, log_file });
    log_diag(&server, "hashline mcp stdio server starting");

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(response) = rx.recv().await {
            if let Ok(encoded) = serde_json::to_string(&response) {
                if stdout.write_all(encoded.as_bytes()).await.is_err() {
                    break;
                }
                if stdout.write_all(b"\n").await.is_err() {
                    break;
                }
                if stdout.flush().await.is_err() {
                    break;
                }
            }
        }
    });

    let in_flight: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let tool_serial_lock = Arc::new(tokio::sync::Mutex::new(()));
    let mut tasks = tokio::task::JoinSet::new();

    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin);
    let mut line = String::new();

    loop {
        line.clear();
        let bytes = reader.read_line(&mut line).await?;
        while tasks.try_join_next().is_some() {}
        if bytes == 0 {
            log_diag(&server, "stdin closed; draining in-flight requests");
            break;
        }
        let trimmed = line.trim().trim_start_matches('\u{FEFF}');
        if trimmed.is_empty() {
            continue;
        }

        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(err) => {
                log_diag(&server, &format!("malformed JSON-RPC request: {err}"));
                let _ = tx.send(error_response(
                    Value::Null,
                    -32700,
                    format!("Parse error: {err}"),
                ));
                continue;
            }
        };

        let Some(id) = req.id else {
            if req.method == "notifications/cancelled" {
                handle_cancelled_notification(&server, &in_flight, &req.params);
            }
            continue;
        };

        match req.method.as_str() {
            "initialize" => {
                let _ = tx.send(handle_initialize(id, &req.params));
            }
            "ping" => {
                let _ = tx.send(ok_response(id, json!({})));
            }
            "tools/list" => {
                let _ = tx.send(handle_tools_list(&server, id));
            }
            "tools/call" => {
                let cancel = Arc::new(AtomicBool::new(false));
                let id_key = request_id_key(&id);
                if let Some(ref key) = id_key
                    && let Ok(mut map) = in_flight.lock()
                {
                    map.insert(key.clone(), Arc::clone(&cancel));
                }

                let is_grep = req.params.get("name").and_then(Value::as_str) == Some("grep");
                let srv = Arc::clone(&server);
                let in_flight_ref = Arc::clone(&in_flight);
                let tx_ref = tx.clone();
                let serial = Arc::clone(&tool_serial_lock);
                let params = req.params;

                tasks.spawn(async move {
                    let _serial_guard = if is_grep {
                        None
                    } else {
                        Some(serial.lock().await)
                    };

                    let response = if cancel.load(Ordering::Acquire) {
                        None
                    } else {
                        let srv_inner = Arc::clone(&srv);
                        let cancel_inner = Arc::clone(&cancel);
                        let id_inner = id.clone();
                        tokio::task::spawn_blocking(move || {
                            handle_tools_call_with_cancel(
                                &srv_inner,
                                id_inner,
                                params,
                                Some(&cancel_inner),
                            )
                        })
                        .await
                        .ok()
                    };

                    if let Some(ref key) = id_key
                        && let Ok(mut map) = in_flight_ref.lock()
                        && map
                            .get(key)
                            .is_some_and(|existing| Arc::ptr_eq(existing, &cancel))
                    {
                        map.remove(key);
                    }

                    if cancel.load(Ordering::Acquire) {
                        log_diag(
                            &srv,
                            &format!(
                                "request {id} cancelled; suppressing stdout response per MCP 2025-03-26"
                            ),
                        );
                        return;
                    }

                    if let Some(resp) = response {
                        let _ = tx_ref.send(resp);
                    }
                });
            }
            other => {
                let _ = tx.send(error_response(
                    id,
                    -32601,
                    format!("Method not found: {other}"),
                ));
            }
        }
    }

    while tasks.join_next().await.is_some() {}
    drop(tx);
    let _ = writer_task.await;
    log_diag(&server, "hashline mcp stdio server stopped cleanly");
    Ok(())
}

pub fn handle_raw_message(server: &McpServer, raw: &str) -> Option<Value> {
    let req: JsonRpcRequest = match serde_json::from_str(raw) {
        Ok(r) => r,
        Err(err) => {
            log_diag(server, &format!("malformed JSON-RPC request: {err}"));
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
        "tools/list" => handle_tools_list(server, id),
        "tools/call" => handle_tools_call(server, id, req.params),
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
                "name": "hashline",
                "version": env!("CARGO_PKG_VERSION")
            },
            "instructions": "Hash-anchored file inspection and editing server (`pi-hashline-edit-pro` v7.2.1 parity). Every line returned by `read`, `outline`, `grep`, `write`, and post-edit diffs carries a unique 5-character lowercase anchor (`anchor│content`). Address edits by anchor—never by line number—and use `batch` for atomic multi-hunk updates."
        }),
    )
}

fn handle_tools_list(server: &McpServer, id: Value) -> Value {
    let cfg = server
        .engine
        .config
        .lock()
        .map(|c| c.clone())
        .unwrap_or_default();

    let mut tools = Vec::new();
    let req_path = |base: &[&'static str]| -> Vec<&'static str> {
        let mut v = base.to_vec();
        if cfg.require_path {
            v.push("path");
        }
        v
    };

    tools.push(json!({
        "name": "read",
        "description": "Read a text file with 5-character lowercase anchors (`anchor│content`) or return a supported image attachment. `offset` accepts a 1-based line number or a served anchor. Pass `anchors: false` for clean unanchored read-only text without consuming anchor quota.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File path (relative or absolute)." },
                "offset": { "oneOf": [{ "type": "integer", "minimum": 1 }, { "type": "string" }], "description": "1-based line number or served 5-char anchor to start from." },
                "limit": { "type": "integer", "minimum": 1, "maximum": 2000, "description": "Maximum number of lines to return." },
                "anchors": { "type": "boolean", "description": "Emit 5-char anchors (overrides config `defaultAnchors`, default true). Pass false for clean unanchored read-only text." }
            },
            "required": ["path"],
            "additionalProperties": false
        }
    }));

    if cfg.outline_enabled {
        tools.push(json!({
            "name": "outline",
            "description": "Return a structural outline of a file, directory, or glob with directly editable declaration anchors (`anchor│content`) and `[limit N]` spans. Pass `anchors: false` for `<line>: <content>` read-only navigation without consuming anchor quota.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File, directory, or glob (e.g. `src/**/*.ts`)." },
                    "depth": { "type": "integer", "minimum": 0, "maximum": 10, "description": "Nesting depth (default 2)." },
                    "anchors": { "type": "boolean", "description": "Emit 5-char anchors (overrides config `defaultAnchors`, default true). Pass false for `<line>: <content>` read-only navigation." }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        }));
    }

    tools.push(json!({
        "name": "replace",
        "description": "Replace an inclusive range of lines addressed by 5-char anchors (`remove_from`..`remove_to`). Pass `text: \"\"` to delete. Returns post-edit diff with fresh live anchors.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "remove_from": { "type": "string", "description": "5-char anchor of FIRST line to remove (inclusive)." },
                "remove_to": { "type": "string", "description": "5-char anchor of LAST line to remove (inclusive)." },
                "text": { "type": "string", "description": "Exact replacement text (`\"\"` deletes the range)." },
                "path": { "type": "string", "description": "Optional path assertion verified against anchor ownership." }
            },
            "required": req_path(&["remove_from", "remove_to", "text"]),
            "additionalProperties": false
        }
    }));

    if cfg.replace_match_enabled {
        tools.push(json!({
            "name": "replace_match",
            "description": "Replace every isolated occurrence of single-line `match` within an anchor-bounded range (`replace_from`..`replace_to`). Rejects matches embedded inside larger identifiers unless `allowEmbeddedMatch: true`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "replace_from": { "type": "string", "description": "5-char anchor of first line in range." },
                    "replace_to": { "type": "string", "description": "5-char anchor of last line in range." },
                    "match": { "type": "string", "description": "Exact single-line substring to find." },
                    "replacement": { "type": "string", "description": "Replacement text (may span lines)." },
                    "allowEmbeddedMatch": { "type": "boolean", "description": "Allow replacing inside larger identifiers (default false)." },
                    "path": { "type": "string", "description": "Optional path assertion." }
                },
                "required": req_path(&["replace_from", "replace_to", "match", "replacement"]),
                "additionalProperties": false
            }
        }));
    }

    tools.push(json!({
        "name": "insert",
        "description": "Insert lines `before` or `after` an existing anchor line without removing or modifying the anchor line. Returns post-edit diff with fresh anchors.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "anchor": { "type": "string", "description": "5-char anchor of reference line." },
                "direction": { "type": "string", "enum": ["before", "after"], "description": "Insert above (`before`) or below (`after`) anchor." },
                "text": { "type": "string", "description": "Exact text to insert (`\"\"` inserts one blank line)." },
                "path": { "type": "string", "description": "Optional path assertion." }
            },
            "required": req_path(&["anchor", "direction", "text"]),
            "additionalProperties": false
        }
    }));

    if cfg.copy_move_enabled {
        tools.push(json!({
            "name": "copy",
            "description": "Duplicate an anchor-bounded line range (`source_from`..`source_to`) before or after `anchor` in the same or another file.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source_from": { "type": "string" },
                    "source_to": { "type": "string" },
                    "anchor": { "type": "string" },
                    "direction": { "type": "string", "enum": ["before", "after"] },
                    "path": { "type": "string" }
                },
                "required": req_path(&["source_from", "source_to", "anchor", "direction"]),
                "additionalProperties": false
            }
        }));
        tools.push(json!({
            "name": "move",
            "description": "Relocate an anchor-bounded line range (`source_from`..`source_to`) before or after `anchor` in the same or another file.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source_from": { "type": "string" },
                    "source_to": { "type": "string" },
                    "anchor": { "type": "string" },
                    "direction": { "type": "string", "enum": ["before", "after"] },
                    "path": { "type": "string" }
                },
                "required": req_path(&["source_from", "source_to", "anchor", "direction"]),
                "additionalProperties": false
            }
        }));
    }

    if cfg.anchor_grep_enabled {
        tools.push(json!({
            "name": "grep",
            "description": "In-process ripgrep search returning anchored hits (`lineNumber:│ anchor│content`) and context rows directly editable without a separate `read`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Rust regex pattern (or literal when `literal: true`)." },
                    "path": { "type": "string", "description": "File or directory to search (default cwd)." },
                    "glob": { "type": "string", "description": "Optional glob filter (e.g. `*.rs`, `**/*.ts`)." },
                    "ignoreCase": { "type": "boolean" },
                    "literal": { "type": "boolean" },
                    "context": { "type": "integer", "minimum": 0 },
                    "limit": { "type": "integer", "minimum": 1 },
                    "timeoutMs": { "type": "integer", "minimum": 500, "maximum": 300000, "description": "Optional search timeout in milliseconds (overrides config `grepTimeoutMs`)." }
                },
                "required": ["pattern"],
                "additionalProperties": false
            }
        }));
    }

    tools.push(json!({
        "name": "write",
        "description": "Create or overwrite a text file atomically with `[E_WRITE_HASH_ECHO]` protection (refuses copied `anchor│` prefixes) and automatic post-write anchor rows.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "content": { "type": "string" }
            },
            "required": ["path", "content"],
            "additionalProperties": false
        }
    }));

    tools.push(json!({
        "name": "batch",
        "description": "Validate and atomically apply multiple disjoint anchored operations (`replace`, `replace_match`, `insert`, `copy`, `move`) against pre-batch state with one combined diff and one undo entry per file.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "operations": {
                    "type": "array",
                    "minItems": 1,
                    "items": {
                        "type": "object",
                        "properties": {
                            "op": { "type": "string", "enum": ["replace", "replace_match", "insert", "copy", "move"] }
                        },
                        "required": ["op"]
                    }
                }
            },
            "required": ["operations"],
            "additionalProperties": false
        }
    }));

    tools.push(json!({
        "name": "undo_last_change",
        "description": "Revert the most recent anchored edit (`replace`, `replace_match`, `insert`, `copy`, `move`, or `batch`) on `path`, restoring exact pre-edit bytes, BOM, line endings, and previous anchors. Persists across restarts.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": { "type": "string" }
            },
            "required": ["path"],
            "additionalProperties": false
        }
    }));

    ok_response(id, json!({ "tools": tools }))
}

fn handle_tools_call(server: &McpServer, id: Value, params: Value) -> Value {
    handle_tools_call_with_cancel(server, id, params, None)
}

fn handle_tools_call_with_cancel(
    server: &McpServer,
    id: Value,
    params: Value,
    cancel: Option<&AtomicBool>,
) -> Value {
    let parsed: ToolCallParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(err) => {
            return error_response(id, -32602, format!("Invalid tools/call params: {err}"));
        }
    };

    let args = parsed.arguments;
    let (strict_input, default_grep_timeout_ms) = server
        .engine
        .config
        .lock()
        .map(|c| (c.strict_input, c.grep_timeout_ms))
        .unwrap_or((false, DEFAULT_GREP_TIMEOUT_MS));
    let res = match parsed.name.as_str() {
        "read" => parse_read_args(&args).and_then(|r| execute_read(&server.engine, &r)),
        "outline" => parse_outline_args(&args).and_then(|r| execute_outline(&server.engine, &r)),
        "replace" => parse_replace_args(&args, strict_input)
            .and_then(|(r, w)| execute_replace_with_warnings(&server.engine, &r, w)),
        "replace_match" => parse_replace_match_args(&args, strict_input)
            .and_then(|(r, w)| execute_replace_match_with_warnings(&server.engine, &r, w)),
        "insert" => parse_insert_args(&args).and_then(|r| execute_insert(&server.engine, &r)),
        "copy" => parse_copy_move_args(&args).and_then(|r| execute_copy(&server.engine, &r)),
        "move" => parse_copy_move_args(&args).and_then(|r| execute_move(&server.engine, &r)),
        "grep" => parse_grep_args(&args, default_grep_timeout_ms)
            .and_then(|r| execute_grep_with_cancel(&server.engine, &r, cancel)),
        "write" => parse_write_args(&args).and_then(|r| execute_write(&server.engine, &r)),
        "batch" => parse_batch_args(&args, strict_input)
            .and_then(|(r, w)| execute_batch_with_warnings(&server.engine, &r, &w)),
        "undo_last_change" => parse_undo_args(&args).and_then(|r| execute_undo(&server.engine, &r)),
        other => {
            return error_response(id, -32602, format!("Unknown tool: {other}"));
        }
    };

    let output = match res {
        Ok(o) => o,
        Err(err) => {
            log_diag(server, &format!("tool `{}` error: {err}", parsed.name));
            ToolOutput::from_error(&err)
        }
    };

    let content: Vec<Value> = output
        .content
        .into_iter()
        .map(|b| match b {
            ContentBlock::Text { text } => json!({ "type": "text", "text": text }),
            ContentBlock::Image { data, mime_type } => json!({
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
            "structuredContent": output.structured_content,
            "isError": output.is_error
        }),
    )
}

fn req_str(args: &Value, key: &str) -> Result<String, HashlineError> {
    args.get(key)
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| {
            HashlineError::new(
                ErrorCode::BadShape,
                format!("Missing or non-string required field `{key}`."),
            )
        })
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(String::from)
}

fn parse_opt_bool(args: &Value, key: &str) -> Result<Option<bool>, HashlineError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(HashlineError::new(
            ErrorCode::BadShape,
            format!("`{key}` must be a boolean."),
        )),
    }
}

fn parse_read_args(args: &Value) -> Result<ReadRequest, HashlineError> {
    let path = req_str(args, "path")?;
    let offset = match args.get("offset") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(_) => {
            return Err(HashlineError::new(
                ErrorCode::BadShape,
                "`offset` must be a 1-based integer or 5-char anchor string.",
            ));
        }
    };
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let anchors = parse_opt_bool(args, "anchors")?;
    Ok(ReadRequest {
        path,
        offset,
        limit,
        anchors,
    })
}

fn parse_outline_args(args: &Value) -> Result<OutlineRequest, HashlineError> {
    let path = req_str(args, "path")?;
    let depth = args
        .get("depth")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(2);
    let anchors = parse_opt_bool(args, "anchors")?;
    Ok(OutlineRequest {
        path,
        depth,
        anchors,
    })
}

fn parse_replace_args(
    args: &Value,
    strict_input: bool,
) -> Result<(ReplaceRequest, Vec<String>), HashlineError> {
    let obj = args.as_object().ok_or_else(|| {
        HashlineError::new(
            ErrorCode::BadShape,
            "Tool `replace` arguments must be a JSON object.",
        )
    })?;
    let norm = normalize_range_pair_args(obj, RangeAliasTool::Replace, strict_input, "")?;
    let text = match obj.get("text") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n"),
        _ => {
            return Err(HashlineError::new(
                ErrorCode::BadShape,
                "Missing or invalid `text` field (expected string).",
            ));
        }
    };
    Ok((
        ReplaceRequest {
            remove_from: norm.from,
            remove_to: norm.to,
            text,
            path: opt_str(args, "path"),
        },
        norm.warnings,
    ))
}

fn parse_replace_match_args(
    args: &Value,
    strict_input: bool,
) -> Result<(ReplaceMatchRequest, Vec<String>), HashlineError> {
    let obj = args.as_object().ok_or_else(|| {
        HashlineError::new(
            ErrorCode::BadShape,
            "Tool `replace_match` arguments must be a JSON object.",
        )
    })?;
    let norm = normalize_range_pair_args(obj, RangeAliasTool::ReplaceMatch, strict_input, "")?;
    Ok((
        ReplaceMatchRequest {
            replace_from: norm.from,
            replace_to: norm.to,
            needle: req_str(args, "match")?,
            replacement: req_str(args, "replacement")?,
            allow_embedded_match: args
                .get("allowEmbeddedMatch")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            path: opt_str(args, "path"),
        },
        norm.warnings,
    ))
}

fn parse_insert_args(args: &Value) -> Result<InsertRequest, HashlineError> {
    let text = match args.get("text") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n"),
        _ => {
            return Err(HashlineError::new(
                ErrorCode::BadShape,
                "Missing or invalid `text` field (expected string).",
            ));
        }
    };
    Ok(InsertRequest {
        anchor: req_str(args, "anchor")?,
        direction: req_str(args, "direction")?,
        text,
        path: opt_str(args, "path"),
    })
}

fn parse_copy_move_args(args: &Value) -> Result<CopyMoveRequest, HashlineError> {
    Ok(CopyMoveRequest {
        source_from: req_str(args, "source_from")?,
        source_to: req_str(args, "source_to")?,
        anchor: req_str(args, "anchor")?,
        direction: req_str(args, "direction")?,
        path: opt_str(args, "path"),
    })
}

fn parse_grep_args(args: &Value, default_timeout_ms: u64) -> Result<GrepRequest, HashlineError> {
    let timeout_ms = match args.get("timeoutMs") {
        None | Some(Value::Null) => Some(clamp_grep_timeout_ms(default_timeout_ms)),
        Some(v) => {
            let raw = v.as_u64().ok_or_else(|| {
                HashlineError::new(
                    ErrorCode::BadShape,
                    "`timeoutMs` must be a non-negative integer in milliseconds.",
                )
            })?;
            Some(clamp_grep_timeout_ms(raw))
        }
    };
    Ok(GrepRequest {
        pattern: req_str(args, "pattern")?,
        path: opt_str(args, "path"),
        glob: opt_str(args, "glob"),
        ignore_case: args
            .get("ignoreCase")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        literal: args
            .get("literal")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        context: args
            .get("context")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(0),
        limit: args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(100),
        timeout_ms,
    })
}

fn parse_write_args(args: &Value) -> Result<WriteRequest, HashlineError> {
    Ok(WriteRequest {
        path: req_str(args, "path")?,
        content: req_str(args, "content")?,
    })
}

fn parse_batch_args(
    args: &Value,
    strict_input: bool,
) -> Result<(BatchRequest, Vec<Vec<String>>), HashlineError> {
    parse_batch_value(args, strict_input, false)
}

fn parse_undo_args(args: &Value) -> Result<UndoRequest, HashlineError> {
    Ok(UndoRequest {
        path: req_str(args, "path")?,
    })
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

fn log_diag(server: &McpServer, message: &str) {
    if let Some(path) = &server.log_file {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "[hashline-mcp] {message}");
        }
    } else {
        eprintln!("[hashline-mcp] {message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn test_server(ws: &TempDir, state: &TempDir) -> McpServer {
        let engine = HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            Some(ws.path().to_path_buf()),
            true,
            Some(state.path()),
            "mcp-unit",
        )
        .unwrap();
        McpServer {
            engine,
            log_file: None,
        }
    }

    #[test]
    fn mcp_lists_all_11_tools_and_executes_read_replace_and_error() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::write(ws.path().join("sample.rs"), "fn a() {}\nfn b() {}\n").unwrap();
        let srv = test_server(&ws, &state);

        let init = handle_raw_message(
            &srv,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
        )
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "hashline");

        assert!(
            handle_raw_message(
                &srv,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
            )
            .is_none()
        );

        let list =
            handle_raw_message(&srv, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#).unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 11);

        let read_res = handle_raw_message(
            &srv,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read","arguments":{"path":"sample.rs"}}}"#,
        )
        .unwrap();
        assert_eq!(read_res["result"]["isError"], false);
        assert_eq!(read_res["result"]["structuredContent"]["ok"], true);
        let a0 = read_res["result"]["structuredContent"]["lines"][0]["anchor"]
            .as_str()
            .unwrap();

        let rep_req = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "replace",
                "arguments": {
                    "remove_from": a0,
                    "remove_to": a0,
                    "text": "fn alpha() {}"
                }
            }
        });
        let rep_res = handle_raw_message(&srv, &rep_req.to_string()).unwrap();
        assert_eq!(rep_res["result"]["isError"], false);
        assert!(
            fs::read_to_string(ws.path().join("sample.rs"))
                .unwrap()
                .starts_with("fn alpha() {}")
        );

        // Stale anchor returns structured isError: true without crashing server
        let err_res = handle_raw_message(
            &srv,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"replace","arguments":{"remove_from":"zzzzz","remove_to":"zzzzz","text":"x"}}}"#,
        )
        .unwrap();
        assert_eq!(err_res["result"]["isError"], true);
        assert_eq!(
            err_res["result"]["structuredContent"]["error"]["code"],
            "E_STALE_ANCHOR"
        );
    }

    #[test]
    fn mcp_normalizes_range_aliases_respects_strict_and_redirects_misdirected_replace() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let file = ws.path().join("demo.rs");
        fs::write(&file, "let alpha = 1;\nlet beta = 2;\nlet gamma = 3;\n").unwrap();
        let srv = test_server(&ws, &state);

        // Canonical tools/list schemas remain unchanged.
        let list =
            handle_raw_message(&srv, r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#).unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        let rep_schema = tools.iter().find(|t| t["name"] == "replace").unwrap();
        assert!(rep_schema["inputSchema"]["properties"]["remove_from"].is_object());
        assert!(rep_schema["inputSchema"]["properties"]["replace_from"].is_null());
        let rm_schema = tools.iter().find(|t| t["name"] == "replace_match").unwrap();
        assert!(rm_schema["inputSchema"]["properties"]["replace_from"].is_object());
        assert!(rm_schema["inputSchema"]["properties"]["remove_from"].is_null());

        let read_res = handle_raw_message(
            &srv,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"read","arguments":{"path":"demo.rs"}}}"#,
        )
        .unwrap();
        let lines = read_res["result"]["structuredContent"]["lines"]
            .as_array()
            .unwrap();
        let a0 = lines[0]["anchor"].as_str().unwrap().to_string();
        let a1 = lines[1]["anchor"].as_str().unwrap().to_string();
        let a2 = lines[2]["anchor"].as_str().unwrap().to_string();

        // Aliased replace succeeds with [W_BAD_SHAPE] in text and structuredContent.warnings.
        let aliased_rep = handle_raw_message(
            &srv,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "replace",
                    "arguments": {
                        "replace_from": a0,
                        "replace_to": a0,
                        "text": "let alpha = 10;"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(aliased_rep["result"]["isError"], false);
        assert!(
            aliased_rep["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("[W_BAD_SHAPE]")
        );
        let rep_warns = aliased_rep["result"]["structuredContent"]["warnings"]
            .as_array()
            .unwrap();
        assert_eq!(rep_warns.len(), 2);
        assert_eq!(
            aliased_rep["result"]["structuredContent"]["metrics"]["warnings"],
            2
        );

        // Aliased replace_match succeeds with [W_BAD_SHAPE].
        let aliased_rm = handle_raw_message(
            &srv,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "replace_match",
                    "arguments": {
                        "remove_from": a1,
                        "remove_to": a1,
                        "match": "beta",
                        "replacement": "beta_v2"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(aliased_rm["result"]["isError"], false);
        assert_eq!(
            aliased_rm["result"]["structuredContent"]["warnings"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // Misdirected replace carrying match/replacement or old_string/new_string fails with guidance.
        let mis = handle_raw_message(
            &srv,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "replace",
                    "arguments": {
                        "remove_from": a2,
                        "remove_to": a2,
                        "match": "gamma",
                        "replacement": "delta"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(mis["result"]["isError"], true);
        assert_eq!(
            mis["result"]["structuredContent"]["error"]["code"],
            "E_BAD_SHAPE"
        );
        assert!(
            mis["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("replace_match")
        );

        // Conflict (both canonical and alias) fails with E_BAD_SHAPE.
        let conflict = handle_raw_message(
            &srv,
            &json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "replace",
                    "arguments": {
                        "remove_from": a2,
                        "replace_from": a2,
                        "remove_to": a2,
                        "text": "let gamma = 30;"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(conflict["result"]["isError"], true);
        assert_eq!(
            conflict["result"]["structuredContent"]["error"]["code"],
            "E_BAD_SHAPE"
        );

        // strictInput=true rejects aliased calls without mutating disk.
        srv.engine.config.lock().unwrap().strict_input = true;
        let strict_rep = handle_raw_message(
            &srv,
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "replace",
                    "arguments": {
                        "replace_from": a2,
                        "replace_to": a2,
                        "text": "let gamma = 99;"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(strict_rep["result"]["isError"], true);
        assert_eq!(
            strict_rep["result"]["structuredContent"]["error"]["code"],
            "E_BAD_SHAPE"
        );
        assert!(
            fs::read_to_string(&file)
                .unwrap()
                .contains("let gamma = 3;\n")
        );
    }

    #[test]
    fn mcp_exposes_grep_timeout_schema_clamps_override_and_handles_cancel_registry() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::write(ws.path().join("item.rs"), "fn alpha() {}\n").unwrap();
        let srv = test_server(&ws, &state);

        let list =
            handle_raw_message(&srv, r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#).unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        let grep_schema = tools.iter().find(|t| t["name"] == "grep").unwrap();
        assert_eq!(
            grep_schema["inputSchema"]["properties"]["timeoutMs"]["minimum"],
            500
        );
        assert_eq!(
            grep_schema["inputSchema"]["properties"]["timeoutMs"]["maximum"],
            300000
        );

        // parse_grep_args uses config default when omitted and clamps per-call overrides.
        let req_default = parse_grep_args(&json!({"pattern": "alpha"}), 15_000).unwrap();
        assert_eq!(req_default.timeout_ms, Some(15_000));
        let req_low =
            parse_grep_args(&json!({"pattern": "alpha", "timeoutMs": 10}), 15_000).unwrap();
        assert_eq!(req_low.timeout_ms, Some(500));
        let req_high =
            parse_grep_args(&json!({"pattern": "alpha", "timeoutMs": 999_999}), 15_000).unwrap();
        assert_eq!(req_high.timeout_ms, Some(300_000));
        let req_bad =
            parse_grep_args(&json!({"pattern": "alpha", "timeoutMs": "fast"}), 15_000).unwrap_err();
        assert_eq!(req_bad.code, ErrorCode::BadShape);

        // Canonical requestId matching distinguishes integer 42 vs string "42".
        let in_flight: Mutex<HashMap<String, Arc<AtomicBool>>> = Mutex::new(HashMap::new());
        let flag_int = Arc::new(AtomicBool::new(false));
        let flag_str = Arc::new(AtomicBool::new(false));
        {
            let mut m = in_flight.lock().unwrap();
            m.insert(request_id_key(&json!(42)).unwrap(), Arc::clone(&flag_int));
            m.insert(request_id_key(&json!("42")).unwrap(), Arc::clone(&flag_str));
        }
        handle_cancelled_notification(
            &srv,
            &in_flight,
            &json!({"requestId": 42, "reason": "stop int"}),
        );
        assert!(flag_int.load(Ordering::Acquire));
        assert!(!flag_str.load(Ordering::Acquire));

        // Unknown requestId is ignored cleanly.
        handle_cancelled_notification(&srv, &in_flight, &json!({"requestId": 999}));
        assert!(!flag_str.load(Ordering::Acquire));
    }

    #[test]
    fn mcp_read_and_outline_anchors_schema_validation_and_precedence() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::write(
            ws.path().join("demo.rs"),
            "pub fn alpha() {}\npub fn beta() {}\n",
        )
        .unwrap();
        let srv = test_server(&ws, &state);

        let list =
            handle_raw_message(&srv, r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#).unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        let read_schema = tools.iter().find(|t| t["name"] == "read").unwrap();
        let outline_schema = tools.iter().find(|t| t["name"] == "outline").unwrap();
        assert_eq!(
            read_schema["inputSchema"]["properties"]["anchors"]["type"],
            "boolean"
        );
        assert_eq!(
            outline_schema["inputSchema"]["properties"]["anchors"]["type"],
            "boolean"
        );

        // Invalid non-boolean `anchors` returns E_BAD_SHAPE.
        let bad_read = handle_raw_message(
            &srv,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "read",
                    "arguments": { "path": "demo.rs", "anchors": "false" }
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(bad_read["result"]["isError"], true);
        assert_eq!(
            bad_read["result"]["structuredContent"]["error"]["code"],
            "E_BAD_SHAPE"
        );

        let bad_outline = handle_raw_message(
            &srv,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "outline",
                    "arguments": { "path": "demo.rs", "anchors": 0 }
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(bad_outline["result"]["isError"], true);
        assert_eq!(
            bad_outline["result"]["structuredContent"]["error"]["code"],
            "E_BAD_SHAPE"
        );

        // Valid anchors=false on read & outline emits unanchored output and allocates zero anchors.
        let un_read = handle_raw_message(
            &srv,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "read",
                    "arguments": { "path": "demo.rs", "anchors": false }
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(un_read["result"]["isError"], false);
        assert_eq!(un_read["result"]["structuredContent"]["anchors"], false);
        assert!(
            !un_read["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains('│')
        );

        let un_outline = handle_raw_message(
            &srv,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "outline",
                    "arguments": { "path": "demo.rs", "anchors": false }
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(un_outline["result"]["isError"], false);
        assert_eq!(un_outline["result"]["structuredContent"]["anchors"], false);
        let otext = un_outline["result"]["content"][0]["text"].as_str().unwrap();
        assert!(otext.contains("1: pub fn alpha() {}"));
        assert!(!otext.contains('│'));

        // Config defaultAnchors=false overridden by per-call anchors=true.
        srv.engine
            .update_config_kv(&["defaultAnchors=false".into()], false)
            .unwrap();
        let on_read = handle_raw_message(
            &srv,
            &json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "read",
                    "arguments": { "path": "demo.rs", "anchors": true }
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(on_read["result"]["isError"], false);
        assert_eq!(on_read["result"]["structuredContent"]["anchors"], true);
        assert!(
            on_read["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains('│')
        );
    }
}
