//! The shell tool. On Windows it runs Windows PowerShell (`powershell.exe`). Elsewhere it
//! runs `sh -c`. Each call has a timeout, after which the process tree is killed, and each
//! output stream is capped, keeping the start and the end of long output.

use crate::{Tool, ToolContext, ToolResult, object_schema, string_arg};
use makingrest_models::ToolSpec;
use serde_json::{Value, json};
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellOutput {
    /// None when the process was killed or ended without a code.
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
}

fn shell_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        // UTF-8 output so the bytes decode cleanly. The trailer passes a native program's
        // exit code through, and turns a failed last cmdlet into exit code 1.
        let script = format!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8\n$ProgressPreference = 'SilentlyContinue'\n{command}\n$__mr_ok = $?\nif ($LASTEXITCODE) {{ exit $LASTEXITCODE }}\nif (-not $__mr_ok) {{ exit 1 }}"
        );
        let mut cmd = Command::new("powershell.exe");
        // ExecutionPolicy Bypass applies to this process only, so scripts the agent writes
        // can run without changing the machine policy.
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ]);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(command);
        cmd
    }
}

/// Runs one shell command in `cwd` and waits up to `timeout`.
pub fn run_shell(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    output_cap: usize,
) -> io::Result<ShellOutput> {
    let mut cmd = shell_command(command);
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Own process group, so a timeout can kill everything the command started.
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let (tx, rx) = mpsc::channel();
    let tx_err = tx.clone();
    thread::spawn(move || {
        let _ = tx.send((true, capture(stdout, output_cap)));
    });
    thread::spawn(move || {
        let _ = tx_err.send((false, capture(stderr, output_cap)));
    });

    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if start.elapsed() >= timeout {
            timed_out = true;
            kill_tree(&mut child);
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };

    // A background process the command left behind can keep a pipe open. Wait a little for
    // the readers, then move on with whatever they have.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut out = Captured::default();
    let mut err = Captured::default();
    for _ in 0..2 {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok((true, captured)) => out = captured,
            Ok((false, captured)) => err = captured,
            Err(_) => break,
        }
    }

    Ok(ShellOutput {
        exit_code: status.and_then(|s| s.code()),
        stdout: out.text,
        stderr: err.text,
        timed_out,
        stdout_bytes: out.total,
        stderr_bytes: err.total,
    })
}

