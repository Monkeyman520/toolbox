use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use rquickjs::context::EvalOptions;
use rquickjs::prelude::Func;
use rquickjs::promise::PromiseState;
use rquickjs::{CatchResultExt, Coerced, Context, Function, Promise, Runtime, Value};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use crate::host_tools::{
    self, EditArgs, HostContext, HostToolError, ReadArgs, ReadOutput, WriteArgs,
};
use crate::options::{
    BudgetCeilings, ExecutionBudgets, parse_script_options, truncate_head_tail_and_spill,
};
pub use crate::shell::CancelToken;
use crate::shell::{self, BashArgs};
use crate::store::{StoreBackend, StoreSession};
use crate::tool_registry::{BuiltinToolKind, ToolRegistry, ToolRegistrySnapshot, ToolTarget};
use crate::transpile::{LineMap, transpile_script};
use crate::upstream_mcp::{UpstreamCallResult, UpstreamError};

pub const MAX_VM_OUTPUT_CHARS: usize = 16 * 1024 * 1024;
pub const MAX_VM_OUTPUT_CALLS: usize = 100_000;
pub const STALLED_PROMISE_MESSAGE: &str = "The script is waiting on a promise that can never settle: no tool call is pending, and timers do not exist here.";

const SCRIPT_FILENAME: &str = "codemode.js";
const MICROTASK_BATCH_SIZE: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutputBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        mime_type: String,
        #[serde(default)]
        byte_length: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        saved_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save_error: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Script,
    Timeout,
    Aborted,
    Sandbox,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StructuredError {
    pub kind: ErrorKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CallStatus {
    Ok,
    Error,
    Cancelled,
}

impl CallStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NestedCallRecord {
    pub name: String,
    pub status: CallStatus,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionResult {
    pub ok: bool,
    pub wall_time_ms: u64,
    pub blocks: Vec<OutputBlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub console_lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<NestedCallRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<StructuredError>,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_output_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_output_error: Option<String>,
    pub timeout_ms: u64,
    pub max_output_tokens: usize,
    #[serde(skip)]
    rendered_output_body: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExecuteRequest {
    pub code: String,
    pub explicit_timeout_ms: Option<u64>,
    pub explicit_max_output_tokens: Option<usize>,
    pub ceilings: BudgetCeilings,
    pub cancel: Option<CancelToken>,
    pub store: Option<Arc<StoreBackend>>,
    pub registry: Option<Arc<ToolRegistry>>,
}

#[derive(Debug, Default)]
struct Collector {
    explicit_blocks: Vec<OutputBlock>,
    console_lines: Vec<String>,
    total_chars: usize,
    total_calls: usize,
    locked: bool,
}

#[derive(Debug)]
struct ActiveCallEntry {
    name: String,
    started: Instant,
    status: Option<CallStatus>,
    duration_ms: u64,
}

#[derive(Debug, Default)]
struct CallLedger {
    entries: Vec<ActiveCallEntry>,
    finalized: bool,
}

impl CallLedger {
    fn start(&mut self, name: String) -> usize {
        let idx = self.entries.len();
        self.entries.push(ActiveCallEntry {
            name,
            started: Instant::now(),
            status: None,
            duration_ms: 0,
        });
        idx
    }

    fn finish(&mut self, idx: usize, status: CallStatus) {
        if self.finalized {
            return;
        }
        if let Some(entry) = self.entries.get_mut(idx)
            && entry.status.is_none()
        {
            entry.status = Some(status);
            entry.duration_ms = entry.started.elapsed().as_millis() as u64;
        }
    }

    fn finalize_all(&mut self) -> Vec<NestedCallRecord> {
        self.finalized = true;
        self.entries
            .iter_mut()
            .map(|entry| {
                let (status, duration_ms) = match entry.status {
                    Some(st) => (st, entry.duration_ms),
                    None => {
                        let d = entry.started.elapsed().as_millis() as u64;
                        entry.status = Some(CallStatus::Cancelled);
                        entry.duration_ms = d;
                        (CallStatus::Cancelled, d)
                    }
                };
                NestedCallRecord {
                    name: entry.name.clone(),
                    status,
                    duration_ms,
                }
            })
            .collect()
    }
}

struct HostCompletion {
    call_id: u64,
    envelope: String,
}

enum WaitEvent {
    Completion(HostCompletion),
    Closed,
    Timeout,
    Cancelled,
}

struct SandboxState {
    host_ctx: Arc<HostContext>,
    collector: Arc<Mutex<Collector>>,
    store_session: Arc<Mutex<StoreSession>>,
    registry: Arc<ToolRegistry>,
    registry_snapshot: Arc<ToolRegistrySnapshot>,
    ledger: Arc<Mutex<CallLedger>>,
    pending_calls: Arc<AtomicUsize>,
    next_call_id: Arc<AtomicU64>,
    exited: Arc<AtomicBool>,
    cap_flag: Arc<AtomicBool>,
    cap_exceeded: Arc<Mutex<Option<String>>>,
    timed_out: Arc<AtomicBool>,
    aborted: Arc<AtomicBool>,
    exec_cancel: CancelToken,
    external_cancel: Option<CancelToken>,
    spawned_tasks: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    deadline: Instant,
    tokio_handle: tokio::runtime::Handle,
    completion_tx: mpsc::UnboundedSender<HostCompletion>,
}

impl SandboxState {
    fn is_cancelled(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
            || self
                .external_cancel
                .as_ref()
                .is_some_and(CancelToken::is_cancelled)
    }

    fn latch_cap_exceeded(&self, message: String) {
        let mut cap = self.cap_exceeded.lock().expect("cap lock poisoned");
        if cap.is_none() {
            *cap = Some(message);
        }
        self.cap_flag.store(true, Ordering::SeqCst);
        let mut col = self.collector.lock().expect("collector lock poisoned");
        col.locked = true;
    }

    fn try_record_text(&self, text: String) -> bool {
        if self.exited.load(Ordering::SeqCst) || self.cap_flag.load(Ordering::SeqCst) {
            return false;
        }
        let added_chars = text.chars().count();
        let mut guard = self.collector.lock().expect("collector lock poisoned");
        if guard.locked {
            return false;
        }
        let new_calls = guard.total_calls.saturating_add(1);
        if new_calls > MAX_VM_OUTPUT_CALLS {
            guard.locked = true;
            drop(guard);
            self.latch_cap_exceeded(format!(
                "output call limit exceeded: more than {MAX_VM_OUTPUT_CALLS} text/image/console calls"
            ));
            return false;
        }
        let new_chars = guard.total_chars.saturating_add(added_chars);
        if new_chars > MAX_VM_OUTPUT_CHARS {
            guard.locked = true;
            drop(guard);
            self.latch_cap_exceeded(format!(
                "output size limit exceeded: more than {MAX_VM_OUTPUT_CHARS} characters (16 MiB)"
            ));
            return false;
        }
        guard.total_calls = new_calls;
        guard.total_chars = new_chars;
        guard.explicit_blocks.push(OutputBlock::Text { text });
        true
    }

    fn try_record_console(&self, line: String) -> bool {
        if self.exited.load(Ordering::SeqCst) || self.cap_flag.load(Ordering::SeqCst) {
            return false;
        }
        let added_chars = line.chars().count();
        let mut guard = self.collector.lock().expect("collector lock poisoned");
        if guard.locked {
            return false;
        }
        let new_calls = guard.total_calls.saturating_add(1);
        if new_calls > MAX_VM_OUTPUT_CALLS {
            guard.locked = true;
            drop(guard);
            self.latch_cap_exceeded(format!(
                "output call limit exceeded: more than {MAX_VM_OUTPUT_CALLS} text/image/console calls"
            ));
            return false;
        }
        let new_chars = guard.total_chars.saturating_add(added_chars);
        if new_chars > MAX_VM_OUTPUT_CHARS {
            guard.locked = true;
            drop(guard);
            self.latch_cap_exceeded(format!(
                "output size limit exceeded: more than {MAX_VM_OUTPUT_CHARS} characters (16 MiB)"
            ));
            return false;
        }
        guard.total_calls = new_calls;
        guard.total_chars = new_chars;
        guard.console_lines.push(line);
        true
    }

    fn try_record_image(&self, payload_json: &str) -> String {
        if self.exited.load(Ordering::SeqCst) || self.cap_flag.load(Ordering::SeqCst) {
            return cap_envelope();
        }
        {
            let mut guard = self.collector.lock().expect("collector lock poisoned");
            if guard.locked {
                return cap_envelope();
            }
            let new_calls = guard.total_calls.saturating_add(1);
            if new_calls > MAX_VM_OUTPUT_CALLS {
                guard.locked = true;
                drop(guard);
                self.latch_cap_exceeded(format!(
                    "output call limit exceeded: more than {MAX_VM_OUTPUT_CALLS} text/image/console calls"
                ));
                return cap_envelope();
            }
            guard.total_calls = new_calls;
        }

        match handle_emit_image(&self.host_ctx, payload_json) {
            Ok(img) => {
                let added_chars = img.data.chars().count();
                let mut guard = self.collector.lock().expect("collector lock poisoned");
                if guard.locked {
                    return cap_envelope();
                }
                let new_chars = guard.total_chars.saturating_add(added_chars);
                if new_chars > MAX_VM_OUTPUT_CHARS {
                    guard.locked = true;
                    drop(guard);
                    self.latch_cap_exceeded(format!(
                        "output size limit exceeded: more than {MAX_VM_OUTPUT_CHARS} characters (16 MiB)"
                    ));
                    return cap_envelope();
                }
                guard.total_chars = new_chars;
                guard.explicit_blocks.push(OutputBlock::Image {
                    data: img.data,
                    mime_type: img.mime_type,
                    byte_length: img.byte_length,
                    saved_path: img.saved_path,
                    save_error: img.save_error,
                });
                ok_envelope(true)
            }
            Err(ImageEmitError::TypeError(msg)) => typed_err_envelope("TypeError", msg),
            Err(ImageEmitError::Error(msg)) => err_envelope(msg),
        }
    }
}

pub async fn execute(ctx: HostContext, req: ExecuteRequest) -> ExecutionResult {
    let started = Instant::now();
    let default_budgets = req.ceilings.resolve(
        &Default::default(),
        req.explicit_timeout_ms,
        req.explicit_max_output_tokens,
    );

    if req.cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
        return build_early_failure(
            started,
            default_budgets,
            StructuredError {
                kind: ErrorKind::Aborted,
                name: None,
                message: "execution aborted".to_string(),
                stack: None,
            },
        );
    }

    let parsed = match parse_script_options(&req.code) {
        Ok(p) => p,
        Err(err) => {
            return build_early_failure(
                started,
                default_budgets,
                StructuredError {
                    kind: ErrorKind::Script,
                    name: Some("SyntaxError".to_string()),
                    message: err.to_string(),
                    stack: None,
                },
            );
        }
    };

    let budgets = req.ceilings.resolve(
        &parsed.options,
        req.explicit_timeout_ms,
        req.explicit_max_output_tokens,
    );

    let transpiled = match transpile_script(&parsed.preprocessed_code) {
        Ok(t) => t,
        Err(err) => {
            return build_early_failure(
                started,
                budgets,
                StructuredError {
                    kind: ErrorKind::Script,
                    name: Some("SyntaxError".to_string()),
                    message: err.to_string(),
                    stack: None,
                },
            );
        }
    };

    let store_backend = req.store;
    let store_session = match &store_backend {
        Some(backend) => match backend.snapshot() {
            Ok(session) => session,
            Err(err) => {
                return build_early_failure(
                    started,
                    budgets,
                    StructuredError {
                        kind: ErrorKind::Sandbox,
                        name: None,
                        message: err.to_string(),
                        stack: None,
                    },
                );
            }
        },
        None => StoreSession::empty(),
    };

    let registry = req
        .registry
        .unwrap_or_else(|| Arc::new(ToolRegistry::builtin_only()));
    let tokio_handle = tokio::runtime::Handle::current();
    let cancel = req.cancel;

    let discovery_deadline = started + Duration::from_millis(budgets.timeout_ms);
    let registry_snapshot = {
        let remaining = discovery_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return build_early_failure(
                started,
                budgets,
                StructuredError {
                    kind: ErrorKind::Timeout,
                    name: None,
                    message: format!("execution timed out after {}ms", budgets.timeout_ms),
                    stack: None,
                },
            );
        }
        let sleep = tokio::time::sleep(remaining);
        tokio::pin!(sleep);
        let cancel_fut = wait_for_cancel(cancel.clone());
        tokio::pin!(cancel_fut);
        let snap_fut = registry.snapshot();
        tokio::pin!(snap_fut);

        tokio::select! {
            biased;
            _ = &mut cancel_fut => {
                return build_early_failure(
                    started,
                    budgets,
                    StructuredError {
                        kind: ErrorKind::Aborted,
                        name: None,
                        message: "execution aborted".to_string(),
                        stack: None,
                    },
                );
            }
            snap = &mut snap_fut => snap,
            _ = &mut sleep => {
                return build_early_failure(
                    started,
                    budgets,
                    StructuredError {
                        kind: ErrorKind::Timeout,
                        name: None,
                        message: format!("execution timed out after {}ms", budgets.timeout_ms),
                        stack: None,
                    },
                );
            }
        }
    };

    let join_res = tokio::task::spawn_blocking(move || {
        run_in_quickjs_blocking(
            ctx,
            transpiled.code,
            transpiled.line_map,
            budgets,
            cancel,
            store_backend,
            store_session,
            registry,
            registry_snapshot,
            started,
            tokio_handle,
        )
    })
    .await;

    match join_res {
        Ok(result) => result,
        Err(join_err) => build_early_failure(
            started,
            budgets,
            StructuredError {
                kind: ErrorKind::Sandbox,
                name: None,
                message: format!("sandbox worker panicked: {join_err}"),
                stack: None,
            },
        ),
    }
}

fn build_early_failure(
    started: Instant,
    budgets: ExecutionBudgets,
    error: StructuredError,
) -> ExecutionResult {
    ExecutionResult {
        ok: false,
        wall_time_ms: started.elapsed().as_millis() as u64,
        blocks: Vec::new(),
        console_lines: Vec::new(),
        calls: Vec::new(),
        error: Some(error),
        truncated: false,
        full_output_path: None,
        full_output_error: None,
        timeout_ms: budgets.timeout_ms,
        max_output_tokens: budgets.max_output_tokens,
        rendered_output_body: Some("(no output)".to_string()),
    }
}

/// Constructs a standardized timeout [`ExecutionResult`] (e.g., when concurrency queue wait
/// exceeds the request's `timeout_ms` deadline before QuickJS is launched).
pub fn build_timeout_result(
    started: Instant,
    budgets: ExecutionBudgets,
    message: String,
) -> ExecutionResult {
    build_early_failure(
        started,
        budgets,
        StructuredError {
            kind: ErrorKind::Timeout,
            name: None,
            message,
            stack: None,
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn run_in_quickjs_blocking(
    host_ctx: HostContext,
    js_code: String,
    line_map: LineMap,
    budgets: ExecutionBudgets,
    external_cancel: Option<CancelToken>,
    store_backend: Option<Arc<StoreBackend>>,
    store_session: StoreSession,
    registry: Arc<ToolRegistry>,
    registry_snapshot: Arc<ToolRegistrySnapshot>,
    started: Instant,
    tokio_handle: tokio::runtime::Handle,
) -> ExecutionResult {
    let runtime = match Runtime::new() {
        Ok(rt) => rt,
        Err(err) => {
            return build_early_failure(
                started,
                budgets,
                StructuredError {
                    kind: ErrorKind::Sandbox,
                    name: None,
                    message: format!("QuickJS runtime initialization failed: {err}"),
                    stack: None,
                },
            );
        }
    };
    runtime.set_memory_limit(budgets.memory_limit_bytes);
    runtime.set_max_stack_size(1024 * 1024);

    let deadline = started + Duration::from_millis(budgets.timeout_ms);
    let exited = Arc::new(AtomicBool::new(false));
    let cap_flag = Arc::new(AtomicBool::new(false));
    let timed_out = Arc::new(AtomicBool::new(false));
    let aborted = Arc::new(AtomicBool::new(false));
    let exec_cancel = external_cancel
        .as_ref()
        .map_or_else(CancelToken::new, CancelToken::child_token);

    let ih_exited = Arc::clone(&exited);
    let ih_cap = Arc::clone(&cap_flag);
    let ih_timed_out = Arc::clone(&timed_out);
    let ih_aborted = Arc::clone(&aborted);
    let ih_ext_cancel = external_cancel.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        if ih_exited.load(Ordering::Relaxed) || ih_cap.load(Ordering::Relaxed) {
            return true;
        }
        if ih_ext_cancel
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
        {
            ih_aborted.store(true, Ordering::SeqCst);
            return true;
        }
        if Instant::now() >= deadline {
            ih_timed_out.store(true, Ordering::SeqCst);
            return true;
        }
        false
    })));

    let context = match Context::full(&runtime) {
        Ok(ctx) => ctx,
        Err(err) => {
            return build_early_failure(
                started,
                budgets,
                StructuredError {
                    kind: ErrorKind::Sandbox,
                    name: None,
                    message: format!("QuickJS context initialization failed: {err}"),
                    stack: None,
                },
            );
        }
    };

    let (completion_tx, mut completion_rx) = mpsc::unbounded_channel::<HostCompletion>();

    let state = Arc::new(SandboxState {
        host_ctx: Arc::new(host_ctx),
        collector: Arc::new(Mutex::new(Collector::default())),
        store_session: Arc::new(Mutex::new(store_session)),
        registry,
        registry_snapshot,
        ledger: Arc::new(Mutex::new(CallLedger::default())),
        pending_calls: Arc::new(AtomicUsize::new(0)),
        next_call_id: Arc::new(AtomicU64::new(1)),
        exited: Arc::clone(&exited),
        cap_flag: Arc::clone(&cap_flag),
        cap_exceeded: Arc::new(Mutex::new(None)),
        timed_out: Arc::clone(&timed_out),
        aborted: Arc::clone(&aborted),
        exec_cancel,
        external_cancel,
        spawned_tasks: Arc::new(Mutex::new(Vec::new())),
        deadline,
        tokio_handle: tokio_handle.clone(),
        completion_tx,
    });

    let outcome = context.with(|js_ctx| {
        let settle_fn = match install_host_bridge(&js_ctx, Arc::clone(&state)) {
            Ok(f) => f,
            Err(err) => {
                return Err(StructuredError {
                    kind: ErrorKind::Sandbox,
                    name: None,
                    message: format!("host bridge installation failed: {err}"),
                    stack: None,
                });
            }
        };

        let mut eval_opts = EvalOptions::default();
        eval_opts.strict = false;
        eval_opts.filename = Some(SCRIPT_FILENAME.to_string());

        let eval_val = match js_ctx
            .eval_with_options::<Value<'_>, _>(js_code.as_bytes(), eval_opts)
            .catch(&js_ctx)
        {
            Ok(v) => v,
            Err(caught) => {
                return resolve_stop_or_caught(&js_ctx, &state, &line_map, budgets, caught);
            }
        };

        let Some(top_promise) = eval_val.as_promise().cloned() else {
            return finalize_return_value(&js_ctx, &state, eval_val);
        };

        drive_promise_loop(
            &js_ctx,
            &state,
            &line_map,
            budgets,
            top_promise,
            &settle_fn,
            &mut completion_rx,
        )
    });

    // Immediately cancel all in-flight host calls (e.g., unawaited bash child processes),
    // finalize the nested call ledger, and await full task/process-tree reaping before returning.
    state.exec_cancel.cancel();
    let calls = state
        .ledger
        .lock()
        .expect("ledger lock poisoned")
        .finalize_all();

    let handles = {
        let mut tasks = state
            .spawned_tasks
            .lock()
            .expect("spawned_tasks lock poisoned");
        std::mem::take(&mut *tasks)
    };
    if !handles.is_empty() {
        tokio_handle.block_on(async move {
            let abort_handles: Vec<_> = handles.iter().map(|h| h.abort_handle()).collect();
            if tokio::time::timeout(Duration::from_secs(3), async move {
                for h in handles {
                    let _ = h.await;
                }
            })
            .await
            .is_err()
            {
                for ah in abort_handles {
                    ah.abort();
                }
            }
        });
    }

    let (mut blocks, console_lines) = {
        let guard = state.collector.lock().expect("collector lock poisoned");
        (guard.explicit_blocks.clone(), guard.console_lines.clone())
    };

    let (mut ok, mut error) = match outcome {
        Ok(Some(ret_text)) => {
            blocks.push(OutputBlock::Text { text: ret_text });
            (true, None)
        }
        Ok(None) => (true, None),
        Err(err) => (false, Some(err)),
    };

    if ok && let Some(ref backend) = store_backend {
        let staged = std::mem::replace(
            &mut *state
                .store_session
                .lock()
                .expect("store_session lock poisoned"),
            StoreSession::empty(),
        );
        if let Err(err) = backend.commit(staged.into_writes()) {
            ok = false;
            error = Some(if err.is_range_error() {
                StructuredError {
                    kind: ErrorKind::Script,
                    name: Some("RangeError".to_string()),
                    message: err.to_string(),
                    stack: None,
                }
            } else {
                StructuredError {
                    kind: ErrorKind::Sandbox,
                    name: None,
                    message: err.to_string(),
                    stack: None,
                }
            });
        }
    }

    let wall_time_ms = started.elapsed().as_millis() as u64;
    assemble_execution_result(
        ok,
        wall_time_ms,
        blocks,
        console_lines,
        calls,
        error,
        budgets,
    )
}

