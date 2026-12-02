use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Notify;

use crate::host_tools::{HostContext, HostToolError};

static SPILL_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Event-driven hierarchical cooperative cancellation token.
///
/// Supports immediate `Notify`-backed async wakeups without polling loops and parent-to-child
/// cancellation propagation using `Weak` child references so expired children do not leak.
#[derive(Debug, Clone)]
pub struct CancelToken {
    inner: Arc<CancelInner>,
}

#[derive(Debug)]
struct CancelInner {
    cancelled: AtomicBool,
    notify: Notify,
    children: Mutex<Vec<Weak<CancelInner>>>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(CancelInner {
                cancelled: AtomicBool::new(false),
                notify: Notify::new(),
                children: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Creates a child token linked to `self`. If `self` is already cancelled, the returned
    /// child is immediately cancelled; otherwise cancelling `self` immediately cancels the child.
    pub fn child_token(&self) -> Self {
        let child = Self::new();
        let mut guard = self.inner.children.lock().expect("cancel lock poisoned");
        if self.inner.cancelled.load(Ordering::Acquire) {
            child.inner.cancelled.store(true, Ordering::Release);
            return child;
        }
        guard.retain(|w| w.strong_count() > 0);
        guard.push(Arc::downgrade(&child.inner));
        child
    }

    /// Cancels `self`, wakes all awaiting tasks, and propagates cancellation to all live children.
    pub fn cancel(&self) {
        let children_to_cancel: Vec<CancelToken> = {
            let mut guard = self.inner.children.lock().expect("cancel lock poisoned");
            if self.inner.cancelled.swap(true, Ordering::SeqCst) {
                return;
            }
            self.inner.notify.notify_waiters();
            guard
                .drain(..)
                .filter_map(|w| w.upgrade().map(|inner| CancelToken { inner }))
                .collect()
        };
        for child in children_to_cancel {
            child.cancel();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Completes immediately if already cancelled, or awaits `cancel()` without polling.
    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let notified = self.inner.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct BashArgs {
    pub command: String,
    pub cwd: Option<String>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BashOutput {
    pub output: String,
    pub exit_code: i32,
    pub truncated: bool,
    pub wall_time_seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_output_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_output_error: Option<String>,
}

pub async fn run_bash(ctx: &HostContext, args: BashArgs) -> Result<BashOutput, HostToolError> {
    run_bash_with_cancel(ctx, args, None).await
}

pub async fn run_bash_with_cancel(
    ctx: &HostContext,
    args: BashArgs,
    cancel: Option<CancelToken>,
) -> Result<BashOutput, HostToolError> {
    run_bash_internal(ctx, args, cancel, std::env::temp_dir()).await
}

async fn run_bash_internal(
    ctx: &HostContext,
    args: BashArgs,
    cancel: Option<CancelToken>,
    spill_dir: PathBuf,
) -> Result<BashOutput, HostToolError> {
    if args.command.trim().is_empty() {
        return Err(HostToolError::InvalidArgument {
            field: "command",
            message: "command must not be empty".to_string(),
        });
    }

    if is_cancelled(&cancel) {
        return Err(HostToolError::CommandAborted);
    }

    let effective_cwd = match &args.cwd {
        Some(dir) => ctx.resolve_path(dir)?,
        None => ctx.cwd.clone(),
    };
    let timeout_ms = args
        .timeout_ms
        .unwrap_or(ctx.default_bash_timeout_ms)
        .max(1);
    let max_bytes = ctx.max_bash_output_bytes;

    if is_cancelled(&cancel) {
        return Err(HostToolError::CommandAborted);
    }

    let started = Instant::now();
    let mut cmd = build_shell_command(&args.command);
    cmd.current_dir(&effective_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().map_err(|source| HostToolError::Io {
        path: args.command.clone(),
        source,
    })?;

    let child_pid = child.id();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
    let stdout_task = tokio::spawn(stream_to_channel(stdout, tx.clone()));
    let stderr_task = tokio::spawn(stream_to_channel(stderr, tx));

    let collector_task = tokio::task::spawn_blocking(move || {
        let mut collector = HeadTailSpillCollector::new(max_bytes, spill_dir);
        while let Some(chunk) = rx.blocking_recv() {
            collector.push(&chunk);
        }
        collector.finish()
    });

    enum WaitOutcome {
        Exited(std::io::Result<std::process::ExitStatus>),
        TimedOut,
        Aborted,
    }

    let deadline = tokio::time::sleep(Duration::from_millis(timeout_ms));
    tokio::pin!(deadline);

    let outcome = tokio::select! {
        biased;
        _ = wait_for_cancel(cancel.as_ref()) => WaitOutcome::Aborted,
        status = child.wait() => WaitOutcome::Exited(status),
        _ = &mut deadline => WaitOutcome::TimedOut,
    };

    let status = match outcome {
        WaitOutcome::Exited(Ok(status)) => status,
        WaitOutcome::Exited(Err(source)) => {
            cleanup_tasks_and_spill(stdout_task, stderr_task, collector_task).await;
            return Err(HostToolError::Io {
                path: args.command,
                source,
            });
        }
        WaitOutcome::TimedOut => {
            kill_process_tree(&mut child, child_pid).await;
            cleanup_tasks_and_spill(stdout_task, stderr_task, collector_task).await;
            return Err(HostToolError::CommandTimeout { timeout_ms });
        }
        WaitOutcome::Aborted => {
            kill_process_tree(&mut child, child_pid).await;
            cleanup_tasks_and_spill(stdout_task, stderr_task, collector_task).await;
            return Err(HostToolError::CommandAborted);
        }
    };

    let _ = stdout_task.await;
    let _ = stderr_task.await;
    let collected = collector_task.await.unwrap_or_default();

    let wall_time_seconds = (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
    let exit_code = status.code().unwrap_or(-1);

    Ok(BashOutput {
        output: collected.output,
        exit_code,
        truncated: collected.truncated,
        wall_time_seconds,
        full_output_path: collected.full_output_path,
        full_output_error: collected.full_output_error,
    })
}

fn is_cancelled(cancel: &Option<CancelToken>) -> bool {
    cancel.as_ref().is_some_and(CancelToken::is_cancelled)
}

async fn wait_for_cancel(cancel: Option<&CancelToken>) {
    let Some(token) = cancel else {
        std::future::pending::<()>().await;
        return;
    };
    token.cancelled().await;
}

async fn cleanup_tasks_and_spill(
    stdout_task: tokio::task::JoinHandle<()>,
    stderr_task: tokio::task::JoinHandle<()>,
    collector_task: tokio::task::JoinHandle<CollectedOutput>,
) {
    let abort_stdout = stdout_task.abort_handle();
    let abort_stderr = stderr_task.abort_handle();
    if tokio::time::timeout(Duration::from_secs(1), async {
        let _ = stdout_task.await;
        let _ = stderr_task.await;
    })
    .await
    .is_err()
    {
        abort_stdout.abort();
        abort_stderr.abort();
    }

    if let Ok(Ok(collected)) = tokio::time::timeout(Duration::from_secs(2), collector_task).await
        && let Some(path) = collected.full_output_path
    {
        let _ = std::fs::remove_file(path);
    }
}

async fn stream_to_channel<R>(stream: Option<R>, tx: tokio::sync::mpsc::Sender<Vec<u8>>)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(mut reader) = stream else {
        return;
    };
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if tx.send(buf[..n].to_vec()).await.is_err() {
                    break;
                }
            }
        }
    }
}

#[derive(Debug, Default)]
struct CollectedOutput {
    output: String,
    truncated: bool,
    full_output_path: Option<String>,
    full_output_error: Option<String>,
}

struct HeadTailSpillCollector {
    max_bytes: usize,
    head_cap: usize,
    tail_cap: usize,
    spill_dir: PathBuf,
    total_bytes: usize,
    truncated: bool,
    in_memory: Vec<u8>,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    spill_writer: Option<BufWriter<File>>,
    spill_path: Option<PathBuf>,
    spill_error: Option<String>,
}

impl HeadTailSpillCollector {
    fn new(max_bytes: usize, spill_dir: PathBuf) -> Self {
        let head_cap = max_bytes / 2;
        let tail_cap = max_bytes - head_cap;
        Self {
            max_bytes,
            head_cap,
            tail_cap,
            spill_dir,
            total_bytes: 0,
            truncated: false,
            in_memory: Vec::new(),
            head: Vec::new(),
            tail: VecDeque::new(),
            spill_writer: None,
            spill_path: None,
            spill_error: None,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }

        if !self.truncated {
            if self.total_bytes.saturating_add(chunk.len()) <= self.max_bytes {
                self.in_memory.extend_from_slice(chunk);
                self.total_bytes += chunk.len();
                return;
            }
            self.begin_truncation();
        }

        self.push_truncated(chunk);
    }

    fn begin_truncation(&mut self) {
        self.truncated = true;
        let buffered = std::mem::take(&mut self.in_memory);

        match create_unique_spill_file(&self.spill_dir) {
            Ok((path, file)) => {
                let mut writer = BufWriter::new(file);
                if let Err(err) = writer.write_all(&buffered) {
                    drop(writer);
                    let _ = std::fs::remove_file(&path);
                    self.spill_error = Some(format!("failed to write bash spill file: {err}"));
                } else {
                    self.spill_writer = Some(writer);
                    self.spill_path = Some(path);
                }
            }
            Err(err) => {
                self.spill_error = Some(format!(
                    "failed to create bash spill file in `{}`: {err}",
                    self.spill_dir.display()
                ));
            }
        }

        let head_take = self.head_cap.min(buffered.len());
        self.head = Vec::with_capacity(self.head_cap);
        self.head.extend_from_slice(&buffered[..head_take]);

        self.tail = VecDeque::with_capacity(self.tail_cap);
        if self.tail_cap > 0 {
            let tail_start = buffered.len().saturating_sub(self.tail_cap);
            self.tail.extend(&buffered[tail_start..]);
        }
    }

    fn push_truncated(&mut self, chunk: &[u8]) {
        if let Some(writer) = self.spill_writer.as_mut()
            && let Err(err) = writer.write_all(chunk)
        {
            self.spill_writer = None;
            if let Some(path) = self.spill_path.take() {
                let _ = std::fs::remove_file(path);
            }
            self.spill_error = Some(format!("failed to write bash spill file: {err}"));
        }

        if self.head.len() < self.head_cap {
            let needed = self.head_cap - self.head.len();
            let take = needed.min(chunk.len());
            self.head.extend_from_slice(&chunk[..take]);
        }

        if self.tail_cap > 0 {
            if chunk.len() >= self.tail_cap {
                self.tail.clear();
                self.tail.extend(&chunk[chunk.len() - self.tail_cap..]);
            } else {
                let overflow = (self.tail.len() + chunk.len()).saturating_sub(self.tail_cap);
                if overflow > 0 {
                    self.tail.drain(..overflow);
                }
                self.tail.extend(chunk);
            }
        }

        self.total_bytes = self.total_bytes.saturating_add(chunk.len());
    }

    fn finish(mut self) -> CollectedOutput {
        if !self.truncated {
            return CollectedOutput {
                output: String::from_utf8_lossy(&self.in_memory).into_owned(),
                truncated: false,
                full_output_path: None,
                full_output_error: None,
            };
        }

        if let Some(mut writer) = self.spill_writer.take()
            && let Err(err) = writer.flush()
        {
            drop(writer);
            if let Some(path) = self.spill_path.take() {
                let _ = std::fs::remove_file(path);
            }
            self.spill_error = Some(format!("failed to flush bash spill file: {err}"));
        }

        let head_trimmed = trim_incomplete_utf8_end(&self.head);
        let tail_contiguous = self.tail.make_contiguous();
        let tail_trimmed = trim_incomplete_utf8_start(tail_contiguous);

        let omitted_bytes = self
            .total_bytes
            .saturating_sub(head_trimmed.len() + tail_trimmed.len());
        let head_str = String::from_utf8_lossy(head_trimmed);
        let tail_str = String::from_utf8_lossy(tail_trimmed);

        let output = match (head_str.is_empty(), tail_str.is_empty()) {
            (true, true) => format!("…{omitted_bytes} bytes truncated…"),
            (true, false) => format!("…{omitted_bytes} bytes truncated…\n{tail_str}"),
            (false, true) => format!("{head_str}\n…{omitted_bytes} bytes truncated…"),
            (false, false) => format!("{head_str}\n…{omitted_bytes} bytes truncated…\n{tail_str}"),
        };

        CollectedOutput {
            output,
            truncated: true,
            full_output_path: self.spill_path.map(|p| p.display().to_string()),
            full_output_error: self.spill_error,
        }
    }
}

fn create_unique_spill_file(dir: &Path) -> std::io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    for _ in 0..16 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = SPILL_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!("codemode-bash-{pid}-{nanos}-{seq}.txt"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        ErrorKind::AlreadyExists,
        "unable to allocate unique bash spill file name",
    ))
}

fn trim_incomplete_utf8_end(bytes: &[u8]) -> &[u8] {
    if bytes.is_empty() {
        return bytes;
    }
    let mut pos = bytes.len() - 1;
    let mut cont_count = 0;
    while (bytes[pos] & 0b1100_0000) == 0b1000_0000 {
        cont_count += 1;
        if pos == 0 || cont_count >= 3 {
            return bytes;
        }
        pos -= 1;
    }
    let lead = bytes[pos];
    let expected_len = if lead < 0x80 {
        1
    } else if (0xC2..=0xDF).contains(&lead) {
        2
    } else if (0xE0..=0xEF).contains(&lead) {
        3
    } else if (0xF0..=0xF4).contains(&lead) {
        4
    } else {
        return bytes;
    };
    if bytes.len() - pos < expected_len {
        &bytes[..pos]
    } else {
        bytes
    }
}

fn trim_incomplete_utf8_start(bytes: &[u8]) -> &[u8] {
    let mut skip = 0;
    while skip < bytes.len() && skip < 3 && (bytes[skip] & 0b1100_0000) == 0b1000_0000 {
        skip += 1;
    }
    &bytes[skip..]
}

fn build_shell_command(command: &str) -> Command {
    if let Ok(custom_shell) = std::env::var("CODEMODE_SHELL")
        && !custom_shell.trim().is_empty()
    {
        let shell_name = std::path::Path::new(&custom_shell)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&custom_shell)
            .to_ascii_lowercase();
        let mut cmd = Command::new(&custom_shell);
        if matches!(
            shell_name.as_str(),
            "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe"
        ) {
            cmd.args(["-NoProfile", "-NonInteractive", "-Command", command]);
        } else if matches!(shell_name.as_str(), "cmd" | "cmd.exe") {
            cmd.args(["/C", command]);
        } else {
            cmd.args(["-c", command]);
        }
        return cmd;
    }

    #[cfg(windows)]
    {
        let mut cmd = Command::new("cmd");
        cmd.arg("/C").arg(command);
        cmd
    }

    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(command);
        cmd
    }
}

