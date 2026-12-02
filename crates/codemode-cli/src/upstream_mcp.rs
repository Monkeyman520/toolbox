use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::future::join_all;
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::shell::CancelToken;

/// Environment variable providing a fallback path to an `mcpServers` JSON configuration file.
pub const MCP_CONFIG_ENV: &str = "CODEMODE_MCP_CONFIG";

/// Default per-server connect and discovery timeout in milliseconds.
pub const DEFAULT_SERVER_TIMEOUT_MS: u64 = 5_000;

/// MCP protocol version advertised during upstream `initialize` handshakes.
pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

const MCP_SESSION_ID_HEADER: &str = "mcp-session-id";
const MAX_TOOLS_LIST_PAGES: usize = 256;
const SHUTDOWN_WAIT_MS: u64 = 200;
const HTTP_SHUTDOWN_TIMEOUT_MS: u64 = 2_000;
const HTTP_CANCEL_NOTIFY_TIMEOUT_MS: u64 = 500;
const MAX_HTTP_ERROR_BODY_BYTES: usize = 4_096;

/// Resolves the effective MCP config path (`--mcp-config` takes precedence over `CODEMODE_MCP_CONFIG`).
///
/// Empty or whitespace-only `CODEMODE_MCP_CONFIG` values are ignored.
pub fn resolve_mcp_config_path(cli_flag: Option<PathBuf>) -> Option<PathBuf> {
    if cli_flag.is_some() {
        return cli_flag;
    }
    let env_val = std::env::var(MCP_CONFIG_ENV).ok();
    resolve_mcp_config_path_from(None, env_val.as_deref())
}

fn resolve_mcp_config_path_from(
    cli_flag: Option<PathBuf>,
    env_value: Option<&str>,
) -> Option<PathBuf> {
    if cli_flag.is_some() {
        return cli_flag;
    }
    env_value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Expands `${ENV_VAR}` placeholders using process environment variables.
///
/// - `${NAME}` expands to `std::env::var(NAME).unwrap_or_default()`.
/// - Literal `$` not followed by a valid `{NAME}` (including `$$`, `$VAR`, or unclosed `${...`)
///   is preserved untouched.
pub fn expand_env_vars(input: &str) -> String {
    expand_env_vars_with(input, |name| std::env::var(name).ok())
}

/// Expands `${ENV_VAR}` placeholders using a custom variable lookup function.
///
/// Missing variables expand to the empty string `""`. Literal `$` without a closed `{NAME}`
/// placeholder (such as `$$`, `$HOME`, or unclosed `${FOO`) is left untouched.
pub fn expand_env_vars_with<F>(input: &str, lookup: F) -> String
where
    F: Fn(&str) -> Option<String>,
{
    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(dollar_idx) = rest.find('$') {
        out.push_str(&rest[..dollar_idx]);
        let after_dollar = &rest[dollar_idx + 1..];

        if let Some(after_brace) = after_dollar.strip_prefix('{')
            && let Some(close_idx) = after_brace.find('}')
        {
            let var_name = &after_brace[..close_idx];
            if is_valid_env_var_name(var_name) {
                if let Some(value) = lookup(var_name) {
                    out.push_str(&value);
                }
                rest = &after_brace[close_idx + 1..];
                continue;
            }
        }

        out.push('$');
        rest = after_dollar;
    }

    out.push_str(rest);
    out
}

fn is_valid_env_var_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

/// Typed error for upstream MCP configuration, transport, protocol, timeout, and cancellation faults.
#[derive(Debug, Error)]
pub enum UpstreamError {
    #[error("unknown upstream MCP namespace `{namespace}`")]
    UnknownNamespace { namespace: String },

    #[error("upstream MCP transport error ({namespace}): {message}")]
    Transport { namespace: String, message: String },

    #[error("upstream MCP protocol error ({namespace}): {message}")]
    Protocol { namespace: String, message: String },

    #[error("upstream MCP request to `{namespace}` timed out after {timeout_ms}ms")]
    Timeout { namespace: String, timeout_ms: u64 },

    #[error("upstream MCP request to `{namespace}` was cancelled")]
    Cancelled { namespace: String },

    #[error("invalid MCP server configuration: {message}")]
    Config { message: String },
}

impl UpstreamError {
    /// Returns true if the failure reflects a broken or dropped transport that warrants a
    /// single automatic hot-reconnect retry.
    pub fn is_reconnectable(&self) -> bool {
        matches!(self, Self::Transport { .. })
    }
}

/// Top-level parsed and validated `mcpServers` configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpServersConfig {
    pub servers: BTreeMap<String, UpstreamServerConfig>,
}

/// Per-server configuration for an upstream MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamServerConfig {
    pub transport: UpstreamTransportConfig,
    pub enabled: bool,
    pub timeout_ms: u64,
    pub description: Option<String>,
    pub allow_tools: Option<Vec<String>>,
    pub deny_tools: Option<Vec<String>>,
}

/// Transport-specific configuration for an upstream MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamTransportConfig {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        cwd: Option<PathBuf>,
    },
    StreamableHttp {
        url: String,
        headers: BTreeMap<String, String>,
    },
}

#[derive(Debug, Deserialize)]
struct RawMcpConfig {
    #[serde(rename = "mcpServers")]
    mcp_servers: BTreeMap<String, RawServerConfig>,
}

#[derive(Debug, Deserialize)]
struct RawServerConfig {
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    cwd: Option<PathBuf>,
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default = "default_enabled")]
    enabled: bool,
    #[serde(rename = "timeoutMs", default = "default_timeout_ms")]
    timeout_ms: u64,
    description: Option<String>,
    #[serde(rename = "allowTools")]
    allow_tools: Option<Vec<String>>,
    #[serde(rename = "denyTools")]
    deny_tools: Option<Vec<String>>,
}

fn default_enabled() -> bool {
    true
}

fn default_timeout_ms() -> u64 {
    DEFAULT_SERVER_TIMEOUT_MS
}

fn default_input_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}

impl McpServersConfig {
    /// Loads, parses, expands `${ENV_VAR}` values, and validates an `mcpServers` JSON config file.
    pub fn load_from_path(path: &Path) -> Result<Self, UpstreamError> {
        let raw = std::fs::read_to_string(path).map_err(|err| UpstreamError::Config {
            message: format!("failed to read MCP config `{}`: {err}", path.display()),
        })?;
        Self::from_json_str(&raw).map_err(|err| match err {
            UpstreamError::Config { message } => UpstreamError::Config {
                message: format!("in MCP config `{}`: {message}", path.display()),
            },
            other => other,
        })
    }

    /// Parses, expands `${ENV_VAR}` values from the process environment, and validates JSON text.
    pub fn from_json_str(raw: &str) -> Result<Self, UpstreamError> {
        Self::from_json_str_with_env(raw, |name| std::env::var(name).ok())
    }

    /// Parses and validates `mcpServers` JSON text using a custom environment variable lookup.
    pub fn from_json_str_with_env<F>(raw: &str, lookup: F) -> Result<Self, UpstreamError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let parsed: RawMcpConfig =
            serde_json::from_str(raw).map_err(|err| UpstreamError::Config {
                message: format!("malformed MCP config JSON: {err}"),
            })?;

        let mut servers = BTreeMap::new();
        for (namespace, entry) in parsed.mcp_servers {
            if namespace.trim().is_empty() {
                return Err(UpstreamError::Config {
                    message: "mcpServers contains an empty server namespace key".to_string(),
                });
            }
            if entry.timeout_ms == 0 {
                return Err(UpstreamError::Config {
                    message: format!(
                        "server `{namespace}` has invalid timeoutMs=0 (expected >= 1)"
                    ),
                });
            }

            let command = entry
                .command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let url = entry
                .url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let transport = match (command, url) {
                (Some(_), Some(_)) => {
                    return Err(UpstreamError::Config {
                        message: format!(
                            "server `{namespace}` cannot specify both `command` and `url`"
                        ),
                    });
                }
                (None, None) => {
                    return Err(UpstreamError::Config {
                        message: format!(
                            "server `{namespace}` must specify either `command` (Stdio) or `url` (Streamable HTTP)"
                        ),
                    });
                }
                (Some(cmd), None) => {
                    let env = entry
                        .env
                        .into_iter()
                        .map(|(k, v)| (k, expand_env_vars_with(&v, &lookup)))
                        .collect();
                    UpstreamTransportConfig::Stdio {
                        command: cmd.to_string(),
                        args: entry.args,
                        env,
                        cwd: entry.cwd,
                    }
                }
                (None, Some(raw_url)) => {
                    let parsed_url =
                        reqwest::Url::parse(raw_url).map_err(|err| UpstreamError::Config {
                            message: format!(
                                "server `{namespace}` has invalid URL `{raw_url}`: {err}"
                            ),
                        })?;
                    if !matches!(parsed_url.scheme(), "http" | "https") {
                        return Err(UpstreamError::Config {
                            message: format!(
                                "server `{namespace}` URL `{raw_url}` must use http or https scheme"
                            ),
                        });
                    }
                    let headers = entry
                        .headers
                        .into_iter()
                        .map(|(k, v)| (k, expand_env_vars_with(&v, &lookup)))
                        .collect();
                    UpstreamTransportConfig::StreamableHttp {
                        url: raw_url.to_string(),
                        headers,
                    }
                }
            };

            servers.insert(
                namespace,
                UpstreamServerConfig {
                    transport,
                    enabled: entry.enabled,
                    timeout_ms: entry.timeout_ms,
                    description: entry.description,
                    allow_tools: entry.allow_tools,
                    deny_tools: entry.deny_tools,
                },
            );
        }

        Ok(Self { servers })
    }

    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }
}

/// Tool schema definition discovered from an upstream MCP server's `tools/list`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UpstreamToolDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "inputSchema", default = "default_input_schema")]
    pub input_schema: Value,
    #[serde(
        rename = "outputSchema",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub output_schema: Option<Value>,
}

/// Connection/probe status recorded for an upstream namespace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum UpstreamDiscoveryStatus {
    Ready,
    Offline { error: String },
    Disabled,
    NotProbed,
}

/// Discovery snapshot for a single configured upstream MCP namespace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UpstreamServerDiscovery {
    pub namespace: String,
    pub description: Option<String>,
    pub instructions: Option<String>,
    pub status: UpstreamDiscoveryStatus,
    pub tools: Vec<UpstreamToolDef>,
}

/// Full MCP `CallToolResult` returned by an upstream `tools/call` invocation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UpstreamCallResult {
    pub content: Vec<Value>,
    pub is_error: bool,
    pub structured_content: Option<Value>,
    pub raw: Value,
}

impl UpstreamCallResult {
    /// Parses a JSON-RPC `tools/call` `result` object while preserving the complete raw JSON payload.
    pub fn from_raw(namespace: &str, raw: Value) -> Result<Self, UpstreamError> {
        let Some(obj) = raw.as_object() else {
            return Err(UpstreamError::Protocol {
                namespace: namespace.to_string(),
                message: "tools/call result must be a JSON object".to_string(),
            });
        };

        let content = match obj.get("content") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items.clone(),
            Some(_) => {
                return Err(UpstreamError::Protocol {
                    namespace: namespace.to_string(),
                    message: "tools/call result `content` must be a JSON array".to_string(),
                });
            }
        };

        let is_error = match obj.get("isError") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(flag)) => *flag,
            Some(_) => {
                return Err(UpstreamError::Protocol {
                    namespace: namespace.to_string(),
                    message: "tools/call result `isError` must be a boolean".to_string(),
                });
            }
        };

        let structured_content = obj
            .get("structuredContent")
            .filter(|v| !v.is_null())
            .cloned();

        Ok(Self {
            content,
            is_error,
            structured_content,
            raw,
        })
    }
}

