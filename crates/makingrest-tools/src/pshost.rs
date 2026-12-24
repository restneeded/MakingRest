//! A PowerShell kept running to run shell commands and checks in, on Windows.
//!
//! Starting PowerShell costs about 0.7 s, which every shell command and every check used
//! to pay: more than the command itself almost always. A host is started once and then
//! given one script at a time, the same script file a fresh PowerShell would have run
//! with `-File`, so a command's output, its exit code, `exit` inside it, and its errors
//! come out as they did.
//!
//! The host takes its scripts over a local TCP connection, never its standard input,
//! which stays closed so a command that reads input gets end of file, as before. Before
//! each script the host goes to the working folder, and after it puts back the
//! environment variables it started with, so nothing one command sets reaches the next.
//! Output is read from the host's own standard output and error, up to a marker line
//! with a random token that the host writes after each script.
//!
//! A command that runs past its time, or is stopped, ends the host and what that command
//! started; programs earlier commands left running in the background are spared, as they
//! were when each command had a PowerShell of its own. The next command gets another
//! host. Hosts are kept in a small pool so commands can run at the same time, and one is
//! started ahead of need so the first command does not wait for it.
//!
//! `MAKINGREST_SHELL_HOST=0` turns hosts off, and every command gets a fresh PowerShell.

use crate::shell::{Capper, ShellOutput};
use crate::{Cancel, killtree};
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

/// Hosts kept idle at most. More run at once when commands overlap.
const POOL_SIZE: usize = 2;
/// How long a new host may take to start and connect.
const START_LIMIT: Duration = Duration::from_secs(20);
/// How long to wait for a command's output to arrive after it has ended.
const DRAIN_LIMIT: Duration = Duration::from_secs(2);
/// A host holding more than this after a command, and still after a garbage collection,
/// is replaced. Windows PowerShell holds about 80 MB after its first command and 100 to
/// 115 MB after a few hundred, with passing peaks near 150 MB that a collection clears.
const HOST_MEMORY_LIMIT: u64 = 130 << 20;
/// Asks a host's .NET to let go of what it no longer uses.
const COLLECT_SCRIPT: &str =
    "[System.GC]::Collect()\n[System.GC]::WaitForPendingFinalizers()\n[System.GC]::Collect()\n";
/// How often a running command is checked for its timeout and a stop.
const POLL: Duration = Duration::from_millis(25);

const HOST_SCRIPT: &str = r#"param([int]$Port, [string]$Token)
$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$__mr_env = @{}
foreach ($__mr_e in @(Get-ChildItem env:)) { $__mr_env[$__mr_e.Name] = $__mr_e.Value }
$__mr_utf8 = New-Object System.Text.UTF8Encoding($false)
$__mr_client = New-Object System.Net.Sockets.TcpClient('127.0.0.1', $Port)
$__mr_stream = $__mr_client.GetStream()
$__mr_reader = New-Object System.IO.StreamReader($__mr_stream, $__mr_utf8)
$__mr_writer = New-Object System.IO.StreamWriter($__mr_stream, $__mr_utf8)
$__mr_writer.AutoFlush = $true
$__mr_writer.WriteLine($Token)
while ($null -ne ($__mr_line = $__mr_reader.ReadLine())) {
  $__mr_parts = $__mr_line.Split([char]9)
  $__mr_id = $__mr_parts[0]
  Set-Location -LiteralPath $__mr_parts[1]
  [Environment]::CurrentDirectory = $__mr_parts[1]
  $global:LASTEXITCODE = 0
  $__mr_code = 0
  try { & $__mr_parts[2] | Out-Default; $__mr_code = $LASTEXITCODE }
  catch { [Console]::Error.WriteLine(($_ | Out-String)); $__mr_code = 1 }
  if ($null -eq $__mr_code) { $__mr_code = 0 }
  foreach ($__mr_e in @(Get-ChildItem env:)) {
    if (-not $__mr_env.ContainsKey($__mr_e.Name)) { [Environment]::SetEnvironmentVariable($__mr_e.Name, $null) }
  }
  foreach ($__mr_k in @($__mr_env.Keys)) {
    if ([Environment]::GetEnvironmentVariable($__mr_k) -cne $__mr_env[$__mr_k]) { [Environment]::SetEnvironmentVariable($__mr_k, $__mr_env[$__mr_k]) }
  }
  # An idle host must not keep the folder open, or a worktree a command ran in cannot be removed.
  Set-Location -LiteralPath $PSHOME
  [Environment]::CurrentDirectory = $PSHOME
  [Console]::Out.Flush()
  [Console]::Out.Write("`n<<mr-end-$Token-$__mr_id>>`n")
  [Console]::Out.Flush()
  [Console]::Error.Write("`n<<mr-end-$Token-$__mr_id>>`n")
  [Console]::Error.Flush()
  $__mr_writer.WriteLine("$__mr_id $__mr_code")
}
"#;

