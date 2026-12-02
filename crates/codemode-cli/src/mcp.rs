use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

use crate::cli::McpArgs;
use crate::dts::DEFAULT_INLINE_BUDGET_TOKENS;
use crate::host_tools::HostContext;
use crate::options::{BudgetCeilings, parse_script_options};
use crate::sandbox::{
    self, CancelToken, ExecuteRequest, OutputBlock, build_timeout_result, format_execution_result,
    format_image_save_note,
};
use crate::store::{StoreBackend, resolve_store_file};
use crate::tool_registry::ToolRegistry;

const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";
pub const DEFAULT_MAX_CONCURRENT: usize = 4;
pub const MAX_CONCURRENT_ENV: &str = "CODEMODE_MAX_CONCURRENT";

/// Resolves the `tools/list` inline token budget (`--inline-budget` > `3000`).
pub fn resolve_inline_budget(cli_flag: Option<usize>) -> Result<usize> {
    match cli_flag {
        Some(0) => Err(anyhow!("--inline-budget must be >= 1")),
        Some(n) => Ok(n),
        None => Ok(DEFAULT_INLINE_BUDGET_TOKENS),
    }
}

/// Resolves the effective concurrency slot limit (`--max-concurrent` > `CODEMODE_MAX_CONCURRENT` > `4`).
pub fn resolve_max_concurrent(cli_flag: Option<usize>) -> Result<usize> {
    if let Some(n) = cli_flag {
        if n == 0 {
            return Err(anyhow!("--max-concurrent must be >= 1"));
        }
        return Ok(n);
    }

    if let Ok(raw) = std::env::var(MAX_CONCURRENT_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let parsed: usize = trimmed.parse().map_err(|err| {
                anyhow!(
                    "invalid {MAX_CONCURRENT_ENV}=`{trimmed}` (expected positive integer): {err}"
                )
            })?;
            if parsed == 0 {
                return Err(anyhow!("{MAX_CONCURRENT_ENV} must be >= 1"));
            }
            return Ok(parsed);
        }
    }

    Ok(DEFAULT_MAX_CONCURRENT)
}

#[derive(Debug)]
struct FifoState {
    available: usize,
    waiters: VecDeque<oneshot::Sender<FifoPermit>>,
}

/// Strictly arrival-order FIFO concurrency limiter.
///
/// Callers register their position synchronously via [`enqueue`](Self::enqueue) before spawning
/// async tasks so Tokio task scheduling cannot reorder back-to-back arrivals. Dropping a queued
/// [`FifoTicket`] (on cancellation or timeout) never leaks a slot because permits are transferred
/// directly through the oneshot channel and auto-released on `Drop`.
#[derive(Debug)]
pub struct FifoConcurrencyLimiter {
    max_concurrent: usize,
    state: Mutex<FifoState>,
}

#[derive(Debug)]
pub struct FifoPermit {
    limiter: Option<Arc<FifoConcurrencyLimiter>>,
}

impl Drop for FifoPermit {
    fn drop(&mut self) {
        if let Some(limiter) = self.limiter.take() {
            limiter.release_slot();
        }
    }
}

#[derive(Debug)]
pub enum AcquireError {
    Cancelled,
    TimedOut,
}

#[derive(Debug)]
pub enum FifoTicket {
    Immediate(FifoPermit),
    Queued(oneshot::Receiver<FifoPermit>),
}

impl FifoTicket {
    pub async fn acquire(
        self,
        cancel: Option<&CancelToken>,
        deadline: Instant,
    ) -> Result<FifoPermit, AcquireError> {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(AcquireError::Cancelled);
        }
        match self {
            Self::Immediate(permit) => Ok(permit),
            Self::Queued(mut rx) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(AcquireError::TimedOut);
                }
                let sleep = tokio::time::sleep(remaining);
                tokio::pin!(sleep);

                let cancel_fut = async {
                    match cancel {
                        Some(tok) => tok.cancelled().await,
                        None => std::future::pending::<()>().await,
                    }
                };
                tokio::pin!(cancel_fut);

                tokio::select! {
                    biased;
                    _ = &mut cancel_fut => Err(AcquireError::Cancelled),
                    res = &mut rx => res.map_err(|_| AcquireError::Cancelled),
                    _ = &mut sleep => Err(AcquireError::TimedOut),
                }
            }
        }
    }
}

