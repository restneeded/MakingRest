//! The shell tool. On Windows it runs PowerShell 7 (`pwsh.exe`) when it is installed and
//! Windows PowerShell (`powershell.exe`) otherwise. Elsewhere it runs `sh -c`. Each call
//! has a timeout, after which the process tree is killed, and each output stream is
//! capped, keeping the start and the end of long output.

use crate::failure::ToolFailure;
use crate::{Cancel, Tool, ToolContext, ToolResult, object_schema, parse_cap, string_arg};
use makingrest_models::ToolSpec;
use serde_json::{Value, json};
use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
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
    /// The run was stopped while the command ran, so it was killed.
    pub cancelled: bool,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
}

/// The command, ready to start, and a script file to delete once it has ended.
pub(crate) struct Prepared {
    pub(crate) command: Command,
    pub(crate) script: Option<PathBuf>,
}

/// The PowerShell script that wraps a command. It makes output UTF-8 and passes on the
/// exit status of the command's last statement: the native program's code when that
/// statement ran a program that failed, 1 when a cmdlet failed, and 0 when it worked,
/// even if an earlier program in the command failed.
#[cfg(any(windows, test))]
/// Turns `a && b` and `a || b`, which Windows PowerShell 5.1 cannot parse, into
/// `a; if ($?) { b }` and `a; if (-not $?) { b }`. Only operators outside quotes,
/// brackets, and braces count; a command with a here-string is left as it is. Models
/// write `cd folder && command` out of habit, and each one failed before this.
#[cfg_attr(not(windows), allow(dead_code))]
fn chain_for_classic(command: &str) -> String {
    if command.contains("@'") || command.contains("@\"") {
        return command.to_string();
    }
    let mut parts: Vec<(&str, String)> = Vec::new();
    let mut current = String::new();
    let (mut single, mut double, mut depth) = (false, false, 0i32);
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            '`' if double => {
                current.push(c);
                if let Some(next) = chars.next() {
                    current.push(next);
                }
                continue;
            }
            '(' | '{' | '[' if !single && !double => depth += 1,
            ')' | '}' | ']' if !single && !double => depth -= 1,
            '&' | '|' if !single && !double && depth == 0 && chars.peek() == Some(&c) => {
                chars.next();
                let op = if c == '&' { "&&" } else { "||" };
                parts.push((op, std::mem::take(&mut current)));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    if parts.is_empty() || single || double || depth != 0 {
        return command.to_string();
    }
    parts.push(("", current));
    // Built from the end, so a failure stops the rest of the chain.
    let mut tail = parts
        .last()
        .map(|(_, s)| s.trim().to_string())
        .unwrap_or_default();
    for i in (0..parts.len() - 1).rev() {
        let test = if parts[i].0 == "&&" { "$?" } else { "-not $?" };
        tail = format!("{}; if ({test}) {{ {tail} }}", parts[i].1.trim());
    }
    tail
}

// Windows PowerShell 5.1 writes `>` and Out-File as UTF-16 and Set-Content as the ANSI
// code page; files the file tools and other programs then misread. UTF-8 instead.
#[cfg(any(windows, test))]
fn powershell_script(command: &str) -> String {
    format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8\n$ProgressPreference = 'SilentlyContinue'\nforeach ($__mr_c in 'Out-File', 'Set-Content', 'Add-Content') {{ $PSDefaultParameterValues[\"$($__mr_c):Encoding\"] = 'utf8' }}\n{command}\n$__mr_ok = $?\nif ($__mr_ok) {{ exit 0 }}\nif ($LASTEXITCODE) {{ exit $LASTEXITCODE }}\nexit 1\n"
    )
}

/// Which PowerShell the shell tool runs. `MAKINGREST_POWERSHELL` names a program to use
/// instead, such as `powershell.exe` to stay on Windows PowerShell 5.1.
#[cfg(windows)]
fn powershell() -> &'static PowerShell {
    use std::sync::OnceLock;
    static FOUND: OnceLock<PowerShell> = OnceLock::new();
    FOUND.get_or_init(|| {
        let chosen = std::env::var_os("MAKINGREST_POWERSHELL")
            .map(PathBuf::from)
            .or_else(find_pwsh);
        match chosen {
            Some(program) => {
                let classic = program
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("powershell.exe"));
                PowerShell {
                    program,
                    modern: !classic,
                }
            }
            None => PowerShell {
                program: PathBuf::from("powershell.exe"),
                modern: false,
            },
        }
    })
}

#[cfg(windows)]
struct PowerShell {
    program: PathBuf,
    /// PowerShell 7, which has `&&` and `||`.
    modern: bool,
}

/// `pwsh.exe` on the PATH or where its installer puts it. The Store and winget install it
/// as an app alias, a link that `exists` does not see, so the link itself is checked.
#[cfg(windows)]
fn find_pwsh() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    let installed =
        std::env::var_os("ProgramFiles").map(|dir| PathBuf::from(dir).join("PowerShell").join("7"));
    on_path
        .into_iter()
        .chain(installed)
        .map(|dir| dir.join("pwsh.exe"))
        .find(|exe| exe.symlink_metadata().is_ok())
}