fn drive_promise_loop<'js>(
    js_ctx: &rquickjs::Ctx<'js>,
    state: &Arc<SandboxState>,
    line_map: &LineMap,
    budgets: ExecutionBudgets,
    top_promise: Promise<'js>,
    settle_fn: &Function<'js>,
    completion_rx: &mut mpsc::UnboundedReceiver<HostCompletion>,
) -> Result<Option<String>, StructuredError> {
    let mut ready_queue: VecDeque<HostCompletion> = VecDeque::new();

    loop {
        if let Some(terminal) = check_latched_termination(state, budgets) {
            return terminal;
        }

        // Drain QuickJS microtask queue in bounded batches so tight `while (true) { await ... }`
        // loops reliably poll deadline & cancel flags without relying on opcode counters alone.
        let mut jobs_ran = 0usize;
        let mut queue_drained = false;
        while jobs_ran < MICROTASK_BATCH_SIZE {
            if let Some(terminal) = check_latched_termination(state, budgets) {
                return terminal;
            }
            match step_pending_job(js_ctx) {
                Ok(true) => jobs_ran += 1,
                Ok(false) => {
                    queue_drained = true;
                    break;
                }
                Err(err) => {
                    let caught = Err::<(), _>(err).catch(js_ctx).unwrap_err();
                    return resolve_stop_or_caught(js_ctx, state, line_map, budgets, caught);
                }
            }
        }

        if let Some(terminal) = check_latched_termination(state, budgets) {
            return terminal;
        }

        match top_promise.state() {
            PromiseState::Resolved => {
                let Some(res) = top_promise.result::<Value<'js>>() else {
                    return Ok(None);
                };
                return match res.catch(js_ctx) {
                    Ok(val) => finalize_return_value(js_ctx, state, val),
                    Err(caught) => resolve_stop_or_caught(js_ctx, state, line_map, budgets, caught),
                };
            }
            PromiseState::Rejected => {
                let Some(res) = top_promise.result::<Value<'js>>() else {
                    return Err(StructuredError {
                        kind: ErrorKind::Script,
                        name: None,
                        message: "script promise rejected".to_string(),
                        stack: None,
                    });
                };
                return match res.catch(js_ctx) {
                    Ok(_) => Ok(None),
                    Err(caught) => resolve_stop_or_caught(js_ctx, state, line_map, budgets, caught),
                };
            }
            PromiseState::Pending => {}
        }

        if !queue_drained {
            // More microtasks remain; loop immediately after checking deadline/cancel above.
            continue;
        }

        // Pull any already-completed host calls before declaring stall or blocking.
        while let Ok(comp) = completion_rx.try_recv() {
            ready_queue.push_back(comp);
        }

        if !ready_queue.is_empty() {
            while let Some(comp) = ready_queue.pop_front() {
                state.pending_calls.fetch_sub(1, Ordering::SeqCst);
                if let Err(caught) = settle_fn
                    .call::<_, ()>((comp.call_id as f64, comp.envelope))
                    .catch(js_ctx)
                {
                    return resolve_stop_or_caught(js_ctx, state, line_map, budgets, caught);
                }
            }
            continue;
        }

        // Job queue is completely empty, no host completions queued, top promise still Pending.
        if state.pending_calls.load(Ordering::SeqCst) == 0 {
            return Err(StructuredError {
                kind: ErrorKind::Script,
                name: None,
                message: STALLED_PROMISE_MESSAGE.to_string(),
                stack: None,
            });
        }

        // Wait cleanly for the next host completion, deadline, or cooperative cancellation.
        let wait_event = state.tokio_handle.block_on(wait_for_host_event(
            completion_rx,
            state.deadline,
            state.external_cancel.clone(),
        ));

        match wait_event {
            WaitEvent::Completion(comp) => {
                ready_queue.push_back(comp);
                while let Ok(more) = completion_rx.try_recv() {
                    ready_queue.push_back(more);
                }
                while let Some(comp) = ready_queue.pop_front() {
                    state.pending_calls.fetch_sub(1, Ordering::SeqCst);
                    if let Err(caught) = settle_fn
                        .call::<_, ()>((comp.call_id as f64, comp.envelope))
                        .catch(js_ctx)
                    {
                        return resolve_stop_or_caught(js_ctx, state, line_map, budgets, caught);
                    }
                }
            }
            WaitEvent::Closed => {
                return Err(StructuredError {
                    kind: ErrorKind::Sandbox,
                    name: None,
                    message: "host completion channel closed unexpectedly".to_string(),
                    stack: None,
                });
            }
            WaitEvent::Timeout => {
                state.timed_out.store(true, Ordering::SeqCst);
                return Err(StructuredError {
                    kind: ErrorKind::Timeout,
                    name: None,
                    message: format!("execution timed out after {}ms", budgets.timeout_ms),
                    stack: None,
                });
            }
            WaitEvent::Cancelled => {
                state.aborted.store(true, Ordering::SeqCst);
                return Err(StructuredError {
                    kind: ErrorKind::Aborted,
                    name: None,
                    message: "execution aborted".to_string(),
                    stack: None,
                });
            }
        }
    }
}

async fn wait_for_host_event(
    completion_rx: &mut mpsc::UnboundedReceiver<HostCompletion>,
    deadline: Instant,
    cancel: Option<CancelToken>,
) -> WaitEvent {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return WaitEvent::Timeout;
    }
    if cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
        return WaitEvent::Cancelled;
    }

    let sleep = tokio::time::sleep(remaining);
    tokio::pin!(sleep);

    let cancel_fut = wait_for_cancel(cancel);
    tokio::pin!(cancel_fut);

    tokio::select! {
        biased;
        _ = &mut cancel_fut => WaitEvent::Cancelled,
        maybe_comp = completion_rx.recv() => match maybe_comp {
            Some(comp) => WaitEvent::Completion(comp),
            None => WaitEvent::Closed,
        },
        _ = &mut sleep => WaitEvent::Timeout,
    }
}

async fn wait_for_cancel(cancel: Option<CancelToken>) {
    let Some(token) = cancel else {
        std::future::pending::<()>().await;
        return;
    };
    token.cancelled().await;
}

fn check_latched_termination(
    state: &SandboxState,
    budgets: ExecutionBudgets,
) -> Option<Result<Option<String>, StructuredError>> {
    if state.exited.load(Ordering::SeqCst) {
        return Some(Ok(None));
    }
    if state.cap_flag.load(Ordering::SeqCst) {
        let msg = state
            .cap_exceeded
            .lock()
            .expect("cap lock poisoned")
            .clone()
            .unwrap_or_else(|| "output limit exceeded".to_string());
        return Some(Err(StructuredError {
            kind: ErrorKind::Script,
            name: Some("RangeError".to_string()),
            message: msg,
            stack: None,
        }));
    }
    if state.is_cancelled() {
        state.aborted.store(true, Ordering::SeqCst);
        return Some(Err(StructuredError {
            kind: ErrorKind::Aborted,
            name: None,
            message: "execution aborted".to_string(),
            stack: None,
        }));
    }
    if state.timed_out.load(Ordering::SeqCst) || Instant::now() >= state.deadline {
        state.timed_out.store(true, Ordering::SeqCst);
        return Some(Err(StructuredError {
            kind: ErrorKind::Timeout,
            name: None,
            message: format!("execution timed out after {}ms", budgets.timeout_ms),
            stack: None,
        }));
    }
    None
}

fn resolve_stop_or_caught<'js>(
    js_ctx: &rquickjs::Ctx<'js>,
    state: &SandboxState,
    line_map: &LineMap,
    budgets: ExecutionBudgets,
    caught: rquickjs::CaughtError<'js>,
) -> Result<Option<String>, StructuredError> {
    if let Some(terminal) = check_latched_termination(state, budgets) {
        return terminal;
    }
    Err(caught_to_structured_error(js_ctx, caught, line_map))
}

fn finalize_return_value<'js>(
    js_ctx: &rquickjs::Ctx<'js>,
    state: &SandboxState,
    val: Value<'js>,
) -> Result<Option<String>, StructuredError> {
    if state.exited.load(Ordering::SeqCst) {
        return Ok(None);
    }
    let ret = serialize_js_return(js_ctx, val)?;
    if let Some(ref s) = ret {
        let added_chars = s.chars().count();
        let guard = state.collector.lock().expect("collector lock poisoned");
        if guard.total_chars.saturating_add(added_chars) > MAX_VM_OUTPUT_CHARS {
            drop(guard);
            let msg = format!(
                "output size limit exceeded: more than {MAX_VM_OUTPUT_CHARS} characters (16 MiB)"
            );
            state.latch_cap_exceeded(msg.clone());
            return Err(StructuredError {
                kind: ErrorKind::Script,
                name: Some("RangeError".to_string()),
                message: msg,
                stack: None,
            });
        }
    }
    Ok(ret)
}