fn initialize_params() -> Value {
    json!({
        "protocolVersion": MCP_PROTOCOL_VERSION,
        "capabilities": {},
        "clientInfo": {
            "name": "codemode",
            "version": env!("CARGO_PKG_VERSION"),
        }
    })
}

fn extract_instructions(init_result: &Value) -> Option<String> {
    init_result
        .get("instructions")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
}

fn parse_tools_page(
    namespace: &str,
    result: &Value,
) -> Result<(Vec<UpstreamToolDef>, Option<String>), UpstreamError> {
    let Some(obj) = result.as_object() else {
        return Err(UpstreamError::Protocol {
            namespace: namespace.to_string(),
            message: "tools/list result must be a JSON object".to_string(),
        });
    };

    let tools = match obj.get("tools") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut defs = Vec::with_capacity(items.len());
            for item in items {
                let def: UpstreamToolDef = serde_json::from_value(item.clone()).map_err(|err| {
                    UpstreamError::Protocol {
                        namespace: namespace.to_string(),
                        message: format!("invalid tool entry in tools/list: {err}"),
                    }
                })?;
                defs.push(def);
            }
            defs
        }
        Some(_) => {
            return Err(UpstreamError::Protocol {
                namespace: namespace.to_string(),
                message: "tools/list `tools` must be a JSON array".to_string(),
            });
        }
    };

    let next_cursor = obj
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    Ok((tools, next_cursor))
}

fn format_jsonrpc_error(err_val: &Value) -> String {
    if let Some(obj) = err_val.as_object() {
        let code = obj.get("code").and_then(Value::as_i64);
        let message = obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown JSON-RPC error");
        let data = obj.get("data").filter(|v| !v.is_null());
        match (code, data) {
            (Some(c), Some(d)) => format!("JSON-RPC error {c}: {message} ({d})"),
            (Some(c), None) => format!("JSON-RPC error {c}: {message}"),
            (None, Some(d)) => format!("JSON-RPC error: {message} ({d})"),
            (None, None) => format!("JSON-RPC error: {message}"),
        }
    } else {
        format!("JSON-RPC error: {err_val}")
    }
}

fn is_cancelled(cancel: Option<&CancelToken>) -> bool {
    cancel.is_some_and(CancelToken::is_cancelled)
}

async fn wait_for_cancel(cancel: Option<&CancelToken>) {
    let Some(token) = cancel else {
        std::future::pending::<()>().await;
        return;
    };
    token.cancelled().await;
}

fn remaining_until(
    deadline: Instant,
    namespace: &str,
    total_timeout: Duration,
) -> Result<Duration, UpstreamError> {
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return Err(UpstreamError::Timeout {
            namespace: namespace.to_string(),
            timeout_ms: total_timeout.as_millis() as u64,
        });
    }
    Ok(rem)
}

struct ChildHandle {
    child: Child,
    pid: Option<u32>,
}

type PendingMap = HashMap<u64, oneshot::Sender<Result<Value, UpstreamError>>>;

/// Stdio MCP client communicating over newline-delimited JSON-RPC with a managed child process
/// (or in-memory async streams in unit tests).
pub struct StdioClient {
    namespace: String,
    next_id: AtomicU64,
    writer: tokio::sync::Mutex<Option<Box<dyn AsyncWrite + Send + Unpin>>>,
    pending: Arc<Mutex<PendingMap>>,
    closed_error: Arc<Mutex<Option<String>>>,
    alive: Arc<AtomicBool>,
    child: tokio::sync::Mutex<Option<ChildHandle>>,
    reader_task: tokio::sync::Mutex<Option<JoinHandle<()>>>,
    stderr_task: tokio::sync::Mutex<Option<JoinHandle<()>>>,
    instructions: Option<String>,
}

impl std::fmt::Debug for StdioClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StdioClient")
            .field("namespace", &self.namespace)
            .field("alive", &self.alive.load(Ordering::Relaxed))
            .field("has_instructions", &self.instructions.is_some())
            .finish()
    }
}

impl StdioClient {
    /// Spawns a Stdio MCP server child process, runs `initialize` + `notifications/initialized`
    /// + `tools/list`, and returns the connected client alongside its discovered tools.
    pub async fn connect(
        namespace: impl Into<String>,
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> Result<(Self, Vec<UpstreamToolDef>), UpstreamError> {
        let namespace = namespace.into();
        let deadline = Instant::now() + timeout;

        let mut cmd = Command::new(command);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }

        #[cfg(unix)]
        {
            cmd.process_group(0);
        }

        let mut child = cmd.spawn().map_err(|err| UpstreamError::Transport {
            namespace: namespace.clone(),
            message: format!("failed to spawn stdio MCP server `{command}`: {err}"),
        })?;

        let pid = child.id();
        let stdin = child.stdin.take().ok_or_else(|| UpstreamError::Transport {
            namespace: namespace.clone(),
            message: "failed to capture child stdin pipe".to_string(),
        })?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| UpstreamError::Transport {
                namespace: namespace.clone(),
                message: "failed to capture child stdout pipe".to_string(),
            })?;
        let stderr = child.stderr.take();

        let stderr_task = tokio::spawn(drain_stderr(stderr));
        let mut client = Self::from_parts(
            namespace,
            Box::new(stdin),
            stdout,
            Some(ChildHandle { child, pid }),
            Some(stderr_task),
        );

        match client.handshake_and_list(deadline, timeout).await {
            Ok(tools) => Ok((client, tools)),
            Err(err) => {
                client.shutdown().await;
                Err(err)
            }
        }
    }

    /// Creates a `StdioClient` over arbitrary async reader/writer streams (useful for unit tests),
    /// completing the MCP `initialize` + `notifications/initialized` + `tools/list` handshake.
    pub async fn connect_streams<R, W>(
        namespace: impl Into<String>,
        reader: R,
        writer: W,
        timeout: Duration,
    ) -> Result<(Self, Vec<UpstreamToolDef>), UpstreamError>
    where
        R: AsyncBufRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let namespace = namespace.into();
        let deadline = Instant::now() + timeout;
        let mut client = Self::from_buffered_parts(namespace, Box::new(writer), reader, None, None);

        match client.handshake_and_list(deadline, timeout).await {
            Ok(tools) => Ok((client, tools)),
            Err(err) => {
                client.shutdown().await;
                Err(err)
            }
        }
    }

    fn from_parts<R>(
        namespace: String,
        writer: Box<dyn AsyncWrite + Send + Unpin>,
        stdout: R,
        child: Option<ChildHandle>,
        stderr_task: Option<JoinHandle<()>>,
    ) -> Self
    where
        R: tokio::io::AsyncRead + Send + Unpin + 'static,
    {
        Self::from_buffered_parts(
            namespace,
            writer,
            BufReader::new(stdout),
            child,
            stderr_task,
        )
    }

    fn from_buffered_parts<R>(
        namespace: String,
        writer: Box<dyn AsyncWrite + Send + Unpin>,
        reader: R,
        child: Option<ChildHandle>,
        stderr_task: Option<JoinHandle<()>>,
    ) -> Self
    where
        R: AsyncBufRead + Send + Unpin + 'static,
    {
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let closed_error = Arc::new(Mutex::new(None));
        let alive = Arc::new(AtomicBool::new(true));

        let reader_task = tokio::spawn(stdio_reader_loop(
            namespace.clone(),
            reader,
            Arc::clone(&pending),
            Arc::clone(&closed_error),
            Arc::clone(&alive),
        ));

        Self {
            namespace,
            next_id: AtomicU64::new(1),
            writer: tokio::sync::Mutex::new(Some(writer)),
            pending,
            closed_error,
            alive,
            child: tokio::sync::Mutex::new(child),
            reader_task: tokio::sync::Mutex::new(Some(reader_task)),
            stderr_task: tokio::sync::Mutex::new(stderr_task),
            instructions: None,
        }
    }

    pub fn instructions(&self) -> Option<&str> {
        self.instructions.as_deref()
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    async fn handshake_and_list(
        &mut self,
        deadline: Instant,
        total_timeout: Duration,
    ) -> Result<Vec<UpstreamToolDef>, UpstreamError> {
        let rem = remaining_until(deadline, &self.namespace, total_timeout)?;
        let init_res = self
            .request("initialize", initialize_params(), None, rem)
            .await?;
        self.instructions = extract_instructions(&init_res);

        self.notify("notifications/initialized", None).await?;
        self.list_tools_until(deadline, total_timeout).await
    }

    /// Queries `tools/list` (following `nextCursor` pagination if present).
    pub async fn list_tools(
        &self,
        timeout: Duration,
    ) -> Result<Vec<UpstreamToolDef>, UpstreamError> {
        self.list_tools_until(Instant::now() + timeout, timeout)
            .await
    }

    async fn list_tools_until(
        &self,
        deadline: Instant,
        total_timeout: Duration,
    ) -> Result<Vec<UpstreamToolDef>, UpstreamError> {
        let mut all_tools = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors = HashSet::new();

        for _ in 0..MAX_TOOLS_LIST_PAGES {
            let rem = remaining_until(deadline, &self.namespace, total_timeout)?;
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let result = self.request("tools/list", params, None, rem).await?;
            let (page_tools, next_cursor) = parse_tools_page(&self.namespace, &result)?;
            all_tools.extend(page_tools);

            match next_cursor {
                Some(next) if seen_cursors.insert(next.clone()) => {
                    cursor = Some(next);
                }
                _ => break,
            }
        }

        Ok(all_tools)
    }

    /// Invokes an upstream MCP tool (`tools/call`), propagating cancellation and timeout via
    /// `notifications/cancelled`.
    pub async fn call_tool(
        &self,
        raw_name: &str,
        args: Value,
        cancel: Option<&CancelToken>,
        timeout: Duration,
    ) -> Result<UpstreamCallResult, UpstreamError> {
        let arguments = if args.is_null() { json!({}) } else { args };
        let params = json!({
            "name": raw_name,
            "arguments": arguments,
        });
        let raw = self.request("tools/call", params, cancel, timeout).await?;
        UpstreamCallResult::from_raw(&self.namespace, raw)
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        cancel: Option<&CancelToken>,
        timeout: Duration,
    ) -> Result<Value, UpstreamError> {
        if is_cancelled(cancel) {
            return Err(UpstreamError::Cancelled {
                namespace: self.namespace.clone(),
            });
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = oneshot::channel();

        {
            let mut pending = self.pending.lock().expect("pending lock poisoned");
            if let Some(reason) = self
                .closed_error
                .lock()
                .expect("closed_error lock poisoned")
                .clone()
            {
                return Err(UpstreamError::Transport {
                    namespace: self.namespace.clone(),
                    message: reason,
                });
            }
            if !self.alive.load(Ordering::Acquire) {
                return Err(UpstreamError::Transport {
                    namespace: self.namespace.clone(),
                    message: "upstream stdio transport is closed".to_string(),
                });
            }
            pending.insert(id, tx);
        }

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.write_json_line(&payload).await {
            self.pending
                .lock()
                .expect("pending lock poisoned")
                .remove(&id);
            return Err(err);
        }

        let timeout_ms = timeout.as_millis() as u64;
        let sleep = tokio::time::sleep(timeout);
        tokio::pin!(sleep);

        tokio::select! {
            biased;
            _ = wait_for_cancel(cancel) => {
                self.pending.lock().expect("pending lock poisoned").remove(&id);
                let _ = self.notify(
                    "notifications/cancelled",
                    Some(json!({ "requestId": id, "reason": "cancelled" })),
                ).await;
                Err(UpstreamError::Cancelled {
                    namespace: self.namespace.clone(),
                })
            }
            res = &mut rx => match res {
                Ok(inner) => inner,
                Err(_) => {
                    let reason = self
                        .closed_error
                        .lock()
                        .expect("closed_error lock poisoned")
                        .clone()
                        .unwrap_or_else(|| "upstream stdio server closed unexpectedly".to_string());
                    Err(UpstreamError::Transport {
                        namespace: self.namespace.clone(),
                        message: reason,
                    })
                }
            },
            _ = &mut sleep => {
                self.pending.lock().expect("pending lock poisoned").remove(&id);
                let _ = self.notify(
                    "notifications/cancelled",
                    Some(json!({ "requestId": id, "reason": format!("timed out after {timeout_ms}ms") })),
                ).await;
                Err(UpstreamError::Timeout {
                    namespace: self.namespace.clone(),
                    timeout_ms,
                })
            }
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), UpstreamError> {
        let payload = match params {
            Some(p) => json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": p,
            }),
            None => json!({
                "jsonrpc": "2.0",
                "method": method,
            }),
        };
        self.write_json_line(&payload).await
    }

    async fn write_json_line(&self, payload: &Value) -> Result<(), UpstreamError> {
        let mut line = serde_json::to_string(payload).map_err(|err| UpstreamError::Protocol {
            namespace: self.namespace.clone(),
            message: format!("failed to serialize JSON-RPC message: {err}"),
        })?;
        line.push('\n');

        let mut guard = self.writer.lock().await;
        let Some(writer) = guard.as_mut() else {
            self.alive.store(false, Ordering::Release);
            return Err(UpstreamError::Transport {
                namespace: self.namespace.clone(),
                message: "upstream stdio stdin is closed".to_string(),
            });
        };

        if let Err(err) = writer.write_all(line.as_bytes()).await {
            self.alive.store(false, Ordering::Release);
            return Err(UpstreamError::Transport {
                namespace: self.namespace.clone(),
                message: format!("failed writing to stdio MCP server: {err}"),
            });
        }
        if let Err(err) = writer.flush().await {
            self.alive.store(false, Ordering::Release);
            return Err(UpstreamError::Transport {
                namespace: self.namespace.clone(),
                message: format!("failed flushing stdio MCP server stdin: {err}"),
            });
        }
        Ok(())
    }

    /// Gracefully closes stdin, terminates the child process if still running, and cleans up tasks.
    pub async fn shutdown(&self) {
        self.alive.store(false, Ordering::Release);
        {
            let mut closed = self
                .closed_error
                .lock()
                .expect("closed_error lock poisoned");
            if closed.is_none() {
                *closed = Some("upstream stdio client shut down".to_string());
            }
        }

        // Drop stdin so well-behaved servers exit on EOF.
        {
            let mut writer_guard = self.writer.lock().await;
            let _ = writer_guard.take();
        }

        // Fail any outstanding waiters immediately.
        fail_all_pending(
            &self.namespace,
            &self.pending,
            "upstream stdio client shut down",
        );

        // Wait briefly for graceful child exit, then force-terminate the process tree.
        if let Some(mut handle) = self.child.lock().await.take() {
            let exited_cleanly =
                tokio::time::timeout(Duration::from_millis(SHUTDOWN_WAIT_MS), handle.child.wait())
                    .await
                    .is_ok();
            if !exited_cleanly {
                kill_child_process_tree(&mut handle.child, handle.pid).await;
            }
        }

        if let Some(task) = self.reader_task.lock().await.take() {
            let abort = task.abort_handle();
            if tokio::time::timeout(Duration::from_millis(200), task)
                .await
                .is_err()
            {
                abort.abort();
            }
        }
        if let Some(task) = self.stderr_task.lock().await.take() {
            let abort = task.abort_handle();
            if tokio::time::timeout(Duration::from_millis(200), task)
                .await
                .is_err()
            {
                abort.abort();
            }
        }
    }
}