/// The shell the tool runs, as the model is told it.
pub fn shell_name() -> &'static str {
    #[cfg(windows)]
    {
        if powershell().modern {
            "PowerShell 7 (pwsh)"
        } else {
            "Windows PowerShell 5.1 (powershell.exe)"
        }
    }
    #[cfg(not(windows))]
    {
        "sh"
    }
}

/// What the model should know about the shell's syntax, or nothing.
fn syntax_note() -> &'static str {
    #[cfg(windows)]
    {
        if powershell().modern {
            " Use PowerShell syntax, not bash or cmd: there are no `<<` heredocs (write a file with a here-string, @'...'@ | Set-Content -Encoding utf8 path, with the closing '@ at the start of its line). `&&` and `||` work. `ls` and `dir` take no `-la` or `/b`; read_file lists a folder for less."
        } else {
            " Use PowerShell syntax, not bash or cmd: there are no `<<` heredocs (write a file with a here-string, @'...'@ | Set-Content -Encoding utf8 path, with the closing '@ at the start of its line). `&&` and `||` between commands work; the runtime turns them into `if ($?) { ... }`. Commands already run in the working directory, so there is no need to `cd` into it. `ls` and `dir` take no `-la` or `/b`; read_file lists a folder for less."
        }
    }
    #[cfg(not(windows))]
    {
        ""
    }
}

/// Names the run a command's facts belong to, for the helper that records them.
pub(crate) const RUN_ID_ENV: &str = "MAKINGREST_RUN_ID";

/// `run_id` is set only for a run that is not the one this process was started for.
pub(crate) fn shell_command(command: &str, run_id: Option<&str>) -> io::Result<Prepared> {
    #[cfg(windows)]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // The command goes in a script file rather than on the command line, so quotes
        // reach PowerShell as written and long commands do not hit the command line limit.
        // The byte order mark makes Windows PowerShell read the file as UTF-8.
        let path = std::env::temp_dir().join(format!(
            "makingrest-{}-{}.ps1",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        let command = if powershell().modern {
            command.to_string()
        } else {
            chain_for_classic(command)
        };
        // Set by the script, since a PowerShell kept running has its environment already.
        // It puts that back after each script.
        if let Some(run_id) = run_id {
            let run_id = run_id.replace('\'', "''");
            bytes.extend_from_slice(format!("$env:{RUN_ID_ENV} = '{run_id}'\n").as_bytes());
        }
        bytes.extend_from_slice(powershell_script(&command).as_bytes());
        std::fs::write(&path, bytes)?;
        let mut cmd = Command::new(&powershell().program);
        // ExecutionPolicy Bypass applies to this process only, so scripts the agent writes
        // can run without changing the machine policy.
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&path);
        // Python writes to a pipe in the Windows code page, so accented text arrives
        // garbled and printing some characters fails outright. PowerShell already reads
        // output as UTF-8; this makes Python write it that way too, unless the person
        // chose otherwise.
        if std::env::var_os("PYTHONIOENCODING").is_none() {
            cmd.env("PYTHONIOENCODING", "utf-8");
        }
        Ok(Prepared {
            command: cmd,
            script: Some(path),
        })
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(command);
        if let Some(run_id) = run_id {
            cmd.env(RUN_ID_ENV, run_id);
        }
        Ok(Prepared {
            command: cmd,
            script: None,
        })
    }
}

/// Starts a shell in the background for the first command to use, where shells are kept
/// running (PowerShell on Windows). Elsewhere it does nothing.
pub fn warm() {
    #[cfg(windows)]
    crate::pshost::warm(powershell().program.clone());
}