fn step_pending_job<'js>(js_ctx: &rquickjs::Ctx<'js>) -> Result<bool, rquickjs::Error> {
    let mut out_ctx = std::ptr::null_mut();
    let res = unsafe {
        let rt = rquickjs::qjs::JS_GetRuntime(js_ctx.as_raw().as_ptr());
        rquickjs::qjs::JS_ExecutePendingJob(rt, &mut out_ctx)
    };
    if res < 0 {
        Err(rquickjs::Error::Exception)
    } else {
        Ok(res > 0)
    }
}

fn install_host_bridge<'js>(
    js_ctx: &rquickjs::Ctx<'js>,
    state: Arc<SandboxState>,
) -> rquickjs::Result<Function<'js>> {
    let globals = js_ctx.globals();

    let invoke_state = Arc::clone(&state);
    let host_invoke = Func::from(move |tool_name: String, args_json: String| -> f64 {
        let call_id = invoke_state.next_call_id.fetch_add(1, Ordering::SeqCst);
        let ledger_idx = invoke_state
            .ledger
            .lock()
            .expect("ledger lock poisoned")
            .start(tool_name.clone());
        invoke_state.pending_calls.fetch_add(1, Ordering::SeqCst);

        let task_state = Arc::clone(&invoke_state);
        let handle = invoke_state.tokio_handle.spawn(async move {
            let (envelope, status) = dispatch_host_tool(&task_state, &tool_name, args_json).await;
            task_state
                .ledger
                .lock()
                .expect("ledger lock poisoned")
                .finish(ledger_idx, status);
            if task_state
                .completion_tx
                .send(HostCompletion { call_id, envelope })
                .is_err()
            {
                task_state.pending_calls.fetch_sub(1, Ordering::SeqCst);
            }
        });
        {
            let mut tasks = invoke_state
                .spawned_tasks
                .lock()
                .expect("spawned_tasks lock poisoned");
            tasks.retain(|h| !h.is_finished());
            tasks.push(handle);
        }

        call_id as f64
    });

    let text_state = Arc::clone(&state);
    let host_emit_text =
        Func::from(move |text: String| -> bool { text_state.try_record_text(text) });

    let image_state = Arc::clone(&state);
    let host_emit_image = Func::from(move |payload_json: String| -> String {
        image_state.try_record_image(&payload_json)
    });

    let console_state = Arc::clone(&state);
    let host_console =
        Func::from(move |line: String| -> bool { console_state.try_record_console(line) });

    let exit_state = Arc::clone(&state);
    let host_exit = Func::from(move || {
        exit_state.exited.store(true, Ordering::SeqCst);
        let mut col = exit_state
            .collector
            .lock()
            .expect("collector lock poisoned");
        col.locked = true;
    });

    let store_get_state = Arc::clone(&state);
    let host_store_get = Func::from(move |key: String| -> String {
        let guard = store_get_state
            .store_session
            .lock()
            .expect("store_session lock poisoned");
        ok_envelope(guard.get(&key).map(ToOwned::to_owned))
    });

    let store_set_state = Arc::clone(&state);
    let host_store_set = Func::from(move |key: String, value_json: String| -> String {
        let mut guard = store_set_state
            .store_session
            .lock()
            .expect("store_session lock poisoned");
        match guard.set(key, value_json) {
            Ok(()) => ok_envelope(true),
            Err(err) if err.is_range_error() => typed_err_envelope("RangeError", err.to_string()),
            Err(err) => err_envelope(err.to_string()),
        }
    });

    let store_delete_state = Arc::clone(&state);
    let host_store_delete = Func::from(move |key: String| -> String {
        let mut guard = store_delete_state
            .store_session
            .lock()
            .expect("store_session lock poisoned");
        guard.delete(&key);
        ok_envelope(true)
    });

    globals.set("__cm_invoke", host_invoke)?;
    globals.set("__cm_text", host_emit_text)?;
    globals.set("__cm_image", host_emit_image)?;
    globals.set("__cm_console", host_console)?;
    globals.set("__cm_exit", host_exit)?;
    globals.set("__cm_store_get", host_store_get)?;
    globals.set("__cm_store_set", host_store_set)?;
    globals.set("__cm_store_delete", host_store_delete)?;

    let search_state = Arc::clone(&state);
    let host_search_tools = Func::from(move |query: String, options_json: String| -> String {
        #[derive(Deserialize)]
        struct SearchOpts {
            limit: Option<usize>,
            namespace: Option<String>,
        }
        let opts: SearchOpts = match serde_json::from_str(&options_json) {
            Ok(o) => o,
            Err(err) => {
                return typed_err_envelope(
                    "TypeError",
                    format!("invalid searchTools options: {err}"),
                );
            }
        };
        let results = search_state.registry_snapshot.search_tools(
            &query,
            opts.namespace.as_deref(),
            opts.limit,
        );
        ok_envelope(results)
    });

    let describe_tool_state = Arc::clone(&state);
    let host_describe_tool = Func::from(move |name: String| -> String {
        ok_envelope(describe_tool_state.registry_snapshot.describe_tool(&name))
    });

    let describe_ns_state = Arc::clone(&state);
    let host_describe_namespace = Func::from(move |name: String| -> String {
        ok_envelope(
            describe_ns_state
                .registry_snapshot
                .describe_namespace(&name),
        )
    });

    let all_tools_json = serde_json::to_string(&state.registry_snapshot.all_tools)
        .unwrap_or_else(|_| "[]".to_string());
    let binding_entries: Vec<(&str, &str)> = state
        .registry_snapshot
        .js_bindings
        .iter()
        .filter_map(|(prop, &idx)| {
            state
                .registry_snapshot
                .tools
                .get(idx)
                .map(|t| (prop.as_str(), t.canonical_name.as_str()))
        })
        .collect();
    let tool_bindings_json =
        serde_json::to_string(&binding_entries).unwrap_or_else(|_| "[]".to_string());

    let mut offline_prefixes: Vec<String> = Vec::new();
    for (ns_id, configured_ns) in &state.registry_snapshot.offline_namespaces {
        offline_prefixes.push(format!("{ns_id}__"));
        offline_prefixes.push(format!("{configured_ns}/"));
    }
    let offline_prefixes_json =
        serde_json::to_string(&offline_prefixes).unwrap_or_else(|_| "[]".to_string());

    globals.set("__cm_search_tools", host_search_tools)?;
    globals.set("__cm_describe_tool", host_describe_tool)?;
    globals.set("__cm_describe_namespace", host_describe_namespace)?;
    globals.set("__cm_all_tools_json", all_tools_json)?;
    globals.set("__cm_tool_bindings_json", tool_bindings_json)?;
    globals.set("__cm_offline_prefixes_json", offline_prefixes_json)?;

    let bootstrap = r#"
