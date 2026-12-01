use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::host_tools::{HostContext, HostToolError};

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
}

pub async fn run_bash(ctx: &HostContext, args: BashArgs) -> Result<BashOutput, HostToolError> {
    if args.command.trim().is_empty() {
        return Err(HostToolError::InvalidArgument {
            field: "command",
            message: "command must not be empty".to_string(),
        });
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

    let stdout_task = tokio::spawn(async move { read_bounded(stdout, max_bytes).await });
    let stderr_task = tokio::spawn(async move { read_bounded(stderr, max_bytes).await });

    let status = match tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(source)) => {
            return Err(HostToolError::Io {
                path: args.command,
                source,
            });
        }
        Err(_) => {
            kill_process_tree(&mut child, child_pid).await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            return Err(HostToolError::CommandTimeout { timeout_ms });
        }
    };

    let (out_bytes, out_trunc) = stdout_task.await.unwrap_or_default();
    let (err_bytes, err_trunc) = stderr_task.await.unwrap_or_default();

    let mut combined = String::from_utf8_lossy(&out_bytes).into_owned();
    let err_str = String::from_utf8_lossy(&err_bytes);
    if !err_str.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&err_str);
    }

    let mut truncated = out_trunc || err_trunc;
    if combined.len() > max_bytes {
        let mut cut = max_bytes;
        while cut > 0 && !combined.is_char_boundary(cut) {
            cut -= 1;
        }
        combined.truncate(cut);
        truncated = true;
    }

    let wall_time_seconds = (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
    let exit_code = status.code().unwrap_or(-1);

    Ok(BashOutput {
        output: combined,
        exit_code,
        truncated,
        wall_time_seconds,
    })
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

async fn read_bounded<R>(stream: Option<R>, max_bytes: usize) -> (Vec<u8>, bool)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(mut reader) = stream else {
        return (Vec::new(), false);
    };
    let mut collected = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];

    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                if collected.len() < max_bytes {
                    let remaining = max_bytes - collected.len();
                    let take = remaining.min(n);
                    collected.extend_from_slice(&buf[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }

    (collected, truncated)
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
}