/// Runs one shell command in `cwd` and waits up to `timeout`.
pub fn run_shell(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    output_cap: usize,
) -> io::Result<ShellOutput> {
    run_shell_until(command, cwd, timeout, output_cap, None, None)
}

/// `run_shell`, but the command is also killed as soon as `cancel` says so, and records
/// facts under `run_id` when one is given.
pub fn run_shell_until(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    output_cap: usize,
    cancel: Option<&Cancel>,
    run_id: Option<&str>,
) -> io::Result<ShellOutput> {
    let Prepared {
        command: mut cmd,
        script,
    } = shell_command(command, run_id)?;
    // A PowerShell kept running takes the same script, without starting one each time.
    #[cfg(windows)]
    if let Some(path) = &script
        && let Some(result) = crate::pshost::run(
            &powershell().program,
            path,
            cwd,
            timeout,
            output_cap,
            cancel,
        )
    {
        let _ = std::fs::remove_file(path);
        return result;
    }
    let result = run_prepared(&mut cmd, cwd, timeout, output_cap, cancel);
    if let Some(path) = script {
        let _ = std::fs::remove_file(path);
    }
    result
}

/// Longest a command may take to be parsed, a cold shell start included.
const PARSE_LIMIT: Duration = Duration::from_secs(20);

/// What the shell's parser says is wrong with `command`, without running any of it. None
/// when it parses, or when the shell could not be asked.
pub fn syntax_error(command: &str) -> Option<String> {
    #[cfg(windows)]
    {
        /// The exit code that says the parser found errors.
        const FOUND: i32 = 3;
        let command = if powershell().modern {
            command.to_string()
        } else {
            chain_for_classic(command)
        };
        // As hex, so nothing in the command is read as part of this script.
        let hex: String = command.bytes().map(|b| format!("{b:02x}")).collect();
        let script = format!(
            "$__mr_h = '{hex}'\n\
             $__mr_b = New-Object byte[] ($__mr_h.Length / 2)\n\
             for ($__mr_i = 0; $__mr_i -lt $__mr_b.Length; $__mr_i++) {{ $__mr_b[$__mr_i] = [Convert]::ToByte($__mr_h.Substring(2 * $__mr_i, 2), 16) }}\n\
             $__mr_t = $null; $__mr_e = $null\n\
             [void][System.Management.Automation.Language.Parser]::ParseInput([System.Text.Encoding]::UTF8.GetString($__mr_b), [ref]$__mr_t, [ref]$__mr_e)\n\
             if ($__mr_e.Count -gt 0) {{ $__mr_e | Select-Object -First 3 | ForEach-Object {{ \"line $($_.Extent.StartLineNumber): $($_.Message)\" }}; exit {FOUND} }}"
        );
        let out = run_shell(&script, &std::env::temp_dir(), PARSE_LIMIT, 4096).ok()?;
        (out.exit_code == Some(FOUND)).then(|| out.stdout.trim().to_string())
    }
    #[cfg(not(windows))]
    {
        let out = run_program(
            "sh",
            &["-n", "-c", command],
            &[],
            &std::env::temp_dir(),
            PARSE_LIMIT,
            4096,
            None,
        )
        .ok()?;
        out.exit_code
            .is_some_and(|code| code != 0)
            .then(|| out.stderr.trim().to_string())
    }
}

/// Runs `program` with `args` straight, with no shell in between, so nothing in an
/// argument is read as shell syntax. Output, timeout and cancelling work as for a shell
/// command.
pub fn run_program(
    program: &str,
    args: &[&str],
    envs: &[(&str, &str)],
    cwd: &Path,
    timeout: Duration,
    output_cap: usize,
    cancel: Option<&Cancel>,
) -> io::Result<ShellOutput> {
    let envs: Vec<_> = envs
        .iter()
        .map(|&(key, value)| (key, Some(value)))
        .collect();
    run_program_with_env(program, args, &envs, cwd, timeout, output_cap, cancel)
}

/// `run_program`, where a variable without a value is removed from the environment the
/// program would otherwise inherit.
pub(crate) fn run_program_with_env(
    program: &str,
    args: &[&str],
    envs: &[(&str, Option<&str>)],
    cwd: &Path,
    timeout: Duration,
    output_cap: usize,
    cancel: Option<&Cancel>,
) -> io::Result<ShellOutput> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    for (key, value) in envs {
        match value {
            Some(value) => cmd.env(key, value),
            None => cmd.env_remove(key),
        };
    }
    run_prepared(&mut cmd, cwd, timeout, output_cap, cancel)
}