struct Host {
    child: Child,
    conn: BufReader<TcpStream>,
    out: Receiver<Vec<u8>>,
    err: Receiver<Vec<u8>>,
    token: String,
    next: u64,
    /// Processes under the host when the last command ended: left running in the
    /// background by earlier commands, and spared when a later one is stopped.
    background: HashSet<u32>,
}

fn pool() -> &'static Mutex<Vec<Host>> {
    static POOL: OnceLock<Mutex<Vec<Host>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(Vec::new()))
}

/// Whether hosts are on: everywhere on Windows unless `MAKINGREST_SHELL_HOST=0`.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("MAKINGREST_SHELL_HOST")
            .map(|v| !matches!(v.trim(), "0" | "false" | "off" | "no"))
            .unwrap_or(true)
    })
}

/// A host being started in the background, for the next command that finds none idle.
fn starting() -> &'static Mutex<Option<thread::JoinHandle<io::Result<Host>>>> {
    static STARTING: OnceLock<Mutex<Option<thread::JoinHandle<io::Result<Host>>>>> =
        OnceLock::new();
    STARTING.get_or_init(|| Mutex::new(None))
}

/// Starts a host in the background when none is idle or starting, so the next command
/// does not wait for one.
pub fn warm(program: PathBuf) {
    if !enabled() || pool().lock().map(|p| !p.is_empty()).unwrap_or(true) {
        return;
    }
    let Ok(mut starting) = starting().lock() else {
        return;
    };
    if starting.is_none() {
        *starting = Some(thread::spawn(move || Host::start(&program)));
    }
}

/// An idle host, the one being started if there is none (waiting for it, since that is
/// sooner than starting another), or a new one.
fn take(program: &Path) -> io::Result<Host> {
    if let Some(host) = pool().lock().ok().and_then(|mut p| p.pop()) {
        return Ok(host);
    }
    let pending = starting().lock().ok().and_then(|mut s| s.take());
    if let Some(Ok(Ok(host))) = pending.map(thread::JoinHandle::join) {
        return Ok(host);
    }
    Host::start(program)
}

fn give_back(host: Host) {
    let Ok(mut pool) = pool().lock() else {
        return;
    };
    if pool.len() < POOL_SIZE {
        pool.push(host);
    } else {
        drop(pool);
        host.end();
    }
}

fn token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h = RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.write_u32(std::process::id());
    format!("{:016x}", h.finish())
}

fn host_script_path() -> io::Result<PathBuf> {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    if let Some(path) = PATH.get() {
        return Ok(path.clone());
    }
    let path = std::env::temp_dir().join(format!("makingrest-host-{}.ps1", std::process::id()));
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(HOST_SCRIPT.as_bytes());
    std::fs::write(&path, bytes)?;
    Ok(PATH.get_or_init(|| path).clone())
}

fn collect_script_path() -> io::Result<PathBuf> {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    if let Some(path) = PATH.get() {
        return Ok(path.clone());
    }
    let path = std::env::temp_dir().join(format!("makingrest-collect-{}.ps1", std::process::id()));
    std::fs::write(&path, COLLECT_SCRIPT)?;
    Ok(PATH.get_or_init(|| path).clone())
}

fn reader_thread(mut stream: impl Read + Send + 'static) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });
    rx
}