async fn drain_stderr<R>(stream: Option<R>)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(mut reader) = stream else {
        return;
    };
    let mut buf = [0u8; 4096];
    while let Ok(n) = reader.read(&mut buf).await {
        if n == 0 {
            break;
        }
    }
}

async fn stdio_reader_loop<R>(
    namespace: String,
    mut reader: R,
    pending: Arc<Mutex<PendingMap>>,
    closed_error: Arc<Mutex<Option<String>>>,
    alive: Arc<AtomicBool>,
) where
    R: AsyncBufRead + Unpin,
{
    let mut line = String::new();
    let disconnect_reason = loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) => break "upstream stdio server closed stdout (EOF)".to_string(),
            Err(err) => break format!("failed reading from stdio MCP server: {err}"),
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    // Ignore non-JSON lines emitted on stdout so stray banners do not break framing.
                    continue;
                };
                let Some(obj) = msg.as_object() else {
                    continue;
                };
                // Ignore notifications and server-initiated requests.
                if obj.contains_key("method")
                    && !obj.contains_key("result")
                    && !obj.contains_key("error")
                {
                    continue;
                }
                let Some(id) = obj.get("id").and_then(Value::as_u64) else {
                    continue;
                };

                let sender = pending.lock().expect("pending lock poisoned").remove(&id);
                if let Some(tx) = sender {
                    let parsed = parse_jsonrpc_response_object(&namespace, obj);
                    let _ = tx.send(parsed);
                }
            }
        }
    };

    alive.store(false, Ordering::Release);
    {
        let mut closed = closed_error.lock().expect("closed_error lock poisoned");
        if closed.is_none() {
            *closed = Some(disconnect_reason.clone());
        }
    }
    fail_all_pending(&namespace, &pending, &disconnect_reason);
}

fn fail_all_pending(namespace: &str, pending: &Arc<Mutex<PendingMap>>, reason: &str) {
    let drained: Vec<oneshot::Sender<Result<Value, UpstreamError>>> = {
        let mut guard = pending.lock().expect("pending lock poisoned");
        guard.drain().map(|(_, tx)| tx).collect()
    };
    for tx in drained {
        let _ = tx.send(Err(UpstreamError::Transport {
            namespace: namespace.to_string(),
            message: reason.to_string(),
        }));
    }
}

fn parse_jsonrpc_response_object(
    namespace: &str,
    obj: &serde_json::Map<String, Value>,
) -> Result<Value, UpstreamError> {
    if let Some(err_val) = obj.get("error").filter(|v| !v.is_null()) {
        return Err(UpstreamError::Protocol {
            namespace: namespace.to_string(),
            message: format_jsonrpc_error(err_val),
        });
    }
    if let Some(result) = obj.get("result") {
        return Ok(result.clone());
    }
    Err(UpstreamError::Protocol {
        namespace: namespace.to_string(),
        message: "JSON-RPC response missing both `result` and `error`".to_string(),
    })
}

async fn kill_child_process_tree(child: &mut Child, pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        unsafe {
            let _ = libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }

    #[cfg(windows)]
    if let Some(pid) = pid {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }

    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// Pure-Rust Streamable HTTP MCP client (`2025-03-26`) built on `reqwest` + `rustls`.
pub struct StreamableHttpClient {
    namespace: String,
    url: String,
    http: reqwest::Client,
    static_headers: HeaderMap,
    session_id: Arc<Mutex<Option<String>>>,
    next_id: AtomicU64,
    alive: AtomicBool,
    instructions: Option<String>,
}

impl std::fmt::Debug for StreamableHttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamableHttpClient")
            .field("namespace", &self.namespace)
            .field("url", &self.url)
            .field("alive", &self.alive.load(Ordering::Relaxed))
            .field("has_session_id", &self.session_id().is_some())
            .finish()
    }
}

