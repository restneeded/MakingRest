//! Cancellation-aware subprocess execution with concurrently drained output pipes.

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessErrorKind {
    Spawn,
    Wait,
    Timeout,
    Cancelled,
}

#[derive(Debug)]
pub struct ProcessError {
    pub kind: ProcessErrorKind,
    pub message: String,
}

impl ProcessError {
    fn new(kind: ProcessErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

fn cancelled(label: &str) -> ProcessError {
    ProcessError::new(
        ProcessErrorKind::Cancelled,
        format!("{label} was cancelled"),
    )
}

fn read_pipe(pipe: impl Read + Send + 'static) -> JoinHandle<std::io::Result<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut pipe = pipe;
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes)?;
        Ok(bytes)
    })
}

#[cfg(windows)]
fn kill_process_tree(child: &mut Child) {
    // Ghidra is launched through cmd.exe and dnSpy may launch its own helpers. Killing
    // only the immediate child leaves those processes alive and can keep cache locks held.
    let _ = Command::new("taskkill")
        .args(["/PID", &child.id().to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
}

#[cfg(unix)]
fn kill_process_tree(child: &mut Child) {
    // run_captured places the child in a new process group, so a negative PID kills the
    // whole tree rather than just a launcher process.
    let _ = Command::new("/bin/kill")
        .args(["-KILL", &format!("-{}", child.id())])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
}

fn finish_cancelled(
    child: &mut Child,
    stdout: JoinHandle<std::io::Result<Vec<u8>>>,
    stderr: JoinHandle<std::io::Result<Vec<u8>>>,
    error: ProcessError,
) -> ProcessError {
    kill_process_tree(child);
    let _ = child.wait();
    let _ = stdout.join();
    let _ = stderr.join();
    error
}

/// Runs a subprocess to completion, draining stdout and stderr on separate threads.
/// Cancellation and timeout both terminate the complete process tree.
pub fn run_captured(
    command: &mut Command,
    timeout: Duration,
    cancel: &dyn Fn() -> bool,
    label: &str,
) -> Result<Output, ProcessError> {
    if cancel() {
        return Err(cancelled(label));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| {
        ProcessError::new(
            ProcessErrorKind::Spawn,
            format!("could not start {label}: {e}"),
        )
    })?;
    let stdout = read_pipe(child.stdout.take().expect("piped stdout"));
    let stderr = read_pipe(child.stderr.take().expect("piped stderr"));
    let start = Instant::now();
    // Fast tools end within milliseconds, so the first checks are close together.
    let mut pause = Duration::from_millis(1);
    let status: ExitStatus = loop {
        if cancel() {
            return Err(finish_cancelled(
                &mut child,
                stdout,
                stderr,
                cancelled(label),
            ));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < timeout => {
                let remaining = timeout.saturating_sub(start.elapsed());
                std::thread::sleep(pause.min(remaining));
                pause = (pause * 2).min(Duration::from_millis(25));
            }
            Ok(None) => {
                return Err(finish_cancelled(
                    &mut child,
                    stdout,
                    stderr,
                    ProcessError::new(
                        ProcessErrorKind::Timeout,
                        format!("{label} timed out after {timeout:?}"),
                    ),
                ));
            }
            Err(e) => {
                return Err(finish_cancelled(
                    &mut child,
                    stdout,
                    stderr,
                    ProcessError::new(
                        ProcessErrorKind::Wait,
                        format!("waiting for {label} failed: {e}"),
                    ),
                ));
            }
        }
    };
    let stdout = stdout.join().map_err(|_| {
        ProcessError::new(
            ProcessErrorKind::Wait,
            format!("reading {label} stdout failed"),
        )
    })?;
    let stderr = stderr.join().map_err(|_| {
        ProcessError::new(
            ProcessErrorKind::Wait,
            format!("reading {label} stderr failed"),
        )
    })?;
    Ok(Output {
        status,
        stdout: stdout.map_err(|e| {
            ProcessError::new(
                ProcessErrorKind::Wait,
                format!("reading {label} stdout failed: {e}"),
            )
        })?,
        stderr: stderr.map_err(|e| {
            ProcessError::new(
                ProcessErrorKind::Wait,
                format!("reading {label} stderr failed: {e}"),
            )
        })?,
    })
}