impl Host {
    fn start(program: &Path) -> io::Result<Host> {
        let script = host_script_path()?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let token = token();
        let mut cmd = Command::new(program);
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&script)
        .args(["-Port", &port.to_string(), "-Token", &token])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        if std::env::var_os("PYTHONIOENCODING").is_none() {
            cmd.env("PYTHONIOENCODING", "utf-8");
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn()?;
        let out = reader_thread(child.stdout.take().expect("stdout is piped"));
        let err = reader_thread(child.stderr.take().expect("stderr is piped"));
        listener.set_nonblocking(true)?;
        let deadline = Instant::now() + START_LIMIT;
        let conn = loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false)?;
                    stream.set_nodelay(true)?;
                    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                    let mut reader = BufReader::new(stream);
                    let mut first = String::new();
                    // Only the host started here knows the token; anything else that
                    // connects is turned away.
                    if reader.read_line(&mut first).is_ok() && first.trim() == token {
                        reader.get_ref().set_read_timeout(Some(POLL))?;
                        break reader;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    killtree::kill_tree(&mut child);
                    return Err(e);
                }
            }
            if Instant::now() >= deadline || matches!(child.try_wait(), Ok(Some(_))) {
                killtree::kill_tree(&mut child);
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the PowerShell host did not start",
                ));
            }
            thread::sleep(Duration::from_millis(5));
        };
        Ok(Host {
            child,
            conn,
            out,
            err,
            token,
            next: 0,
            background: HashSet::new(),
        })
    }

    /// Whether it holds more than `HOST_MEMORY_LIMIT`, even after it is asked to collect
    /// its garbage. Only a host past the limit is asked, so most commands pay nothing.
    fn grown(&mut self, cwd: &Path) -> bool {
        let over = |host: &Host| {
            killtree::working_set(host.child.id()).is_some_and(|b| b > HOST_MEMORY_LIMIT)
        };
        if !over(self) {
            return false;
        }
        let Ok(script) = collect_script_path() else {
            return true;
        };
        match self.run(&script, cwd, Duration::from_secs(10), 4096, None) {
            Ok((_, true)) => over(self),
            _ => true,
        }
    }

    fn end(mut self) {
        killtree::kill_tree_sparing(&mut self.child, &self.background);
    }

    /// Runs one script. Returns the output and whether the host can take another.
    fn run(
        &mut self,
        script: &Path,
        cwd: &Path,
        timeout: Duration,
        output_cap: usize,
        cancel: Option<&Cancel>,
    ) -> io::Result<(ShellOutput, bool)> {
        // Output left by a process that finished just after the previous end marker is
        // not part of this command either.
        discard_pending(&self.out);
        discard_pending(&self.err);
        self.next += 1;
        let id = self.next;
        let marker = format!("\n<<mr-end-{}-{id}>>\n", self.token).into_bytes();
        let line = format!("{id}\t{}\t{}\n", cwd.display(), script.display());
        self.conn.get_mut().write_all(line.as_bytes())?;
        let start = Instant::now();
        let mut reply = String::new();
        let mut last_cancel_check = start;
        let (mut timed_out, mut cancelled) = (false, false);
        // The exit code, or None when the host ended or was ended.
        let code: Option<i32> = loop {
            match self.conn.read_line(&mut reply) {
                Ok(0) => break None,
                Ok(_) if reply.ends_with('\n') => {
                    let mut words = reply.split_whitespace();
                    if words.next() == Some(&id.to_string()) {
                        break words.next().and_then(|c| c.parse().ok()).or(Some(0));
                    }
                    reply.clear();
                }
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break None,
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
                break None;
            }
        };
        let alive = code.is_some();
        let exit_code = match code {
            Some(code) => Some(code),
            None if timed_out || cancelled => {
                killtree::kill_tree_sparing(&mut self.child, &self.background);
                None
            }
            // The host ended on its own, as with [Environment]::Exit: its code is the
            // command's.
            None => {
                let deadline = Instant::now() + DRAIN_LIMIT;
                loop {
                    if let Ok(Some(status)) = self.child.try_wait() {
                        break status.code();
                    }
                    if Instant::now() >= deadline {
                        killtree::kill_tree_sparing(&mut self.child, &self.background);
                        break None;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            }
        };
        let (stdout, stdout_bytes) = drain(&self.out, &marker, output_cap, alive);
        let (stderr, stderr_bytes) = drain(&self.err, &marker, output_cap, alive);
        if alive {
            self.background = killtree::descendants(self.child.id());
        }
        // A background process shares this host's stdout/stderr. If it writes after the
        // end marker, those bytes would otherwise be waiting in a reader channel and be
        // attributed to the next command. Retire this host but spare the background
        // processes, just as a fresh PowerShell per command used to do.
        let reusable = alive && self.background.is_empty();
        if alive && !reusable {
            killtree::kill_tree_sparing(&mut self.child, &self.background);
        }
        Ok((
            ShellOutput {
                exit_code,
                stdout,
                stderr,
                timed_out,
                cancelled,
                stdout_bytes,
                stderr_bytes,
            },
            reusable,
        ))
    }
}

/// Reads one command's output from `rx` up to `marker`, keeping it as the shell tool
/// does. When the host has ended there is no marker, and everything left is read.
fn drain(rx: &Receiver<Vec<u8>>, marker: &[u8], cap: usize, alive: bool) -> (String, usize) {
    let mut capper = Capper::new(cap);
    let mut pending: Vec<u8> = Vec::new();
    let deadline = Instant::now() + DRAIN_LIMIT;
    loop {
        let wait = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok(chunk) => {
                pending.extend_from_slice(&chunk);
                if alive && let Some(at) = find(&pending, marker) {
                    capper.push(&pending[..at]);
                    // Anything after the marker was written by a program a command left
                    // running, after the command ended; it belongs to no command.
                    break;
                }
                // Keep enough back to find a marker split across reads.
                let keep = if alive { marker.len() } else { 0 };
                if pending.len() > keep {
                    let cut = pending.len() - keep;
                    capper.push(&pending[..cut]);
                    pending.drain(..cut);
                }
            }
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {
                capper.push(&pending);
                break;
            }
        }
    }
    capper.finish()
}