impl FifoConcurrencyLimiter {
    pub fn new(max_concurrent: usize) -> Arc<Self> {
        let slots = max_concurrent.max(1);
        Arc::new(Self {
            max_concurrent: slots,
            state: Mutex::new(FifoState {
                available: slots,
                waiters: VecDeque::new(),
            }),
        })
    }

    pub fn max_concurrent(&self) -> usize {
        self.max_concurrent
    }

    /// Synchronously reserves a slot or registers a FIFO waiter in exact arrival order.
    pub fn enqueue(self: &Arc<Self>) -> FifoTicket {
        let mut guard = self.state.lock().expect("limiter lock poisoned");
        if guard.available > 0 && guard.waiters.is_empty() {
            guard.available -= 1;
            FifoTicket::Immediate(FifoPermit {
                limiter: Some(Arc::clone(self)),
            })
        } else {
            let (tx, rx) = oneshot::channel();
            guard.waiters.push_back(tx);
            FifoTicket::Queued(rx)
        }
    }

    fn release_slot(self: &Arc<Self>) {
        loop {
            let next_tx = {
                let mut guard = self.state.lock().expect("limiter lock poisoned");
                match guard.waiters.pop_front() {
                    Some(tx) => Some(tx),
                    None => {
                        guard.available += 1;
                        return;
                    }
                }
            };
            if let Some(tx) = next_tx {
                let permit = FifoPermit {
                    limiter: Some(Arc::clone(self)),
                };
                match tx.send(permit) {
                    Ok(()) => return,
                    Err(mut rejected_permit) => {
                        // Waiter was cancelled or timed out before receiving; disarm its Drop and
                        // pass the slot to the next live FIFO waiter.
                        rejected_permit.limiter.take();
                        continue;
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct McpServerConfig {
    pub host_ctx: HostContext,
    pub ceilings: BudgetCeilings,
    pub log_file: Option<PathBuf>,
    pub store: Arc<StoreBackend>,
    pub limiter: Arc<FifoConcurrencyLimiter>,
    pub registry: Arc<ToolRegistry>,
    pub inline_budget: usize,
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelledNotificationParams {
    request_id: Option<Value>,
    reason: Option<String>,
}

type InFlightMap = Arc<Mutex<HashMap<String, CancelToken>>>;

pub async fn run_stdio(args: McpArgs) -> Result<()> {
    let host_ctx = crate::build_host_context(args.cwd, args.root, args.restrict_root)?;
    let mut ceilings = BudgetCeilings::default();
    if let Some(max_timeout) = args.max_timeout_ms {
        ceilings.max_timeout_ms = max_timeout.max(1);
        ceilings.default_timeout_ms = ceilings.default_timeout_ms.min(ceilings.max_timeout_ms);
    }
    if let Some(max_tokens) = args.max_output_tokens {
        ceilings.max_output_tokens_ceiling = max_tokens;
        ceilings.default_max_output_tokens = ceilings
            .default_max_output_tokens
            .min(ceilings.max_output_tokens_ceiling);
    }

    let store_path = resolve_store_file(args.store_file);
    let store = StoreBackend::open(store_path)?;
    let max_concurrent = resolve_max_concurrent(args.max_concurrent)?;
    let limiter = FifoConcurrencyLimiter::new(max_concurrent);
    let inline_budget = resolve_inline_budget(args.inline_budget)?;
    let registry =
        crate::build_tool_registry(args.mcp_config, args.no_builtin_tools, &args.allow_tools)?;

    let config = Arc::new(McpServerConfig {
        host_ctx,
        ceilings,
        log_file: args.log_file,
        store,
        limiter,
        registry,
        inline_budget,
    });

    log_diag(&config, "codemode mcp stdio server starting");

    let reader = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_stdio_with_io(config, reader, stdout).await
}

async fn run_stdio_with_io<R, W>(
    config: Arc<McpServerConfig>,
    mut reader: R,
    mut writer: W,
) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_handle = tokio::spawn(async move {
        while let Some(response) = out_rx.recv().await {
            let encoded = match serde_json::to_string(&response) {
                Ok(s) => s,
                Err(_) => continue,
            };
            if writer.write_all(encoded.as_bytes()).await.is_err() {
                break;
            }
            if writer.write_all(b"\n").await.is_err() {
                break;
            }
            if writer.flush().await.is_err() {
                break;
            }
        }
    });

    let in_flight: InFlightMap = Arc::new(Mutex::new(HashMap::new()));
    let mut active_tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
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

        // Prune completed task handles opportunistically to bound memory over long sessions.
        active_tasks.retain(|h| !h.is_finished());

        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(req) => req,
            Err(err) => {
                log_diag(&config, &format!("malformed JSON-RPC request: {err}"));
                let _ = out_tx.send(error_response(
                    Value::Null,
                    -32700,
                    format!("Parse error: {err}"),
                ));
                continue;
            }
        };

        // JSON-RPC notifications omit `id` and must not receive a response.
        let Some(id) = req.id else {
            if req.method == "notifications/cancelled" {
                handle_cancelled_notification(&config, &in_flight, &req.params);
            }
            continue;
        };

        match req.method.as_str() {
            "initialize" => {
                let _ = out_tx.send(handle_initialize(id, &req.params));
            }
            "ping" => {
                let _ = out_tx.send(ok_response(id, json!({})));
            }
            "tools/list" => {
                let task_cfg = Arc::clone(&config);
                let task_tx = out_tx.clone();
                let handle = tokio::spawn(async move {
                    let resp = handle_tools_list(&task_cfg, id).await;
                    let _ = task_tx.send(resp);
                });
                active_tasks.push(handle);
            }
            "tools/call" => {
                let key = canonical_request_id(&id);
                let cancel_token = CancelToken::new();
                {
                    let mut map = in_flight.lock().expect("in_flight lock poisoned");
                    map.insert(key.clone(), cancel_token.clone());
                }
                // Register FIFO position synchronously in stdin arrival order before spawning.
                let ticket = config.limiter.enqueue();

                let task_cfg = Arc::clone(&config);
                let task_in_flight = Arc::clone(&in_flight);
                let task_tx = out_tx.clone();
                let params = req.params;

                let handle = tokio::spawn(async move {
                    let response = handle_tools_call_with_cancel(
                        &task_cfg,
                        id,
                        params,
                        Some(cancel_token.clone()),
                        ticket,
                    )
                    .await;

                    {
                        let mut map = task_in_flight.lock().expect("in_flight lock poisoned");
                        if let Some(current) = map.get(&key)
                            && current.ptr_eq(&cancel_token)
                        {
                            map.remove(&key);
                        }
                    }

                    // Per MCP 2025-03-26, suppress emitting a JSON-RPC response for cancelled requests.
                    if cancel_token.is_cancelled() {
                        log_diag(
                            &task_cfg,
                            &format!("suppressed response for cancelled requestId={key}"),
                        );
                        return;
                    }

                    let _ = task_tx.send(response);
                });
                active_tasks.push(handle);
            }
            other => {
                let _ = out_tx.send(error_response(
                    id,
                    -32601,
                    format!("Method not found: {other}"),
                ));
            }
        }
    }

    // Cancel any remaining in-flight tasks on stdin EOF so subprocesses exit cleanly.
    {
        let map = in_flight.lock().expect("in_flight lock poisoned");
        for token in map.values() {
            token.cancel();
        }
    }
    for handle in active_tasks {
        let _ = handle.await;
    }
    config.registry.shutdown().await;

    drop(out_tx);
    let _ = writer_handle.await;

    Ok(())
}

fn canonical_request_id(id: &Value) -> String {
    serde_json::to_string(id).unwrap_or_else(|_| id.to_string())
}

fn handle_cancelled_notification(
    config: &McpServerConfig,
    in_flight: &InFlightMap,
    params: &Value,
) {
    let parsed: CancelledNotificationParams = match serde_json::from_value(params.clone()) {
        Ok(p) => p,
        Err(_) => return,
    };
    let Some(req_id) = parsed.request_id else {
        return;
    };
    if req_id.is_null() {
        return;
    }

    let key = canonical_request_id(&req_id);
    let token = {
        let map = in_flight.lock().expect("in_flight lock poisoned");
        map.get(&key).cloned()
    };

    if let Some(cancel_token) = token {
        cancel_token.cancel();
        match parsed.reason {
            Some(reason) if !reason.trim().is_empty() => log_diag(
                config,
                &format!("cancelled in-flight requestId={key} (reason: {reason})"),
            ),
            _ => log_diag(config, &format!("cancelled in-flight requestId={key}")),
        }
    } else {
        log_diag(
            config,
            &format!("ignored notifications/cancelled for unknown/completed requestId={key}"),
        );
    }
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
        "tools/list" => handle_tools_list(config, id).await,
        "tools/call" => {
            let ticket = config.limiter.enqueue();
            handle_tools_call_with_cancel(config, id, req.params, None, ticket).await
        }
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

async fn handle_tools_list(config: &McpServerConfig, id: Value) -> Value {
    let snap = config.registry.snapshot().await;
    let rendered = snap.render_tools_list_dts(config.inline_budget);
    let preamble = if snap.include_builtin_types && config.registry.has_upstreams() {
        "Execute a JavaScript or TypeScript script inside an isolated per-call QuickJS sandbox with Pi-style local tools (`tools.read`, `tools.write`, `tools.edit`, `tools.bash`), aggregated upstream MCP server tools (`tools.<ns>__<tool>`), in-sandbox runtime discovery (`ALL_TOOLS`, `searchTools`, `describeTool`, `describeNamespace`), synchronous cross-call KV state (`store`, `load`), and output/control helpers (`text`, `image`, `exit`). Batch parallel reads, filtering, edits, and upstream MCP calls in one script so intermediate payloads and upstream schemas never bloat LLM context."
    } else if !snap.include_builtin_types {
        "Execute a JavaScript or TypeScript script inside an isolated per-call QuickJS sandbox orchestrating aggregated upstream MCP server tools (`tools.<ns>__<tool>`), in-sandbox runtime discovery (`ALL_TOOLS`, `searchTools`, `describeTool`, `describeNamespace`), synchronous cross-call KV state (`store`, `load`), and output/control helpers (`text`, `image`, `exit`). Batch parallel upstream MCP calls and in-memory filtering in one script so intermediate payloads and upstream schemas never bloat LLM context."
    } else {
        "Execute a JavaScript or TypeScript script inside an isolated per-call QuickJS sandbox with Pi-style local tools (`tools.read`, `tools.write`, `tools.edit`, `tools.bash`), in-sandbox runtime discovery (`ALL_TOOLS`, `searchTools`, `describeTool`, `describeNamespace`), synchronous cross-call KV state (`store`, `load`), and output/control helpers (`text`, `image`, `exit`). Batch parallel reads, filtering, edits, and command checks in one call so intermediate payloads never bloat LLM context."
    };
    let description = format!("{preamble}\n\n```ts\n{}```", rendered.dts);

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
                                "description": "JavaScript or TypeScript async script body. Supports top-level `await`, `return`, `text(...)`, `image(...)`, `store(...)`, `load(...)`, `exit()`, and optional line-1 `// @options: {\"timeout_ms\": ..., \"max_output_tokens\": ...}`."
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
                                "minimum": 0,
                                "description": "Optional output token budget (0 truncates and spills full output to a temp file; clamped to server ceiling)."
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

async fn handle_tools_call_with_cancel(
    config: &McpServerConfig,
    id: Value,
    params: Value,
    cancel: Option<CancelToken>,
    ticket: FifoTicket,
) -> Value {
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

    let admission_started = Instant::now();
    let script_opts = parse_script_options(&args.code)
        .map(|p| p.options)
        .unwrap_or_default();
    let effective_budgets =
        config
            .ceilings
            .resolve(&script_opts, args.timeout_ms, args.max_output_tokens);
    let deadline = admission_started + Duration::from_millis(effective_budgets.timeout_ms);

    let _permit = match ticket.acquire(cancel.as_ref(), deadline).await {
        Ok(permit) => permit,
        Err(AcquireError::Cancelled) => {
            return ok_response(
                id,
                json!({
                    "content": [{ "type": "text", "text": "execution aborted" }],
                    "isError": true
                }),
            );
        }
        Err(AcquireError::TimedOut) => {
            let timeout_res = build_timeout_result(
                admission_started,
                effective_budgets,
                format!(
                    "execution timed out after {}ms while waiting for a concurrency slot (max_concurrent={})",
                    effective_budgets.timeout_ms,
                    config.limiter.max_concurrent()
                ),
            );
            return ok_response(
                id,
                json!({
                    "content": [{ "type": "text", "text": format_execution_result(&timeout_res) }],
                    "isError": true
                }),
            );
        }
    };

    let remaining_ms = deadline
        .saturating_duration_since(Instant::now())
        .as_millis() as u64;
    if remaining_ms == 0 {
        let timeout_res = build_timeout_result(
            admission_started,
            effective_budgets,
            format!(
                "execution timed out after {}ms while waiting for a concurrency slot (max_concurrent={})",
                effective_budgets.timeout_ms,
                config.limiter.max_concurrent()
            ),
        );
        return ok_response(
            id,
            json!({
                "content": [{ "type": "text", "text": format_execution_result(&timeout_res) }],
                "isError": true
            }),
        );
    }

    let exec_res = sandbox::execute(
        effective_ctx,
        ExecuteRequest {
            code: args.code,
            explicit_timeout_ms: Some(remaining_ms),
            explicit_max_output_tokens: args.max_output_tokens,
            ceilings: config.ceilings,
            cancel,
            store: Some(Arc::clone(&config.store)),
            registry: Some(Arc::clone(&config.registry)),
        },
    )
    .await;

    if !exec_res.ok
        && let Some(ref err) = exec_res.error
    {
        log_diag(
            config,
            &format!(
                "codemode execution failed ({:?}): {}",
                err.kind, err.message
            ),
        );
    }

    let formatted_text = format_execution_result(&exec_res);
    let mut content: Vec<Value> = vec![json!({
        "type": "text",
        "text": formatted_text
    })];
    for block in exec_res.blocks {
        if let OutputBlock::Image {
            data,
            mime_type,
            byte_length,
            saved_path,
            save_error,
        } = block
        {
            if let Some(note) = format_image_save_note(
                &mime_type,
                byte_length,
                saved_path.as_deref(),
                save_error.as_deref(),
            ) {
                content.push(json!({
                    "type": "text",
                    "text": note
                }));
            }
            content.push(json!({
                "type": "image",
                "data": data,
                "mimeType": mime_type
            }));
        }
    }

    ok_response(
        id,
        json!({
            "content": content,
            "isError": !exec_res.ok
        }),
    )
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
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    fn test_config(dir: &TempDir) -> McpServerConfig {
        McpServerConfig {
            host_ctx: HostContext::new(dir.path().to_path_buf(), None).unwrap(),
            ceilings: BudgetCeilings::default(),
            log_file: None,
            store: StoreBackend::in_memory(),
            limiter: FifoConcurrencyLimiter::new(DEFAULT_MAX_CONCURRENT),
            registry: Arc::new(ToolRegistry::builtin_only()),
            inline_budget: DEFAULT_INLINE_BUDGET_TOKENS,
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
        assert!(
            tools[0]["description"]
                .as_str()
                .unwrap()
                .contains("exit(): never")
        );

        let call = handle_raw_message(
            &cfg,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"codemode","arguments":{"code":"const x: number = 21 * 2; return x;"}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(call["result"]["isError"], false);
        assert_eq!(call["result"]["content"][0]["type"], "text");
        assert_eq!(
            tools[0]["inputSchema"]["properties"]["max_output_tokens"]["minimum"],
            0
        );
        let text = call["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("Script completed"), "got: {text}");
        assert!(text.contains("Output:\n42"), "got: {text}");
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

    #[tokio::test]
    async fn async_stdio_handles_ping_and_suppresses_cancelled_request_response() {
        let dir = TempDir::new().unwrap();
        let cfg = Arc::new(test_config(&dir));

        let (mut client_in, server_in) = tokio::io::duplex(64 * 1024);
        let (server_out, client_out) = tokio::io::duplex(64 * 1024);

        let server_task = tokio::spawn(run_stdio_with_io(
            cfg,
            BufReader::new(server_in),
            server_out,
        ));

        let mut reader = BufReader::new(client_out);

        // 1. Start a long-running JS loop (10s timeout) with id=10
        let start_call = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": {
                    "code": "// @options: {\"timeout_ms\": 10000}\nwhile (true) { await Promise.resolve(); }"
                }
            }
        });
        client_in
            .write_all(format!("{start_call}\n").as_bytes())
            .await
            .unwrap();
        client_in.flush().await.unwrap();

        // 2. While id=10 is running, `ping` (id=11) must respond immediately!
        let ping_req = json!({ "jsonrpc": "2.0", "id": 11, "method": "ping" });
        client_in
            .write_all(format!("{ping_req}\n").as_bytes())
            .await
            .unwrap();
        client_in.flush().await.unwrap();

        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
            .await
            .expect("ping timed out while tools/call was running")
            .unwrap();
        let ping_resp: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(ping_resp["id"], 11);

        // 3. Cancel id=10 AND send cancellation for unknown id=999 (must produce no error/output)
        let started_cancel = Instant::now();
        let cancel_10 = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 10, "reason": "user aborted" }
        });
        let cancel_unknown = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 999 }
        });
        client_in
            .write_all(format!("{cancel_10}\n{cancel_unknown}\n").as_bytes())
            .await
            .unwrap();

        // 4. Send a follow-up healthy call (id=12); the next stdout line MUST be id=12 (id=10 suppressed!)
        let follow_up = json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": { "code": "return 'after-cancel';" }
            }
        });
        client_in
            .write_all(format!("{follow_up}\n").as_bytes())
            .await
            .unwrap();
        client_in.flush().await.unwrap();

        line.clear();
        tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line))
            .await
            .expect("follow-up request timed out")
            .unwrap();
        let follow_resp: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(follow_resp["id"], 12, "id=10 response must be suppressed");
        assert_eq!(follow_resp["result"]["isError"], false);
        assert!(
            follow_resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("after-cancel")
        );

        drop(client_in);
        tokio::time::timeout(Duration::from_secs(3), server_task)
            .await
            .expect("server did not shut down cleanly")
            .unwrap()
            .unwrap();
        assert!(started_cancel.elapsed() < Duration::from_secs(3));

        // Verify no stray response was written for id=10 before EOF.
        line.clear();
        let extra = reader.read_line(&mut line).await.unwrap();
        assert_eq!(extra, 0, "unexpected stray stdout line: {line}");
    }

    #[test]
    fn resolve_max_concurrent_rejects_zero() {
        assert_eq!(resolve_max_concurrent(Some(2)).unwrap(), 2);
        assert!(resolve_max_concurrent(Some(0)).is_err());
    }

    #[tokio::test]
    async fn fifo_limiter_enforces_strict_arrival_order_and_skips_cancelled_waiters() {
        let limiter = FifoConcurrencyLimiter::new(1);
        let order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

        let t1 = limiter.enqueue();
        let t2 = limiter.enqueue();
        let t3 = limiter.enqueue();
        let t4 = limiter.enqueue();

        let p1 = t1
            .acquire(None, Instant::now() + Duration::from_secs(5))
            .await
            .unwrap();
        order.lock().unwrap().push("r1");

        // Cancel t2 while queued.
        let cancel_t2 = CancelToken::new();
        let h2 = tokio::spawn({
            let cancel_t2 = cancel_t2.clone();
            async move {
                t2.acquire(Some(&cancel_t2), Instant::now() + Duration::from_secs(5))
                    .await
            }
        });

        let h3 = tokio::spawn({
            let order = Arc::clone(&order);
            async move {
                let p3 = t3
                    .acquire(None, Instant::now() + Duration::from_secs(5))
                    .await
                    .unwrap();
                order.lock().unwrap().push("r3");
                tokio::time::sleep(Duration::from_millis(20)).await;
                drop(p3);
            }
        });

        let h4 = tokio::spawn({
            let order = Arc::clone(&order);
            async move {
                let p4 = t4
                    .acquire(None, Instant::now() + Duration::from_secs(5))
                    .await
                    .unwrap();
                order.lock().unwrap().push("r4");
                drop(p4);
            }
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel_t2.cancel();
        assert!(matches!(h2.await.unwrap(), Err(AcquireError::Cancelled)));

        // Release slot 1 -> r3 must run before r4, without leaking t2's slot.
        drop(p1);
        h3.await.unwrap();
        h4.await.unwrap();

        assert_eq!(*order.lock().unwrap(), vec!["r1", "r3", "r4"]);

        // Slot must now be free again.
        let t5 = limiter.enqueue();
        assert!(matches!(t5, FifoTicket::Immediate(_)));
    }
}