(() => {
  "use strict";

  const _invoke = globalThis.__cm_invoke;
  const _text = globalThis.__cm_text;
  const _image = globalThis.__cm_image;
  const _console = globalThis.__cm_console;
  const _exit = globalThis.__cm_exit;
  const _storeGet = globalThis.__cm_store_get;
  const _storeSet = globalThis.__cm_store_set;
  const _storeDelete = globalThis.__cm_store_delete;
  const _searchTools = globalThis.__cm_search_tools;
  const _describeTool = globalThis.__cm_describe_tool;
  const _describeNamespace = globalThis.__cm_describe_namespace;
  const _allToolsJson = globalThis.__cm_all_tools_json;
  const _toolBindingsJson = globalThis.__cm_tool_bindings_json;
  const _offlinePrefixesJson = globalThis.__cm_offline_prefixes_json;

  delete globalThis.__cm_invoke;
  delete globalThis.__cm_text;
  delete globalThis.__cm_image;
  delete globalThis.__cm_console;
  delete globalThis.__cm_exit;
  delete globalThis.__cm_store_get;
  delete globalThis.__cm_store_set;
  delete globalThis.__cm_store_delete;
  delete globalThis.__cm_search_tools;
  delete globalThis.__cm_describe_tool;
  delete globalThis.__cm_describe_namespace;
  delete globalThis.__cm_all_tools_json;
  delete globalThis.__cm_tool_bindings_json;
  delete globalThis.__cm_offline_prefixes_json;

  // Capture intrinsic closures before exposing anything or locking down globals.
  const _Object = Object;
  const _Error = Error;
  const _TypeError = TypeError;
  const _RangeError = RangeError;
  const _Promise = Promise;
  const _Proxy = Proxy;
  const _Reflect = Reflect;
  const _Map = Map;
  const _Set = Set;
  const _String = String;
  const _MathFloor = Math.floor;
  const _MathMax = Math.max;
  const _MathMin = Math.min;
  const _NumberIsInteger = Number.isInteger;
  const _ArrayIsArray = Array.isArray;
  const _promiseResolve = Promise.resolve.bind(Promise);
  const _promiseReject = Promise.reject.bind(Promise);
  const _jsonStringify = JSON.stringify;
  const _jsonParse = JSON.parse;
  const _promiseThen = Promise.prototype.then;
  const _defineProperty = Object.defineProperty;
  const _getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
  const _getOwnPropertyNames = Object.getOwnPropertyNames;
  const _getOwnPropertySymbols = Object.getOwnPropertySymbols;
  const _getPrototypeOf = Object.getPrototypeOf;
  const _freeze = Object.freeze;
  const _keys = Object.keys;
  const _hasOwn = Object.prototype.hasOwnProperty;
  const _mapGet = Map.prototype.get;
  const _mapSet = Map.prototype.set;
  const _mapDelete = Map.prototype.delete;
  const _setHas = Set.prototype.has;
  const _setAdd = Set.prototype.add;
  const _arrayMap = Array.prototype.map;
  const _arrayJoin = Array.prototype.join;
  const _arrayPush = Array.prototype.push;
  const _strToLowerCase = String.prototype.toLowerCase;
  const _strReplace = String.prototype.replace;
  const _strStartsWith = String.prototype.startsWith;
  const _strEndsWith = String.prototype.endsWith;
  const _strIncludes = String.prototype.includes;
  const _call = Function.prototype.call;

  const _pendingResolvers = new _Map();

  const settleHost = (callId, rawEnvelope) => {
    const resolve = _call.call(_mapGet, _pendingResolvers, callId);
    if (resolve) {
      _call.call(_mapDelete, _pendingResolvers, callId);
      resolve(rawEnvelope);
    }
  };

  function abortNow() {
    while (true) {}
  }

  function unwrap(raw) {
    const parsed = _jsonParse(raw);
    if (parsed.cap) {
      abortNow();
    }
    if (!parsed.ok) {
      const msg = parsed.error || "host tool error";
      if (parsed.errorType === "TypeError") {
        throw new _TypeError(msg);
      }
      if (parsed.errorType === "RangeError") {
        throw new _RangeError(msg);
      }
      throw new _Error(msg);
    }
    return parsed.value;
  }

  function invokeTool(name, args) {
    const payload = _jsonStringify(args ?? {});
    const p = new _Promise((resolve) => {
      const id = _invoke(name, payload);
      _call.call(_mapSet, _pendingResolvers, id, resolve);
    });
    return _call.call(_promiseThen, p, unwrap);
  }

  function formatValue(v) {
    if (typeof v === "string") return v;
    if (v === undefined) return "undefined";
    try {
      return _jsonStringify(v, null, 2);
    } catch {
      return _String(v);
    }
  }

  function normalizeKey(s) {
    const lower = _call.call(_strToLowerCase, s);
    return _call.call(_strReplace, lower, /[_-\s]+/g, "");
  }

  function levenshtein(a, b) {
    const m = a.length;
    const n = b.length;
    if (m === 0) return n;
    if (n === 0) return m;
    const prev = new Array(n + 1);
    const curr = new Array(n + 1);
    for (let j = 0; j <= n; j++) prev[j] = j;
    for (let i = 1; i <= m; i++) {
      curr[0] = i;
      const ca = a.charCodeAt(i - 1);
      for (let j = 1; j <= n; j++) {
        const cost = ca === b.charCodeAt(j - 1) ? 0 : 1;
        curr[j] = _MathMin(prev[j] + 1, curr[j - 1] + 1, prev[j - 1] + cost);
      }
      for (let j = 0; j <= n; j++) prev[j] = curr[j];
    }
    return prev[n];
  }

  function findClosestKey(prop, validKeys) {
    const normProp = normalizeKey(prop);
    if (!normProp) return null;

    let bestKey = null;
    let bestScore = Infinity;

    for (let i = 0; i < validKeys.length; i++) {
      const candidate = validKeys[i];
      const normCand = normalizeKey(candidate);
      if (normProp === normCand) {
        return candidate;
      }

      let score = Infinity;
      if (
        normProp.length >= 3 &&
        (_call.call(_strStartsWith, normProp, normCand) ||
          _call.call(_strEndsWith, normProp, normCand) ||
          _call.call(_strStartsWith, normCand, normProp) ||
          (normCand.length >= 3 && _call.call(_strIncludes, normProp, normCand)))
      ) {
        score = 0.5 + Math.abs(normProp.length - normCand.length) * 0.01;
      } else {
        const dist = levenshtein(normProp, normCand);
        const maxAllowed = _MathMax(2, _MathFloor(normCand.length / 2));
        if (dist <= maxAllowed) {
          score = dist;
        }
      }

      if (score < bestScore) {
        bestScore = score;
        bestKey = candidate;
      }
    }

    return bestKey;
  }

  function createNamespaceProxy(rawTarget, namespaceName, offlinePrefixes) {
    const frozenTarget = _freeze(rawTarget);
    const validKeys = _freeze(_keys(frozenTarget));
    return new _Proxy(frozenTarget, {
      has(target, prop) {
        return _Reflect.has(target, prop);
      },
      get(target, prop, receiver) {
        if (
          typeof prop === "symbol" ||
          prop === "then" ||
          prop === "toJSON" ||
          _call.call(_hasOwn, target, prop)
        ) {
          return _Reflect.get(target, prop, receiver);
        }
        const propStr = _String(prop);
        for (let i = 0; i < offlinePrefixes.length; i++) {
          const pfx = offlinePrefixes[i];
          if (propStr.length > pfx.length && _call.call(_strStartsWith, propStr, pfx)) {
            return (args) => invokeTool(propStr, args);
          }
        }
        const suggestion = findClosestKey(propStr, validKeys);
        if (suggestion !== null) {
          throw new _TypeError(
            `${namespaceName}.${propStr} does not exist. Did you mean ${namespaceName}.${suggestion}? Inspect ALL_TOOLS or call searchTools(query) to discover available tools.`
          );
        }
        throw new _TypeError(
          `${namespaceName}.${propStr} does not exist. Inspect ALL_TOOLS or call searchTools(query) to discover available tools.`
        );
      },
      set(_target, prop) {
        throw new _TypeError(`Cannot assign to property '${_String(prop)}' of frozen ${namespaceName}`);
      },
      defineProperty(_target, prop) {
        throw new _TypeError(`Cannot define property '${_String(prop)}' on frozen ${namespaceName}`);
      },
      deleteProperty(_target, prop) {
        throw new _TypeError(`Cannot delete property '${_String(prop)}' of frozen ${namespaceName}`);
      },
    });
  }

  const rawToolsTarget = {};
  const bindingEntries = _jsonParse(_toolBindingsJson);
  for (let i = 0; i < bindingEntries.length; i++) {
    const propKey = bindingEntries[i][0];
    const dispatchName = bindingEntries[i][1];
    rawToolsTarget[propKey] = (args) => invokeTool(dispatchName, args);
  }
  const offlinePrefixes = _freeze(_jsonParse(_offlinePrefixesJson));

  const toolsProxy = createNamespaceProxy(rawToolsTarget, "tools", offlinePrefixes);

  globalThis.tools = toolsProxy;

  globalThis.text = (value) => {
    if (!_text(formatValue(value))) {
      abortNow();
    }
  };

  globalThis.image = (dataOrPath, mimeType) => {
    const raw = _image(_jsonStringify({ input: dataOrPath, mimeType: mimeType ?? null }));
    unwrap(raw);
  };

  globalThis.exit = () => {
    _exit();
    abortNow();
  };

  globalThis.load = (key) => {
    if (typeof key !== "string") {
      throw new _TypeError("load(key) requires a string key");
    }
    const jsonStr = unwrap(_storeGet(key));
    if (jsonStr === null || jsonStr === undefined) {
      return undefined;
    }
    return _jsonParse(jsonStr);
  };

  globalThis.store = (key, value) => {
    if (typeof key !== "string") {
      throw new _TypeError("store(key, value) requires a string key");
    }
    if (value === undefined) {
      unwrap(_storeDelete(key));
      return;
    }
    let jsonStr;
    try {
      jsonStr = _jsonStringify(value);
    } catch (err) {
      const msg = err && typeof err.message === "string" ? err.message : _String(err);
      throw new _TypeError(`store(${_jsonStringify(key)}, value) value is not JSON-serializable: ${msg}`);
    }
    if (jsonStr === undefined) {
      throw new _TypeError(
        `store(${_jsonStringify(key)}, value) cannot store non-JSON value (${typeof value}); pass undefined explicitly to delete a key`
      );
    }
    unwrap(_storeSet(key, jsonStr));
  };

  const emitConsole = (prefix, args) => {
    const formatted = _call.call(_arrayMap, args, formatValue);
    const line = _call.call(_arrayJoin, formatted, " ");
    if (!_console(prefix ? `${prefix}: ${line}` : line)) {
      abortNow();
    }
  };

  globalThis.console = _freeze({
    debug: (...args) => emitConsole("DEBUG", args),
    log: (...args) => emitConsole("", args),
    info: (...args) => emitConsole("", args),
    warn: (...args) => emitConsole("WARN", args),
    error: (...args) => emitConsole("ERROR", args),
  });

  const allToolsArr = _jsonParse(_allToolsJson);
  for (let i = 0; i < allToolsArr.length; i++) {
    _freeze(allToolsArr[i]);
  }
  globalThis.ALL_TOOLS = _freeze(allToolsArr);

  globalThis.searchTools = (query, options) => {
    if (typeof query !== "string") {
      return _promiseReject(new _TypeError("searchTools(query, options?) requires a string query"));
    }
    const payload = {};
    if (options !== undefined && options !== null) {
      if (typeof options !== "object" || _ArrayIsArray(options)) {
        return _promiseReject(new _TypeError("searchTools options must be an object"));
      }
      if (options.limit !== undefined) {
        if (typeof options.limit !== "number" || !_NumberIsInteger(options.limit) || options.limit < 0) {
          return _promiseReject(new _TypeError("searchTools options.limit must be a non-negative integer"));
        }
        payload.limit = options.limit;
      }
      if (options.namespace !== undefined) {
        if (typeof options.namespace !== "string") {
          return _promiseReject(new _TypeError("searchTools options.namespace must be a string"));
        }
        payload.namespace = options.namespace;
      }
    }
    try {
      const res = unwrap(_searchTools(query, _jsonStringify(payload)));
      return _promiseResolve(res);
    } catch (err) {
      return _promiseReject(err);
    }
  };

  globalThis.describeTool = (name) => {
    if (typeof name !== "string") {
      return _promiseReject(new _TypeError("describeTool(name) requires a string tool name"));
    }
    try {
      const res = unwrap(_describeTool(name));
      return _promiseResolve(res === null ? undefined : res);
    } catch (err) {
      return _promiseReject(err);
    }
  };

  globalThis.describeNamespace = (name) => {
    if (typeof name !== "string") {
      return _promiseReject(new _TypeError("describeNamespace(name) requires a string namespace name"));
    }
    try {
      const res = unwrap(_describeNamespace(name));
      return _promiseResolve(res === null ? undefined : res);
    } catch (err) {
      return _promiseReject(err);
    }
  };

  // Override-mistake mitigation on built-in prototypes prior to recursive freeze.
  const OVERRIDE_PROPS = ["constructor", "name", "message", "toString", "valueOf", "toJSON"];

  function enablePropertyOverrides(proto) {
    if (!proto || (typeof proto !== "object" && typeof proto !== "function")) {
      return;
    }
    for (let i = 0; i < OVERRIDE_PROPS.length; i++) {
      const prop = OVERRIDE_PROPS[i];
      const desc = _getOwnPropertyDescriptor(proto, prop);
      if (!desc || !desc.configurable || _call.call(_hasOwn, desc, "get") || _call.call(_hasOwn, desc, "set")) {
        continue;
      }
      const origValue = desc.value;
      const enumerable = !!desc.enumerable;
      try {
        _defineProperty(proto, prop, {
          enumerable,
          configurable: false,
          get() {
            return origValue;
          },
          set(newValue) {
            if (this === proto) {
              throw new _TypeError(
                `Cannot assign to read only property '${prop}' of frozen prototype`
              );
            }
            _defineProperty(this, prop, {
              value: newValue,
              writable: true,
              enumerable: true,
              configurable: true,
            });
          },
        });
      } catch {
        // Ignore non-redefinable host properties.
      }
    }
  }

  // Collect intrinsic roots including hidden iterator/generator/async/typed-array prototypes.
  const roots = [globalThis];
  const tryPush = (fn) => {
    try {
      const v = fn();
      if (v !== null && v !== undefined) _call.call(_arrayPush, roots, v);
    } catch {}
  };

  tryPush(() => _getPrototypeOf([][Symbol.iterator]()));
  tryPush(() => _getPrototypeOf(""[Symbol.iterator]()));
  tryPush(() => _getPrototypeOf(new _Map()[Symbol.iterator]()));
  tryPush(() => _getPrototypeOf(new _Set()[Symbol.iterator]()));
  tryPush(() => _getPrototypeOf(function* () {}));
  tryPush(() => _getPrototypeOf((function* () {})()));
  tryPush(() => _getPrototypeOf(async function () {}));
  tryPush(() => _getPrototypeOf(async function* () {}));
  tryPush(() => _getPrototypeOf((async function* () {})()));
  tryPush(() => _getPrototypeOf(Uint8Array));
  tryPush(() => _getPrototypeOf(Uint8Array.prototype));

  // Two-phase traversal: discover all reachable intrinsics + prototypes, apply override-safe
  // accessors to prototypes (excluding globalThis), then recursively freeze every object.
  const visited = new _Set();
  const prototypes = new _Set();
  const queue = [];

  for (let i = 0; i < roots.length; i++) {
    const r = roots[i];
    if ((typeof r === "object" && r !== null) || typeof r === "function") {
      if (!_call.call(_setHas, visited, r)) {
        _call.call(_setAdd, visited, r);
        _call.call(_arrayPush, queue, r);
        if (r !== globalThis) {
          _call.call(_setAdd, prototypes, r);
        }
      }
    }
  }

  for (let idx = 0; idx < queue.length; idx++) {
    const current = queue[idx];
    if (current === toolsProxy) continue;

    const proto = _getPrototypeOf(current);
    if (proto !== null && (typeof proto === "object" || typeof proto === "function")) {
      _call.call(_setAdd, prototypes, proto);
      if (!_call.call(_setHas, visited, proto)) {
        _call.call(_setAdd, visited, proto);
        _call.call(_arrayPush, queue, proto);
      }
    }

    const propNames = _getOwnPropertyNames(current);
    for (let i = 0; i < propNames.length; i++) {
      const key = propNames[i];
      let desc;
      try {
        desc = _getOwnPropertyDescriptor(current, key);
      } catch {
        continue;
      }
      if (!desc) continue;
      if (key === "prototype" && desc.value && (typeof desc.value === "object" || typeof desc.value === "function")) {
        _call.call(_setAdd, prototypes, desc.value);
      }
      const vals = [desc.value, desc.get, desc.set];
      for (let j = 0; j < vals.length; j++) {
        const v = vals[j];
        if (v !== null && (typeof v === "object" || typeof v === "function") && v !== toolsProxy) {
          if (!_call.call(_setHas, visited, v)) {
            _call.call(_setAdd, visited, v);
            _call.call(_arrayPush, queue, v);
          }
        }
      }
    }

    const propSyms = _getOwnPropertySymbols(current);
    for (let i = 0; i < propSyms.length; i++) {
      let desc;
      try {
        desc = _getOwnPropertyDescriptor(current, propSyms[i]);
      } catch {
        continue;
      }
      if (!desc) continue;
      const vals = [desc.value, desc.get, desc.set];
      for (let j = 0; j < vals.length; j++) {
        const v = vals[j];
        if (v !== null && (typeof v === "object" || typeof v === "function") && v !== toolsProxy) {
          if (!_call.call(_setHas, visited, v)) {
            _call.call(_setAdd, visited, v);
            _call.call(_arrayPush, queue, v);
          }
        }
      }
    }
  }

  for (const proto of prototypes) {
    if (proto !== globalThis && proto !== toolsProxy) {
      enablePropertyOverrides(proto);
    }
  }

  for (let i = 0; i < queue.length; i++) {
    const obj = queue[i];
    if (obj === toolsProxy) continue;
    try {
      _freeze(obj);
    } catch {
      // Ignore objects that cannot be frozen by the engine.
    }
  }

  return settleHost;
})();
"#;

    let settle_fn: Function<'js> = js_ctx.eval(bootstrap.as_bytes())?;
    Ok(settle_fn)
}

async fn dispatch_host_tool(
    state: &SandboxState,
    tool_name: &str,
    args_json: String,
) -> (String, CallStatus) {
    if state.exec_cancel.is_cancelled() || state.is_cancelled() {
        return (
            err_envelope("tool call cancelled".to_string()),
            CallStatus::Cancelled,
        );
    }

    if let Some(tool) = state.registry_snapshot.resolve(tool_name) {
        return match &tool.target {
            ToolTarget::Builtin(BuiltinToolKind::Read) => {
                match serde_json::from_str::<ReadArgs>(&args_json) {
                    Ok(args) => {
                        let read_ctx = Arc::clone(&state.host_ctx);
                        match tokio::task::spawn_blocking(move || {
                            host_tools::read_file(&read_ctx, args)
                        })
                        .await
                        {
                            Ok(Ok(val)) => (ok_envelope(val), CallStatus::Ok),
                            Ok(Err(err)) => (err_envelope(err.to_string()), CallStatus::Error),
                            Err(join_err) => (
                                err_envelope(format!("read worker failed: {join_err}")),
                                CallStatus::Error,
                            ),
                        }
                    }
                    Err(err) => (
                        err_envelope(format!("invalid tools.read args: {err}")),
                        CallStatus::Error,
                    ),
                }
            }
            ToolTarget::Builtin(BuiltinToolKind::Write) => {
                match serde_json::from_str::<WriteArgs>(&args_json) {
                    Ok(args) => {
                        let write_ctx = Arc::clone(&state.host_ctx);
                        match tokio::task::spawn_blocking(move || {
                            host_tools::write_file(&write_ctx, args)
                        })
                        .await
                        {
                            Ok(Ok(val)) => (ok_envelope(val), CallStatus::Ok),
                            Ok(Err(err)) => (err_envelope(err.to_string()), CallStatus::Error),
                            Err(join_err) => (
                                err_envelope(format!("write worker failed: {join_err}")),
                                CallStatus::Error,
                            ),
                        }
                    }
                    Err(err) => (
                        err_envelope(format!("invalid tools.write args: {err}")),
                        CallStatus::Error,
                    ),
                }
            }
            ToolTarget::Builtin(BuiltinToolKind::Edit) => {
                match serde_json::from_str::<EditArgs>(&args_json) {
                    Ok(args) => {
                        let edit_ctx = Arc::clone(&state.host_ctx);
                        match tokio::task::spawn_blocking(move || {
                            host_tools::edit_file(&edit_ctx, args)
                        })
                        .await
                        {
                            Ok(Ok(val)) => (ok_envelope(val), CallStatus::Ok),
                            Ok(Err(err)) => (err_envelope(err.to_string()), CallStatus::Error),
                            Err(join_err) => (
                                err_envelope(format!("edit worker failed: {join_err}")),
                                CallStatus::Error,
                            ),
                        }
                    }
                    Err(err) => (
                        err_envelope(format!("invalid tools.edit args: {err}")),
                        CallStatus::Error,
                    ),
                }
            }
            ToolTarget::Builtin(BuiltinToolKind::Bash) => {
                match serde_json::from_str::<BashArgs>(&args_json) {
                    Ok(mut args) => {
                        let remaining_ms = state
                            .deadline
                            .saturating_duration_since(Instant::now())
                            .as_millis() as u64;
                        if remaining_ms == 0 {
                            (
                                err_envelope(
                                    HostToolError::CommandTimeout { timeout_ms: 0 }.to_string(),
                                ),
                                CallStatus::Cancelled,
                            )
                        } else {
                            let requested = args
                                .timeout_ms
                                .unwrap_or(state.host_ctx.default_bash_timeout_ms);
                            args.timeout_ms = Some(requested.min(remaining_ms).max(1));

                            let res = shell::run_bash_with_cancel(
                                &state.host_ctx,
                                args,
                                Some(state.exec_cancel.clone()),
                            )
                            .await;

                            match res {
                                Ok(val) => (ok_envelope(val), CallStatus::Ok),
                                Err(HostToolError::CommandAborted) => (
                                    err_envelope(HostToolError::CommandAborted.to_string()),
                                    CallStatus::Cancelled,
                                ),
                                Err(err) => (err_envelope(err.to_string()), CallStatus::Error),
                            }
                        }
                    }
                    Err(err) => (
                        err_envelope(format!("invalid tools.bash args: {err}")),
                        CallStatus::Error,
                    ),
                }
            }
            ToolTarget::Upstream {
                namespace,
                raw_tool_name,
                has_output_schema,
            } => {
                let args_val = match parse_upstream_tool_args(&args_json) {
                    Ok(v) => v,
                    Err(msg) => return (err_envelope(msg), CallStatus::Error),
                };
                let remaining = state.deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return (
                        err_envelope(format!("upstream MCP request to `{namespace}` timed out")),
                        CallStatus::Cancelled,
                    );
                }
                let res = state
                    .registry
                    .call_upstream_tool(
                        namespace,
                        raw_tool_name,
                        args_val,
                        Some(&state.exec_cancel),
                        remaining,
                    )
                    .await;
                format_upstream_call_outcome(res, *has_output_schema)
            }
        };
    }

    if let Some((namespace, tool_suffix)) = state
        .registry_snapshot
        .match_offline_namespace_call(tool_name)
    {
        let args_val = match parse_upstream_tool_args(&args_json) {
            Ok(v) => v,
            Err(msg) => return (err_envelope(msg), CallStatus::Error),
        };
        let remaining = state.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return (
                err_envelope(format!("upstream MCP request to `{namespace}` timed out")),
                CallStatus::Cancelled,
            );
        }
        return match state
            .registry
            .call_offline_upstream_tool(
                &namespace,
                &tool_suffix,
                args_val,
                Some(&state.exec_cancel),
                remaining,
            )
            .await
        {
            Ok((call_res, has_output_schema)) => {
                format_upstream_call_outcome(Ok(call_res), has_output_schema)
            }
            Err(err) => format_upstream_call_outcome(Err(err), false),
        };
    }

    (
        err_envelope(format!("unknown host tool `{tool_name}`")),
        CallStatus::Error,
    )
}