fn discard_pending(rx: &Receiver<Vec<u8>>) {
    while rx.try_recv().is_ok() {}
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Runs a prepared script file in a host. None when no host could be had, and the caller
/// starts a fresh PowerShell instead.
pub fn run(
    program: &Path,
    script: &Path,
    cwd: &Path,
    timeout: Duration,
    output_cap: usize,
    cancel: Option<&Cancel>,
) -> Option<io::Result<ShellOutput>> {
    if !enabled() {
        return None;
    }
    let mut host = take(program).ok()?;
    let result = host.run(script, cwd, timeout, output_cap, cancel);
    match result {
        Ok((output, true)) => {
            if host.grown(cwd) {
                // A fresh one starts in the background, which a model's next reply
                // usually gives time for.
                host.end();
                warm(program.to_path_buf());
                return Some(Ok(output));
            }
            give_back(host);
            // Another host for the next command to start on, if none is idle.
            warm(program.to_path_buf());
            Some(Ok(output))
        }
        Ok((output, false)) => {
            let _ = host.child.wait();
            warm(program.to_path_buf());
            Some(Ok(output))
        }
        Err(e) => {
            host.end();
            Some(Err(e))
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::run_shell;
    use std::time::{Duration, Instant};

    const LONG: Duration = Duration::from_secs(60);

    fn shell(command: &str, dir: &std::path::Path) -> crate::ShellOutput {
        run_shell(command, dir, LONG, 64 * 1024).unwrap()
    }

    #[test]
    fn commands_after_the_first_do_not_start_powershell_again() {
        let dir = tempfile::tempdir().unwrap();
        shell("echo warm", dir.path());
        let start = Instant::now();
        for i in 0..10 {
            let out = shell(&format!("echo n{i}"), dir.path());
            assert_eq!(out.exit_code, Some(0), "{out:?}");
            assert_eq!(out.stdout.trim(), format!("n{i}"), "{out:?}");
        }
        // Ten fresh PowerShells take seven seconds or more.
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn exit_codes_errors_and_output_come_through_as_from_a_fresh_powershell() {
        let dir = tempfile::tempdir().unwrap();
        let out = shell("if ($true) { exit 7 }; 'after'", dir.path());
        assert_eq!(out.exit_code, Some(7), "{out:?}");
        assert!(!out.stdout.contains("after"), "{out:?}");
        let out = shell("throw 'boom'", dir.path());
        assert_eq!(out.exit_code, Some(1), "{out:?}");
        assert!(out.stderr.contains("boom"), "{out:?}");
        let out = shell("Write-Error 'bad'; 'still here'", dir.path());
        assert_eq!(out.exit_code, Some(0), "{out:?}");
        assert!(out.stderr.contains("bad"), "{out:?}");
        assert!(out.stdout.contains("still here"), "{out:?}");
        let out = shell(
            "cmd /c \"echo to-out & echo to-err 1>&2 & exit 5\"",
            dir.path(),
        );
        assert_eq!(out.exit_code, Some(5), "{out:?}");
        assert!(out.stdout.contains("to-out"), "{out:?}");
        assert!(out.stderr.contains("to-err"), "{out:?}");
        let out = shell("[Console]::Out.Write('no newline')", dir.path());
        assert_eq!(out.stdout, "no newline", "{out:?}");
        let out = shell("'é ü 中'", dir.path());
        assert_eq!(out.stdout.trim(), "é ü 中", "{out:?}");
    }

    #[test]
    fn one_command_leaves_nothing_behind_for_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        shell(
            "$env:MR_LEFT = 'x'; Set-Location sub; $script:v = 1",
            dir.path(),
        );
        let out = shell("\"[$env:MR_LEFT] $((Get-Location).Path)\"", dir.path());
        let (left, at) = out.stdout.trim().split_once(' ').unwrap();
        assert_eq!(left, "[]", "{out:?}");
        // The temp folder can be spelled short, as `RUNNER~1`, on one side only.
        assert_eq!(
            std::fs::canonicalize(at).unwrap(),
            std::fs::canonicalize(dir.path()).unwrap(),
            "{out:?}"
        );
        // A variable the host had at the start keeps its value.
        let out = shell("$env:PATH = 'nothing'; 'set'", dir.path());
        assert_eq!(out.exit_code, Some(0));
        let out = shell("cmd /c ver", dir.path());
        assert_eq!(out.exit_code, Some(0), "{out:?}");
    }

    #[test]
    fn a_command_reading_input_gets_none_and_does_not_hang() {
        let dir = tempfile::tempdir().unwrap();
        let start = Instant::now();
        let out = run_shell(
            "$x = [Console]::In.ReadToEnd(); \"len=$($x.Length)\"",
            dir.path(),
            Duration::from_secs(20),
            4096,
        )
        .unwrap();
        assert!(!out.timed_out, "{out:?}");
        assert!(out.stdout.contains("len=0"), "{out:?}");
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_command_that_ends_powershell_gives_its_code_and_the_next_one_still_runs() {
        let dir = tempfile::tempdir().unwrap();
        let out = shell("'bye'; [Environment]::Exit(6)", dir.path());
        assert_eq!(out.exit_code, Some(6), "{out:?}");
        assert!(out.stdout.contains("bye"), "{out:?}");
        let out = shell("'next'", dir.path());
        assert_eq!(out.exit_code, Some(0), "{out:?}");
        assert_eq!(out.stdout.trim(), "next");
    }

    #[test]
    fn delayed_background_output_does_not_join_the_next_command() {
        let dir = tempfile::tempdir().unwrap();
        let out = shell(
            "$p = Start-Process -FilePath cmd.exe -ArgumentList '/c','ping -n 3 127.0.0.1 >nul & echo delayed & echo done >done.txt' -NoNewWindow -PassThru; 'first'",
            dir.path(),
        );
        assert_eq!(out.exit_code, Some(0), "{out:?}");
        assert!(out.stdout.contains("first"), "{out:?}");

        // The next command is still running when the background program writes, which also
        // shows that program was left to finish.
        let out = shell(
            "for ($i = 0; $i -lt 200 -and -not (Test-Path done.txt); $i++) { Start-Sleep -Milliseconds 100 }; Start-Sleep -Milliseconds 300; 'second'",
            dir.path(),
        );
        assert_eq!(out.exit_code, Some(0), "{out:?}");
        assert_eq!(out.stdout.trim(), "second", "{out:?}");
        assert!(
            dir.path().join("done.txt").exists(),
            "the background program was ended"
        );
    }

    #[test]
    fn a_timeout_ends_the_command_but_spares_what_earlier_commands_left_running() {
        let dir = tempfile::tempdir().unwrap();
        // Hosts are shared by the tests in this process, so this one keeps to whichever
        // it gets: the background program is started and checked through the same calls.
        let out = shell(
            "$p = Start-Process -FilePath ping.exe -ArgumentList '-n','60','127.0.0.1' -WindowStyle Hidden -PassThru; $p.Id",
            dir.path(),
        );
        let pid: u32 = out.stdout.trim().parse().expect("a process id");
        let out = run_shell(
            "Start-Sleep -Seconds 30",
            dir.path(),
            Duration::from_secs(2),
            4096,
        )
        .unwrap();
        assert!(out.timed_out, "{out:?}");
        let alive = shell(
            &format!("[bool](Get-Process -Id {pid} -ErrorAction SilentlyContinue)"),
            dir.path(),
        );
        let _ = shell(
            &format!("Stop-Process -Id {pid} -Force -ErrorAction SilentlyContinue"),
            dir.path(),
        );
        assert_eq!(alive.stdout.trim(), "True", "{alive:?}");
        // And the command after the timeout runs as normal.
        assert_eq!(shell("'ok'", dir.path()).stdout.trim(), "ok");
    }

    #[test]
    fn the_marker_is_found_when_split_across_reads() {
        let (tx, rx) = std::sync::mpsc::channel();
        let marker = b"\n<<mr-end-t-1>>\n";
        tx.send(b"hello\n<<mr-e".to_vec()).unwrap();
        tx.send(b"nd-t-1>>\nlater".to_vec()).unwrap();
        let (text, _) = super::drain(&rx, marker, 4096, true);
        assert_eq!(text, "hello");
    }
}