impl StreamableHttpClient {
    /// Connects to a Streamable HTTP MCP server, performing `initialize`,
    /// `notifications/initialized`, and `tools/list`.
    pub async fn connect(
        namespace: impl Into<String>,
        url: &str,
        headers: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> Result<(Self, Vec<UpstreamToolDef>), UpstreamError> {
        let namespace = namespace.into();
        let deadline = Instant::now() + timeout;

        let parsed_url = reqwest::Url::parse(url).map_err(|err| UpstreamError::Config {
            message: format!("invalid Streamable HTTP URL `{url}`: {err}"),
        })?;

        let mut static_headers = HeaderMap::new();
        for (name, value) in headers {
            let header_name =
                HeaderName::from_bytes(name.as_bytes()).map_err(|err| UpstreamError::Config {
                    message: format!(
                        "server `{namespace}` has invalid header name `{name}`: {err}"
                    ),
                })?;
            let header_val = HeaderValue::from_str(value).map_err(|err| UpstreamError::Config {
                message: format!(
                    "server `{namespace}` has invalid header value for `{name}`: {err}"
                ),
            })?;
            static_headers.insert(header_name, header_val);
        }

        let mut builder = reqwest::Client::builder();
        if is_loopback_host(parsed_url.host_str()) {
            builder = builder.no_proxy();
        }
        let http = builder.build().map_err(|err| UpstreamError::Transport {
            namespace: namespace.clone(),
            message: format!("failed to build rustls HTTP client: {err}"),
        })?;

        let mut client = Self {
            namespace,
            url: url.to_string(),
            http,
            static_headers,
            session_id: Arc::new(Mutex::new(None)),
            next_id: AtomicU64::new(1),
            alive: AtomicBool::new(true),
            instructions: None,
        };

        let rem = remaining_until(deadline, &client.namespace, timeout)?;
        let init_res = client
            .request("initialize", initialize_params(), None, rem)
            .await?;
        client.instructions = extract_instructions(&init_res);

        let rem = remaining_until(deadline, &client.namespace, timeout)?;
        client
            .notify("notifications/initialized", None, None, rem)
            .await?;

        let tools = client.list_tools_until(deadline, timeout).await?;
        Ok((client, tools))
    }

    pub fn instructions(&self) -> Option<&str> {
        self.instructions.as_deref()
    }

    pub fn session_id(&self) -> Option<String> {
        self.session_id
            .lock()
            .expect("session_id lock poisoned")
            .clone()
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Queries `tools/list` (supporting `nextCursor` pagination).
    pub async fn list_tools(
        &self,
        timeout: Duration,
    ) -> Result<Vec<UpstreamToolDef>, UpstreamError> {
        self.list_tools_until(Instant::now() + timeout, timeout)
            .await
    }

    async fn list_tools_until(
        &self,
        deadline: Instant,
        total_timeout: Duration,
    ) -> Result<Vec<UpstreamToolDef>, UpstreamError> {
        let mut all_tools = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors = HashSet::new();

        for _ in 0..MAX_TOOLS_LIST_PAGES {
            let rem = remaining_until(deadline, &self.namespace, total_timeout)?;
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let result = self.request("tools/list", params, None, rem).await?;
            let (page_tools, next_cursor) = parse_tools_page(&self.namespace, &result)?;
            all_tools.extend(page_tools);

            match next_cursor {
                Some(next) if seen_cursors.insert(next.clone()) => {
                    cursor = Some(next);
                }
                _ => break,
            }
        }

        Ok(all_tools)
    }

    /// Invokes an upstream MCP tool via Streamable HTTP `POST` (handling both JSON and SSE).
    pub async fn call_tool(
        &self,
        raw_name: &str,
        args: Value,
        cancel: Option<&CancelToken>,
        timeout: Duration,
    ) -> Result<UpstreamCallResult, UpstreamError> {
        let arguments = if args.is_null() { json!({}) } else { args };
        let params = json!({
            "name": raw_name,
            "arguments": arguments,
        });
        let raw = self.request("tools/call", params, cancel, timeout).await?;
        UpstreamCallResult::from_raw(&self.namespace, raw)
    }

    fn build_request_headers(&self) -> Result<HeaderMap, UpstreamError> {
        let mut headers = self.static_headers.clone();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        if let Some(sid) = self.session_id() {
            let val = HeaderValue::from_str(&sid).map_err(|err| UpstreamError::Protocol {
                namespace: self.namespace.clone(),
                message: format!("invalid Mcp-Session-Id value `{sid}`: {err}"),
            })?;
            headers.insert(HeaderName::from_static(MCP_SESSION_ID_HEADER), val);
        }
        Ok(headers)
    }

    fn capture_session_id(&self, headers: &HeaderMap) {
        if let Some(val) = headers.get(MCP_SESSION_ID_HEADER)
            && let Ok(s) = val.to_str()
            && !s.trim().is_empty()
        {
            *self.session_id.lock().expect("session_id lock poisoned") = Some(s.trim().to_string());
        }
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        cancel: Option<&CancelToken>,
        timeout: Duration,
    ) -> Result<Value, UpstreamError> {
        if is_cancelled(cancel) {
            return Err(UpstreamError::Cancelled {
                namespace: self.namespace.clone(),
            });
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let headers = self.build_request_headers()?;
        let timeout_ms = timeout.as_millis() as u64;

        let op = self.execute_http_request(id, payload, headers);
        let sleep = tokio::time::sleep(timeout);
        tokio::pin!(sleep);

        tokio::select! {
            biased;
            _ = wait_for_cancel(cancel) => {
                self.spawn_best_effort_cancel_notify(id, "cancelled");
                Err(UpstreamError::Cancelled {
                    namespace: self.namespace.clone(),
                })
            }
            res = op => res,
            _ = &mut sleep => {
                self.spawn_best_effort_cancel_notify(id, &format!("timed out after {timeout_ms}ms"));
                Err(UpstreamError::Timeout {
                    namespace: self.namespace.clone(),
                    timeout_ms,
                })
            }
        }
    }

    async fn execute_http_request(
        &self,
        expected_id: u64,
        payload: Value,
        headers: HeaderMap,
    ) -> Result<Value, UpstreamError> {
        let response = self
            .http
            .post(&self.url)
            .headers(headers)
            .json(&payload)
            .send()
            .await
            .map_err(|err| {
                self.alive.store(false, Ordering::Release);
                UpstreamError::Transport {
                    namespace: self.namespace.clone(),
                    message: format!("HTTP POST to `{}` failed: {err}", self.url),
                }
            })?;

        self.capture_session_id(response.headers());
        let status = response.status();
        if !status.is_success() {
            let body = read_truncated_error_body(response).await;
            let detail = if body.is_empty() {
                format!("HTTP {status}")
            } else {
                format!("HTTP {status}: {body}")
            };

            if status.as_u16() == 404 && self.session_id().is_some() {
                // MCP Streamable HTTP: 404 indicates session expired; trigger reconnect.
                *self.session_id.lock().expect("session_id lock poisoned") = None;
                self.alive.store(false, Ordering::Release);
                return Err(UpstreamError::Transport {
                    namespace: self.namespace.clone(),
                    message: format!("MCP session expired ({detail})"),
                });
            }

            if status.is_server_error() {
                self.alive.store(false, Ordering::Release);
                return Err(UpstreamError::Transport {
                    namespace: self.namespace.clone(),
                    message: detail,
                });
            }

            return Err(UpstreamError::Protocol {
                namespace: self.namespace.clone(),
                message: detail,
            });
        }

        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| {
                s.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            })
            .unwrap_or_default();

        if content_type == "text/event-stream" {
            self.read_sse_response(response, expected_id).await
        } else {
            let bytes = response.bytes().await.map_err(|err| {
                self.alive.store(false, Ordering::Release);
                UpstreamError::Transport {
                    namespace: self.namespace.clone(),
                    message: format!("failed reading HTTP response body: {err}"),
                }
            })?;
            let value: Value =
                serde_json::from_slice(&bytes).map_err(|err| UpstreamError::Protocol {
                    namespace: self.namespace.clone(),
                    message: format!("invalid JSON-RPC response body: {err}"),
                })?;
            extract_matching_jsonrpc_response(&self.namespace, &value, expected_id)?.ok_or_else(
                || UpstreamError::Protocol {
                    namespace: self.namespace.clone(),
                    message: format!(
                        "JSON-RPC response did not contain matching id `{expected_id}`"
                    ),
                },
            )
        }
    }

    async fn read_sse_response(
        &self,
        response: reqwest::Response,
        expected_id: u64,
    ) -> Result<Value, UpstreamError> {
        let mut parser = SseParser::new();
        let mut stream = response.bytes_stream();

        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.map_err(|err| {
                self.alive.store(false, Ordering::Release);
                UpstreamError::Transport {
                    namespace: self.namespace.clone(),
                    message: format!("error reading SSE stream: {err}"),
                }
            })?;

            for event_data in parser.push_chunk(&chunk) {
                if let Some(res) = self.inspect_sse_event(&event_data, expected_id)? {
                    return Ok(res);
                }
            }
        }

        if let Some(event_data) = parser.finish()
            && let Some(res) = self.inspect_sse_event(&event_data, expected_id)?
        {
            return Ok(res);
        }

        Err(UpstreamError::Protocol {
            namespace: self.namespace.clone(),
            message: format!(
                "SSE stream ended without a JSON-RPC response matching id `{expected_id}`"
            ),
        })
    }

    fn inspect_sse_event(
        &self,
        event_data: &str,
        expected_id: u64,
    ) -> Result<Option<Value>, UpstreamError> {
        let trimmed = event_data.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let value: Value =
            serde_json::from_str(trimmed).map_err(|err| UpstreamError::Protocol {
                namespace: self.namespace.clone(),
                message: format!("invalid JSON in SSE event data: {err}"),
            })?;
        extract_matching_jsonrpc_response(&self.namespace, &value, expected_id)
    }

    async fn notify(
        &self,
        method: &str,
        params: Option<Value>,
        cancel: Option<&CancelToken>,
        timeout: Duration,
    ) -> Result<(), UpstreamError> {
        if is_cancelled(cancel) {
            return Err(UpstreamError::Cancelled {
                namespace: self.namespace.clone(),
            });
        }

        let payload = match params {
            Some(p) => json!({ "jsonrpc": "2.0", "method": method, "params": p }),
            None => json!({ "jsonrpc": "2.0", "method": method }),
        };
        let headers = self.build_request_headers()?;
        let timeout_ms = timeout.as_millis() as u64;

        let op = async {
            let response = self
                .http
                .post(&self.url)
                .headers(headers)
                .json(&payload)
                .send()
                .await
                .map_err(|err| {
                    self.alive.store(false, Ordering::Release);
                    UpstreamError::Transport {
                        namespace: self.namespace.clone(),
                        message: format!("HTTP notification `{method}` failed: {err}"),
                    }
                })?;

            self.capture_session_id(response.headers());
            let status = response.status();
            if status.is_success() {
                Ok(())
            } else {
                let body = read_truncated_error_body(response).await;
                Err(UpstreamError::Protocol {
                    namespace: self.namespace.clone(),
                    message: format!("HTTP {status} on notification `{method}`: {body}"),
                })
            }
        };

        let sleep = tokio::time::sleep(timeout);
        tokio::pin!(sleep);

        tokio::select! {
            biased;
            _ = wait_for_cancel(cancel) => Err(UpstreamError::Cancelled {
                namespace: self.namespace.clone(),
            }),
            res = op => res,
            _ = &mut sleep => Err(UpstreamError::Timeout {
                namespace: self.namespace.clone(),
                timeout_ms,
            }),
        }
    }

    fn spawn_best_effort_cancel_notify(&self, request_id: u64, reason: &str) {
        let Some(sid) = self.session_id() else {
            return;
        };
        let Ok(mut headers) = self.build_request_headers() else {
            return;
        };
        if let Ok(val) = HeaderValue::from_str(&sid) {
            headers.insert(HeaderName::from_static(MCP_SESSION_ID_HEADER), val);
        }
        let http = self.http.clone();
        let url = self.url.clone();
        let payload = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {
                "requestId": request_id,
                "reason": reason,
            }
        });
        tokio::spawn(async move {
            let _ = tokio::time::timeout(
                Duration::from_millis(HTTP_CANCEL_NOTIFY_TIMEOUT_MS),
                http.post(&url).headers(headers).json(&payload).send(),
            )
            .await;
        });
    }

    /// Sends HTTP `DELETE` with `Mcp-Session-Id` (best-effort) when an active session exists.
    pub async fn shutdown(&self) {
        self.alive.store(false, Ordering::Release);
        let session_id = self
            .session_id
            .lock()
            .expect("session_id lock poisoned")
            .take();

        let Some(sid) = session_id else {
            return;
        };

        let mut headers = self.static_headers.clone();
        if let Ok(val) = HeaderValue::from_str(&sid) {
            headers.insert(HeaderName::from_static(MCP_SESSION_ID_HEADER), val);
        }

        let _ = tokio::time::timeout(
            Duration::from_millis(HTTP_SHUTDOWN_TIMEOUT_MS),
            self.http.delete(&self.url).headers(headers).send(),
        )
        .await;
    }
}

fn is_loopback_host(host: Option<&str>) -> bool {
    matches!(host, Some("127.0.0.1" | "localhost" | "::1" | "[::1]"))
}

async fn read_truncated_error_body(response: reqwest::Response) -> String {
    match response.bytes().await {
        Ok(bytes) => {
            let slice = &bytes[..bytes.len().min(MAX_HTTP_ERROR_BODY_BYTES)];
            String::from_utf8_lossy(slice).trim().to_string()
        }
        Err(_) => String::new(),
    }
}