/// Starts a prepared command in `cwd` with no input, both output streams piped, and no
/// console window, as the start of a tree that can be ended whole.
pub(crate) fn spawn(cmd: &mut Command, cwd: &Path) -> io::Result<Child> {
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
    cmd.spawn()
}

fn run_prepared(
    cmd: &mut Command,
    cwd: &Path,
    timeout: Duration,
    output_cap: usize,
    cancel: Option<&Cancel>,
) -> io::Result<ShellOutput> {
    let mut child = spawn(cmd, cwd)?;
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
    let mut cancelled = false;
    let mut last_cancel_check = start;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(e) => {
                // It cannot be followed any more, so it is not left running unseen.
                kill_tree(&mut child);
                return Err(io::Error::new(e.kind(), WaitFailed(e)));
            }
        }
        if start.elapsed() >= timeout {
            timed_out = true;
        } else if let Some(cancel) = cancel
            && last_cancel_check.elapsed() >= Duration::from_millis(200)
        {
            last_cancel_check = Instant::now();
            cancelled = cancel.is_set();
        }
        if timed_out || cancelled {
            crate::killtree::stop_tree(&mut child);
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
        cancelled,
        stdout_bytes: out.total,
        stderr_bytes: err.total,
    })
}

/// A command that was started, and whose end could then not be waited for.
#[derive(Debug)]
struct WaitFailed(io::Error);

impl fmt::Display for WaitFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for WaitFailed {}

/// What the model is told when a command could not be run to its end.
pub(crate) fn run_failure(e: &io::Error) -> ToolFailure {
    use io::ErrorKind::*;
    if e.get_ref().is_some_and(|inner| inner.is::<WaitFailed>()) {
        return ToolFailure::new(
            "WaitFailed",
            format!("the command was started and then lost track of, so it was ended: {e}"),
            "check what it already did before running it again",
        );
    }
    // Nothing ran yet, and these pass: the system was short of something, or the shell
    // kept running for commands had ended, and the next command gets a new one.
    let passing = matches!(
        e.kind(),
        Interrupted
            | WouldBlock
            | TimedOut
            | ResourceBusy
            | ExecutableFileBusy
            | OutOfMemory
            | BrokenPipe
            | ConnectionReset
            | ConnectionAborted
            | NotConnected
    );
    let fix = if passing {
        "run the same command again".to_string()
    } else {
        format!(
            "check that {} can be started and that the working directory exists",
            shell_name()
        )
    };
    ToolFailure::new(
        "LaunchFailed",
        format!("could not start the shell: {e}"),
        fix,
    )
    .retryable(passing)
}

/// The output cap a call asks for, or `default`.
pub(crate) fn cap_arg(args: &Value, default: usize) -> Result<usize, ToolFailure> {
    let asked = match args.get("cap") {
        None | Some(Value::Null) => return Ok(default),
        Some(Value::String(text)) => parse_cap(text),
        Some(other) => parse_cap(&other.to_string()),
    };
    asked.map_err(|e| {
        ToolFailure::invalid_argument(e, "correct `cap`, or leave it out for the default")
    })
}

fn kill_tree(child: &mut Child) {
    crate::killtree::kill_tree(child);
}

#[derive(Debug, Default)]
struct Captured {
    text: String,
    total: usize,
}

/// Keeps roughly the first three quarters of `cap` bytes of a stream and the last
/// quarter, with a note about what was left out.
pub(crate) struct Capper {
    head_cap: usize,
    tail_cap: usize,
    head: Vec<u8>,
    tail: Vec<u8>,
    total: usize,
}

impl Capper {
    pub(crate) fn new(cap: usize) -> Self {
        let tail_cap = cap / 4;
        Self {
            head_cap: cap - tail_cap,
            tail_cap,
            head: Vec::new(),
            tail: Vec::new(),
            total: 0,
        }
    }

    pub(crate) fn push(&mut self, mut chunk: &[u8]) {
        self.total += chunk.len();
        if self.head.len() < self.head_cap {
            let take = (self.head_cap - self.head.len()).min(chunk.len());
            self.head.extend_from_slice(&chunk[..take]);
            chunk = &chunk[take..];
        }
        if !chunk.is_empty() {
            self.tail.extend_from_slice(chunk);
            if self.tail.len() > self.tail_cap * 2 {
                let cut = self.tail.len() - self.tail_cap;
                self.tail.drain(..cut);
            }
        }
    }

