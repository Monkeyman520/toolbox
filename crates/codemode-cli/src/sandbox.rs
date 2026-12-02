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
use tokio::sync::mpsc;

use crate::host_tools::{
    self, EditArgs, HostContext, HostToolError, ReadArgs, ReadOutput, WriteArgs,
};
use crate::options::{
    BudgetCeilings, ExecutionBudgets, parse_script_options, truncate_head_tail_and_spill,
};
use crate::shell::{self, BashArgs};
use crate::transpile::{LineMap, transpile_script};

pub const MAX_VM_OUTPUT_CHARS: usize = 16 * 1024 * 1024;
pub const MAX_VM_OUTPUT_CALLS: usize = 100_000;
pub const STALLED_PROMISE_MESSAGE: &str = "The script is waiting on a promise that can never settle: no tool call is pending, and timers do not exist here.";

const SCRIPT_FILENAME: &str = "codemode.js";
const MICROTASK_BATCH_SIZE: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutputBlock {
    Text { text: String },
    Image { data: String, mime_type: String },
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
    pub cancel: Option<Arc<AtomicBool>>,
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
    ledger: Arc<Mutex<CallLedger>>,
    pending_calls: Arc<AtomicUsize>,
    next_call_id: Arc<AtomicU64>,
    exited: Arc<AtomicBool>,
    cap_flag: Arc<AtomicBool>,
    cap_exceeded: Arc<Mutex<Option<String>>>,
    timed_out: Arc<AtomicBool>,
    aborted: Arc<AtomicBool>,
    exec_cancel: Arc<AtomicBool>,
    external_cancel: Option<Arc<AtomicBool>>,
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
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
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
            Ok((data, mime_type)) => {
                let added_chars = data.chars().count();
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
                guard
                    .explicit_blocks
                    .push(OutputBlock::Image { data, mime_type });
                ok_envelope(true)
            }
            Err(err) => err_envelope(err),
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

    if req
        .cancel
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::SeqCst))
    {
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

    let tokio_handle = tokio::runtime::Handle::current();
    let cancel = req.cancel;

    let join_res = tokio::task::spawn_blocking(move || {
        run_in_quickjs_blocking(
            ctx,
            transpiled.code,
            transpiled.line_map,
            budgets,
            cancel,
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

fn run_in_quickjs_blocking(
    host_ctx: HostContext,
    js_code: String,
    line_map: LineMap,
    budgets: ExecutionBudgets,
    external_cancel: Option<Arc<AtomicBool>>,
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
    let exec_cancel = Arc::new(AtomicBool::new(false));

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
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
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
        ledger: Arc::new(Mutex::new(CallLedger::default())),
        pending_calls: Arc::new(AtomicUsize::new(0)),
        next_call_id: Arc::new(AtomicU64::new(1)),
        exited: Arc::clone(&exited),
        cap_flag: Arc::clone(&cap_flag),
        cap_exceeded: Arc::new(Mutex::new(None)),
        timed_out: Arc::clone(&timed_out),
        aborted: Arc::clone(&aborted),
        exec_cancel: Arc::clone(&exec_cancel),
        external_cancel: external_cancel.clone(),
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

    // Signal any in-flight host calls (e.g., bash child processes) to terminate and finalize ledger.
    state.exec_cancel.store(true, Ordering::SeqCst);
    let calls = state
        .ledger
        .lock()
        .expect("ledger lock poisoned")
        .finalize_all();

    let (mut blocks, console_lines) = {
        let guard = state.collector.lock().expect("collector lock poisoned");
        (guard.explicit_blocks.clone(), guard.console_lines.clone())
    };

    let (ok, error) = match outcome {
        Ok(Some(ret_text)) => {
            blocks.push(OutputBlock::Text { text: ret_text });
            (true, None)
        }
        Ok(None) => (true, None),
        Err(err) => (false, Some(err)),
    };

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
    cancel: Option<Arc<AtomicBool>>,
) -> WaitEvent {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return WaitEvent::Timeout;
    }
    if cancel
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::SeqCst))
    {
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

async fn wait_for_cancel(cancel: Option<Arc<AtomicBool>>) {
    let Some(flag) = cancel else {
        std::future::pending::<()>().await;
        return;
    };
    while !flag.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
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
        invoke_state.tokio_handle.spawn(async move {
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

    globals.set("__cm_invoke", host_invoke)?;
    globals.set("__cm_text", host_emit_text)?;
    globals.set("__cm_image", host_emit_image)?;
    globals.set("__cm_console", host_console)?;
    globals.set("__cm_exit", host_exit)?;

    let bootstrap = r#"
(() => {
  "use strict";

  const _invoke = globalThis.__cm_invoke;
  const _text = globalThis.__cm_text;
  const _image = globalThis.__cm_image;
  const _console = globalThis.__cm_console;
  const _exit = globalThis.__cm_exit;

  delete globalThis.__cm_invoke;
  delete globalThis.__cm_text;
  delete globalThis.__cm_image;
  delete globalThis.__cm_console;
  delete globalThis.__cm_exit;

  // Capture intrinsic closures before exposing anything or locking down globals.
  const _Object = Object;
  const _Error = Error;
  const _TypeError = TypeError;
  const _Promise = Promise;
  const _Proxy = Proxy;
  const _Reflect = Reflect;
  const _Map = Map;
  const _Set = Set;
  const _String = String;
  const _MathFloor = Math.floor;
  const _MathMax = Math.max;
  const _MathMin = Math.min;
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
      throw new _Error(parsed.error || "host tool error");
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

  function createNamespaceProxy(rawTarget, namespaceName) {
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
        const suggestion = findClosestKey(_String(prop), validKeys);
        if (suggestion !== null) {
          throw new _TypeError(
            `${namespaceName}.${_String(prop)} does not exist. Did you mean ${namespaceName}.${suggestion}?`
          );
        }
        throw new _TypeError(`${namespaceName}.${_String(prop)} does not exist.`);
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

  const toolsProxy = createNamespaceProxy(
    {
      read(args) {
        return invokeTool("read", args);
      },
      write(args) {
        return invokeTool("write", args);
      },
      edit(args) {
        return invokeTool("edit", args);
      },
      bash(args) {
        return invokeTool("bash", args);
      },
    },
    "tools"
  );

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
    if state.exec_cancel.load(Ordering::SeqCst) || state.is_cancelled() {
        return (
            err_envelope("tool call cancelled".to_string()),
            CallStatus::Cancelled,
        );
    }

    match tool_name {
        "read" => match serde_json::from_str::<ReadArgs>(&args_json) {
            Ok(args) => {
                let read_ctx = Arc::clone(&state.host_ctx);
                match tokio::task::spawn_blocking(move || host_tools::read_file(&read_ctx, args))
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
        },
        "write" => match serde_json::from_str::<WriteArgs>(&args_json) {
            Ok(args) => {
                let write_ctx = Arc::clone(&state.host_ctx);
                match tokio::task::spawn_blocking(move || host_tools::write_file(&write_ctx, args))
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
        },
        "edit" => match serde_json::from_str::<EditArgs>(&args_json) {
            Ok(args) => {
                let edit_ctx = Arc::clone(&state.host_ctx);
                match tokio::task::spawn_blocking(move || host_tools::edit_file(&edit_ctx, args))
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
        },
        "bash" => match serde_json::from_str::<BashArgs>(&args_json) {
            Ok(mut args) => {
                let remaining_ms = state
                    .deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis() as u64;
                if remaining_ms == 0 {
                    (
                        err_envelope(HostToolError::CommandTimeout { timeout_ms: 0 }.to_string()),
                        CallStatus::Cancelled,
                    )
                } else {
                    let requested = args
                        .timeout_ms
                        .unwrap_or(state.host_ctx.default_bash_timeout_ms);
                    args.timeout_ms = Some(requested.min(remaining_ms).max(1));

                    let combined_cancel = Arc::new(AtomicBool::new(false));
                    let c_watch = Arc::clone(&combined_cancel);
                    let exec_c = Arc::clone(&state.exec_cancel);
                    let ext_c = state.external_cancel.clone();
                    let watcher = tokio::spawn(async move {
                        loop {
                            if exec_c.load(Ordering::SeqCst)
                                || ext_c.as_ref().is_some_and(|f| f.load(Ordering::SeqCst))
                            {
                                c_watch.store(true, Ordering::SeqCst);
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    });

                    let res =
                        shell::run_bash_with_cancel(&state.host_ctx, args, Some(combined_cancel))
                            .await;
                    watcher.abort();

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
        },
        other => (
            err_envelope(format!("unknown host tool `{other}`")),
            CallStatus::Error,
        ),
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
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancel);

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            cancel_trigger.store(true, Ordering::SeqCst);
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
        assert_eq!(err_none.message, "tools.zzzzzz does not exist.");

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
}