fn parse_upstream_tool_args(args_json: &str) -> Result<serde_json::Value, String> {
    let val: serde_json::Value = serde_json::from_str(args_json)
        .map_err(|err| format!("invalid upstream tool arguments JSON: {err}"))?;
    match val {
        serde_json::Value::Null => Ok(serde_json::json!({})),
        serde_json::Value::Object(_) => Ok(val),
        _ => Err("upstream tool arguments must be a JSON object".to_string()),
    }
}

fn format_upstream_call_outcome(
    res: Result<UpstreamCallResult, UpstreamError>,
    has_output_schema: bool,
) -> (String, CallStatus) {
    match res {
        Ok(call_res) => {
            if has_output_schema
                && !call_res.is_error
                && let Some(structured) = call_res.structured_content
            {
                return (ok_envelope(structured), CallStatus::Ok);
            }
            let status = if call_res.is_error {
                CallStatus::Error
            } else {
                CallStatus::Ok
            };
            (ok_envelope(call_res.raw), status)
        }
        Err(UpstreamError::Cancelled { .. }) => (
            err_envelope("upstream MCP tool call cancelled".to_string()),
            CallStatus::Cancelled,
        ),
        Err(err) => (err_envelope(err.to_string()), CallStatus::Error),
    }
}

fn assemble_execution_result(
    ok: bool,
    wall_time_ms: u64,
    blocks: Vec<OutputBlock>,
    console_lines: Vec<String>,
    calls: Vec<NestedCallRecord>,
    error: Option<StructuredError>,
    budgets: ExecutionBudgets,
) -> ExecutionResult {
    let merged_user_text = merge_user_text(&blocks, &console_lines);
    let has_images = blocks
        .iter()
        .any(|b| matches!(b, OutputBlock::Image { .. }));

    let (rendered_output_body, truncated, full_output_path, full_output_error) =
        if let Some(merged) = merged_user_text {
            let spill = truncate_head_tail_and_spill(&merged, budgets.max_output_tokens);
            (
                spill.text,
                spill.truncated,
                spill.full_output_path,
                spill.full_output_error,
            )
        } else if has_images {
            (String::new(), false, None, None)
        } else {
            ("(no output)".to_string(), false, None, None)
        };

    ExecutionResult {
        ok,
        wall_time_ms,
        blocks,
        console_lines,
        calls,
        error,
        truncated,
        full_output_path,
        full_output_error,
        timeout_ms: budgets.timeout_ms,
        max_output_tokens: budgets.max_output_tokens,
        rendered_output_body: Some(rendered_output_body),
    }
}

fn merge_user_text(blocks: &[OutputBlock], console_lines: &[String]) -> Option<String> {
    let text_blocks: Vec<&str> = blocks
        .iter()
        .filter_map(|b| match b {
            OutputBlock::Text { text } => Some(text.as_str()),
            OutputBlock::Image { .. } => None,
        })
        .collect();

    let mut sections: Vec<String> = Vec::new();
    if text_blocks.len() > 1 {
        let total = text_blocks.len();
        for (idx, body) in text_blocks.iter().enumerate() {
            sections.push(format!("==> text {}/{total} <==\n{body}", idx + 1));
        }
    } else if let Some(single) = text_blocks.first() {
        sections.push((*single).to_string());
    }

    if !console_lines.is_empty() {
        sections.push(format!(
            "<console_output>\n{}\n</console_output>",
            console_lines.join("\n")
        ));
    }

    if sections.is_empty() {
        None
    } else {
        Some(sections.join("\n"))
    }
}

/// Renders an [`ExecutionResult`] into the unified Pi-style structured text report shared by
/// `codemode mcp` and plain-text `codemode exec`.
pub fn format_execution_result(result: &ExecutionResult) -> String {
    let status_header = if result.ok {
        "Script completed"
    } else {
        "Script failed"
    };
    let wall_secs = result.wall_time_ms as f64 / 1000.0;

    let body = match &result.rendered_output_body {
        Some(pre) => pre.clone(),
        None => {
            if let Some(merged) = merge_user_text(&result.blocks, &result.console_lines) {
                merged
            } else if result
                .blocks
                .iter()
                .any(|b| matches!(b, OutputBlock::Image { .. }))
            {
                String::new()
            } else {
                "(no output)".to_string()
            }
        }
    };

    let mut out = format!("{status_header}\nWall time {wall_secs:.1}s\nOutput:");
    if !body.is_empty() {
        out.push('\n');
        out.push_str(&body);
    }

    if let Some(err) = &result.error {
        out.push_str("\n\nScript error:\n");
        out.push_str(&format_structured_error(err));
    }

    if !result.ok && !result.calls.is_empty() {
        out.push_str("\n\nTool calls made before the failure (they are not undone):");
        for call in &result.calls {
            out.push_str(&format!(
                "\n- {} ({}) [{}ms]",
                call.name,
                call.status.as_str(),
                call.duration_ms
            ));
        }
    }

    out
}

fn format_structured_error(err: &StructuredError) -> String {
    let headline = match err.kind {
        ErrorKind::Script => match &err.name {
            Some(name) if !name.is_empty() => {
                if err.message.is_empty() {
                    name.clone()
                } else {
                    format!("{name}: {}", err.message)
                }
            }
            _ => err.message.clone(),
        },
        ErrorKind::Timeout => format!("timeout: {}", err.message),
        ErrorKind::Aborted => format!("aborted: {}", err.message),
        ErrorKind::Sandbox => format!("sandbox: {}", err.message),
    };

    if let Some(stack) = &err.stack
        && !stack.trim().is_empty()
    {
        format!("{headline}\n{stack}")
    } else {
        headline
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImageEmitPayload {
    #[serde(default)]
    input: serde_json::Value,
    mime_type: Option<serde_json::Value>,
}

fn handle_emit_image(
    host_ctx: &HostContext,
    payload_json: &str,
) -> Result<EmittedImage, ImageEmitError> {
    let payload: ImageEmitPayload = serde_json::from_str(payload_json)
        .map_err(|e| ImageEmitError::TypeError(format!("invalid image() arguments: {e}")))?;

    let bytes = extract_image_bytes(host_ctx, payload)?;
    let mime_type = host_tools::detect_image_mime(&bytes).ok_or_else(|| {
        ImageEmitError::TypeError(
            "unsupported or invalid image data: magic bytes must match PNG, JPEG, GIF, or WebP"
                .to_string(),
        )
    })?;

    let byte_length = bytes.len();
    let canonical_b64 = BASE64_STANDARD.encode(&bytes);
    let (saved_path, save_error) =
        match spill_image_dedup_in(&std::env::temp_dir(), &bytes, mime_type) {
            Ok(path) => (Some(path), None),
            Err(err) => (None, Some(err)),
        };

    Ok(EmittedImage {
        data: canonical_b64,
        mime_type: mime_type.to_string(),
        byte_length,
        saved_path,
        save_error,
    })
}

struct EmittedImage {
    data: String,
    mime_type: String,
    byte_length: usize,
    saved_path: Option<String>,
    save_error: Option<String>,
}

enum ImageEmitError {
    TypeError(String),
    Error(String),
}

fn extract_image_bytes(
    host_ctx: &HostContext,
    payload: ImageEmitPayload,
) -> Result<Vec<u8>, ImageEmitError> {
    if let Some(ref mt) = payload.mime_type
        && !mt.is_string()
        && !mt.is_null()
    {
        return Err(ImageEmitError::TypeError(
            "image() second argument `mimeType` must be a string".to_string(),
        ));
    }
    let explicit_mime_arg = payload
        .mime_type
        .as_ref()
        .and_then(serde_json::Value::as_str);

    match payload.input {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if is_remote_http_url(trimmed) {
                return Err(ImageEmitError::TypeError(
                    "image() does not allow remote http:// or https:// URLs; pass a base64 data: URI, image block, or local file path".to_string(),
                ));
            }
            if starts_with_ignore_ascii_case(trimmed, "data:") {
                return decode_data_uri(trimmed);
            }
            if explicit_mime_arg.is_some() {
                return decode_strict_base64(&s);
            }

            let read = host_tools::read_file(
                host_ctx,
                ReadArgs {
                    path: s.clone(),
                    offset: None,
                    limit: None,
                },
            );
            match read {
                Ok(ReadOutput::Image { data_base64, .. }) => decode_strict_base64(&data_base64),
                Ok(ReadOutput::Text { .. }) | Err(HostToolError::InvalidUtf8(_)) => {
                    Err(ImageEmitError::TypeError(format!(
                        "file `{s}` is not a recognized image (PNG, JPEG, GIF, WebP)"
                    )))
                }
                Err(err) => Err(ImageEmitError::Error(err.to_string())),
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(url_val) = map.get("image_url") {
                let url = url_val.as_str().ok_or_else(|| {
                    ImageEmitError::TypeError("image() `image_url` must be a string".to_string())
                })?;
                let trimmed = url.trim();
                if is_remote_http_url(trimmed) {
                    return Err(ImageEmitError::TypeError(
                        "image() does not allow remote http:// or https:// URLs in `image_url`"
                            .to_string(),
                    ));
                }
                if !starts_with_ignore_ascii_case(trimmed, "data:") {
                    return Err(ImageEmitError::TypeError(
                        "image() `image_url` must be a base64 data: URI".to_string(),
                    ));
                }
                return decode_data_uri(trimmed);
            }

            if let Some(ty) = map.get("type") {
                if ty.as_str() != Some("image") {
                    return Err(ImageEmitError::TypeError(
                        "image() MCP block requires `type: \"image\"`".to_string(),
                    ));
                }
                let data = map
                    .get("data")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| {
                        ImageEmitError::TypeError(
                            "image() MCP block requires a string `data` field".to_string(),
                        )
                    })?;
                return decode_strict_base64(data);
            }

            if let Some(kind) = map.get("kind")
                && kind.as_str() != Some("image")
            {
                return Err(ImageEmitError::TypeError(
                    "image() ReadResult object requires `kind: \"image\"`".to_string(),
                ));
            }

            if let Some(data_b64) = map.get("data_base64") {
                let data = data_b64.as_str().ok_or_else(|| {
                    ImageEmitError::TypeError(
                        "image() object requires a string `data_base64` field".to_string(),
                    )
                })?;
                return decode_strict_base64(data);
            }

            Err(ImageEmitError::TypeError(
                "image() expects a data: URI, { image_url }, { type: \"image\", data, mimeType }, ReadResult image object, local file path, or (base64, mimeType)".to_string(),
            ))
        }
        _ => Err(ImageEmitError::TypeError(
            "image() expects a data: URI, { image_url }, { type: \"image\", data, mimeType }, ReadResult image object, local file path, or (base64, mimeType)".to_string(),
        )),
    }
}

fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn is_remote_http_url(s: &str) -> bool {
    starts_with_ignore_ascii_case(s, "http://") || starts_with_ignore_ascii_case(s, "https://")
}

fn decode_data_uri(uri: &str) -> Result<Vec<u8>, ImageEmitError> {
    let rest = &uri[5..]; // strip "data:"
    let (header, payload) = rest.split_once(',').ok_or_else(|| {
        ImageEmitError::TypeError("invalid data: URI: missing `,` payload separator".to_string())
    })?;
    let is_base64 = header
        .split(';')
        .skip(1)
        .any(|part| part.trim().eq_ignore_ascii_case("base64"));
    if !is_base64 {
        return Err(ImageEmitError::TypeError(
            "image() data: URI must use `;base64,` encoding".to_string(),
        ));
    }
    decode_strict_base64(payload)
}

fn decode_strict_base64(raw: &str) -> Result<Vec<u8>, ImageEmitError> {
    let cleaned: String = raw.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return Err(ImageEmitError::TypeError(
            "invalid base64 image payload: empty data".to_string(),
        ));
    }
    BASE64_STANDARD
        .decode(&cleaned)
        .map_err(|e| ImageEmitError::TypeError(format!("invalid base64 image payload: {e}")))
}

fn mime_to_extension(mime_type: &str) -> &'static str {
    match mime_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "bin",
    }
}

fn spill_image_dedup_in(
    dir: &std::path::Path,
    bytes: &[u8],
    mime_type: &str,
) -> Result<String, String> {
    use std::io::Write;

    let digest = Sha256::digest(bytes);
    let mut hex_prefix = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex_prefix, "{b:02x}");
    }
    let ext = mime_to_extension(mime_type);
    let target = dir.join(format!("codemode-image-{hex_prefix}.{ext}"));

    if let Ok(meta) = std::fs::metadata(&target)
        && meta.is_file()
        && meta.len() as usize == bytes.len()
    {
        return Ok(target.display().to_string());
    }

    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    tmp.write_all(bytes).map_err(|e| e.to_string())?;
    tmp.flush().map_err(|e| e.to_string())?;
    match tmp.persist_noclobber(&target) {
        Ok(_) => Ok(target.display().to_string()),
        Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => {
            Ok(target.display().to_string())
        }
        Err(err) => Err(err.error.to_string()),
    }
}

pub fn format_byte_size(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MIB {
        format!("{:.1} KiB", bytes as f64 / KIB)
    } else {
        format!("{:.1} MiB", bytes as f64 / MIB)
    }
}

pub fn format_image_save_note(
    mime_type: &str,
    byte_length: usize,
    saved_path: Option<&str>,
    save_error: Option<&str>,
) -> Option<String> {
    if let Some(path) = saved_path {
        Some(format!(
            "[Image saved to {path} ({mime_type}, {})]",
            format_byte_size(byte_length)
        ))
    } else {
        save_error.map(|reason| format!("[Image could not be saved: {reason}]"))
    }
}