async fn kill_process_tree(child: &mut tokio::process::Child, pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        // Kill the entire process group created via process_group(0).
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn print_file_command(file_name: &str) -> String {
        #[cfg(windows)]
        {
            format!("type {file_name}")
        }
        #[cfg(not(windows))]
        {
            format!("cat {file_name}")
        }
    }

    #[tokio::test]
    async fn bash_executes_command_and_returns_structured_output() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();

        let res = run_bash(
            &ctx,
            BashArgs {
                command: "echo hello-codemode".to_string(),
                cwd: None,
                timeout_ms: Some(5_000),
            },
        )
        .await
        .unwrap();

        assert_eq!(res.exit_code, 0);
        assert!(!res.truncated);
        assert!(res.full_output_path.is_none());
        assert!(res.full_output_error.is_none());
        assert!(res.output.contains("hello-codemode"));
        assert!(res.wall_time_seconds >= 0.0);
    }

    #[tokio::test]
    async fn bash_enforces_timeout() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();

        #[cfg(windows)]
        let slow_cmd = "ping -n 6 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let slow_cmd = "sleep 5";

        let err = run_bash(
            &ctx,
            BashArgs {
                command: slow_cmd.to_string(),
                cwd: None,
                timeout_ms: Some(250),
            },
        )
        .await
        .unwrap_err();

        assert!(matches!(
            err,
            HostToolError::CommandTimeout { timeout_ms: 250 }
        ));
    }

    #[tokio::test]
    async fn bash_under_or_equal_limit_creates_no_spill_file() {
        let dir = TempDir::new().unwrap();
        let spill_dir = TempDir::new().unwrap();
        let mut ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        ctx.max_bash_output_bytes = 1024;

        let payload = "A".repeat(1024);
        std::fs::write(dir.path().join("exact.txt"), &payload).unwrap();

        let res = run_bash_internal(
            &ctx,
            BashArgs {
                command: print_file_command("exact.txt"),
                cwd: None,
                timeout_ms: Some(5_000),
            },
            None,
            spill_dir.path().to_path_buf(),
        )
        .await
        .unwrap();

        assert_eq!(res.exit_code, 0);
        assert!(!res.truncated);
        assert!(res.full_output_path.is_none());
        assert!(res.full_output_error.is_none());
        assert_eq!(res.output, payload);
        assert_eq!(std::fs::read_dir(spill_dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn bash_over_1_mib_truncates_head_tail_and_spills_full_output() {
        let dir = TempDir::new().unwrap();
        let spill_dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        assert_eq!(ctx.max_bash_output_bytes, 1_048_576);

        let head_marker = "HEAD_MARKER_START\n";
        let tail_marker = "\nTAIL_MARKER_END";
        let middle_len = 1_572_864 - head_marker.len() - tail_marker.len();
        let mut payload = String::with_capacity(1_572_864);
        payload.push_str(head_marker);
        payload.push_str(&"X".repeat(middle_len));
        payload.push_str(tail_marker);

        std::fs::write(dir.path().join("large.txt"), &payload).unwrap();

        let res = run_bash_internal(
            &ctx,
            BashArgs {
                command: print_file_command("large.txt"),
                cwd: None,
                timeout_ms: Some(15_000),
            },
            None,
            spill_dir.path().to_path_buf(),
        )
        .await
        .unwrap();

        assert_eq!(res.exit_code, 0);
        assert!(res.truncated);
        assert!(res.full_output_error.is_none());
        assert!(res.output.starts_with(head_marker));
        assert!(res.output.ends_with(tail_marker));
        assert!(res.output.contains("…524288 bytes truncated…"));

        let spill_path = res
            .full_output_path
            .as_deref()
            .expect("expected full_output_path on truncation");
        let file_name = Path::new(spill_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap();
        assert!(file_name.starts_with("codemode-bash-"));
        assert!(file_name.ends_with(".txt"));

        let spilled = std::fs::read_to_string(spill_path).unwrap();
        assert_eq!(spilled.len(), payload.len());
        assert_eq!(spilled, payload);
    }

    #[tokio::test]
    async fn bash_spill_write_failure_falls_back_preserving_head_tail() {
        let dir = TempDir::new().unwrap();
        let mut ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        ctx.max_bash_output_bytes = 256;

        // Point spill_dir at a regular file so spill creation fails deterministically on all OSes.
        let bad_spill_dir = dir.path().join("not-a-directory");
        std::fs::write(&bad_spill_dir, "blocker").unwrap();

        let payload = format!("HEAD_START{}TAIL_END", "M".repeat(2048));
        std::fs::write(dir.path().join("overflow.txt"), &payload).unwrap();

        let res = run_bash_internal(
            &ctx,
            BashArgs {
                command: print_file_command("overflow.txt"),
                cwd: None,
                timeout_ms: Some(5_000),
            },
            None,
            bad_spill_dir,
        )
        .await
        .unwrap();

        assert_eq!(res.exit_code, 0);
        assert!(res.truncated);
        assert!(res.full_output_path.is_none());
        assert!(
            res.full_output_error
                .as_deref()
                .is_some_and(|msg| msg.contains("failed to create bash spill file"))
        );
        assert!(res.output.starts_with("HEAD_START"));
        assert!(res.output.ends_with("TAIL_END"));
        assert!(res.output.contains("bytes truncated…"));
    }

    #[tokio::test]
    async fn bash_cooperative_cancel_aborts_promptly_and_kills_process() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();

        #[cfg(windows)]
        let slow_cmd = "ping -n 15 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let slow_cmd = "sleep 15";

        let cancel = CancelToken::new();
        let cancel_trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            cancel_trigger.cancel();
        });

        let started = Instant::now();
        let err = run_bash_with_cancel(
            &ctx,
            BashArgs {
                command: slow_cmd.to_string(),
                cwd: None,
                timeout_ms: Some(15_000),
            },
            Some(cancel),
        )
        .await
        .unwrap_err();

        let elapsed = started.elapsed();
        assert!(matches!(err, HostToolError::CommandAborted));
        assert!(
            elapsed < Duration::from_secs(5),
            "expected prompt cancellation well before timeout_ms, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn bash_pre_cancelled_token_aborts_immediately() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();
        let cancel = CancelToken::new();
        cancel.cancel();

        let err = run_bash_with_cancel(
            &ctx,
            BashArgs {
                command: "echo should-not-run".to_string(),
                cwd: None,
                timeout_ms: Some(5_000),
            },
            Some(cancel),
        )
        .await
        .unwrap_err();

        assert!(matches!(err, HostToolError::CommandAborted));
    }

    #[test]
    fn head_tail_collector_preserves_utf8_boundaries_across_multibyte_chars() {
        let spill_dir = TempDir::new().unwrap();
        // Each '中' is 3 bytes. max_bytes = 10 -> head_cap = 5, tail_cap = 5.
        // 6 chars = 18 bytes > 10 bytes.
        // head gets 5 bytes (1 full char + 2 partial bytes -> trimmed to 3 bytes = "中").
        // tail gets 5 bytes (2 partial bytes + 1 full char -> trimmed to 3 bytes = "中").
        // omitted = 18 - 3 - 3 = 12 bytes.
        let mut collector = HeadTailSpillCollector::new(10, spill_dir.path().to_path_buf());
        let input = "中中中中中中";
        collector.push(input.as_bytes());
        let out = collector.finish();

        assert!(out.truncated);
        assert!(out.full_output_error.is_none());
        assert_eq!(out.output, "中\n…12 bytes truncated…\n中");
        assert!(!out.output.contains('\u{FFFD}'));
        let spilled = std::fs::read_to_string(out.full_output_path.unwrap()).unwrap();
        assert_eq!(spilled, input);
    }

    #[test]
    fn head_tail_collector_handles_chunk_spanning_transition_and_zero_limit() {
        let spill_dir = TempDir::new().unwrap();

        // Transition where in_memory < head_cap and a single large chunk fills head and overflows tail.
        let mut collector = HeadTailSpillCollector::new(10, spill_dir.path().to_path_buf());
        collector.push(b"abc"); // 3 bytes (< head_cap=5)
        collector.push(b"defghijklmnop"); // +13 bytes = 16 bytes total
        let out = collector.finish();
        assert!(out.truncated);
        assert_eq!(out.output, "abcde\n…6 bytes truncated…\nlmnop");
        let spilled = std::fs::read_to_string(out.full_output_path.unwrap()).unwrap();
        assert_eq!(spilled, "abcdefghijklmnop");

        // Zero byte cap spills everything cleanly.
        let mut zero_collector = HeadTailSpillCollector::new(0, spill_dir.path().to_path_buf());
        zero_collector.push(b"hello world");
        let zero_out = zero_collector.finish();
        assert!(zero_out.truncated);
        assert_eq!(zero_out.output, "…11 bytes truncated…");
        let zero_spilled = std::fs::read_to_string(zero_out.full_output_path.unwrap()).unwrap();
        assert_eq!(zero_spilled, "hello world");
    }

    #[tokio::test]
    async fn bash_captures_combined_stdout_and_stderr() {
        let dir = TempDir::new().unwrap();
        let ctx = HostContext::new(dir.path().to_path_buf(), None).unwrap();

        let res = run_bash(
            &ctx,
            BashArgs {
                command: "echo out-line && echo err-line 1>&2".to_string(),
                cwd: None,
                timeout_ms: Some(5_000),
            },
        )
        .await
        .unwrap();

        assert_eq!(res.exit_code, 0);
        assert!(!res.truncated);
        assert!(res.output.contains("out-line"));
        assert!(res.output.contains("err-line"));
    }

    #[test]
    fn bash_output_json_omits_optional_spill_fields_when_none() {
        let clean = BashOutput {
            output: "ok".to_string(),
            exit_code: 0,
            truncated: false,
            wall_time_seconds: 0.01,
            full_output_path: None,
            full_output_error: None,
        };
        let clean_json = serde_json::to_value(&clean).unwrap();
        assert!(clean_json.get("full_output_path").is_none());
        assert!(clean_json.get("full_output_error").is_none());

        let spilled = BashOutput {
            output: "head\n…10 bytes truncated…\ntail".to_string(),
            exit_code: 0,
            truncated: true,
            wall_time_seconds: 0.02,
            full_output_path: Some("/tmp/codemode-bash-1.txt".to_string()),
            full_output_error: None,
        };
        let spilled_json = serde_json::to_value(&spilled).unwrap();
        assert_eq!(
            spilled_json
                .get("full_output_path")
                .and_then(|v| v.as_str()),
            Some("/tmp/codemode-bash-1.txt")
        );
        assert!(spilled_json.get("full_output_error").is_none());
    }
}
