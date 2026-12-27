//! Cancellation-aware subprocess execution with concurrently drained output pipes.

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long to wait for more output of a process that ended by itself. A process it left
/// behind can hold its pipes open for as long as it lives.
const QUIET_AFTER_EXIT: Duration = Duration::from_secs(10);
/// The same for a process that was killed.
const QUIET_AFTER_KILL: Duration = Duration::from_secs(2);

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
    /// What it wrote before it was stopped.
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl ProcessError {
    fn new(kind: ProcessErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }
}

fn cancelled(label: &str) -> ProcessError {
    ProcessError::new(
        ProcessErrorKind::Cancelled,
        format!("{label} was cancelled"),
    )
}

/// A pipe read on its own thread, so that what was read can be had before it closes.
struct Pipe {
    bytes: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<std::io::Result<()>>,
}

impl Pipe {
    fn read(mut pipe: impl Read + Send + 'static) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let shared = bytes.clone();
        let reader = std::thread::spawn(move || {
            let mut chunk = vec![0; 64 * 1024];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => return Ok(()),
                    Ok(n) => shared
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
        });
        Self { bytes, reader }
    }

    fn len(&self) -> usize {
        self.bytes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Waits until the pipe closes, nothing has come for `quiet`, or `stop` says so.
    fn settle(&self, quiet: Duration, stop: &dyn Fn() -> bool) {
        let mut last = (self.len(), Instant::now());
        let mut pause = Duration::from_millis(1);
        while !self.reader.is_finished() && last.1.elapsed() < quiet && !stop() {
            std::thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_millis(25));
            let len = self.len();
            if len != last.0 {
                last = (len, Instant::now());
            }
        }
    }

    fn take(self) -> std::io::Result<Vec<u8>> {
        if self.reader.is_finished() {
            self.reader
                .join()
                .unwrap_or_else(|_| Err(std::io::Error::other("the reader panicked")))?;
        }
        let mut bytes = self.bytes.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(std::mem::take(&mut *bytes))
    }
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

fn stop(child: &mut Child, stdout: Pipe, stderr: Pipe, error: ProcessError) -> ProcessError {
    kill_process_tree(child);
    let _ = child.wait();
    for pipe in [&stdout, &stderr] {
        pipe.settle(QUIET_AFTER_KILL, &|| false);
    }
    ProcessError {
        stdout: stdout.take().unwrap_or_default(),
        stderr: stderr.take().unwrap_or_default(),
        ..error
    }
}

/// Runs a subprocess to completion, draining stdout and stderr on separate threads.
/// Cancellation and timeout both terminate the complete process tree, and the error keeps
/// what it wrote until then.
pub fn run_captured(
    command: &mut Command,
    timeout: Duration,
    cancel: &dyn Fn() -> bool,
    label: &str,
) -> Result<Output, ProcessError> {
    run_captured_with(command, timeout, cancel, label, &|_| {})
}

/// The same, and shows the process to `started` as soon as it runs.
pub(crate) fn run_captured_with(
    command: &mut Command,
    timeout: Duration,
    cancel: &dyn Fn() -> bool,
    label: &str,
    started: &dyn Fn(&Child),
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
    started(&child);
    let stdout = Pipe::read(child.stdout.take().expect("piped stdout"));
    let stderr = Pipe::read(child.stderr.take().expect("piped stderr"));
    let start = Instant::now();
    // Fast tools end within milliseconds, so the first checks are close together.
    let mut pause = Duration::from_millis(1);
    let status: ExitStatus = loop {
        if cancel() {
            return Err(stop(&mut child, stdout, stderr, cancelled(label)));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < timeout => {
                let remaining = timeout.saturating_sub(start.elapsed());
                std::thread::sleep(pause.min(remaining));
                pause = (pause * 2).min(Duration::from_millis(25));
            }
            Ok(None) => {
                return Err(stop(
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
                return Err(stop(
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
    // One that ended just in time still gets a moment for its last output.
    let limit = timeout.saturating_add(QUIET_AFTER_KILL);
    for pipe in [&stdout, &stderr] {
        pipe.settle(QUIET_AFTER_EXIT, &|| cancel() || start.elapsed() >= limit);
    }
    let read = |pipe: Pipe, name: &str| {
        pipe.take().map_err(|e| {
            ProcessError::new(
                ProcessErrorKind::Wait,
                format!("reading {label} {name} failed: {e}"),
            )
        })
    };
    Ok(Output {
        status,
        stdout: read(stdout, "stdout")?,
        stderr: read(stderr, "stderr")?,
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn cmd(line: &str) -> Command {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("cmd.exe");
        command.raw_arg(format!("/D /C {line}"));
        command
    }

    #[test]
    fn a_timeout_keeps_what_was_written() {
        let start = Instant::now();
        let error = run_captured(
            &mut cmd("echo first& echo problem 1>&2& ping -n 60 127.0.0.1 >nul"),
            Duration::from_secs(2),
            &|| false,
            "a slow tool",
        )
        .unwrap_err();
        assert_eq!(error.kind, ProcessErrorKind::Timeout);
        assert!(error.message.contains("a slow tool timed out after 2s"));
        assert_eq!(String::from_utf8_lossy(&error.stdout).trim(), "first");
        assert_eq!(String::from_utf8_lossy(&error.stderr).trim(), "problem");
        assert!(start.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn a_process_left_behind_does_not_keep_the_result() {
        let start = Instant::now();
        let output = run_captured(
            &mut cmd("echo done& start /b ping -n 40 127.0.0.1"),
            Duration::from_secs(3),
            &|| false,
            "a launcher",
        )
        .unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("done"));
        assert!(start.elapsed() < Duration::from_secs(20));
    }
}