    /// How many bytes were pushed since the last take.
    #[cfg(test)]
    pub(crate) fn total(&self) -> usize {
        self.total
    }

    /// Takes everything pushed since the last take, cut to `cap` (or to this one's own cap
    /// when that is smaller), and starts over. While the stream is `open`, a character
    /// whose last bytes have not arrived yet is left for the next take.
    pub(crate) fn take(&mut self, cap: usize, open: bool) -> String {
        let own_cap = self.head_cap + self.tail_cap;
        let taken = std::mem::replace(self, Self::new(own_cap));
        let mut kept = taken.head;
        kept.extend_from_slice(&taken.tail);
        let mut total = taken.total;
        if open {
            let partial = kept.split_off(kept.len() - partial_char(&kept));
            total -= partial.len();
            self.push(&partial);
        }
        // When the middle is already gone, the start and the end kept here are each at
        // least as long as the ones `cap` asks for.
        let mut cut = Self::new(cap.min(own_cap));
        cut.tail = kept.split_off(cut.head_cap.min(kept.len()));
        cut.head = kept;
        cut.total = total;
        cut.finish().0
    }

    /// The text kept, and how many bytes the stream had in all.
    pub(crate) fn finish(mut self) -> (String, usize) {
        if self.tail.len() > self.tail_cap {
            let cut = self.tail.len() - self.tail_cap;
            self.tail.drain(..cut);
        }
        let kept = self.head.len() + self.tail.len();
        let mut text = String::from_utf8_lossy(&self.head).into_owned();
        if kept < self.total {
            text.push_str(&format!(
                "\n[... {} bytes left out ...]\n",
                self.total - kept
            ));
        }
        text.push_str(&String::from_utf8_lossy(&self.tail));
        (text, self.total)
    }
}

/// How many bytes at the end of `bytes` are the start of a UTF-8 character that is cut off.
fn partial_char(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let needed = match bytes[bytes.len() - back] {
            0x80..=0xBF => continue,
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => 1,
        };
        return if needed > back { back } else { 0 };
    }
    0
}

/// Reads a stream to the end, keeping it as `Capper` does.
fn capture<R: Read>(mut reader: R, cap: usize) -> Captured {
    let mut capper = Capper::new(cap);
    let mut buf = [0u8; 8192];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        capper.push(&buf[..n]);
    }
    let (text, total) = capper.finish();
    Captured { text, total }
}

pub struct ShellTool;