fn extract_matching_jsonrpc_response(
    namespace: &str,
    value: &Value,
    expected_id: u64,
) -> Result<Option<Value>, UpstreamError> {
    match value {
        Value::Object(obj) => {
            if obj.contains_key("method")
                && !obj.contains_key("result")
                && !obj.contains_key("error")
            {
                return Ok(None);
            }
            if obj.get("id").and_then(Value::as_u64) == Some(expected_id) {
                return parse_jsonrpc_response_object(namespace, obj).map(Some);
            }
            Ok(None)
        }
        Value::Array(items) => {
            for item in items {
                if let Some(found) =
                    extract_matching_jsonrpc_response(namespace, item, expected_id)?
                {
                    return Ok(Some(found));
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Incremental Server-Sent Events (`text/event-stream`) parser assembling multi-line `data:`
/// payloads across arbitrary byte chunk boundaries.
struct SseParser {
    pending_bytes: Vec<u8>,
    data_lines: Vec<String>,
}

impl SseParser {
    fn new() -> Self {
        Self {
            pending_bytes: Vec::new(),
            data_lines: Vec::new(),
        }
    }

    fn push_chunk(&mut self, chunk: &[u8]) -> Vec<String> {
        self.pending_bytes.extend_from_slice(chunk);
        let mut events = Vec::new();

        while let Some(newline_pos) = self.pending_bytes.iter().position(|&b| b == b'\n') {
            let mut line_bytes: Vec<u8> = self.pending_bytes.drain(..=newline_pos).collect();
            if line_bytes.last() == Some(&b'\n') {
                line_bytes.pop();
            }
            if line_bytes.last() == Some(&b'\r') {
                line_bytes.pop();
            }
            let line = String::from_utf8_lossy(&line_bytes);
            if let Some(event) = self.process_line(&line) {
                events.push(event);
            }
        }

        events
    }

    fn finish(&mut self) -> Option<String> {
        if !self.pending_bytes.is_empty() {
            let mut line_bytes = std::mem::take(&mut self.pending_bytes);
            if line_bytes.last() == Some(&b'\r') {
                line_bytes.pop();
            }
            let line = String::from_utf8_lossy(&line_bytes);
            if let Some(event) = self.process_line(&line) {
                return Some(event);
            }
        }
        self.flush_event()
    }

    fn process_line(&mut self, line: &str) -> Option<String> {
        if line.is_empty() {
            return self.flush_event();
        }
        if line.starts_with(':') {
            return None;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            let data = rest.strip_prefix(' ').unwrap_or(rest);
            self.data_lines.push(data.to_string());
        }
        None
    }

    fn flush_event(&mut self) -> Option<String> {
        if self.data_lines.is_empty() {
            return None;
        }
        let joined = self.data_lines.join("\n");
        self.data_lines.clear();
        Some(joined)
    }
}

enum UpstreamClient {
    Stdio(Box<StdioClient>),
    StreamableHttp(StreamableHttpClient),
}

impl UpstreamClient {
    fn instructions(&self) -> Option<String> {
        match self {
            Self::Stdio(c) => c.instructions().map(ToOwned::to_owned),
            Self::StreamableHttp(c) => c.instructions().map(ToOwned::to_owned),
        }
    }

    fn is_alive(&self) -> bool {
        match self {
            Self::Stdio(c) => c.is_alive(),
            Self::StreamableHttp(c) => c.is_alive(),
        }
    }

    async fn call_tool(
        &self,
        raw_name: &str,
        args: Value,
        cancel: Option<&CancelToken>,
        timeout: Duration,
    ) -> Result<UpstreamCallResult, UpstreamError> {
        match self {
            Self::Stdio(c) => c.call_tool(raw_name, args, cancel, timeout).await,
            Self::StreamableHttp(c) => c.call_tool(raw_name, args, cancel, timeout).await,
        }
    }

    async fn shutdown(&self) {
        match self {
            Self::Stdio(c) => c.shutdown().await,
            Self::StreamableHttp(c) => c.shutdown().await,
        }
    }
}

/// Manages lifecycle, bounded concurrent discovery, lazy hot reconnect, and graceful shutdown
/// for all configured upstream MCP servers.
pub struct UpstreamManager {
    config: McpServersConfig,
    slots: HashMap<String, Arc<tokio::sync::Mutex<Option<Arc<UpstreamClient>>>>>,
}

impl std::fmt::Debug for UpstreamManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpstreamManager")
            .field("server_count", &self.config.servers.len())
            .finish()
    }
}

impl UpstreamManager {
    /// Creates a new `UpstreamManager` without spawning child processes or opening network sockets.
    pub fn new(config: McpServersConfig) -> Self {
        let slots = config
            .servers
            .keys()
            .map(|ns| (ns.clone(), Arc::new(tokio::sync::Mutex::new(None))))
            .collect();
        Self { config, slots }
    }

    /// Returns all configured upstream servers in deterministic namespace order.
    pub fn configured_servers(&self) -> &BTreeMap<String, UpstreamServerConfig> {
        &self.config.servers
    }

    /// Probes all enabled upstream servers concurrently, each bounded by its configured
    /// `timeout_ms` (default 5000ms).
    ///
    /// Healthy servers have their connected client cached for subsequent tool calls; failed or
    /// timed-out servers are recorded as `UpstreamDiscoveryStatus::Offline`.
    pub async fn discover_all(&self) -> Vec<UpstreamServerDiscovery> {
        let futures = self
            .config
            .servers
            .iter()
            .map(|(namespace, cfg)| async move { self.probe_server(namespace, cfg).await });
        join_all(futures).await
    }

    /// Probes a single configured namespace on demand.
    pub async fn discover_namespace(
        &self,
        namespace: &str,
    ) -> Result<UpstreamServerDiscovery, UpstreamError> {
        let cfg =
            self.config
                .servers
                .get(namespace)
                .ok_or_else(|| UpstreamError::UnknownNamespace {
                    namespace: namespace.to_string(),
                })?;
        Ok(self.probe_server(namespace, cfg).await)
    }

    async fn probe_server(
        &self,
        namespace: &str,
        cfg: &UpstreamServerConfig,
    ) -> UpstreamServerDiscovery {
        if !cfg.enabled {
            return UpstreamServerDiscovery {
                namespace: namespace.to_string(),
                description: cfg.description.clone(),
                instructions: None,
                status: UpstreamDiscoveryStatus::Disabled,
                tools: Vec::new(),
            };
        }

        let timeout = Duration::from_millis(cfg.timeout_ms);
        match connect_server(namespace, cfg, timeout).await {
            Ok((client, tools)) => {
                let instructions = client.instructions();
                let client = Arc::new(client);
                if let Some(slot) = self.slots.get(namespace) {
                    let previous = {
                        let mut guard = slot.lock().await;
                        guard.replace(client)
                    };
                    if let Some(old) = previous {
                        old.shutdown().await;
                    }
                }
                UpstreamServerDiscovery {
                    namespace: namespace.to_string(),
                    description: cfg.description.clone(),
                    instructions,
                    status: UpstreamDiscoveryStatus::Ready,
                    tools,
                }
            }
            Err(err) => UpstreamServerDiscovery {
                namespace: namespace.to_string(),
                description: cfg.description.clone(),
                instructions: None,
                status: UpstreamDiscoveryStatus::Offline {
                    error: err.to_string(),
                },
                tools: Vec::new(),
            },
        }
    }

    /// Invokes a tool on the target upstream namespace.
    ///
    /// Lazily connects if no live client is cached. If an active connection fails with a
    /// transport/EOF/broken-pipe error (for example, a Stdio child process crashed between calls),
    /// drops the broken handle and performs one automatic hot reconnect + retry.
    pub async fn call_tool(
        &self,
        namespace: &str,
        raw_tool_name: &str,
        args: Value,
        cancel: Option<&CancelToken>,
        timeout: Duration,
    ) -> Result<UpstreamCallResult, UpstreamError> {
        let cfg =
            self.config
                .servers
                .get(namespace)
                .ok_or_else(|| UpstreamError::UnknownNamespace {
                    namespace: namespace.to_string(),
                })?;

        if !cfg.enabled {
            return Err(UpstreamError::Config {
                message: format!("upstream MCP namespace `{namespace}` is disabled"),
            });
        }
        if is_cancelled(cancel) {
            return Err(UpstreamError::Cancelled {
                namespace: namespace.to_string(),
            });
        }

        let deadline = Instant::now() + timeout;
        let connect_cap = Duration::from_millis(cfg.timeout_ms);

        let connect_timeout = remaining_until(deadline, namespace, timeout)?.min(connect_cap);
        let client = self
            .get_or_connect(namespace, cfg, cancel, connect_timeout)
            .await?;

        let call_timeout = remaining_until(deadline, namespace, timeout)?;
        match client
            .call_tool(raw_tool_name, args.clone(), cancel, call_timeout)
            .await
        {
            Ok(result) => Ok(result),
            Err(err) if err.is_reconnectable() && !is_cancelled(cancel) => {
                self.evict_client(namespace, &client).await;
                client.shutdown().await;

                let retry_connect_timeout =
                    remaining_until(deadline, namespace, timeout)?.min(connect_cap);
                let fresh = self
                    .get_or_connect(namespace, cfg, cancel, retry_connect_timeout)
                    .await?;

                let retry_call_timeout = remaining_until(deadline, namespace, timeout)?;
                fresh
                    .call_tool(raw_tool_name, args, cancel, retry_call_timeout)
                    .await
            }
            Err(err) => Err(err),
        }
    }

    async fn get_or_connect(
        &self,
        namespace: &str,
        cfg: &UpstreamServerConfig,
        cancel: Option<&CancelToken>,
        timeout: Duration,
    ) -> Result<Arc<UpstreamClient>, UpstreamError> {
        let slot = self
            .slots
            .get(namespace)
            .ok_or_else(|| UpstreamError::UnknownNamespace {
                namespace: namespace.to_string(),
            })?;

        let mut guard = slot.lock().await;
        if let Some(existing) = guard.as_ref() {
            if existing.is_alive() {
                return Ok(Arc::clone(existing));
            }
            if let Some(stale) = guard.take() {
                stale.shutdown().await;
            }
        }

        if is_cancelled(cancel) {
            return Err(UpstreamError::Cancelled {
                namespace: namespace.to_string(),
            });
        }

        let connect_fut = connect_server(namespace, cfg, timeout);
        let (client, _tools) = tokio::select! {
            biased;
            _ = wait_for_cancel(cancel) => {
                return Err(UpstreamError::Cancelled {
                    namespace: namespace.to_string(),
                });
            }
            res = connect_fut => res?,
        };

        let arc = Arc::new(client);
        *guard = Some(Arc::clone(&arc));
        Ok(arc)
    }

    async fn evict_client(&self, namespace: &str, broken: &Arc<UpstreamClient>) {
        if let Some(slot) = self.slots.get(namespace) {
            let mut guard = slot.lock().await;
            if guard
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, broken))
            {
                let _ = guard.take();
            }
        }
    }

    /// Gracefully shuts down all active Stdio child processes and Streamable HTTP sessions.
    pub async fn shutdown(&self) {
        let futures = self.slots.values().map(|slot| async move {
            let client = {
                let mut guard = slot.lock().await;
                guard.take()
            };
            if let Some(c) = client {
                c.shutdown().await;
            }
        });
        join_all(futures).await;
    }
}

async fn connect_server(
    namespace: &str,
    cfg: &UpstreamServerConfig,
    timeout: Duration,
) -> Result<(UpstreamClient, Vec<UpstreamToolDef>), UpstreamError> {
    match &cfg.transport {
        UpstreamTransportConfig::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            let (client, tools) =
                StdioClient::connect(namespace, command, args, env, cwd.as_deref(), timeout)
                    .await?;
            Ok((UpstreamClient::Stdio(Box::new(client)), tools))
        }
        UpstreamTransportConfig::StreamableHttp { url, headers } => {
            let (client, tools) =
                StreamableHttpClient::connect(namespace, url, headers, timeout).await?;
            Ok((UpstreamClient::StreamableHttp(client), tools))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};
    use std::sync::atomic::AtomicUsize;
    use tempfile::TempDir;
    use tokio::net::TcpListener;

    // -------------------------------------------------------------------------
    // Config loader, precedence & ${ENV_VAR} expansion tests
    // -------------------------------------------------------------------------

    #[test]
    fn resolve_config_path_cli_overrides_env_and_trims_empty() {
        let cli = Some(PathBuf::from("/explicit/mcp.json"));
        assert_eq!(
            resolve_mcp_config_path_from(cli.clone(), Some("/env/mcp.json")),
            cli
        );
        assert_eq!(
            resolve_mcp_config_path_from(None, Some("  /env/mcp.json  ")),
            Some(PathBuf::from("/env/mcp.json"))
        );
        assert_eq!(resolve_mcp_config_path_from(None, Some("   ")), None);
        assert_eq!(resolve_mcp_config_path_from(None, Some("")), None);
        assert_eq!(resolve_mcp_config_path_from(None, None), None);
    }

    #[test]
    fn expand_env_vars_handles_present_missing_and_literals() {
        let lookup = |k: &str| match k {
            "API_KEY" => Some("secret-123".to_string()),
            "HOST" => Some("mcp.example.com".to_string()),
            _ => None,
        };

        assert_eq!(
            expand_env_vars_with("Bearer ${API_KEY}", lookup),
            "Bearer secret-123"
        );
        assert_eq!(
            expand_env_vars_with("https://${HOST}/v1?k=${API_KEY}&m=${MISSING}", lookup),
            "https://mcp.example.com/v1?k=secret-123&m="
        );
        assert_eq!(
            expand_env_vars_with("p@$$word $RAW ${UNCLOSED ${} tail$", lookup),
            "p@$$word $RAW ${UNCLOSED ${} tail$"
        );
    }

    #[test]
    fn parses_stdio_and_http_config_with_env_expansion_and_defaults() {
        let raw = r#"{
            "mcpServers": {
                "hashline": {
                    "command": "hashline",
                    "args": ["mcp", "--quiet"],
                    "env": {
                        "TOKEN": "tok-${SECRET_VAL}",
                        "EMPTY": "${UNSET_VAR}"
                    },
                    "cwd": "/workspace",
                    "description": "Hashline editor",
                    "allowTools": ["read", "outline"],
                    "denyTools": ["write"]
                },
                "remote": {
                    "url": "https://api.example.com/mcp",
                    "headers": {
                        "Authorization": "Bearer ${SECRET_VAL}"
                    },
                    "timeoutMs": 9000,
                    "enabled": false
                }
            }
        }"#;

        let cfg = McpServersConfig::from_json_str_with_env(raw, |k| {
            (k == "SECRET_VAL").then(|| "xyz-789".to_string())
        })
        .expect("valid config should parse");

        assert_eq!(cfg.servers.len(), 2);

        let hashline = &cfg.servers["hashline"];
        assert!(hashline.enabled);
        assert_eq!(hashline.timeout_ms, DEFAULT_SERVER_TIMEOUT_MS);
        assert_eq!(hashline.description.as_deref(), Some("Hashline editor"));
        assert_eq!(
            hashline.allow_tools.as_deref(),
            Some(&["read".to_string(), "outline".to_string()][..])
        );
        assert_eq!(
            hashline.deny_tools.as_deref(),
            Some(&["write".to_string()][..])
        );
        match &hashline.transport {
            UpstreamTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => {
                assert_eq!(command, "hashline");
                assert_eq!(args, &vec!["mcp".to_string(), "--quiet".to_string()]);
                assert_eq!(env.get("TOKEN").map(String::as_str), Some("tok-xyz-789"));
                assert_eq!(env.get("EMPTY").map(String::as_str), Some(""));
                assert_eq!(cwd.as_deref(), Some(Path::new("/workspace")));
            }
            other => panic!("expected Stdio transport, got {other:?}"),
        }

        let remote = &cfg.servers["remote"];
        assert!(!remote.enabled);
        assert_eq!(remote.timeout_ms, 9000);
        match &remote.transport {
            UpstreamTransportConfig::StreamableHttp { url, headers } => {
                assert_eq!(url, "https://api.example.com/mcp");
                assert_eq!(
                    headers.get("Authorization").map(String::as_str),
                    Some("Bearer xyz-789")
                );
            }
            other => panic!("expected StreamableHttp transport, got {other:?}"),
        }
    }

    #[test]
    fn rejects_malformed_and_invalid_configs() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("does-not-exist.json");
        assert!(matches!(
            McpServersConfig::load_from_path(&missing),
            Err(UpstreamError::Config { .. })
        ));

        let cases = [
            "not json",
            "{}",
            r#"{"mcpServers":{"bad":{}}}"#,
            r#"{"mcpServers":{"both":{"command":"a","url":"http://127.0.0.1:8080"}}}"#,
            r#"{"mcpServers":{"zero":{"command":"a","timeoutMs":0}}}"#,
            r#"{"mcpServers":{"badurl":{"url":"ftp://example.com/mcp"}}}"#,
            r#"{"mcpServers":{"":{"command":"a"}}}"#,
        ];

        for raw in cases {
            assert!(
                matches!(
                    McpServersConfig::from_json_str(raw),
                    Err(UpstreamError::Config { .. })
                ),
                "expected Config error for input: {raw}"
            );
        }
    }

    #[test]
    fn loads_config_file_from_disk() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("mcp.json");
        std::fs::write(
            &path,
            r#"{"mcpServers":{"local":{"command":"echo","args":["hi"]}}}"#,
        )
        .unwrap();

        let cfg = McpServersConfig::load_from_path(&path).unwrap();
        assert!(cfg.servers.contains_key("local"));
    }

    // -------------------------------------------------------------------------
    // Non-blocking UpstreamManager::new test
    // -------------------------------------------------------------------------

    #[test]
    fn manager_new_is_strictly_non_blocking_with_dead_servers() {
        let cfg = McpServersConfig::from_json_str(
            r#"{
                "mcpServers": {
                    "bad_stdio": { "command": "nonexistent-codemode-test-binary-xyz" },
                    "bad_http": { "url": "http://127.0.0.1:1/mcp" }
                }
            }"#,
        )
        .unwrap();

        let started = Instant::now();
        let mgr = UpstreamManager::new(cfg);
        assert!(started.elapsed() < Duration::from_millis(50));
        assert_eq!(mgr.configured_servers().len(), 2);
    }

    // -------------------------------------------------------------------------
    // Stdio framing, pagination, cancellation, timeout & EOF tests (in-memory duplex)
    // -------------------------------------------------------------------------

    #[tokio::test]
    async fn stdio_duplex_handshake_pagination_call_cancel_and_timeout() {
        let (client_read, server_write) = tokio::io::duplex(64 * 1024);
        let (server_read, client_write) = tokio::io::duplex(64 * 1024);

        let cancelled_ids = Arc::new(Mutex::new(Vec::<u64>::new()));
        let cancelled_ids_srv = Arc::clone(&cancelled_ids);

        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let mut writer = server_write;
            let mut line = String::new();

            while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                let msg: Value = serde_json::from_str(line.trim()).unwrap();
                line.clear();

                let method = msg["method"].as_str().unwrap_or("");
                let id = msg.get("id").and_then(Value::as_u64);

                match method {
                    "initialize" => {
                        // Emit a server notification first to verify demux ignores it.
                        let notif = json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/message",
                            "params": { "level": "info", "data": "booting" }
                        });
                        writer
                            .write_all(format!("{notif}\n").as_bytes())
                            .await
                            .unwrap();

                        let resp = json!({
                            "jsonrpc": "2.0",
                            "id": id.unwrap(),
                            "result": {
                                "protocolVersion": MCP_PROTOCOL_VERSION,
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "duplex-mock", "version": "1.0.0" },
                                "instructions": "Use page tools carefully."
                            }
                        });
                        writer
                            .write_all(format!("{resp}\n").as_bytes())
                            .await
                            .unwrap();
                        writer.flush().await.unwrap();
                    }
                    "notifications/initialized" => {}
                    "notifications/cancelled" => {
                        if let Some(req_id) = msg["params"]["requestId"].as_u64() {
                            cancelled_ids_srv.lock().unwrap().push(req_id);
                        }
                    }
                    "tools/list" => {
                        let cursor = msg["params"].get("cursor").and_then(Value::as_str);
                        let resp = if cursor.is_none() {
                            json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": {
                                    "tools": [{
                                        "name": "tool_a",
                                        "description": "First tool",
                                        "inputSchema": { "type": "object" },
                                        "outputSchema": { "type": "object", "properties": { "ok": { "type": "boolean" } } }
                                    }],
                                    "nextCursor": "page-2"
                                }
                            })
                        } else {
                            json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": {
                                    "tools": [{
                                        "name": "tool_b",
                                        "description": "Second tool",
                                        "inputSchema": { "type": "object" }
                                    }]
                                }
                            })
                        };
                        writer
                            .write_all(format!("{resp}\n").as_bytes())
                            .await
                            .unwrap();
                        writer.flush().await.unwrap();
                    }
                    "tools/call" => {
                        let name = msg["params"]["name"].as_str().unwrap_or("");
                        match name {
                            "tool_a" => {
                                let resp = json!({
                                    "jsonrpc": "2.0",
                                    "id": id.unwrap(),
                                    "result": {
                                        "content": [{ "type": "text", "text": "ok" }],
                                        "isError": false,
                                        "structuredContent": { "ok": true }
                                    }
                                });
                                writer
                                    .write_all(format!("{resp}\n").as_bytes())
                                    .await
                                    .unwrap();
                                writer.flush().await.unwrap();
                            }
                            "tool_err" => {
                                let resp = json!({
                                    "jsonrpc": "2.0",
                                    "id": id.unwrap(),
                                    "result": {
                                        "content": [{ "type": "text", "text": "app error" }],
                                        "isError": true
                                    }
                                });
                                writer
                                    .write_all(format!("{resp}\n").as_bytes())
                                    .await
                                    .unwrap();
                                writer.flush().await.unwrap();
                            }
                            "slow" => {
                                // Intentionally never reply; client cancels or times out.
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        });

        let (client, tools) = StdioClient::connect_streams(
            "duplex",
            BufReader::new(client_read),
            client_write,
            Duration::from_secs(2),
        )
        .await
        .unwrap();

        assert_eq!(client.instructions(), Some("Use page tools carefully."));
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].name, "tool_a");
        assert!(tools[0].output_schema.is_some());
        assert_eq!(tools[1].name, "tool_b");

        let res = client
            .call_tool("tool_a", json!({}), None, Duration::from_secs(2))
            .await
            .unwrap();
        assert!(!res.is_error);
        assert_eq!(res.structured_content, Some(json!({ "ok": true })));

        let err_res = client
            .call_tool("tool_err", json!({}), None, Duration::from_secs(2))
            .await
            .unwrap();
        assert!(err_res.is_error);
        assert_eq!(err_res.content[0]["text"], "app error");

        // Cancel in-flight request via CancelToken.
        let token = CancelToken::new();
        let cancel_trigger = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            cancel_trigger.cancel();
        });
        let cancelled = client
            .call_tool("slow", json!({}), Some(&token), Duration::from_secs(5))
            .await;
        assert!(matches!(cancelled, Err(UpstreamError::Cancelled { .. })));

        // Timeout in-flight request.
        let timed_out = client
            .call_tool("slow", json!({}), None, Duration::from_millis(60))
            .await;
        assert!(matches!(timed_out, Err(UpstreamError::Timeout { .. })));

        // Wait briefly for server task to process cancellation notifications.
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(cancelled_ids.lock().unwrap().len(), 2);

        client.shutdown().await;
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn stdio_duplex_eof_fails_pending_with_transport_error() {
        let (client_read, server_write) = tokio::io::duplex(4096);
        let (server_read, client_write) = tokio::io::duplex(4096);

        tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let mut writer = server_write;
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                let msg: Value = serde_json::from_str(line.trim()).unwrap();
                line.clear();
                let method = msg["method"].as_str().unwrap_or("");
                let id = msg.get("id").and_then(Value::as_u64);
                if method == "initialize" {
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": id.unwrap(),
                        "result": { "protocolVersion": MCP_PROTOCOL_VERSION, "capabilities": {} }
                    });
                    writer
                        .write_all(format!("{resp}\n").as_bytes())
                        .await
                        .unwrap();
                    writer.flush().await.unwrap();
                } else if method == "tools/list" {
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": id.unwrap(),
                        "result": { "tools": [] }
                    });
                    writer
                        .write_all(format!("{resp}\n").as_bytes())
                        .await
                        .unwrap();
                    writer.flush().await.unwrap();
                } else if method == "tools/call" {
                    // Simulate abrupt crash (drop writer -> EOF).
                    break;
                }
            }
        });

        let (client, _) = StdioClient::connect_streams(
            "crash",
            BufReader::new(client_read),
            client_write,
            Duration::from_secs(2),
        )
        .await
        .unwrap();

        let err = client
            .call_tool("boom", json!({}), None, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(matches!(err, UpstreamError::Transport { .. }));
        assert!(!client.is_alive());
    }

    // -------------------------------------------------------------------------
    // Real Stdio child process test helper (zero external runtime dependencies)
    // -------------------------------------------------------------------------

    /// Helper test invoked as a real child process via `std::env::current_exe()` by
    /// `real_stdio_discover_isolation_and_hot_reconnect`.
    #[test]
    #[ignore]
    fn mock_stdio_mcp_server_helper() {
        let mode = std::env::var("CODEMODE_TEST_STDIO_MODE").unwrap_or_else(|_| "normal".into());
        let marker_file = std::env::var("CODEMODE_TEST_CRASH_MARKER").ok();

        // Emit noisy stderr to verify stderr draining never deadlocks or leaks.
        eprintln!("[mock-stdio-server] started in mode={mode}");

        if mode == "hang_init" {
            std::thread::sleep(Duration::from_secs(10));
            std::process::exit(0);
        }

        let stdin = std::io::stdin();
        let mut stdout = std::io::stdout().lock();

        for line_res in stdin.lock().lines() {
            let Ok(line) = line_res else {
                break;
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            let method = msg["method"].as_str().unwrap_or("");
            let id = msg.get("id").and_then(Value::as_u64);

            match method {
                "initialize" => {
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": id.unwrap(),
                        "result": {
                            "protocolVersion": MCP_PROTOCOL_VERSION,
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "real-stdio-mock", "version": "0.1.0" },
                            "instructions": "Real subprocess MCP server ready."
                        }
                    });
                    writeln!(stdout, "{resp}").unwrap();
                    stdout.flush().unwrap();
                }
                "notifications/initialized" => {}
                "tools/list" => {
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": id.unwrap(),
                        "result": {
                            "tools": [
                                {
                                    "name": "echo",
                                    "description": "Echoes message and server PID",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": { "msg": { "type": "string" } },
                                        "required": ["msg"]
                                    }
                                },
                                {
                                    "name": "crash_once",
                                    "description": "Crashes the first time it is called, succeeds after reconnect",
                                    "inputSchema": { "type": "object" }
                                }
                            ]
                        }
                    });
                    writeln!(stdout, "{resp}").unwrap();
                    stdout.flush().unwrap();
                }
                "tools/call" => {
                    let name = msg["params"]["name"].as_str().unwrap_or("");
                    if name == "crash_once"
                        && let Some(ref marker) = marker_file
                        && !Path::new(marker).exists()
                    {
                        let _ = std::fs::write(marker, "crashed");
                        // Exit immediately without replying to simulate abrupt crash.
                        std::process::exit(1);
                    }

                    let reply_text = if name == "echo" {
                        let m = msg["params"]["arguments"]["msg"].as_str().unwrap_or("");
                        format!("echo:{m}:pid={}", std::process::id())
                    } else {
                        format!("recovered:pid={}", std::process::id())
                    };
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": id.unwrap(),
                        "result": {
                            "content": [{ "type": "text", "text": reply_text }],
                            "isError": false
                        }
                    });
                    writeln!(stdout, "{resp}").unwrap();
                    stdout.flush().unwrap();
                }
                _ => {}
            }
        }

        std::process::exit(0);
    }

    fn helper_stdio_server_config(
        mode: &str,
        timeout_ms: u64,
        crash_marker: Option<&Path>,
    ) -> UpstreamServerConfig {
        let exe = std::env::current_exe()
            .expect("current test binary path")
            .to_string_lossy()
            .into_owned();
        let mut env = BTreeMap::new();
        env.insert("CODEMODE_TEST_STDIO_MODE".to_string(), mode.to_string());
        if let Some(marker) = crash_marker {
            env.insert(
                "CODEMODE_TEST_CRASH_MARKER".to_string(),
                marker.to_string_lossy().into_owned(),
            );
        }
        UpstreamServerConfig {
            transport: UpstreamTransportConfig::Stdio {
                command: exe,
                args: vec![
                    "upstream_mcp::tests::mock_stdio_mcp_server_helper".to_string(),
                    "--exact".to_string(),
                    "--ignored".to_string(),
                    "--nocapture".to_string(),
                ],
                env,
                cwd: None,
            },
            enabled: true,
            timeout_ms,
            description: Some(format!("helper ({mode})")),
            allow_tools: None,
            deny_tools: None,
        }
    }

    #[tokio::test]
    async fn real_stdio_discover_isolation_and_hot_reconnect() {
        let tmp = TempDir::new().unwrap();
        let marker = tmp.path().join("crashed-once.marker");

        let mut servers = BTreeMap::new();
        servers.insert(
            "a_healthy".to_string(),
            helper_stdio_server_config("normal", 5_000, Some(&marker)),
        );
        servers.insert(
            "b_slow".to_string(),
            helper_stdio_server_config("hang_init", 250, None),
        );
        servers.insert(
            "c_missing".to_string(),
            UpstreamServerConfig {
                transport: UpstreamTransportConfig::Stdio {
                    command: "definitely-missing-binary-codemode-xyz".to_string(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                    cwd: None,
                },
                enabled: true,
                timeout_ms: 2_000,
                description: Some("broken".to_string()),
                allow_tools: None,
                deny_tools: None,
            },
        );
        servers.insert(
            "d_disabled".to_string(),
            UpstreamServerConfig {
                transport: UpstreamTransportConfig::Stdio {
                    command: "ignored".to_string(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                    cwd: None,
                },
                enabled: false,
                timeout_ms: 1_000,
                description: None,
                allow_tools: None,
                deny_tools: None,
            },
        );

        let manager = UpstreamManager::new(McpServersConfig { servers });
        let started = Instant::now();
        let discovered = manager.discover_all().await;
        // Slow server had 250ms timeout; total discovery must stay well below 10s hang.
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "discover_all took too long: {:?}",
            started.elapsed()
        );

        assert_eq!(discovered.len(), 4);
        assert_eq!(discovered[0].namespace, "a_healthy");
        assert_eq!(discovered[0].status, UpstreamDiscoveryStatus::Ready);
        assert_eq!(
            discovered[0].instructions.as_deref(),
            Some("Real subprocess MCP server ready.")
        );
        assert_eq!(discovered[0].tools.len(), 2);

        assert_eq!(discovered[1].namespace, "b_slow");
        assert!(matches!(
            discovered[1].status,
            UpstreamDiscoveryStatus::Offline { .. }
        ));

        assert_eq!(discovered[2].namespace, "c_missing");
        assert!(matches!(
            discovered[2].status,
            UpstreamDiscoveryStatus::Offline { .. }
        ));

        assert_eq!(discovered[3].namespace, "d_disabled");
        assert_eq!(discovered[3].status, UpstreamDiscoveryStatus::Disabled);

        // First call succeeds on initial PID.
        let first = manager
            .call_tool(
                "a_healthy",
                "echo",
                json!({ "msg": "hello" }),
                None,
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        let first_text = first.content[0]["text"].as_str().unwrap().to_string();
        assert!(first_text.starts_with("echo:hello:pid="));

        // Call `crash_once`: first child crashes abruptly, UpstreamManager automatically
        // hot-reconnects a fresh child process and retries the call!
        let recovered = manager
            .call_tool(
                "a_healthy",
                "crash_once",
                json!({}),
                None,
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        let recovered_text = recovered.content[0]["text"].as_str().unwrap();
        assert!(
            recovered_text.starts_with("recovered:pid="),
            "expected recovered response after hot reconnect, got: {recovered_text}"
        );
        assert!(marker.exists());

        // Subsequent call runs on the new child PID (different from initial PID).
        let second = manager
            .call_tool(
                "a_healthy",
                "echo",
                json!({ "msg": "after" }),
                None,
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        let second_text = second.content[0]["text"].as_str().unwrap();
        assert!(second_text.starts_with("echo:after:pid="));
        assert_ne!(
            first_text.split("pid=").nth(1),
            second_text.split("pid=").nth(1),
            "hot reconnect should have spawned a new child PID"
        );

        manager.shutdown().await;
    }

    // -------------------------------------------------------------------------
    // Real local TCP Streamable HTTP + SSE MCP test server
    // -------------------------------------------------------------------------

    struct MockHttpState {
        expected_auth: String,
        session_id: String,
        delete_count: AtomicUsize,
        initialized_notif_count: AtomicUsize,
        seen_session_ids: Mutex<Vec<Option<String>>>,
    }

    async fn spawn_mock_http_mcp_server(
        expected_auth: &str,
        session_id: &str,
    ) -> (String, Arc<MockHttpState>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(MockHttpState {
            expected_auth: expected_auth.to_string(),
            session_id: session_id.to_string(),
            delete_count: AtomicUsize::new(0),
            initialized_notif_count: AtomicUsize::new(0),
            seen_session_ids: Mutex::new(Vec::new()),
        });
        let server_state = Arc::clone(&state);

        let handle = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let st = Arc::clone(&server_state);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end;
                    loop {
                        let Ok(n) = socket.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }

                    let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut lines = header_str.split("\r\n");
                    let request_line = lines.next().unwrap_or("");
                    let method = request_line.split_whitespace().next().unwrap_or("");

                    let mut headers = HashMap::new();
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                        }
                    }

                    let content_len: usize = headers
                        .get("content-length")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        let Ok(n) = socket.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body =
                        &buf[header_end..header_end + content_len.min(buf.len() - header_end)];

                    // Enforce expanded Authorization header.
                    if headers.get("authorization").map(String::as_str) != Some(&st.expected_auth) {
                        let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 12\r\nConnection: close\r\n\r\nunauthorized";
                        let _ = socket.write_all(resp.as_bytes()).await;
                        return;
                    }

                    let incoming_sid = headers.get("mcp-session-id").cloned();

                    if method == "DELETE" {
                        if incoming_sid.as_deref() == Some(&st.session_id) {
                            st.delete_count.fetch_add(1, Ordering::SeqCst);
                            let resp =
                                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = socket.write_all(resp.as_bytes()).await;
                        } else {
                            let resp = "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = socket.write_all(resp.as_bytes()).await;
                        }
                        return;
                    }

                    let Ok(rpc) = serde_json::from_slice::<Value>(body) else {
                        let resp = "HTTP/1.1 400 Bad Request\r\nContent-Length: 8\r\nConnection: close\r\n\r\nbad json";
                        let _ = socket.write_all(resp.as_bytes()).await;
                        return;
                    };

                    let rpc_method = rpc["method"].as_str().unwrap_or("");
                    let id = rpc.get("id").and_then(Value::as_u64);
                    st.seen_session_ids.lock().unwrap().push(incoming_sid);

                    match rpc_method {
                        "initialize" => {
                            let payload = serde_json::to_string(&json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": {
                                    "protocolVersion": MCP_PROTOCOL_VERSION,
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "http-mock", "version": "1.0.0" },
                                    "instructions": "Streamable HTTP server instructions."
                                }
                            }))
                            .unwrap();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                st.session_id,
                                payload.len(),
                                payload
                            );
                            let _ = socket.write_all(resp.as_bytes()).await;
                        }
                        "notifications/initialized" => {
                            st.initialized_notif_count.fetch_add(1, Ordering::SeqCst);
                            let resp = "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = socket.write_all(resp.as_bytes()).await;
                        }
                        "notifications/cancelled" => {
                            let resp = "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = socket.write_all(resp.as_bytes()).await;
                        }
                        "tools/list" => {
                            let payload = serde_json::to_string(&json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": {
                                    "tools": [
                                        {
                                            "name": "json_tool",
                                            "description": "Returns JSON structuredContent",
                                            "inputSchema": { "type": "object" },
                                            "outputSchema": {
                                                "type": "object",
                                                "properties": { "count": { "type": "integer" } }
                                            }
                                        },
                                        {
                                            "name": "sse_tool",
                                            "description": "Streams SSE events",
                                            "inputSchema": { "type": "object" }
                                        },
                                        {
                                            "name": "app_error_tool",
                                            "description": "Returns isError: true",
                                            "inputSchema": { "type": "object" }
                                        }
                                    ]
                                }
                            }))
                            .unwrap();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                payload.len(),
                                payload
                            );
                            let _ = socket.write_all(resp.as_bytes()).await;
                        }
                        "tools/call" => {
                            let name = rpc["params"]["name"].as_str().unwrap_or("");
                            match name {
                                "json_tool" => {
                                    let payload = serde_json::to_string(&json!({
                                        "jsonrpc": "2.0",
                                        "id": id.unwrap(),
                                        "result": {
                                            "content": [{ "type": "text", "text": "{\"count\":7}" }],
                                            "isError": false,
                                            "structuredContent": { "count": 7 }
                                        }
                                    }))
                                    .unwrap();
                                    let resp = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                        payload.len(),
                                        payload
                                    );
                                    let _ = socket.write_all(resp.as_bytes()).await;
                                }
                                "sse_tool" => {
                                    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nConnection: close\r\n\r\n";
                                    let _ = socket.write_all(head.as_bytes()).await;
                                    let _ = socket.flush().await;

                                    // Chunk 1: SSE comment + progress notification split mid-line.
                                    let progress = json!({
                                        "jsonrpc": "2.0",
                                        "method": "notifications/progress",
                                        "params": { "progress": 50 }
                                    });
                                    let chunk1 = format!(": keepalive\r\ndata: {progress}\r\n\r\n");
                                    let _ = socket.write_all(chunk1.as_bytes()).await;
                                    let _ = socket.flush().await;

                                    tokio::time::sleep(Duration::from_millis(15)).await;

                                    // Chunk 2 & 3: multi-line `data:` event split across chunks.
                                    let final_json = serde_json::to_string_pretty(&json!({
                                        "jsonrpc": "2.0",
                                        "id": id.unwrap(),
                                        "result": {
                                            "content": [{ "type": "text", "text": "from-sse" }],
                                            "isError": false
                                        }
                                    }))
                                    .unwrap();
                                    let mut sse_event = String::new();
                                    sse_event.push_str("event: message\r\n");
                                    for l in final_json.lines() {
                                        sse_event.push_str("data: ");
                                        sse_event.push_str(l);
                                        sse_event.push_str("\r\n");
                                    }
                                    sse_event.push_str("\r\n");
                                    let split_at = sse_event.len() / 2;
                                    let _ =
                                        socket.write_all(&sse_event.as_bytes()[..split_at]).await;
                                    let _ = socket.flush().await;
                                    tokio::time::sleep(Duration::from_millis(10)).await;
                                    let _ =
                                        socket.write_all(&sse_event.as_bytes()[split_at..]).await;
                                    let _ = socket.flush().await;
                                }
                                "app_error_tool" => {
                                    let payload = serde_json::to_string(&json!({
                                        "jsonrpc": "2.0",
                                        "id": id.unwrap(),
                                        "result": {
                                            "content": [{ "type": "text", "text": "validation failed" }],
                                            "isError": true
                                        }
                                    }))
                                    .unwrap();
                                    let resp = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                        payload.len(),
                                        payload
                                    );
                                    let _ = socket.write_all(resp.as_bytes()).await;
                                }
                                "rpc_error_tool" => {
                                    let payload = serde_json::to_string(&json!({
                                        "jsonrpc": "2.0",
                                        "id": id.unwrap(),
                                        "error": { "code": -32601, "message": "tool not found" }
                                    }))
                                    .unwrap();
                                    let resp = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                        payload.len(),
                                        payload
                                    );
                                    let _ = socket.write_all(resp.as_bytes()).await;
                                }
                                "slow_tool" => {
                                    tokio::time::sleep(Duration::from_secs(5)).await;
                                }
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                });
            }
        });

        (format!("http://{addr}/mcp"), state, handle)
    }

    #[tokio::test]
    async fn streamable_http_json_sse_session_headers_errors_cancel_and_delete() {
        let (url, state, server_handle) =
            spawn_mock_http_mcp_server("Bearer secret-http-token", "sess-abc-42").await;

        let raw_cfg = format!(
            r#"{{
                "mcpServers": {{
                    "remote": {{
                        "url": "{url}",
                        "headers": {{
                            "Authorization": "Bearer ${{HTTP_TEST_TOKEN}}"
                        }},
                        "timeoutMs": 3000
                    }}
                }}
            }}"#
        );
        let cfg = McpServersConfig::from_json_str_with_env(&raw_cfg, |k| {
            (k == "HTTP_TEST_TOKEN").then(|| "secret-http-token".to_string())
        })
        .unwrap();

        let manager = UpstreamManager::new(cfg);
        let discovered = manager.discover_all().await;
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].status, UpstreamDiscoveryStatus::Ready);
        assert_eq!(
            discovered[0].instructions.as_deref(),
            Some("Streamable HTTP server instructions.")
        );
        assert_eq!(discovered[0].tools.len(), 3);
        assert!(discovered[0].tools[0].output_schema.is_some());
        assert_eq!(state.initialized_notif_count.load(Ordering::SeqCst), 1);

        // JSON response with structuredContent.
        let json_res = manager
            .call_tool(
                "remote",
                "json_tool",
                json!({}),
                None,
                Duration::from_secs(3),
            )
            .await
            .unwrap();
        assert!(!json_res.is_error);
        assert_eq!(json_res.structured_content, Some(json!({ "count": 7 })));

        // SSE chunked response with comment, progress notification, and multi-line data:.
        let sse_res = manager
            .call_tool(
                "remote",
                "sse_tool",
                json!({}),
                None,
                Duration::from_secs(3),
            )
            .await
            .unwrap();
        assert!(!sse_res.is_error);
        assert_eq!(sse_res.content[0]["text"], "from-sse");

        // Application-level isError: true passes through as Ok(UpstreamCallResult).
        let app_err = manager
            .call_tool(
                "remote",
                "app_error_tool",
                json!({}),
                None,
                Duration::from_secs(3),
            )
            .await
            .unwrap();
        assert!(app_err.is_error);
        assert_eq!(app_err.content[0]["text"], "validation failed");

        // JSON-RPC error converts to UpstreamError::Protocol.
        let rpc_err = manager
            .call_tool(
                "remote",
                "rpc_error_tool",
                json!({}),
                None,
                Duration::from_secs(3),
            )
            .await
            .unwrap_err();
        assert!(matches!(rpc_err, UpstreamError::Protocol { .. }));

        // Cancellation via CancelToken aborts in-flight HTTP request promptly.
        let cancel = CancelToken::new();
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            trigger.cancel();
        });
        let started = Instant::now();
        let cancelled = manager
            .call_tool(
                "remote",
                "slow_tool",
                json!({}),
                Some(&cancel),
                Duration::from_secs(5),
            )
            .await
            .unwrap_err();
        assert!(matches!(cancelled, UpstreamError::Cancelled { .. }));
        assert!(started.elapsed() < Duration::from_secs(1));

        // Verify Mcp-Session-Id was omitted on `initialize` and echoed on every subsequent call.
        {
            let sids = state.seen_session_ids.lock().unwrap();
            assert!(sids.len() >= 6);
            assert_eq!(sids[0], None);
            for sid in &sids[1..] {
                assert_eq!(sid.as_deref(), Some("sess-abc-42"));
            }
        }

        // Shutdown sends HTTP DELETE with Mcp-Session-Id.
        manager.shutdown().await;
        assert_eq!(state.delete_count.load(Ordering::SeqCst), 1);

        server_handle.abort();
    }

    #[tokio::test]
    async fn streamable_http_connection_refused_returns_transport_error() {
        // Bind then drop an ephemeral port so connections to it are reliably refused.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        // Windows loopback TCP SYN retries take ~2s before returning WSAECONNREFUSED,
        // so allow 5s to observe the OS connection-refused Transport error rather than Timeout.
        let cfg = McpServersConfig::from_json_str(&format!(
            r#"{{"mcpServers":{{"dead":{{"url":"http://{addr}/mcp","timeoutMs":5000}}}}}}"#
        ))
        .unwrap();

        let manager = UpstreamManager::new(cfg);
        let discovered = manager.discover_all().await;
        assert_eq!(discovered.len(), 1);
        assert!(matches!(
            discovered[0].status,
            UpstreamDiscoveryStatus::Offline { .. }
        ));

        let err = manager
            .call_tool("dead", "ping", json!({}), None, Duration::from_secs(6))
            .await
            .unwrap_err();
        assert!(
            matches!(err, UpstreamError::Transport { .. }),
            "expected UpstreamError::Transport on connection refused, got: {err:?}"
        );
    }

    #[tokio::test]
    async fn streamable_http_timeout_returns_timeout_error() {
        let (url, _state, server_handle) =
            spawn_mock_http_mcp_server("Bearer timeout-tok", "sess-timeout").await;

        let cfg = McpServersConfig::from_json_str(&format!(
            r#"{{
                "mcpServers": {{
                    "slow_http": {{
                        "url": "{url}",
                        "headers": {{ "Authorization": "Bearer timeout-tok" }},
                        "timeoutMs": 3000
                    }}
                }}
            }}"#
        ))
        .unwrap();

        let manager = UpstreamManager::new(cfg);
        let err = manager
            .call_tool(
                "slow_http",
                "slow_tool",
                json!({}),
                None,
                Duration::from_millis(120),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, UpstreamError::Timeout { .. }),
            "expected Timeout, got: {err:?}"
        );

        manager.shutdown().await;
        server_handle.abort();
    }

    #[tokio::test]
    async fn streamable_http_lazy_reconnect_after_offline_discovery() {
        // Reserve a port, drop it so initial discover_all sees Offline, then start the server.
        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = probe.local_addr().unwrap();
        drop(probe);

        let url = format!("http://{addr}/mcp");
        let cfg = McpServersConfig::from_json_str(&format!(
            r#"{{
                "mcpServers": {{
                    "delayed": {{
                        "url": "{url}",
                        "headers": {{ "Authorization": "Bearer late-token" }},
                        "timeoutMs": 300
                    }}
                }}
            }}"#
        ))
        .unwrap();

        let manager = UpstreamManager::new(cfg);
        let discovered = manager.discover_all().await;
        assert_eq!(discovered.len(), 1);
        assert!(matches!(
            discovered[0].status,
            UpstreamDiscoveryStatus::Offline { .. }
        ));

        // Now bring up a minimal HTTP MCP server on the exact same address.
        let listener = TcpListener::bind(addr).await.unwrap();
        let server_handle = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end;
                    loop {
                        let Ok(n) = socket.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let content_len: usize = header_str
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        let Ok(n) = socket.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body =
                        &buf[header_end..header_end + content_len.min(buf.len() - header_end)];
                    let Ok(rpc) = serde_json::from_slice::<Value>(body) else {
                        let _ = socket
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    };
                    let id = rpc.get("id").and_then(Value::as_u64);
                    let resp = match rpc["method"].as_str().unwrap_or("") {
                        "initialize" => {
                            let p = serde_json::to_string(&json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": { "protocolVersion": MCP_PROTOCOL_VERSION, "capabilities": {} }
                            }))
                            .unwrap();
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: late-sess\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                p.len(),
                                p
                            )
                        }
                        "notifications/initialized" => {
                            "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                        }
                        "tools/list" => {
                            let p = serde_json::to_string(&json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": { "tools": [{ "name": "ping", "inputSchema": { "type": "object" } }] }
                            }))
                            .unwrap();
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                p.len(),
                                p
                            )
                        }
                        "tools/call" => {
                            let p = serde_json::to_string(&json!({
                                "jsonrpc": "2.0",
                                "id": id.unwrap(),
                                "result": { "content": [{ "type": "text", "text": "pong-after-boot" }], "isError": false }
                            }))
                            .unwrap();
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                p.len(),
                                p
                            )
                        }
                        _ => "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                    };
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });

        let result = manager
            .call_tool("delayed", "ping", json!({}), None, Duration::from_secs(3))
            .await
            .unwrap();
        assert_eq!(result.content[0]["text"], "pong-after-boot");

        manager.shutdown().await;
        server_handle.abort();
    }
}
