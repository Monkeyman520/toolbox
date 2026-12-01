use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use rquickjs::function::Async;
use rquickjs::prelude::Func;
use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, Function, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::host_tools::{
    self, EditArgs, HostContext, HostToolError, ReadArgs, ReadOutput, WriteArgs,
};
use crate::options::{
    BudgetCeilings, ExecutionBudgets, OptionsError, parse_options_pragma, truncate_to_token_budget,
};
use crate::shell::{self, BashArgs};
use crate::transpile::{TranspileError, transpile_async_body};

#[derive(Debug, Error)]
pub enum SandboxError {
    #[error(transparent)]
    Options(#[from] OptionsError),

    #[error(transparent)]
    Transpile(#[from] TranspileError),

    #[error("execution timed out after {timeout_ms}ms")]
    Timeout { timeout_ms: u64 },

    #[error("QuickJS runtime error: {0}")]
    Runtime(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutputBlock {
    Text { text: String },
    Image { data: String, mime_type: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionResult {
    pub blocks: Vec<OutputBlock>,
    pub truncated: bool,
    pub timeout_ms: u64,
    pub max_output_tokens: usize,
}

#[derive(Debug, Clone)]
pub struct ExecuteRequest {
    pub code: String,
    pub explicit_timeout_ms: Option<u64>,
    pub explicit_max_output_tokens: Option<usize>,
    pub ceilings: BudgetCeilings,
}

#[derive(Debug, Default)]
struct Collector {
    explicit_blocks: Vec<OutputBlock>,
    console_lines: Vec<String>,
}

pub async fn execute(
    ctx: HostContext,
    req: ExecuteRequest,
) -> Result<ExecutionResult, SandboxError> {
    let pragma = parse_options_pragma(&req.code)?;
    let budgets = req.ceilings.resolve(
        &pragma,
        req.explicit_timeout_ms,
        req.explicit_max_output_tokens,
    );
    let js_code = transpile_async_body(&req.code)?;

    run_in_quickjs(ctx, js_code, budgets).await
}

async fn run_in_quickjs(
    host_ctx: HostContext,
    js_code: String,
    budgets: ExecutionBudgets,
) -> Result<ExecutionResult, SandboxError> {
    let runtime = AsyncRuntime::new().map_err(|e| SandboxError::Runtime(e.to_string()))?;
    runtime.set_memory_limit(budgets.memory_limit_bytes).await;
    runtime.set_max_stack_size(1024 * 1024).await;

    let deadline = Instant::now() + Duration::from_millis(budgets.timeout_ms);
    let timed_out = Arc::new(AtomicBool::new(false));
    let timed_out_interrupt = Arc::clone(&timed_out);
    runtime
        .set_interrupt_handler(Some(Box::new(move || {
            if Instant::now() >= deadline {
                timed_out_interrupt.store(true, Ordering::SeqCst);
                true
            } else {
                false
            }
        })))
        .await;

    let context = AsyncContext::full(&runtime)
        .await
        .map_err(|e| SandboxError::Runtime(e.to_string()))?;

    let collector = Arc::new(Mutex::new(Collector::default()));
    let host_ctx = Arc::new(host_ctx);

    let eval_future = context.async_with(async |js_ctx| {
        install_host_bridge(
            &js_ctx,
            Arc::clone(&host_ctx),
            Arc::clone(&collector),
            deadline,
        )
        .map_err(|e| SandboxError::Runtime(e.to_string()))?;

        let eval_res: Result<Value<'_>, _> = js_ctx.eval(js_code.as_bytes());
        let val = eval_res.catch(&js_ctx).map_err(format_caught_error)?;

        let resolved: Value<'_> = if let Some(promise) = val.as_promise().cloned() {
            promise
                .into_future::<Value<'_>>()
                .await
                .catch(&js_ctx)
                .map_err(format_caught_error)?
        } else {
            val
        };

        let return_text = serialize_js_return(&js_ctx, resolved)?;
        Ok::<Option<String>, SandboxError>(return_text)
    });

    let remaining = deadline.saturating_duration_since(Instant::now());
    let eval_outcome = match tokio::time::timeout(remaining, eval_future).await {
        Ok(res) => res,
        Err(_) => {
            timed_out.store(true, Ordering::SeqCst);
            return Err(SandboxError::Timeout {
                timeout_ms: budgets.timeout_ms,
            });
        }
    };

    if timed_out.load(Ordering::SeqCst) {
        return Err(SandboxError::Timeout {
            timeout_ms: budgets.timeout_ms,
        });
    }

    let return_text = eval_outcome.map_err(|e| SandboxError::Runtime(e.to_string()))??;

    let mut raw_blocks = {
        let guard = collector.lock().expect("collector lock poisoned");
        let mut blocks = guard.explicit_blocks.clone();
        if let Some(ret) = return_text {
            blocks.push(OutputBlock::Text { text: ret });
        } else if blocks.is_empty() && !guard.console_lines.is_empty() {
            blocks.push(OutputBlock::Text {
                text: guard.console_lines.join("\n"),
            });
        }
        blocks
    };

    if raw_blocks.is_empty() {
        raw_blocks.push(OutputBlock::Text {
            text: "(no output)".to_string(),
        });
    }

    let (blocks, truncated) = apply_output_budget(raw_blocks, budgets.max_output_tokens);

    Ok(ExecutionResult {
        blocks,
        truncated,
        timeout_ms: budgets.timeout_ms,
        max_output_tokens: budgets.max_output_tokens,
    })
}

fn install_host_bridge<'js>(
    js_ctx: &rquickjs::Ctx<'js>,
    host_ctx: Arc<HostContext>,
    collector: Arc<Mutex<Collector>>,
    deadline: Instant,
) -> rquickjs::Result<()> {
    let globals = js_ctx.globals();

    // Host async bridge functions returning JSON envelopes `{ ok: true, value } | { ok: false, error }`.
    let read_ctx = Arc::clone(&host_ctx);
    let host_read = Function::new(
        js_ctx.clone(),
        Async(move |args_json: String| {
            let read_ctx = Arc::clone(&read_ctx);
            async move {
                let envelope = match serde_json::from_str::<ReadArgs>(&args_json) {
                    Ok(args) => {
                        match tokio::task::spawn_blocking(move || {
                            host_tools::read_file(&read_ctx, args)
                        })
                        .await
                        {
                            Ok(Ok(val)) => ok_envelope(val),
                            Ok(Err(err)) => err_envelope(err.to_string()),
                            Err(join_err) => {
                                err_envelope(format!("read worker failed: {join_err}"))
                            }
                        }
                    }
                    Err(err) => err_envelope(format!("invalid tools.read args: {err}")),
                };
                Ok::<String, rquickjs::Error>(envelope)
            }
        }),
    )?;

    let write_ctx = Arc::clone(&host_ctx);
    let host_write = Function::new(
        js_ctx.clone(),
        Async(move |args_json: String| {
            let write_ctx = Arc::clone(&write_ctx);
            async move {
                let envelope = match serde_json::from_str::<WriteArgs>(&args_json) {
                    Ok(args) => {
                        match tokio::task::spawn_blocking(move || {
                            host_tools::write_file(&write_ctx, args)
                        })
                        .await
                        {
                            Ok(Ok(val)) => ok_envelope(val),
                            Ok(Err(err)) => err_envelope(err.to_string()),
                            Err(join_err) => {
                                err_envelope(format!("write worker failed: {join_err}"))
                            }
                        }
                    }
                    Err(err) => err_envelope(format!("invalid tools.write args: {err}")),
                };
                Ok::<String, rquickjs::Error>(envelope)
            }
        }),
    )?;

    let edit_ctx = Arc::clone(&host_ctx);
    let host_edit = Function::new(
        js_ctx.clone(),
        Async(move |args_json: String| {
            let edit_ctx = Arc::clone(&edit_ctx);
            async move {
                let envelope = match serde_json::from_str::<EditArgs>(&args_json) {
                    Ok(args) => {
                        match tokio::task::spawn_blocking(move || {
                            host_tools::edit_file(&edit_ctx, args)
                        })
                        .await
                        {
                            Ok(Ok(val)) => ok_envelope(val),
                            Ok(Err(err)) => err_envelope(err.to_string()),
                            Err(join_err) => {
                                err_envelope(format!("edit worker failed: {join_err}"))
                            }
                        }
                    }
                    Err(err) => err_envelope(format!("invalid tools.edit args: {err}")),
                };
                Ok::<String, rquickjs::Error>(envelope)
            }
        }),
    )?;

    let bash_ctx = Arc::clone(&host_ctx);
    let host_bash = Function::new(
        js_ctx.clone(),
        Async(move |args_json: String| {
            let bash_ctx = Arc::clone(&bash_ctx);
            async move {
                let envelope = match serde_json::from_str::<BashArgs>(&args_json) {
                    Ok(mut args) => {
                        let remaining_ms = deadline
                            .saturating_duration_since(Instant::now())
                            .as_millis() as u64;
                        if remaining_ms == 0 {
                            err_envelope(
                                HostToolError::CommandTimeout { timeout_ms: 0 }.to_string(),
                            )
                        } else {
                            let requested =
                                args.timeout_ms.unwrap_or(bash_ctx.default_bash_timeout_ms);
                            args.timeout_ms = Some(requested.min(remaining_ms).max(1));
                            match shell::run_bash(&bash_ctx, args).await {
                                Ok(val) => ok_envelope(val),
                                Err(err) => err_envelope(err.to_string()),
                            }
                        }
                    }
                    Err(err) => err_envelope(format!("invalid tools.bash args: {err}")),
                };
                Ok::<String, rquickjs::Error>(envelope)
            }
        }),
    )?;

    let text_collector = Arc::clone(&collector);
    let host_emit_text = Func::from(move |text: String| {
        let mut guard = text_collector.lock().expect("collector lock poisoned");
        guard.explicit_blocks.push(OutputBlock::Text { text });
    });

    let image_collector = Arc::clone(&collector);
    let image_ctx = Arc::clone(&host_ctx);
    let host_emit_image = Func::from(move |payload_json: String| -> String {
        match handle_emit_image(&image_ctx, &payload_json) {
            Ok((data, mime_type)) => {
                let mut guard = image_collector.lock().expect("collector lock poisoned");
                guard
                    .explicit_blocks
                    .push(OutputBlock::Image { data, mime_type });
                ok_envelope(true)
            }
            Err(err) => err_envelope(err),
        }
    });

    let console_collector = Arc::clone(&collector);
    let host_console = Func::from(move |line: String| {
        let mut guard = console_collector.lock().expect("collector lock poisoned");
        guard.console_lines.push(line);
    });

    globals.set("__cm_read", host_read)?;
    globals.set("__cm_write", host_write)?;
    globals.set("__cm_edit", host_edit)?;
    globals.set("__cm_bash", host_bash)?;
    globals.set("__cm_text", host_emit_text)?;
    globals.set("__cm_image", host_emit_image)?;
    globals.set("__cm_console", host_console)?;

    let bootstrap = r#"
(() => {
  const _read = globalThis.__cm_read;
  const _write = globalThis.__cm_write;
  const _edit = globalThis.__cm_edit;
  const _bash = globalThis.__cm_bash;
  const _text = globalThis.__cm_text;
  const _image = globalThis.__cm_image;
  const _console = globalThis.__cm_console;

  delete globalThis.__cm_read;
  delete globalThis.__cm_write;
  delete globalThis.__cm_edit;
  delete globalThis.__cm_bash;
  delete globalThis.__cm_text;
  delete globalThis.__cm_image;
  delete globalThis.__cm_console;

  function unwrap(raw) {
    const parsed = JSON.parse(raw);
    if (!parsed.ok) {
      throw new Error(parsed.error || "host tool error");
    }
    return parsed.value;
  }

  function formatValue(v) {
    if (typeof v === "string") return v;
    if (v === undefined) return "undefined";
    try {
      return JSON.stringify(v, null, 2);
    } catch {
      return String(v);
    }
  }

  globalThis.tools = Object.freeze({
    async read(args) {
      return unwrap(await _read(JSON.stringify(args ?? {})));
    },
    async write(args) {
      return unwrap(await _write(JSON.stringify(args ?? {})));
    },
    async edit(args) {
      return unwrap(await _edit(JSON.stringify(args ?? {})));
    },
    async bash(args) {
      return unwrap(await _bash(JSON.stringify(args ?? {})));
    },
  });

  globalThis.text = (value) => {
    _text(formatValue(value));
  };

  globalThis.image = (dataOrPath, mimeType) => {
    const raw = _image(JSON.stringify({ input: dataOrPath, mimeType: mimeType ?? null }));
    unwrap(raw);
  };

  const emitConsole = (prefix, args) => {
    const line = args.map(formatValue).join(" ");
    _console(prefix ? `${prefix}: ${line}` : line);
  };

  globalThis.console = Object.freeze({
    log: (...args) => emitConsole("", args),
    info: (...args) => emitConsole("", args),
    warn: (...args) => emitConsole("WARN", args),
    error: (...args) => emitConsole("ERROR", args),
  });
})();
"#;

    let _: () = js_ctx.eval(bootstrap.as_bytes())?;
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImageEmitPayload {
    input: serde_json::Value,
    mime_type: Option<String>,
}

fn handle_emit_image(
    host_ctx: &HostContext,
    payload_json: &str,
) -> Result<(String, String), String> {
    let payload: ImageEmitPayload =
        serde_json::from_str(payload_json).map_err(|e| format!("invalid image() args: {e}"))?;

    match payload.input {
        serde_json::Value::Object(map) => {
            let data = map
                .get("data_base64")
                .or_else(|| map.get("data"))
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "image() object requires `data_base64` string".to_string())?;
            let mime = payload
                .mime_type
                .or_else(|| {
                    map.get("mime_type")
                        .or_else(|| map.get("mimeType"))
                        .and_then(serde_json::Value::as_str)
                        .map(ToOwned::to_owned)
                })
                .ok_or_else(|| "image() object requires `mime_type`".to_string())?;
            Ok((data.to_string(), mime))
        }
        serde_json::Value::String(s) => {
            if let Some(mime) = payload.mime_type {
                BASE64_STANDARD
                    .decode(&s)
                    .map_err(|e| format!("invalid base64 image payload: {e}"))?;
                return Ok((s, mime));
            }

            let read = host_tools::read_file(
                host_ctx,
                ReadArgs {
                    path: s.clone(),
                    offset: None,
                    limit: None,
                },
            )
            .map_err(|e| e.to_string())?;

            match read {
                ReadOutput::Image {
                    data_base64,
                    mime_type,
                    ..
                } => Ok((data_base64, mime_type)),
                ReadOutput::Text { .. } => Err(format!(
                    "file `{s}` is not a recognized image (png/jpeg/gif/webp)"
                )),
            }
        }
        _ => Err(
            "image() expects a file path, ReadResult image object, or (base64, mimeType)"
                .to_string(),
        ),
    }
}

fn serialize_js_return<'js>(
    js_ctx: &rquickjs::Ctx<'js>,
    val: Value<'js>,
) -> Result<Option<String>, SandboxError> {
    if val.is_undefined() {
        return Ok(None);
    }
    if let Some(s) = val.as_string() {
        let text = s
            .to_string()
            .map_err(|e| SandboxError::Runtime(e.to_string()))?;
        return Ok(Some(text));
    }
    match js_ctx.json_stringify_replacer_space(val, Value::new_undefined(js_ctx.clone()), 2) {
        Ok(Some(json_str)) => {
            let text = json_str
                .to_string()
                .map_err(|e| SandboxError::Runtime(e.to_string()))?;
            Ok(Some(text))
        }
        Ok(None) => Ok(None),
        Err(err) => Err(SandboxError::Runtime(err.to_string())),
    }
}

fn format_caught_error(err: rquickjs::CaughtError<'_>) -> SandboxError {
    match err {
        rquickjs::CaughtError::Exception(ex) => {
            let msg = ex
                .message()
                .unwrap_or_else(|| "uncaught JS exception".to_string());
            if let Some(stack) = ex.stack()
                && !stack.trim().is_empty()
            {
                return SandboxError::Runtime(format!("{msg}\n{stack}"));
            }
            SandboxError::Runtime(msg)
        }
        rquickjs::CaughtError::Value(v) => SandboxError::Runtime(format!("uncaught value: {v:?}")),
        rquickjs::CaughtError::Error(e) => SandboxError::Runtime(e.to_string()),
    }
}

fn apply_output_budget(
    blocks: Vec<OutputBlock>,
    max_output_tokens: usize,
) -> (Vec<OutputBlock>, bool) {
    let mut remaining_tokens = max_output_tokens;
    let mut out = Vec::with_capacity(blocks.len());
    let mut any_truncated = false;

    for block in blocks {
        match block {
            OutputBlock::Image { data, mime_type } => {
                out.push(OutputBlock::Image { data, mime_type });
            }
            OutputBlock::Text { text } => {
                if remaining_tokens == 0 {
                    any_truncated = true;
                    continue;
                }
                let (bounded, was_truncated) = truncate_to_token_budget(&text, remaining_tokens);
                if was_truncated {
                    any_truncated = true;
                    remaining_tokens = 0;
                } else {
                    let used = bounded.chars().count().div_ceil(4);
                    remaining_tokens = remaining_tokens.saturating_sub(used);
                }
                out.push(OutputBlock::Text { text: bounded });
            }
        }
    }

    (out, any_truncated)
}

fn ok_envelope<T: Serialize>(value: T) -> String {
    serde_json::json!({ "ok": true, "value": value }).to_string()
}

fn err_envelope(error: String) -> String {
    serde_json::json!({ "ok": false, "error": error }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[tokio::test]
    async fn executes_typescript_with_parallel_tools_and_no_context_tax() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("a.txt"), "alpha SECRET_TOKEN_A").unwrap();
        fs::write(dir.path().join("b.txt"), "beta SECRET_TOKEN_B").unwrap();

        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res = execute(
            ctx,
            ExecuteRequest {
                code: r#"
interface Summary {
  count: number;
  hasAlpha: boolean;
}
const [a, b] = await Promise.all([
  tools.read({ path: "a.txt" }),
  tools.read({ path: "b.txt" }),
]);
const summary: Summary = {
  count: 2,
  hasAlpha: a.kind === "text" && a.content.includes("alpha") && b.kind === "text",
};
return summary;
"#
                .to_string(),
                explicit_timeout_ms: None,
                explicit_max_output_tokens: None,
                ceilings: BudgetCeilings::default(),
            },
        )
        .await
        .unwrap();

        assert!(!res.truncated);
        assert_eq!(res.blocks.len(), 1);
        let OutputBlock::Text { text } = &res.blocks[0] else {
            panic!("expected text block");
        };
        assert!(text.contains("\"hasAlpha\": true"));
        assert!(!text.contains("SECRET_TOKEN_A"));
        assert!(!text.contains("SECRET_TOKEN_B"));
    }

    #[tokio::test]
    async fn blocks_node_and_os_globals() {
        let dir = TempDir::new().unwrap();
        for probe in [
            "return require('fs');",
            "return process.exit(1);",
            "return fetch('http://127.0.0.1');",
        ] {
            let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
            let err = execute(
                ctx,
                ExecuteRequest {
                    code: probe.to_string(),
                    explicit_timeout_ms: None,
                    explicit_max_output_tokens: None,
                    ceilings: BudgetCeilings::default(),
                },
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, SandboxError::Runtime(_)),
                "expected runtime error for `{probe}`, got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn interrupts_infinite_loop_on_options_timeout() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let started = Instant::now();
        let err = execute(
            ctx,
            ExecuteRequest {
                code: "// @options: {\"timeout_ms\": 150}\nwhile (true) {}\n".to_string(),
                explicit_timeout_ms: None,
                explicit_max_output_tokens: None,
                ceilings: BudgetCeilings::default(),
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, SandboxError::Timeout { timeout_ms: 150 }));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn truncates_output_per_options_budget_and_emits_image_block() {
        let dir = TempDir::new().unwrap();
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR";
        fs::write(dir.path().join("dot.png"), png).unwrap();

        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res = execute(
            ctx,
            ExecuteRequest {
                code: r#"// @options: {"max_output_tokens": 50}
const img = await tools.read({ path: "dot.png" });
image(img);
text("X".repeat(2000));
"#
                .to_string(),
                explicit_timeout_ms: None,
                explicit_max_output_tokens: None,
                ceilings: BudgetCeilings::default(),
            },
        )
        .await
        .unwrap();

        assert!(res.truncated);
        assert!(matches!(
            &res.blocks[0],
            OutputBlock::Image { mime_type, .. } if mime_type == "image/png"
        ));
        assert!(matches!(
            &res.blocks[1],
            OutputBlock::Text { text } if text.contains("output truncated to max_output_tokens=50")
        ));
    }
}