impl ShellTool {
    /// What the command came to. It is a failure only when it did not run to its end; one
    /// that ended with another code than 0 is a result that is not ok.
    fn run(ctx: &ToolContext, args: &Value) -> Result<ToolResult, ToolFailure> {
        let needs_command =
            |e: String| ToolFailure::invalid_argument(e, "set `command` to the command to run");
        let command = string_arg(args, "command").map_err(needs_command)?;
        if command.trim().is_empty() {
            return Err(needs_command("`command` is empty".into()));
        }
        // Before either way of running it, in the foreground or as a job.
        crate::guard::command(ctx, command)?;
        // A shell kept running would run the command in another folder instead.
        if !ctx.workdir.is_dir() {
            return Err(ToolFailure::new(
                "LaunchFailed",
                format!(
                    "the working directory {} does not exist",
                    ctx.workdir.display()
                ),
                "put the working directory back; no command can run without it",
            ));
        }
        // Anything but true or false is refused rather than taken as false: a command that
        // never ends would then hold the run up until the timeout.
        match args.get("background") {
            None | Some(Value::Null | Value::Bool(false)) => {}
            Some(Value::Bool(true)) => {
                return ctx
                    .jobs
                    .start(
                        command,
                        &ctx.workdir,
                        ctx.cancel.clone(),
                        ctx.run_id.as_deref(),
                    )
                    .map(ToolResult::ok);
            }
            Some(other) => {
                return Err(ToolFailure::invalid_argument(
                    format!("`background` must be true or false, not {other}"),
                    "set `background` to true, without quotes, or leave it out to wait for the command",
                ));
            }
        }
        let timeout = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .map(Duration::from_secs)
            .map_or(ctx.shell_timeout, |asked| asked.min(ctx.shell_timeout));
        let cap = cap_arg(args, ctx.output_cap)?;
        let out = run_shell_until(
            command,
            &ctx.workdir,
            timeout,
            cap,
            ctx.cancel.as_ref(),
            ctx.run_id.as_deref(),
        )
        .map_err(|e| run_failure(&e))?;
        // Neither is retryable: the command was ended part way, and what it had done by
        // then is not undone.
        let cut_short = if out.cancelled {
            Some(ToolFailure::new(
                "Cancelled",
                "the run was asked to stop, so the command was ended",
                "nothing to correct; if the run goes on later, check what the command already did before running it again",
            ))
        } else if out.timed_out {
            let fix = if timeout < ctx.shell_timeout {
                "leave out `timeout_secs` to give it longer, or set `background` to true if it is meant to keep running"
            } else {
                "set `background` to true if it is meant to keep running or needs longer, or split it into shorter commands"
            };
            Some(ToolFailure::new(
                "Timeout",
                format!(
                    "timed out after {:.1}s and was stopped",
                    timeout.as_secs_f64()
                ),
                fix,
            ))
        } else {
            None
        };
        if let Some(failure) = cut_short {
            return Err(failure
                .with_result("stdout", out.stdout)
                .with_result("stderr", out.stderr));
        }
        let mut text = match out.exit_code {
            Some(code) => format!("exit code {code}"),
            None => "ended without an exit code".to_string(),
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
        Ok(if out.exit_code == Some(0) {
            ToolResult::ok(text)
        } else {
            ToolResult::error(text)
        })
    }
}

impl Tool for ShellTool {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn spec(&self) -> ToolSpec {
        let (shell, syntax) = (shell_name(), syntax_note());
        ToolSpec {
            name: self.name().into(),
            description: format!(
                "Run a command with {shell}, starting in the working directory. Long output keeps its start and end. The command is stopped if it runs past the timeout. Set `background` for a launch, attach, server, or log that keeps running: it returns a job id at once, with no timeout.{syntax}"
            ),
            parameters: object_schema(
                json!({
                    "command": { "type": "string", "description": "The command to run." },
                    "background": { "type": "boolean", "description": "It and what it started end with the run." },
                    "timeout_secs": { "type": "integer", "minimum": 1, "description": "A shorter timeout." },
                    "read_only": { "type": "boolean", "description": "Planner only: declares that the project program it runs only reads. Default false." },
                    "cap": { "type": "string", "description": "Most output kept per stream, in bytes or like `64K` or `1M`. Default `16K`." }
                }),
                &["command"],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        Self::run(ctx, args).unwrap_or_else(ToolResult::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn and_and_or_chains_are_rewritten_for_windows_powershell() {
        assert_eq!(
            chain_for_classic("cd work && python -m unittest"),
            "cd work; if ($?) { python -m unittest }"
        );
        assert_eq!(
            chain_for_classic("a && b || c"),
            "a; if ($?) { b; if (-not $?) { c } }"
        );
        // Inside quotes, brackets, and here-strings it is not an operator.
        for kept in [
            "Write-Output 'a && b'",
            "python -c \"print(1 if a && b else 2)\"",
            "if ($x) { a && b }",
            "@'\na && b\n'@ | Set-Content f",
            "plain command",
        ] {
            assert_eq!(chain_for_classic(kept), kept);
        }
    }

    #[cfg(windows)]
    #[test]
    fn commands_chain_with_and_in_either_powershell() {
        if powershell().modern {
            assert_eq!(shell_name(), "PowerShell 7 (pwsh)");
        }
        let dir = std::env::temp_dir();
        let both = run_shell(
            "Write-Output a && Write-Output b",
            &dir,
            Duration::from_secs(60),
            10_000,
        )
        .unwrap();
        assert_eq!(both.exit_code, Some(0), "{}", both.stderr);
        assert!(both.stdout.contains('a') && both.stdout.contains('b'));
        // A failing program stops the chain and its exit code comes through.
        let stopped = run_shell(
            "cmd /c exit 3 && Write-Output never",
            &dir,
            Duration::from_secs(60),
            10_000,
        )
        .unwrap();
        assert_eq!(stopped.exit_code, Some(3));
        assert!(!stopped.stdout.contains("never"));
    }

    #[cfg(windows)]
    #[test]
    fn files_a_command_writes_are_utf8_not_utf16() {
        let dir = tempfile::tempdir().unwrap();
        let out = run_shell(
            "Write-Output 'caf\u{e9} ok' > a.txt; 'second' | Out-File b.txt; Set-Content c.txt 'third'",
            dir.path(),
            Duration::from_secs(60),
            10_000,
        )
        .unwrap();
        assert_eq!(out.exit_code, Some(0), "{}", out.stderr);
        for (name, text) in [
            ("a.txt", "caf\u{e9} ok"),
            ("b.txt", "second"),
            ("c.txt", "third"),
        ] {
            let bytes = std::fs::read(dir.path().join(name)).unwrap();
            assert!(!bytes.contains(&0), "{name}: {bytes:?}");
            let read = String::from_utf8(bytes).unwrap();
            assert_eq!(
                read.trim_start_matches('\u{feff}').trim_end(),
                text,
                "{name}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn python_is_told_to_write_utf8() {
        if std::env::var_os("PYTHONIOENCODING").is_some() {
            return;
        }
        let dir = std::env::temp_dir();
        let out = run_shell(
            "Write-Output \"enc=$env:PYTHONIOENCODING\"",
            &dir,
            Duration::from_secs(60),
            10_000,
        )
        .unwrap();
        assert!(out.stdout.contains("enc=utf-8"), "{}", out.stdout);
    }
    use crate::Toolbox;
    use crate::failure::check;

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
    fn an_earlier_failure_does_not_fail_a_command_whose_last_part_worked() {
        let dir = tmp();
        let command = if cfg!(windows) {
            "cmd /c exit 4; Write-Output done"
        } else {
            "sh -c 'exit 4'; echo done"
        };
        let out = run_shell(command, dir.path(), Duration::from_secs(60), 4096).unwrap();
        assert_eq!(out.exit_code, Some(0), "{out:?}");
        assert!(out.stdout.contains("done"));
    }

    #[test]
    fn quotes_reach_the_shell_as_written() {
        let dir = tmp();
        let command = r#"echo "it's" 'say "hi"'"#;
        let out = run_shell(command, dir.path(), Duration::from_secs(60), 4096).unwrap();
        assert_eq!(out.exit_code, Some(0), "{out:?}");
        assert!(out.stdout.contains("it's"), "{out:?}");
        assert!(out.stdout.contains(r#"say "hi""#), "{out:?}");
    }

    #[test]
    fn the_wrapper_passes_on_the_last_statement_status() {
        let script = powershell_script("Write-Output hi");
        let tail: Vec<&str> = script.lines().rev().take(4).collect();
        assert_eq!(
            tail,
            vec![
                "exit 1",
                "if ($LASTEXITCODE) { exit $LASTEXITCODE }",
                "if ($__mr_ok) { exit 0 }",
                "$__mr_ok = $?"
            ]
        );
    }

    #[test]
    fn a_run_id_reaches_its_own_command_and_not_the_next() {
        let dir = tmp();
        let show = if cfg!(windows) {
            "Write-Output \"run=[$env:MAKINGREST_RUN_ID]\""
        } else {
            "echo \"run=[$MAKINGREST_RUN_ID]\""
        };
        let run = |id: Option<&str>| {
            let limit = Duration::from_secs(60);
            run_shell_until(show, dir.path(), limit, 4096, None, id)
                .unwrap()
                .stdout
        };
        let before = run(None);
        assert!(run(Some("it's-x1")).contains("run=[it's-x1]"));
        assert_eq!(run(None), before);
    }

    #[test]
    fn a_cancel_kills_the_command_early() {
        let dir = tmp();
        let sleep = if cfg!(windows) {
            "Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let start = Instant::now();
        let cancel = Cancel::new(move || start.elapsed() > Duration::from_millis(500));
        let out = run_shell_until(
            sleep,
            dir.path(),
            Duration::from_secs(60),
            4096,
            Some(&cancel),
            None,
        )
        .unwrap();
        assert!(out.cancelled);
        assert!(!out.timed_out);
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "took {:?}",
            start.elapsed()
        );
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
    fn the_shell_cap_defaults_to_16k_and_can_be_changed_per_call() {
        let dir = tmp();
        std::fs::write(dir.path().join("big.txt"), "z".repeat(20_000)).unwrap();
        let ctx = ToolContext::new(dir.path());
        let tools = Toolbox::standard();
        let call = |cap: Value| {
            let mut args = json!({ "command": "cat big.txt" });
            if !cap.is_null() {
                args["cap"] = cap;
            }
            tools.call(&ctx, "shell", &args.to_string())
        };
        let kept = |out: &ToolResult| out.content.matches('z').count();
        let default = call(Value::Null);
        assert!(default.ok, "{}", default.content);
        assert!(default.content.contains("bytes left out"));
        assert!((16_000..=16_384).contains(&kept(&default)));
        for cap in [json!("1K"), json!(1024)] {
            let small = call(cap);
            assert!(small.content.contains("bytes left out"));
            assert!((1_000..=1_024).contains(&kept(&small)));
        }
        let large = call(json!("32K"));
        assert!(!large.content.contains("bytes left out"));
        assert_eq!(kept(&large), 20_000);
        let bad = call(json!("lots"));
        check::error(&bad, "InvalidArgument", false);
        assert!(
            bad.content.contains("`lots` is not an output cap"),
            "{}",
            bad.content
        );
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
        let value = check::error(&slow, "Timeout", false);
        assert_eq!(value["message"], "timed out after 1.0s and was stopped");
        assert!(value["fix"].as_str().unwrap().contains("`timeout_secs`"));
    }

    #[test]
    fn a_command_cut_short_keeps_its_output_beside_the_envelope() {
        let dir = tmp();
        let mut ctx = ToolContext::new(dir.path());
        ctx.shell_timeout = Duration::from_secs(3);
        let tools = Toolbox::standard();
        let command = if cfg!(windows) {
            "'so \"far\"'; [Console]::Error.WriteLine('oops'); Start-Sleep -Seconds 30"
        } else {
            "echo 'so \"far\"'; echo oops >&2; sleep 30"
        };
        let args = json!({ "command": command }).to_string();
        let check_output = |value: &Value| {
            assert_eq!(value["stdout"].as_str().unwrap().trim(), "so \"far\"");
            assert_eq!(value["stderr"].as_str().unwrap().trim(), "oops");
        };
        let slow = tools.call(&ctx, "shell", &args);
        let value = check::error_with_results(&slow, "Timeout", false);
        check_output(&value);
        assert!(value["fix"].as_str().unwrap().contains("`background`"));

        ctx.shell_timeout = Duration::from_secs(60);
        let start = Instant::now();
        ctx.cancel = Some(Cancel::new(move || {
            start.elapsed() > Duration::from_secs(3)
        }));
        let stopped = tools.call(&ctx, "shell", &args);
        check_output(&check::error_with_results(&stopped, "Cancelled", false));
    }

    #[test]
    fn a_command_that_fails_is_a_result_and_not_an_envelope() {
        let dir = tmp();
        let ctx = ToolContext::new(dir.path());
        let failed = Toolbox::standard().call(&ctx, "shell", r#"{"command": "echo out; exit 7"}"#);
        assert!(!failed.ok);
        assert!(
            failed.content.starts_with("exit code 7\n\nstdout:\nout"),
            "{}",
            failed.content
        );
    }

    #[test]
    fn calls_that_run_nothing_are_envelopes() {
        let dir = tmp();
        let mut ctx = ToolContext::new(dir.path());
        let tools = Toolbox::standard();
        for args in [
            "{}",
            r#"{"command": "  "}"#,
            r#"{"command": ["echo"]}"#,
            r#"{"command": "echo x", "background": "true"}"#,
            r#"{"command": "echo x", "background": 1}"#,
            r#"{"command": "echo x", "cap": 1}"#,
        ] {
            check::error(&tools.call(&ctx, "shell", args), "InvalidArgument", false);
        }
        ctx.workdir = dir.path().join("gone");
        let lost = tools.call(&ctx, "shell", r#"{"command": "echo x"}"#);
        let value = check::error(&lost, "LaunchFailed", false);
        assert!(value["message"].as_str().unwrap().contains("gone"));
    }

    #[test]
    fn a_failed_start_is_retryable_only_when_it_may_pass() {
        use io::ErrorKind::*;
        for (kind, passing) in [
            (NotFound, false),
            (PermissionDenied, false),
            (Other, false),
            (WouldBlock, true),
            (OutOfMemory, true),
            (ConnectionReset, true),
        ] {
            let failure = run_failure(&io::Error::from(kind));
            check::error(&failure.into(), "LaunchFailed", passing);
        }
        // Once it ran, running it again may do something twice.
        let e = io::Error::new(WouldBlock, WaitFailed(io::Error::from(WouldBlock)));
        check::error(&run_failure(&e).into(), "WaitFailed", false);
    }
}
