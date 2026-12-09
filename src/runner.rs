use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Semaphore;

/// Default maximum output bytes returned per tool call (~8.8 KB).
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 8_800;

/// Default per-command timeout in milliseconds.
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;

/// Maximum number of concurrent batch commands if parallelism cannot be queried.
const FALLBACK_CONCURRENCY: usize = 4;

/// Result of executing a single shell command.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandResult {
    /// The command string that was executed.
    pub cmd: String,
    /// Exit code (0 on success, -1 on timeout or signal termination).
    pub exit_code: i32,
    /// Combined or primary stdout output (truncated to budget if needed).
    pub stdout: String,
    /// Stderr output (truncated to budget if needed).
    pub stderr: String,
    /// Wall-clock execution duration in milliseconds.
    pub duration_ms: u64,
    /// Whether the command was terminated due to timeout.
    pub timed_out: bool,
    /// Whether output was truncated to fit `max_output_bytes`.
    pub truncated: bool,
}

/// Options controlling command execution and output budgeting.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// Optional working directory for the command.
    pub cwd: Option<String>,
    /// Maximum execution time in milliseconds.
    pub timeout_ms: u64,
    /// Maximum combined output bytes before truncation.
    pub max_output_bytes: usize,
    /// Whether to compact noisy output (collapse blank lines and repeated lines).
    pub compact: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            cwd: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            compact: false,
        }
    }
}

/// Execute a single command via `/bin/zsh -c` (or `/bin/sh -c` fallback) with timeout
/// and bounded output capture.
pub async fn run_command(cmd: &str, opts: &RunOptions) -> Result<CommandResult> {
    let start = Instant::now();
    let shell = if Path::new("/bin/zsh").exists() {
        "/bin/zsh"
    } else {
        "/bin/sh"
    };

    let mut command = Command::new(shell);
    command
        .arg("-c")
        .arg(cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    if let Some(dir) = &opts.cwd {
        command.current_dir(dir);
    }

    let mut child = command
        .spawn()
        .with_context(|| format!("failed to spawn shell for command: {cmd}"))?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });

    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });

    let timeout = Duration::from_millis(opts.timeout_ms.max(100));
    let (exit_code, timed_out) = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => (status.code().unwrap_or(-1), false),
        Ok(Err(err)) => return Err(err).context("failed waiting on child process"),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            (-1, true)
        }
    };

    // Give pipe readers a short 150ms grace window so orphaned background children
    // holding stdout/stderr open cannot hang the agent.
    let grace = Duration::from_millis(150);
    let raw_out = tokio::time::timeout(grace, stdout_task)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();
    let raw_err = tokio::time::timeout(grace, stderr_task)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();

    let mut stdout = String::from_utf8_lossy(&raw_out).into_owned();
    let mut stderr = String::from_utf8_lossy(&raw_err).into_owned();

    if opts.compact {
        stdout = compact_text(&stdout);
        stderr = compact_text(&stderr);
    }

    let (stdout, stderr, truncated) = apply_budget(stdout, stderr, opts.max_output_bytes);
    let duration_ms = start.elapsed().as_millis() as u64;

    Ok(CommandResult {
        cmd: cmd.to_string(),
        exit_code,
        stdout,
        stderr,
        duration_ms,
        timed_out,
        truncated,
    })
}

/// Execute multiple independent commands in parallel, bounded by hardware concurrency.
pub async fn run_batch(cmds: &[String], opts: &RunOptions) -> Result<Vec<CommandResult>> {
    let max_workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(FALLBACK_CONCURRENCY)
        .max(2);

    let semaphore = std::sync::Arc::new(Semaphore::new(max_workers));
    let per_cmd_budget = if cmds.is_empty() {
        opts.max_output_bytes
    } else {
        (opts.max_output_bytes / cmds.len()).max(512)
    };

    let mut handles = Vec::with_capacity(cmds.len());
    for cmd in cmds {
        let permit = semaphore.clone().acquire_owned().await?;
        let cmd_str = cmd.clone();
        let mut cmd_opts = opts.clone();
        cmd_opts.max_output_bytes = per_cmd_budget;

        handles.push(tokio::spawn(async move {
            let _permit = permit;
            run_command(&cmd_str, &cmd_opts).await
        }));
    }

    let mut results = Vec::with_capacity(handles.len());
    for handle in handles {
        results.push(handle.await??);
    }
    Ok(results)
}

/// Collapse consecutive blank lines and deduplicate identical adjacent lines.
pub fn compact_text(input: &str) -> String {
    let mut out = Vec::new();
    let mut prev: Option<&str> = None;
    let mut repeat_count: usize = 0;

    for line in input.lines() {
        let trimmed_end = line.trim_end();
        if trimmed_end.is_empty() && prev == Some("") {
            continue;
        }
        if prev == Some(trimmed_end) && !trimmed_end.is_empty() {
            repeat_count += 1;
            continue;
        }
        if repeat_count > 0 {
            out.push(format!("... (repeated {repeat_count} more times)"));
            repeat_count = 0;
        }
        out.push(trimmed_end.to_string());
        prev = Some(trimmed_end);
    }
    if repeat_count > 0 {
        out.push(format!("... (repeated {repeat_count} more times)"));
    }
    out.join("\n")
}

/// Truncate stdout and stderr proportionally to fit within `max_bytes`.
fn apply_budget(stdout: String, stderr: String, max_bytes: usize) -> (String, String, bool) {
    if max_bytes == 0 || stdout.len() + stderr.len() <= max_bytes {
        return (stdout, stderr, false);
    }

    let err_budget = (max_bytes / 3).min(stderr.len());
    let out_budget = max_bytes.saturating_sub(err_budget);

    let out_trunc = truncate_utf8(&stdout, out_budget);
    let err_trunc = truncate_utf8(&stderr, err_budget);
    (out_trunc, err_trunc, true)
}

/// Truncate a string at a valid UTF-8 boundary and append a marker.
pub fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let marker = "\n... [truncated]";
    let limit = max_bytes.saturating_sub(marker.len());
    let mut end = limit.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &s[..end], marker)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_run_command_echo() {
        let res = run_command("echo hello_fastsh", &RunOptions::default())
            .await
            .unwrap();
        assert_eq!(res.exit_code, 0);
        assert_eq!(res.stdout.trim(), "hello_fastsh");
        assert!(!res.timed_out);
    }

    #[tokio::test]
    async fn test_run_batch_parallel() {
        let cmds = vec!["echo one".into(), "echo two".into(), "echo three".into()];
        let res = run_batch(&cmds, &RunOptions::default()).await.unwrap();
        assert_eq!(res.len(), 3);
        assert_eq!(res[0].stdout.trim(), "one");
        assert_eq!(res[1].stdout.trim(), "two");
        assert_eq!(res[2].stdout.trim(), "three");
    }

    #[test]
    fn test_compact_text_dedups() {
        let raw = "a\na\na\n\n\nb\n";
        let compacted = compact_text(raw);
        assert!(compacted.contains("repeated 2 more times"));
        assert!(compacted.contains("b"));
    }
}