#[cfg(windows)]
fn kill_tree(child: &mut Child) {
    let _ = Command::new("taskkill")
        .args(["/T", "/F", "/PID", &child.id().to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
}

#[cfg(not(windows))]
fn kill_tree(child: &mut Child) {
    let _ = Command::new("kill")
        .args(["-KILL", &format!("-{}", child.id())])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
}

#[derive(Debug, Default)]
struct Captured {
    text: String,
    total: usize,
}

/// Reads a stream to the end, keeping roughly the first three quarters of `cap` bytes and
/// the last quarter, with a note about what was left out.
fn capture<R: Read>(mut reader: R, cap: usize) -> Captured {
    let tail_cap = cap / 4;
    let head_cap = cap - tail_cap;
    let mut head = Vec::new();
    let mut tail: Vec<u8> = Vec::new();
    let mut total = 0usize;
    let mut buf = [0u8; 8192];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        total += n;
        let mut chunk = &buf[..n];
        if head.len() < head_cap {
            let take = (head_cap - head.len()).min(chunk.len());
            head.extend_from_slice(&chunk[..take]);
            chunk = &chunk[take..];
        }
        if !chunk.is_empty() {
            tail.extend_from_slice(chunk);
            if tail.len() > tail_cap * 2 {
                let cut = tail.len() - tail_cap;
                tail.drain(..cut);
            }
        }
    }
    if tail.len() > tail_cap {
        let cut = tail.len() - tail_cap;
        tail.drain(..cut);
    }
    let kept = head.len() + tail.len();
    let mut text = String::from_utf8_lossy(&head).into_owned();
    if kept < total {
        text.push_str(&format!("\n[... {} bytes left out ...]\n", total - kept));
    }
    text.push_str(&String::from_utf8_lossy(&tail));
    Captured { text, total }
}

pub struct ShellTool;

impl ShellTool {
    fn run(ctx: &ToolContext, args: &Value) -> Result<String, String> {
        let command = string_arg(args, "command")?;
        if command.trim().is_empty() {
            return Err("`command` is empty".into());
        }
        let timeout = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .map(Duration::from_secs)
            .map_or(ctx.shell_timeout, |asked| asked.min(ctx.shell_timeout));
        let out = run_shell(command, &ctx.workdir, timeout, ctx.output_cap)
            .map_err(|e| format!("could not start the shell: {e}"))?;
        let mut text = if out.timed_out {
            format!(
                "timed out after {:.1}s and was stopped",
                timeout.as_secs_f64()
            )
        } else {
            match out.exit_code {
                Some(code) => format!("exit code {code}"),
                None => "ended without an exit code".to_string(),
            }
        };
        if !out.stdout.is_empty() {
            text.push_str("\n\nstdout:\n");
            text.push_str(&out.stdout);
        }
        if !out.stderr.is_empty() {
            text.push_str("\n\nstderr:\n");
            text.push_str(&out.stderr);
        }
        if out.stdout.is_empty() && out.stderr.is_empty() {
            text.push_str("\n\n(no output)");
        }
        if out.timed_out || out.exit_code != Some(0) {
            Err(text)
        } else {
            Ok(text)
        }
    }
}

impl Tool for ShellTool {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn spec(&self) -> ToolSpec {
        let shell = if cfg!(windows) {
            "Windows PowerShell (powershell.exe)"
        } else {
            "sh"
        };
        ToolSpec {
            name: self.name().into(),
            description: format!(
                "Run a command with {shell}, starting in the working directory. Long output keeps its start and end. The command is stopped if it runs past the timeout."
            ),
            parameters: object_schema(
                json!({
                    "command": { "type": "string", "description": "The command to run." },
                    "timeout_secs": { "type": "integer", "minimum": 1, "description": "Optional shorter timeout in seconds." }
                }),
                &["command"],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        ToolResult::from_result(Self::run(ctx, args))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Toolbox;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn echo_succeeds_in_the_workdir() {
        let dir = tmp();
        std::fs::write(dir.path().join("marker.txt"), "here").unwrap();
        let listing = if cfg!(windows) {
            "Get-ChildItem -Name"
        } else {
            "ls"
        };
        let out = run_shell(
            &format!("echo hello; {listing}"),
            dir.path(),
            Duration::from_secs(60),
            4096,
        )
        .unwrap();
        assert_eq!(out.exit_code, Some(0), "{out:?}");
        assert!(out.stdout.contains("hello"));
        assert!(out.stdout.contains("marker.txt"));
        assert!(!out.timed_out);
    }

    #[test]
    fn exit_codes_come_through() {
        let dir = tmp();
        let out = run_shell("exit 3", dir.path(), Duration::from_secs(60), 4096).unwrap();
        assert_eq!(out.exit_code, Some(3));
        let native = if cfg!(windows) {
            "cmd /c exit 4"
        } else {
            "sh -c 'exit 4'"
        };
        let out = run_shell(native, dir.path(), Duration::from_secs(60), 4096).unwrap();
        assert_eq!(out.exit_code, Some(4));
    }

    #[test]
    fn long_commands_are_stopped_at_the_timeout() {
        let dir = tmp();
        let sleep = if cfg!(windows) {
            "Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let start = Instant::now();
        let out = run_shell(sleep, dir.path(), Duration::from_secs(2), 4096).unwrap();
        assert!(out.timed_out);
        assert_eq!(out.exit_code, None);
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn long_output_keeps_start_and_end() {
        let dir = tmp();
        let many = if cfg!(windows) {
            "1..5000 | ForEach-Object { \"line $_\" }"
        } else {
            "seq 1 5000 | sed 's/^/line /'"
        };
        let out = run_shell(many, dir.path(), Duration::from_secs(60), 1000).unwrap();
        assert_eq!(out.exit_code, Some(0));
        assert!(out.stdout.starts_with("line 1"));
        assert!(out.stdout.contains("bytes left out"));
        assert!(out.stdout.trim_end().ends_with("line 5000"));
        assert!(out.stdout_bytes > 20_000);
        assert!(out.stdout.len() < 1200);
    }

    #[test]
    fn capture_keeps_short_output_whole() {
        let captured = capture(&b"short"[..], 1000);
        assert_eq!(captured.text, "short");
        assert_eq!(captured.total, 5);
    }

    #[test]
    fn tool_reports_failure_and_respects_a_shorter_timeout() {
        let dir = tmp();
        let mut ctx = ToolContext::new(dir.path());
        ctx.shell_timeout = Duration::from_secs(60);
        let tools = Toolbox::standard();
        let failed = tools.call(&ctx, "shell", r#"{"command": "exit 2"}"#);
        assert!(!failed.ok);
        assert!(failed.content.starts_with("exit code 2"));
        let sleep = if cfg!(windows) {
            "Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let args = json!({ "command": sleep, "timeout_secs": 1 }).to_string();
        let slow = tools.call(&ctx, "shell", &args);
        assert!(!slow.ok);
        assert!(slow.content.starts_with("timed out"));
    }
}