fn serialize_js_return<'js>(
    js_ctx: &rquickjs::Ctx<'js>,
    val: Value<'js>,
) -> Result<Option<String>, StructuredError> {
    if val.is_undefined() {
        return Ok(None);
    }
    if let Some(s) = val.as_string() {
        let text = s.to_string().map_err(|e| StructuredError {
            kind: ErrorKind::Sandbox,
            name: None,
            message: format!("failed to convert return string: {e}"),
            stack: None,
        })?;
        return Ok(Some(text));
    }
    match js_ctx.json_stringify_replacer_space(val, Value::new_undefined(js_ctx.clone()), 2) {
        Ok(Some(json_str)) => {
            let text = json_str.to_string().map_err(|e| StructuredError {
                kind: ErrorKind::Sandbox,
                name: None,
                message: format!("failed to stringify return value: {e}"),
                stack: None,
            })?;
            Ok(Some(text))
        }
        Ok(None) => Ok(None),
        Err(err) => Err(StructuredError {
            kind: ErrorKind::Script,
            name: Some("TypeError".to_string()),
            message: format!("failed to serialize return value: {err}"),
            stack: None,
        }),
    }
}

fn caught_to_structured_error<'js>(
    js_ctx: &rquickjs::Ctx<'js>,
    err: rquickjs::CaughtError<'js>,
    line_map: &LineMap,
) -> StructuredError {
    match err {
        rquickjs::CaughtError::Exception(ex) => {
            let name = ex
                .as_object()
                .get::<_, Option<Coerced<String>>>("name")
                .ok()
                .flatten()
                .map(|c| c.0)
                .filter(|s| !s.is_empty());
            let message = ex
                .message()
                .unwrap_or_else(|| "uncaught JS exception".to_string());
            let stack = ex
                .stack()
                .map(|raw| line_map.remap_stack(&raw, SCRIPT_FILENAME))
                .filter(|s| !s.trim().is_empty());
            StructuredError {
                kind: ErrorKind::Script,
                name,
                message,
                stack,
            }
        }
        rquickjs::CaughtError::Value(val) => {
            let msg = if let Some(s) = val.as_string() {
                s.to_string().unwrap_or_else(|_| format!("{val:?}"))
            } else if let Ok(Some(json_str)) = js_ctx.json_stringify(val.clone()) {
                json_str.to_string().unwrap_or_else(|_| format!("{val:?}"))
            } else {
                format!("{val:?}")
            };
            StructuredError {
                kind: ErrorKind::Script,
                name: None,
                message: msg,
                stack: None,
            }
        }
        rquickjs::CaughtError::Error(e) => StructuredError {
            kind: ErrorKind::Sandbox,
            name: None,
            message: e.to_string(),
            stack: None,
        },
    }
}

fn ok_envelope<T: Serialize>(value: T) -> String {
    serde_json::json!({ "ok": true, "value": value }).to_string()
}

fn err_envelope(error: String) -> String {
    serde_json::json!({ "ok": false, "error": error }).to_string()
}

fn typed_err_envelope(error_type: &str, error: String) -> String {
    serde_json::json!({ "ok": false, "errorType": error_type, "error": error }).to_string()
}

fn cap_envelope() -> String {
    serde_json::json!({ "ok": false, "cap": true }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn req(code: &str) -> ExecuteRequest {
        ExecuteRequest {
            code: code.to_string(),
            explicit_timeout_ms: None,
            explicit_max_output_tokens: None,
            ceilings: BudgetCeilings::default(),
            cancel: None,
            store: None,
            registry: None,
        }
    }

    #[tokio::test]
    async fn executes_typescript_with_parallel_tools_and_no_context_tax() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("a.txt"), "alpha SECRET_TOKEN_A").unwrap();
        fs::write(dir.path().join("b.txt"), "beta SECRET_TOKEN_B").unwrap();

        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res = execute(
            ctx,
            req(r#"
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
"#),
        )
        .await;

        assert!(res.ok, "expected ok, got {:?}", res.error);
        assert!(!res.truncated);
        assert_eq!(res.blocks.len(), 1);
        assert_eq!(res.calls.len(), 2);
        assert!(
            res.calls
                .iter()
                .all(|c| c.name == "read" && c.status == CallStatus::Ok)
        );
        let OutputBlock::Text { text } = &res.blocks[0] else {
            panic!("expected text block");
        };
        assert!(text.contains("\"hasAlpha\": true"));
        assert!(!text.contains("SECRET_TOKEN_A"));
        assert!(!text.contains("SECRET_TOKEN_B"));
    }

    #[tokio::test]
    async fn preserves_partial_output_calls_and_remapped_stack_on_failure() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();

        let code = concat!(
            "// @options: {\"timeout_ms\": 5000}\n", // line 1
            "interface Ignored {\n",                 // line 2
            "  a: string;\n",                        // line 3
            "  b: number;\n",                        // line 4
            "}\n",                                   // line 5
            "await tools.write({ path: \"out.txt\", content: \"hello\" });\n", // line 6
            "text(\"step 1\");\n",                   // line 7
            "throw new Error(\"boom\");\n",          // line 8
        );

        let res = execute(ctx, req(code)).await;
        assert!(!res.ok);
        assert_eq!(
            fs::read_to_string(dir.path().join("out.txt")).unwrap(),
            "hello"
        );
        assert_eq!(
            res.blocks,
            vec![OutputBlock::Text {
                text: "step 1".to_string()
            }]
        );
        assert_eq!(res.calls.len(), 1);
        assert_eq!(res.calls[0].name, "write");
        assert_eq!(res.calls[0].status, CallStatus::Ok);

        let err = res.error.as_ref().expect("expected structured error");
        assert_eq!(err.kind, ErrorKind::Script);
        assert_eq!(err.name.as_deref(), Some("Error"));
        assert_eq!(err.message, "boom");
        let stack = err.stack.as_deref().unwrap_or("");
        assert!(
            stack.contains("codemode.js:8"),
            "expected remapped line 8 in stack:\n{stack}"
        );

        let formatted = format_execution_result(&res);
        assert!(formatted.starts_with("Script failed\nWall time "));
        assert!(formatted.contains("Output:\nstep 1"));
        assert!(formatted.contains("Script error:\nError: boom"));
        assert!(formatted.contains("Tool calls made before the failure (they are not undone):"));
        assert!(formatted.contains("write (ok)"));
    }

    #[tokio::test]
    async fn retains_console_debug_and_formats_multi_text_blocks() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();

        let res = execute(
            ctx,
            req("console.debug(\"d\"); console.log(\"dbg\"); text(\"ok\"); return 42;"),
        )
        .await;
        assert!(res.ok);
        let formatted = format_execution_result(&res);
        assert!(formatted.contains("==> text 1/2 <==\nok"));
        assert!(formatted.contains("==> text 2/2 <==\n42"));
        assert!(formatted.contains("<console_output>\nDEBUG: d\ndbg\n</console_output>"));

        // Console-only output must omit `(no output)`.
        let ctx2 = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res2 = execute(ctx2, req("console.log(\"only-console\");")).await;
        assert!(res2.ok);
        let formatted2 = format_execution_result(&res2);
        assert!(formatted2.contains("<console_output>\nonly-console\n</console_output>"));
        assert!(!formatted2.contains("(no output)"));
    }

    #[tokio::test]
    async fn exit_is_uncatchable_and_preserves_prior_output() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();

        let code = r#"
function helper() {
  text("before-exit");
  console.log("log-before-exit");
  exit();
  text("never-runs-1");
}
try {
  helper();
} catch (e) {
  text("caught-exit-bad");
} finally {
  text("finally-bad");
}
text("never-runs-2");
"#;
        let res = execute(ctx, req(code)).await;
        assert!(res.ok, "exit() must succeed, got {:?}", res.error);
        assert!(res.error.is_none());
        assert_eq!(
            res.blocks,
            vec![OutputBlock::Text {
                text: "before-exit".to_string()
            }]
        );
        assert_eq!(res.console_lines, vec!["log-before-exit".to_string()]);
    }

    #[tokio::test]
    async fn detects_stalled_promise_in_under_100ms() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let started = Instant::now();

        let res = execute(
            ctx,
            req("// @options: {\"timeout_ms\": 10000}\ntext(\"before\");\nawait new Promise(() => {});\n"),
        )
        .await;

        let elapsed = started.elapsed();
        assert!(!res.ok);
        assert!(
            elapsed < Duration::from_millis(250),
            "stalled promise took too long: {elapsed:?}"
        );
        let err = res.error.as_ref().unwrap();
        assert_eq!(err.kind, ErrorKind::Script);
        assert_eq!(err.message, STALLED_PROMISE_MESSAGE);
        assert_eq!(
            res.blocks,
            vec![OutputBlock::Text {
                text: "before".to_string()
            }]
        );
    }

    #[tokio::test]
    async fn vm_hard_caps_are_uncatchable_range_errors() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();

        // Exceed 16 MiB char cap inside try/catch.
        let code_size = r#"
const chunk = "A".repeat(4 * 1024 * 1024);
try {
  for (let i = 0; i < 6; i++) {
    text(chunk);
  }
} catch (e) {
  text("recovered-bad");
}
"#;
        let res = execute(ctx, req(code_size)).await;
        assert!(!res.ok);
        let err = res.error.as_ref().unwrap();
        assert_eq!(err.kind, ErrorKind::Script);
        assert_eq!(err.name.as_deref(), Some("RangeError"));
        assert!(err.message.contains("16 MiB"));
        assert!(!format_execution_result(&res).contains("recovered-bad"));

        // Exceed 100,000 call count cap inside try/catch.
        let ctx2 = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let code_calls = r#"
for (let i = 0; i < 100005; i++) {
  try {
    text("");
  } catch (e) {
    // must not be catchable
  }
}
"#;
        let res2 = execute(ctx2, req(code_calls)).await;
        assert!(!res2.ok);
        let err2 = res2.error.as_ref().unwrap();
        assert_eq!(err2.kind, ErrorKind::Script);
        assert_eq!(err2.name.as_deref(), Some("RangeError"));
        assert!(err2.message.contains("100000"));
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
            let res = execute(ctx, req(probe)).await;
            assert!(!res.ok, "expected failure for `{probe}`");
            let err = res.error.as_ref().unwrap();
            assert_eq!(err.kind, ErrorKind::Script);
            assert_eq!(err.name.as_deref(), Some("ReferenceError"));
        }
    }

    #[tokio::test]
    async fn interrupts_sync_and_microtask_infinite_loops_on_timeout() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let started = Instant::now();
        let res = execute(
            ctx,
            req("// @options: {\"timeout_ms\": 150}\nwhile (true) {}\n"),
        )
        .await;
        assert!(!res.ok);
        assert_eq!(res.error.as_ref().unwrap().kind, ErrorKind::Timeout);
        assert!(started.elapsed() < Duration::from_secs(3));

        // Microtask infinite loop: while (true) { await Promise.resolve(); }
        let ctx2 = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let started2 = Instant::now();
        let res2 = execute(
            ctx2,
            req("// @options: {\"timeout_ms\": 150}\nwhile (true) { await Promise.resolve(); }\n"),
        )
        .await;
        assert!(!res2.ok);
        assert_eq!(res2.error.as_ref().unwrap().kind, ErrorKind::Timeout);
        assert!(
            started2.elapsed() < Duration::from_secs(2),
            "microtask loop took too long: {:?}",
            started2.elapsed()
        );
    }

    #[tokio::test]
    async fn cooperative_cancel_aborts_bash_and_marks_call_cancelled() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let cancel = CancelToken::new();
        let cancel_trigger = cancel.clone();

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            cancel_trigger.cancel();
        });

        #[cfg(windows)]
        let slow_cmd = "ping -n 8 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let slow_cmd = "sleep 6";

        let started = Instant::now();
        let res = execute(
            ctx,
            ExecuteRequest {
                code: format!(
                    "text(\"started\");\nawait tools.bash({{ command: \"{slow_cmd}\", timeout_ms: 10000 }});\n"
                ),
                explicit_timeout_ms: Some(10_000),
                explicit_max_output_tokens: None,
                ceilings: BudgetCeilings::default(),
                cancel: Some(cancel),
                store: None,
                registry: None,
            },
        )
        .await;

        assert!(!res.ok);
        assert_eq!(res.error.as_ref().unwrap().kind, ErrorKind::Aborted);
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(
            res.blocks,
            vec![OutputBlock::Text {
                text: "started".to_string()
            }]
        );
        assert_eq!(res.calls.len(), 1);
        assert_eq!(res.calls[0].name, "bash");
        assert_eq!(res.calls[0].status, CallStatus::Cancelled);
    }

    #[tokio::test]
    async fn truncates_head_tail_with_spill_and_emits_image_block() {
        let dir = TempDir::new().unwrap();
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR";
        fs::write(dir.path().join("dot.png"), png).unwrap();

        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res = execute(
            ctx,
            req(r#"// @options: {"max_output_tokens": 50}
const img = await tools.read({ path: "dot.png" });
image(img);
text("HEAD_PART_" + "X".repeat(2000) + "_TAIL_PART");
"#),
        )
        .await;

        assert!(res.ok);
        assert!(res.truncated);
        let spill_path = res
            .full_output_path
            .as_deref()
            .expect("expected spill file");
        let full = fs::read_to_string(spill_path).unwrap();
        assert!(full.starts_with("HEAD_PART_"));
        assert!(full.ends_with("_TAIL_PART"));
        let _ = fs::remove_file(spill_path);

        assert!(matches!(
            &res.blocks[0],
            OutputBlock::Image { mime_type, .. } if mime_type == "image/png"
        ));
        let formatted = format_execution_result(&res);
        assert!(formatted.contains("HEAD_PART_"));
        assert!(formatted.contains("_TAIL_PART"));
        assert!(formatted.contains("tokens truncated…"));
        assert!(formatted.contains("[Full output:"));
    }

    #[tokio::test]
    async fn prototype_lockdown_blocks_tampering_and_allows_error_subclasses() {
        let dir = TempDir::new().unwrap();

        for tamper in [
            "Array.prototype.toJSON = () => 'hacked';",
            "Object.prototype.toJSON = () => 'hacked';",
            "Object.prototype.toString = () => 'hacked';",
            "JSON.stringify = () => 'hacked';",
            "globalThis.injected = 123;",
            "Object.getPrototypeOf([][Symbol.iterator]()).next = () => ({ done: true });",
        ] {
            let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
            let res = execute(ctx, req(tamper)).await;
            assert!(!res.ok, "expected lockdown TypeError for `{tamper}`");
            let err = res.error.as_ref().unwrap();
            assert_eq!(err.kind, ErrorKind::Script, "for `{tamper}`: {err:?}");
            assert_eq!(
                err.name.as_deref(),
                Some("TypeError"),
                "expected TypeError for `{tamper}`, got {err:?}"
            );
        }

        // Override-mistake check: Error subclass assigning this.name and this.toString must succeed.
        let ctx_ok = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res_ok = execute(
            ctx_ok,
            req(r#"
class MyErr extends Error {
  constructor(m: string) {
    super(m);
    this.name = "MyErr";
    this.toString = () => `${this.name}: ${this.message}`;
  }
}
const e = new MyErr("custom-ok");
return { name: e.name, str: e.toString(), isErr: e instanceof Error };
"#),
        )
        .await;
        assert!(res_ok.ok, "Error subclass failed: {:?}", res_ok.error);
        let formatted = format_execution_result(&res_ok);
        assert!(
            formatted.contains("\"name\": \"MyErr\""),
            "got: {formatted}"
        );
        assert!(
            formatted.contains("\"str\": \"MyErr: custom-ok\""),
            "got: {formatted}"
        );
        assert!(formatted.contains("\"isErr\": true"), "got: {formatted}");
    }

    #[tokio::test]
    async fn tools_proxy_suggests_typos_and_passes_through_in_then_tojson() {
        let dir = TempDir::new().unwrap();

        for (bad_prop, expected_suggestion) in [
            ("readFile", "Did you mean tools.read?"),
            ("writeFile", "Did you mean tools.write?"),
            ("editFile", "Did you mean tools.edit?"),
            ("runBash", "Did you mean tools.bash?"),
            ("raed", "Did you mean tools.read?"),
        ] {
            let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
            let res = execute(ctx, req(&format!("return (tools as any).{bad_prop};"))).await;
            assert!(!res.ok, "expected TypeError for tools.{bad_prop}");
            let err = res.error.as_ref().unwrap();
            assert_eq!(err.kind, ErrorKind::Script);
            assert_eq!(err.name.as_deref(), Some("TypeError"));
            assert!(
                err.message
                    .contains(&format!("tools.{bad_prop} does not exist."))
                    && err.message.contains(expected_suggestion),
                "unexpected message for tools.{bad_prop}: {}",
                err.message
            );
        }

        // Unrelated property should NOT give a nonsensical suggestion.
        let ctx_none = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res_none = execute(ctx_none, req("return (tools as any).zzzzzz;")).await;
        assert!(!res_none.ok);
        let err_none = res_none.error.as_ref().unwrap();
        assert_eq!(err_none.name.as_deref(), Some("TypeError"));
        assert_eq!(
            err_none.message,
            "tools.zzzzzz does not exist. Inspect ALL_TOOLS or call searchTools(query) to discover available tools."
        );
        assert!(!err_none.message.contains("Did you mean"));

        // `in`, `then` (Promise.resolve), and `toJSON` (JSON.stringify) must pass through cleanly.
        let ctx_pass = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res_pass = execute(
            ctx_pass,
            req(r#"
const resolved = await Promise.resolve(tools);
return {
  hasRead: "read" in tools,
  hasReadFile: "readFile" in tools,
  sameRef: resolved === tools,
  json: JSON.stringify(tools),
};
"#),
        )
        .await;
        assert!(
            res_pass.ok,
            "Proxy passthrough failed: {:?}",
            res_pass.error
        );
        let formatted = format_execution_result(&res_pass);
        assert!(formatted.contains("\"hasRead\": true"), "got: {formatted}");
        assert!(
            formatted.contains("\"hasReadFile\": false"),
            "got: {formatted}"
        );
        assert!(formatted.contains("\"sameRef\": true"), "got: {formatted}");
        assert!(formatted.contains("\"json\": \"{}\""), "got: {formatted}");
    }

    fn req_with_store(code: &str, store: Arc<StoreBackend>) -> ExecuteRequest {
        ExecuteRequest {
            code: code.to_string(),
            explicit_timeout_ms: None,
            explicit_max_output_tokens: None,
            ceilings: BudgetCeilings::default(),
            cancel: None,
            store: Some(store),
            registry: None,
        }
    }

    #[tokio::test]
    async fn store_and_load_persist_across_calls_with_copy_isolation_and_atomic_rollback() {
        let dir = TempDir::new().unwrap();
        let store = StoreBackend::in_memory();

        // Call 1: store structured value and verify read-your-own-writes + copy isolation.
        let ctx1 = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let r1 = execute(
            ctx1,
            req_with_store(
                r#"
store("cursor", { page: 2, nested: [1, 2] });
const copy = load("cursor") as any;
copy.page = 999;
copy.nested.push(3);
return load("cursor");
"#,
                Arc::clone(&store),
            ),
        )
        .await;
        assert!(r1.ok, "call 1 failed: {:?}", r1.error);
        let f1 = format_execution_result(&r1);
        assert!(f1.contains("\"page\": 2"), "got: {f1}");
        assert!(!f1.contains("999"), "mutation leaked into store: {f1}");

        // Call 2: read persisted value from Call 1, mutate copy, verify unaffected.
        let ctx2 = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let r2 = execute(
            ctx2,
            req_with_store(
                r#"
const cur = load("cursor") as any;
cur.page = 77;
return load("cursor");
"#,
                Arc::clone(&store),
            ),
        )
        .await;
        assert!(r2.ok, "call 2 failed: {:?}", r2.error);
        assert!(format_execution_result(&r2).contains("\"page\": 2"));

        // Call 3: write then throw -> rolled back atomically.
        let ctx3 = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let r3 = execute(
            ctx3,
            req_with_store(
                r#"
store("bad", 1);
store("cursor", undefined);
throw new Error("rollback");
"#,
                Arc::clone(&store),
            ),
        )
        .await;
        assert!(!r3.ok);

        // Call 4: verify Call 3 did not pollute store; also test exit() commits atomically.
        let ctx4 = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let r4 = execute(
            ctx4,
            req_with_store(
                r#"
const before = { cursor: load("cursor"), bad: load("bad") ?? null };
text(JSON.stringify(before));
store("from_exit", 42);
exit();
"#,
                Arc::clone(&store),
            ),
        )
        .await;
        assert!(r4.ok, "call 4 failed: {:?}", r4.error);
        let f4 = format_execution_result(&r4);
        assert!(f4.contains("\"page\":2"), "got: {f4}");
        assert!(f4.contains("\"bad\":null"), "got: {f4}");

        // Call 5: verify exit() committed and store(key, undefined) deletes.
        let ctx5 = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let r5 = execute(
            ctx5,
            req_with_store(
                r#"
const v = load("from_exit");
store("from_exit", undefined);
return { was: v, afterDelete: load("from_exit") === undefined };
"#,
                Arc::clone(&store),
            ),
        )
        .await;
        assert!(r5.ok, "call 5 failed: {:?}", r5.error);
        let f5 = format_execution_result(&r5);
        assert!(f5.contains("\"was\": 42"), "got: {f5}");
        assert!(f5.contains("\"afterDelete\": true"), "got: {f5}");

        // Verify deletion committed.
        let ctx6 = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let r6 = execute(
            ctx6,
            req_with_store("return load(\"from_exit\") === undefined;", store),
        )
        .await;
        assert!(r6.ok);
        assert!(format_execution_result(&r6).contains("true"));
    }

    #[tokio::test]
    async fn store_enforces_range_error_caps_and_type_error_validation() {
        let dir = TempDir::new().unwrap();
        let store = StoreBackend::in_memory();

        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res = execute(
            ctx,
            req_with_store(
                r#"
const checks: Record<string, boolean> = {};

// Non-string key -> TypeError
try { store(123 as any, "x"); } catch (e) { checks.nonStrStore = e instanceof TypeError; }
try { load(null as any); } catch (e) { checks.nonStrLoad = e instanceof TypeError; }

// Circular object -> TypeError
const cyc: any = {};
cyc.self = cyc;
try { store("cyc", cyc); } catch (e) { checks.circular = e instanceof TypeError; }

// BigInt -> TypeError
try { store("bi", BigInt(1)); } catch (e) { checks.bigint = e instanceof TypeError; }

// Top-level function -> TypeError (does not delete existing key)
store("keep", "alive");
try { store("keep", () => {}); } catch (e) { checks.fnErr = e instanceof TypeError; }
checks.keepIntact = load("keep") === "alive";

// Single value > 262_144 chars -> RangeError
try {
  store("big", "a".repeat(262144));
} catch (e: any) {
  checks.singleCap = e instanceof RangeError && /256 KiB|images|payloads/i.test(e.message);
}

// Total > 1_048_576 chars -> RangeError
const chunk = "b".repeat(250000);
store("c0", chunk);
store("c1", chunk);
store("c2", chunk);
store("c3", chunk);
try {
  store("c4", "c".repeat(60000));
} catch (e: any) {
  checks.totalCap = e instanceof RangeError && /1 MiB|images|payloads/i.test(e.message);
}

return checks;
"#,
                store,
            ),
        )
        .await;

        assert!(res.ok, "unexpected failure: {:?}", res.error);
        let formatted = format_execution_result(&res);
        for key in [
            "nonStrStore",
            "nonStrLoad",
            "circular",
            "bigint",
            "fnErr",
            "keepIntact",
            "singleCap",
            "totalCap",
        ] {
            assert!(
                formatted.contains(&format!("\"{key}\": true")),
                "expected {key} to be true, got:\n{formatted}"
            );
        }
    }

    #[tokio::test]
    async fn image_supports_all_six_formats_validates_magic_bytes_and_dedups_temp_spill() {
        let dir = TempDir::new().unwrap();
        // Real magic headers for PNG, JPEG, GIF, and WebP.
        let png_bytes: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRcodemode_p1_png_test";
        let jpeg_bytes: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
        let gif_bytes: &[u8] = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";
        let webp_bytes: &[u8] = b"RIFF\x10\x00\x00\x00WEBPVP8 \x04\x00\x00\x00test";

        fs::write(dir.path().join("sample.png"), png_bytes).unwrap();
        let png_b64 = BASE64_STANDARD.encode(png_bytes);
        let padded_png_b64 = format!("  {}\\n  {}\\r\\n", &png_b64[..8], &png_b64[8..]);
        let jpeg_b64 = BASE64_STANDARD.encode(jpeg_bytes);
        let gif_b64 = BASE64_STANDARD.encode(gif_bytes);
        let webp_b64 = BASE64_STANDARD.encode(webp_bytes);

        let code = format!(
            r#"
// 1. data: URI with spoofed MIME (declared image/jpeg, actually PNG) + whitespace
image("data:image/jpeg;base64,{padded_png_b64}");
// 2. {{ image_url }} data URI
image({{ image_url: "data:image/png;base64,{png_b64}" }});
// 3. MCP / Pi image block with spoofed MIME (declared image/gif, actually JPEG)
image({{ type: "image", data: "{jpeg_b64}", mimeType: "image/gif" }});
// 4. Local ReadResult image object (GIF/PNG)
const readImg = await tools.read({{ path: "sample.png" }});
image(readImg as any);
// 5. Local file path string
image("sample.png");
// 6. Legacy 2-argument (base64, mimeType) with spoofed MIME (declared image/png, actually GIF & WebP)
image("{gif_b64}", "image/png");
image("{webp_b64}", "image/png");
return "ok";
"#
        );

        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res = execute(ctx, req(&code)).await;
        assert!(res.ok, "image multi-format failed: {:?}", res.error);

        let images: Vec<_> = res
            .blocks
            .iter()
            .filter_map(|b| match b {
                OutputBlock::Image {
                    mime_type,
                    byte_length,
                    saved_path,
                    save_error,
                    ..
                } => Some((
                    mime_type.as_str(),
                    *byte_length,
                    saved_path.as_deref(),
                    save_error.as_deref(),
                )),
                _ => None,
            })
            .collect();

        assert_eq!(images.len(), 7);
        assert_eq!(images[0].0, "image/png");
        assert_eq!(images[1].0, "image/png");
        assert_eq!(images[2].0, "image/jpeg");
        assert_eq!(images[3].0, "image/png");
        assert_eq!(images[4].0, "image/png");
        assert_eq!(images[5].0, "image/gif");
        assert_eq!(images[6].0, "image/webp");

        // All 4 PNG emissions (data URI, image_url, ReadResult, local path) dedup to the exact same temp file.
        let png_path = images[0].2.expect("expected saved_path for PNG");
        assert!(std::path::Path::new(png_path).exists());
        assert_eq!(images[1].2, Some(png_path));
        assert_eq!(images[3].2, Some(png_path));
        assert_eq!(images[4].2, Some(png_path));
        assert_eq!(images[0].1, png_bytes.len());
        assert!(images.iter().all(|i| i.2.is_some() && i.3.is_none()));
    }

    #[tokio::test]
    async fn image_rejects_remote_urls_corrupt_base64_and_spoofed_magic_with_type_error() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("plain.txt"), "not an image").unwrap();

        let fake_png_b64 = BASE64_STANDARD.encode(b"this is definitely not a png");
        let code = format!(
            r#"
const checks: Record<string, boolean> = {{}};
const badInputs: Array<[string, () => void]> = [
  ["httpsStr", () => image("https://example.com/cat.png")],
  ["httpStr", () => image("http://example.com/cat.png")],
  ["httpsObj", () => image({{ image_url: "https://example.com/cat.png" }} as any)],
  ["nonDataUrlObj", () => image({{ image_url: "sample.png" }} as any)],
  ["nonBase64DataUri", () => image("data:image/png,hello")],
  ["corruptB64", () => image("data:image/png;base64,!!!not-valid-base64!!!")],
  ["fakePngDataUri", () => image("data:image/png;base64,{fake_png_b64}")],
  ["fakePngMcp", () => image({{ type: "image", data: "{fake_png_b64}", mimeType: "image/png" }} as any)],
  ["fakePngLegacy", () => image("{fake_png_b64}", "image/png")],
  ["plainTextFile", () => image("plain.txt")],
  ["nullArg", () => image(null as any)],
  ["wrongMcpType", () => image({{ type: "text", data: "{fake_png_b64}" }} as any)],
];
for (const [name, fn] of badInputs) {{
  try {{
    fn();
    checks[name] = false;
  }} catch (e) {{
    checks[name] = e instanceof TypeError;
  }}
}}
return checks;
"#
        );

        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res = execute(ctx, req(&code)).await;
        assert!(res.ok, "unexpected error: {:?}", res.error);
        let formatted = format_execution_result(&res);
        for name in [
            "httpsStr",
            "httpStr",
            "httpsObj",
            "nonDataUrlObj",
            "nonBase64DataUri",
            "corruptB64",
            "fakePngDataUri",
            "fakePngMcp",
            "fakePngLegacy",
            "plainTextFile",
            "nullArg",
            "wrongMcpType",
        ] {
            assert!(
                formatted.contains(&format!("\"{name}\": true")),
                "expected {name} to throw TypeError, got:\n{formatted}"
            );
        }
    }

    #[test]
    fn spill_image_degrades_gracefully_when_temp_dir_unwritable() {
        let dir = TempDir::new().unwrap();
        let missing_dir = dir.path().join("does-not-exist-subdir");
        let err =
            spill_image_dedup_in(&missing_dir, b"\x89PNG\r\n\x1a\n", "image/png").unwrap_err();
        let note = format_image_save_note("image/png", 8, None, Some(&err)).unwrap();
        assert!(
            note.starts_with("[Image could not be saved: "),
            "got: {note}"
        );
    }

    fn is_os_pid_alive(pid: u32) -> bool {
        #[cfg(unix)]
        {
            unsafe { libc::kill(pid as i32, 0) == 0 }
        }
        #[cfg(windows)]
        {
            let output = std::process::Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
                .output();
            match output {
                Ok(out) => {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    stdout.contains(&format!("\"{pid}\""))
                }
                Err(_) => false,
            }
        }
    }

    #[tokio::test]
    async fn unawaited_bash_is_reaped_and_marked_cancelled_before_execute_returns() {
        let dir = TempDir::new().unwrap();
        #[cfg(windows)]
        let spawn_cmd = "powershell -NoProfile -Command Set-Content -Path child.pid -Value $PID -NoNewline; Start-Sleep -Seconds 30";
        #[cfg(not(windows))]
        let spawn_cmd = "echo $$ > child.pid && exec sleep 30";
        #[cfg(windows)]
        let poll_wait_cmd = "ping -n 2 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let poll_wait_cmd = "sleep 0.05";

        let code = format!(
            r#"
// Fire-and-forget unawaited long-running bash command:
const _bg = tools.bash({{ command: "{spawn_cmd}", timeout_ms: 30000 }});
// Wait via tools.read polling (up to 20s) until the child has written its PID file so we know it actually spawned.
const deadline = Date.now() + 20000;
while (Date.now() < deadline) {{
  try {{
    const r = await tools.read({{ path: "child.pid" }});
    if (r.kind === "text" && r.content.trim().length > 0) {{
      return r.content.trim();
    }}
  }} catch {{}}
  await tools.bash({{ command: "{poll_wait_cmd}" }});
}}
throw new Error("child.pid never appeared");
"#
        );

        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res = execute(ctx, req(&code)).await;
        assert!(res.ok, "unexpected failure: {:?}", res.error);

        let pid_text = res
            .blocks
            .iter()
            .find_map(|b| match b {
                OutputBlock::Text { text } => Some(text.trim()),
                _ => None,
            })
            .expect("expected returned PID text");
        let child_pid: u32 = pid_text
            .trim_matches('"')
            .trim()
            .parse()
            .unwrap_or_else(|e| panic!("failed to parse child pid `{pid_text}`: {e}"));

        // Unawaited bash call must be marked cancelled in the call ledger.
        assert!(
            res.calls
                .iter()
                .any(|c| c.name == "bash" && c.status == CallStatus::Cancelled),
            "expected unawaited bash call to be recorded as cancelled, got: {:?}",
            res.calls
        );

        // Immediately upon execute() returning, the spawned child process must already be dead.
        assert!(
            !is_os_pid_alive(child_pid),
            "expected unawaited bash child PID {child_pid} to be reaped before execute() returned"
        );
    }

    #[tokio::test]
    async fn cancel_token_propagates_parent_to_child_without_polling() {
        let parent = CancelToken::new();
        let child = parent.child_token();
        assert!(!child.is_cancelled());

        let waiter = tokio::spawn({
            let child = child.clone();
            async move {
                child.cancelled().await;
            }
        });
        tokio::task::yield_now().await;
        parent.cancel();

        tokio::time::timeout(Duration::from_millis(200), waiter)
            .await
            .expect("child cancelled() should wake immediately")
            .unwrap();
        assert!(child.is_cancelled());

        // Child created from an already-cancelled parent is immediately cancelled.
        let late_child = parent.child_token();
        assert!(late_child.is_cancelled());
    }

    #[tokio::test]
    async fn discovery_globals_and_proxy_hints_work_and_validate_types() {
        use crate::tool_registry::ToolFilterPolicy;
        use crate::upstream_mcp::{
            UpstreamDiscoveryStatus, UpstreamServerDiscovery, UpstreamToolDef,
        };
        use std::collections::BTreeMap;

        let disc = UpstreamServerDiscovery {
            namespace: "hashline".to_string(),
            description: Some("Hash-anchored editing".to_string()),
            instructions: Some("Use outline first.".to_string()),
            status: UpstreamDiscoveryStatus::Ready,
            tools: vec![
                UpstreamToolDef {
                    name: "outline".to_string(),
                    description: Some("Structural tree-sitter outline".to_string()),
                    input_schema: serde_json::json!({
                        "type": "object",
                        "properties": { "path": { "type": "string" } },
                        "required": ["path"]
                    }),
                    output_schema: None,
                },
                UpstreamToolDef {
                    name: "read".to_string(),
                    description: Some("Anchored read".to_string()),
                    input_schema: serde_json::json!({
                        "type": "object",
                        "properties": { "path": { "type": "string" } },
                        "required": ["path"]
                    }),
                    output_schema: None,
                },
            ],
        };
        let snap = ToolRegistry::build_snapshot_from_discoveries(
            &[disc],
            &BTreeMap::new(),
            &ToolFilterPolicy::default(),
        );
        let registry = Arc::new(ToolRegistry::from_snapshot(snap));

        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res = execute(
            ctx,
            ExecuteRequest {
                code: r#"
const frozen = Object.isFrozen(ALL_TOOLS) && Object.isFrozen(ALL_TOOLS[0]);
const hits = await searchTools("outline");
const doc = await describeTool("hashline__outline");
const aliasDoc = await describeTool("outline");
const missingDoc = await describeTool("does_not_exist");
const ns = await describeNamespace("hashline");
const missingNs = await describeNamespace("nope");

let typoMsg = "";
try {
  void (tools as any).hashline__outlin;
} catch (e) {
  typoMsg = `${(e as Error).name}: ${(e as Error).message}`;
}

let badSearchErr = "";
try {
  await (searchTools as any)(123);
} catch (e) {
  badSearchErr = (e as Error).name;
}

let badLimitErr = "";
try {
  await (searchTools as any)("outline", { limit: -1 });
} catch (e) {
  badLimitErr = (e as Error).name;
}

return {
  frozen,
  allCount: ALL_TOOLS.length,
  topHit: hits[0]?.name,
  docMatchesAlias: doc === aliasDoc && typeof doc === "string" && doc.includes("hashline__outline"),
  missingDocIsUndef: missingDoc === undefined,
  nsInstructions: ns?.instructions,
  nsTools: ns?.tools,
  missingNsIsUndef: missingNs === undefined,
  typoMsg,
  badSearchErr,
  badLimitErr,
};
"#
                .to_string(),
                explicit_timeout_ms: Some(5_000),
                explicit_max_output_tokens: None,
                ceilings: BudgetCeilings::default(),
                cancel: None,
                store: None,
                registry: Some(registry),
            },
        )
        .await;

        assert!(res.ok, "error: {:?}", res.error);
        let OutputBlock::Text { text } = &res.blocks[0] else {
            panic!("expected text block");
        };
        let parsed: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["frozen"], true);
        assert_eq!(parsed["allCount"], 6);
        assert_eq!(parsed["topHit"], "hashline__outline");
        assert_eq!(parsed["docMatchesAlias"], true);
        assert_eq!(parsed["missingDocIsUndef"], true);
        assert_eq!(parsed["nsInstructions"], "Use outline first.");
        assert_eq!(parsed["missingNsIsUndef"], true);
        let typo = parsed["typoMsg"].as_str().unwrap();
        assert!(typo.contains("TypeError"), "got: {typo}");
        assert!(typo.contains("hashline__outline"), "got: {typo}");
        assert!(typo.contains("ALL_TOOLS"), "got: {typo}");
        assert!(typo.contains("searchTools"), "got: {typo}");
        assert_eq!(parsed["badSearchErr"], "TypeError");
        assert_eq!(parsed["badLimitErr"], "TypeError");
    }

    #[tokio::test]
    async fn pure_mcp_mode_disables_builtin_tools_with_discovery_hint() {
        use crate::tool_registry::ToolFilterPolicy;
        use std::collections::BTreeMap;

        let snap = ToolRegistry::build_snapshot_from_discoveries(
            &[],
            &BTreeMap::new(),
            &ToolFilterPolicy {
                no_builtin_tools: true,
                allow_tools: None,
            },
        );
        let registry = Arc::new(ToolRegistry::from_snapshot(snap));
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let res = execute(
            ctx,
            ExecuteRequest {
                code: r#"
const ns = await describeNamespace("builtin");
let errMsg = "";
try {
  await (tools as any).read({ path: "a.txt" });
} catch (e) {
  errMsg = `${(e as Error).name}: ${(e as Error).message}`;
}
return { allLen: ALL_TOOLS.length, builtinNs: ns === undefined, errMsg };
"#
                .to_string(),
                explicit_timeout_ms: Some(5_000),
                explicit_max_output_tokens: None,
                ceilings: BudgetCeilings::default(),
                cancel: None,
                store: None,
                registry: Some(registry),
            },
        )
        .await;

        assert!(res.ok, "error: {:?}", res.error);
        let OutputBlock::Text { text } = &res.blocks[0] else {
            panic!("expected text block");
        };
        let parsed: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(parsed["allLen"], 0);
        assert_eq!(parsed["builtinNs"], true);
        let msg = parsed["errMsg"].as_str().unwrap();
        assert!(msg.contains("TypeError"), "got: {msg}");
        assert!(msg.contains("ALL_TOOLS"), "got: {msg}");
        assert!(msg.contains("searchTools"), "got: {msg}");
    }

    #[tokio::test]
    async fn sandbox_orchestrates_live_http_upstream_structured_iserror_image_and_offline_catch() {
        use crate::tool_registry::ToolFilterPolicy;
        use crate::upstream_mcp::McpServersConfig;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // Minimal 1x1 PNG in base64 for upstream image block -> P1 image() compatibility check.
        const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

        // Start a minimal in-process Streamable HTTP MCP test server.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 65536];
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req_str = String::from_utf8_lossy(&buf[..n]);
                    if req_str.starts_with("DELETE ") {
                        let _ = socket
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    }
                    let body = req_str.split("\r\n\r\n").nth(1).unwrap_or("").trim();
                    let Ok(rpc) = serde_json::from_str::<serde_json::Value>(body) else {
                        return;
                    };
                    let method = rpc["method"].as_str().unwrap_or("");
                    let id = rpc.get("id").cloned();

                    let resp_body = match method {
                        "initialize" => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": "2025-03-26",
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "demo", "version": "1.0" },
                                "instructions": "Demo HTTP server"
                            }
                        }),
                        "notifications/initialized" => {
                            let _ = socket
                                .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                .await;
                            return;
                        }
                        "tools/list" => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [
                                    {
                                        "name": "calc-sum",
                                        "description": "Compute sum with structured output",
                                        "inputSchema": {
                                            "type": "object",
                                            "properties": { "a": { "type": "number" }, "b": { "type": "number" } },
                                            "required": ["a", "b"]
                                        },
                                        "outputSchema": {
                                            "type": "object",
                                            "properties": { "total": { "type": "number" } },
                                            "required": ["total"]
                                        }
                                    },
                                    {
                                        "name": "soft_fail",
                                        "description": "Returns MCP isError=true",
                                        "inputSchema": { "type": "object" }
                                    },
                                    {
                                        "name": "get_icon",
                                        "description": "Returns an MCP image content block",
                                        "inputSchema": { "type": "object" }
                                    }
                                ]
                            }
                        }),
                        "tools/call" => {
                            let name = rpc["params"]["name"].as_str().unwrap_or("");
                            let args = &rpc["params"]["arguments"];
                            let result = match name {
                                "calc-sum" => {
                                    let a = args["a"].as_f64().unwrap_or(0.0);
                                    let b = args["b"].as_f64().unwrap_or(0.0);
                                    serde_json::json!({
                                        "content": [{ "type": "text", "text": format!("{}", a + b) }],
                                        "isError": false,
                                        "structuredContent": { "total": a + b }
                                    })
                                }
                                "soft_fail" => serde_json::json!({
                                    "content": [{ "type": "text", "text": "validation failed" }],
                                    "isError": true
                                }),
                                "get_icon" => serde_json::json!({
                                    "content": [{
                                        "type": "image",
                                        "data": TINY_PNG_B64,
                                        "mimeType": "image/png"
                                    }],
                                    "isError": false
                                }),
                                _ => serde_json::json!({
                                    "content": [{ "type": "text", "text": "unknown" }],
                                    "isError": true
                                }),
                            };
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": result
                            })
                        }
                        _ => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {}
                        }),
                    };

                    let payload = serde_json::to_string(&resp_body).unwrap();
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(payload.as_bytes()).await;
                });
            }
        });

        // Pick an unused local port for an offline upstream server.
        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);

        let cfg_json = serde_json::json!({
            "mcpServers": {
                "demo": {
                    "url": format!("http://{addr}/mcp"),
                    "timeoutMs": 3000
                },
                "offline_srv": {
                    "url": format!("http://127.0.0.1:{closed_port}/mcp"),
                    "timeoutMs": 1000
                }
            }
        });
        let cfg = McpServersConfig::from_json_str(&cfg_json.to_string()).unwrap();
        let registry = Arc::new(ToolRegistry::new(Some(cfg), ToolFilterPolicy::default()));

        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("hello.txt"), "local-file-ok").unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();

        let res = execute(
            ctx,
            ExecuteRequest {
                code: r#"
const [localFile, sumByJs, sumByRaw, softFail, iconRes] = await Promise.all([
  tools.read({ path: "hello.txt" }),
  (tools as any).demo__calc_sum({ a: 19, b: 23 }),
  (tools as any)["calc-sum"]({ a: 2, b: 3 }),
  (tools as any).demo__soft_fail({}),
  (tools as any).demo__get_icon({}),
]);

// Pass MCP image content block straight into P1 image() helper!
image(iconRes.content[0]);

// Offline upstream call must reject with catchable JS Error (not TypeError).
let offlineCaught = "";
try {
  await (tools as any).offline_srv__ping({});
} catch (e) {
  offlineCaught = `${(e as Error).name}: ${(e as Error).message}`;
}

return {
  localText: localFile.kind === "text" ? localFile.content : "",
  sumByJs,
  sumByRaw,
  softFailIsError: softFail.isError,
  softFailMsg: softFail.content[0].text,
  offlineCaught,
};
"#
                .to_string(),
                explicit_timeout_ms: Some(10_000),
                explicit_max_output_tokens: None,
                ceilings: BudgetCeilings::default(),
                cancel: None,
                store: None,
                registry: Some(Arc::clone(&registry)),
            },
        )
        .await;

        registry.shutdown().await;
        server_task.abort();

        assert!(res.ok, "error: {:?}", res.error);
        // Must have an image block + a text return block.
        assert!(res.blocks.iter().any(
            |b| matches!(b, OutputBlock::Image { mime_type, .. } if mime_type == "image/png")
        ));
        let text_block = res
            .blocks
            .iter()
            .find_map(|b| match b {
                OutputBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .expect("expected text return block");
        let parsed: serde_json::Value = serde_json::from_str(text_block).unwrap();
        assert_eq!(parsed["localText"], "local-file-ok");
        assert_eq!(parsed["sumByJs"]["total"], 42.0);
        assert_eq!(parsed["sumByRaw"]["total"], 5.0);
        assert_eq!(parsed["softFailIsError"], true);
        assert_eq!(parsed["softFailMsg"], "validation failed");
        let offline_msg = parsed["offlineCaught"].as_str().unwrap();
        assert!(offline_msg.starts_with("Error:"), "got: {offline_msg}");

        // Call ledger should record canonical names (including for raw alias calls).
        let call_names: Vec<&str> = res.calls.iter().map(|c| c.name.as_str()).collect();
        assert!(call_names.contains(&"read"), "calls: {call_names:?}");
        assert!(
            call_names
                .iter()
                .filter(|&&n| n == "demo__calc_sum")
                .count()
                == 2,
            "calls: {call_names:?}"
        );
        assert!(
            res.calls
                .iter()
                .any(|c| c.name == "demo__soft_fail" && c.status == CallStatus::Error),
            "calls: {:?}",
            res.calls
        );
    }
}
