//! A probe of one function's entry, made with the bundled `frida-inject`.
//!
//! The helper loads `frida_agent.js` into the target, which hooks the function and prints every
//! call as a line. The hook is taken out by asking the script and waiting for its answer. Without
//! an answer, ending the helper closes the session, and Frida then unloads the script by itself.
//! The helper is in a job, so that it ends with this process however that ends.
//!
//! Frida never unmaps its library. What stays in the target is 33 MB for each probe that no thread
//! runs in.

use super::process::{SCANNED_SLOTS, TargetProcess, slots};
use super::{
    NATIVE_STACK_SLOTS, NativeAccess, NativeHit, NativeProbe, NativeRegisters, NativeWatchPlan,
    ProbePoll,
};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::Deserialize;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::PCWSTR;

const AGENT: &str = include_str!("frida_agent.js");
/// How long the helper may take to get the hook into the target.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(30);
/// How much longer than the watch the script stays when nobody ends it.
const LIFETIME_MARGIN: Duration = Duration::from_secs(5);
/// How long each step of detaching may take.
const DETACH_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a target may take to end after the helper lost it.
const EXIT_TIMEOUT: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(25);
/// The most of the helper's error output that is kept.
const MAX_STDERR: u64 = 4096;

/// A line of the script.
#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Line {
    Ready {
        before: String,
        after: String,
    },
    Hit(RawHit),
    Fail {
        why: String,
        message: String,
    },
    Bye {
        /// The calls while the hook was in, also those that were not printed.
        seen: u64,
        /// Whether the code is as it was.
        restored: bool,
    },
}

#[derive(Deserialize)]
struct RawHit {
    thread: u32,
    rip: String,
    general: Vec<String>,
    flags: u32,
    xmm: String,
    stack: String,
}

/// A running helper.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    stderr: Option<JoinHandle<String>>,
    /// Where threads outside of any module ran before.
    others: HashSet<u64>,
    /// Where the threads of Frida run.
    homes: HashSet<u64>,
    _script: tempfile::TempPath,
    _job: OwnedHandle,
}

/// Hooks the function at the address of a plan for [`NativeAccess::Execute`].
pub struct FridaProbe {
    helper: PathBuf,
    pid: u32,
    cancelled: fn() -> bool,
    process: Option<TargetProcess>,
    session: Option<Session>,
    code_before: Vec<u8>,
    code_after: Vec<u8>,
    /// Hits that `poll` returned.
    delivered: u64,
    /// Hits that came after that.
    undelivered: u64,
    bye: Option<(u64, bool)>,
}

impl FridaProbe {
    /// `helper` is `frida-inject`. Attaching can take seconds, and ends early once `cancelled`
    /// says so.
    pub fn new(helper: PathBuf, pid: u32, cancelled: fn() -> bool) -> Self {
        Self {
            helper,
            pid,
            cancelled,
            process: None,
            session: None,
            code_before: Vec::new(),
            code_after: Vec::new(),
            delivered: 0,
            undelivered: 0,
            bye: None,
        }
    }

    fn start(&mut self, plan: &NativeWatchPlan) -> WbResult<()> {
        self.process = Some(TargetProcess::open(self.pid)?);
        self.session = Some(self.launch(plan).map_err(|e| {
            self.unavailable(format!("could not start {}: {e}", self.helper.display()))
        })?);
        let deadline = Instant::now() + ATTACH_TIMEOUT;
        loop {
            if (self.cancelled)() {
                return Err(TypedFailure::new(
                    "NativeProbeCancelled",
                    "the probe was cancelled before it was in the target",
                    "run it again",
                ));
            }
            if Instant::now() >= deadline {
                return Err(
                    self.unavailable(format!("the hook was not in process {} in time", self.pid))
                );
            }
            if self.exit_code().is_some() {
                return Err(TypedFailure::process_not_found(self.pid));
            }
            match self.session().lines.recv_timeout(TICK) {
                Ok(text) => match self.parse(&text)? {
                    Line::Ready { before, after } => {
                        self.code_before = self.bytes(&before)?;
                        self.code_after = self.bytes(&after)?;
                        self.find_frida();
                        return Ok(());
                    }
                    Line::Fail { why, message } => return Err(self.refused(plan, &why, &message)),
                    _ => return Err(self.malformed("a hit before the hook was in")),
                },
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    if self.wait_for_exit().is_some() {
                        return Err(TypedFailure::process_not_found(self.pid));
                    }
                    let said = self.helper_error();
                    return Err(
                        self.unavailable(format!("could not hook process {}: {said}", self.pid))
                    );
                }
            }
        }
    }

    fn launch(&self, plan: &NativeWatchPlan) -> std::io::Result<Session> {
        let settings = serde_json::json!({
            "address": format!("0x{:x}", plan.address()),
            "hits": plan.max_hits(),
            "lifetime": (plan.ttl() + LIFETIME_MARGIN).as_millis() as u64,
            "stack": SCANNED_SLOTS * 8,
        });
        let mut script = tempfile::Builder::new()
            .prefix("makingrest-probe-")
            .suffix(".js")
            .tempfile()?;
        write!(script, "const PLAN = {settings};\n{AGENT}")?;
        script.flush()?;
        let script = script.into_temp_path();
        let others = self.thread_homes();
        let job = kill_on_close_job()?;
        // Without a console of its own the helper would get Ctrl+C too, and end before the hook
        // is out.
        let mut child = Command::new(&self.helper)
            .args(["-p", &self.pid.to_string(), "-R", "qjs", "-i", "-s"])
            .arg(&script)
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let assigned = unsafe {
            AssignProcessToJobObject(
                HANDLE(job.as_raw_handle()),
                HANDLE(AsRawHandle::as_raw_handle(&child)),
            )
        };
        if let Err(e) = assigned {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e.into());
        }
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        // The script prints no more hits than the plan allows, so this does not grow without end.
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if !line.trim().is_empty() && sender.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = std::thread::spawn(move || {
            let mut text = Vec::new();
            let mut stderr = stderr;
            let _ = stderr.by_ref().take(MAX_STDERR).read_to_end(&mut text);
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
            String::from_utf8_lossy(&text).trim().to_string()
        });
        Ok(Session {
            stdin: child.stdin.take(),
            child,
            lines,
            stderr: Some(stderr),
            others,
            homes: HashSet::new(),
            _script: script,
            _job: job,
        })
    }

    fn session(&self) -> &Session {
        self.session.as_ref().expect("the helper was started")
    }

    fn exit_code(&self) -> Option<u32> {
        self.process.as_ref().and_then(TargetProcess::exit_code)
    }

    /// The helper may notice the end of the target before its exit code is there.
    fn wait_for_exit(&self) -> Option<u32> {
        let deadline = Instant::now() + EXIT_TIMEOUT;
        loop {
            let code = self.exit_code();
            if code.is_some() || Instant::now() >= deadline {
                return code;
            }
            std::thread::sleep(TICK);
        }
    }

    /// What a helper that is ending by itself printed.
    fn helper_error(&mut self) -> String {
        let session = self.session.as_mut().expect("the helper was started");
        wait_or_kill(&mut session.child);
        let said = session
            .stderr
            .take()
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default();
        if said.is_empty() {
            "the helper ended without a reason".into()
        } else {
            said
        }
    }

    fn unavailable(&self, message: String) -> TypedFailure {
        TypedFailure::new(
            "NativeAttachUnavailable",
            message,
            "the process may be protected, suspended or run with more rights; reading its memory does not need this",
        )
    }

    fn refused(&self, plan: &NativeWatchPlan, why: &str, message: &str) -> TypedFailure {
        let address = plan.address();
        if why == "entry" {
            TypedFailure::invalid_argument(
                format!("0x{address:x} is not a function entry to hook: {message}"),
                "pass the first byte of a function; for other code use `mem native watch --access execute`",
            )
        } else {
            TypedFailure::new(
                "NativeAttachUnavailable",
                format!("could not hook 0x{address:x}: {message}"),
                "the function may be too short to hook; try `mem native watch --access execute`",
            )
        }
    }

    fn malformed(&self, what: &str) -> TypedFailure {
        let what: String = what.chars().take(300).collect();
        failed(format!("the helper printed something unexpected: {what}"))
    }

    fn parse(&self, text: &str) -> WbResult<Line> {
        // This is also how the helper prints an error of the script.
        serde_json::from_str(text).map_err(|_| self.malformed(text))
    }

    fn bytes(&self, hex: &str) -> WbResult<Vec<u8>> {
        unhex(hex).ok_or_else(|| self.malformed("bytes that are not hex"))
    }

    fn hit(&mut self, raw: &RawHit) -> Option<NativeHit> {
        let general: Vec<u64> = raw
            .general
            .iter()
            .map(|text| address(text))
            .collect::<Option<_>>()?;
        let xmm: Vec<u128> = unhex(&raw.xmm)?
            .as_chunks::<16>()
            .0
            .iter()
            .map(|value| u128::from_le_bytes(*value))
            .collect();
        let mut stack = slots(&unhex(&raw.stack)?);
        stack.truncate(SCANNED_SLOTS);
        let mut returns = self.process.as_mut()?.returns(&stack);
        // At an entry the first slot is the return address, also when no call put it there.
        if let Some(first) = stack.first()
            && returns.first().is_none_or(|(slot, _)| *slot != 0)
        {
            returns.insert(0, (0, *first));
        }
        stack.truncate(NATIVE_STACK_SLOTS);
        Some(NativeHit {
            thread_id: raw.thread,
            registers: NativeRegisters {
                general: general.try_into().ok()?,
                rip: address(&raw.rip)?,
                rflags: raw.flags,
                xmm: xmm.try_into().ok()?,
            },
            code_before: self.code_before.clone(),
            code_after: self.code_after.clone(),
            stack,
            returns,
        })
    }

    fn thread_homes(&self) -> HashSet<u64> {
        self.process
            .as_ref()
            .map(TargetProcess::foreign_thread_homes)
            .unwrap_or_default()
    }

    /// Remembers where Frida runs, as early as possible: the target can start such threads too.
    fn find_frida(&mut self) {
        let now = self.thread_homes();
        if let Some(session) = self.session.as_mut()
            && session.homes.is_empty()
        {
            session.homes = now.difference(&session.others).copied().collect();
        }
    }

    /// Reads what is still printed until the script says that the hook is out.
    fn take_rest(&mut self) {
        let deadline = Instant::now() + DETACH_TIMEOUT;
        while self.bye.is_none() && Instant::now() < deadline {
            match self.session().lines.recv_timeout(TICK) {
                Ok(text) => match self.parse(&text) {
                    Ok(Line::Hit(_)) => self.undelivered += 1,
                    Ok(Line::Bye { seen, restored }) => self.bye = Some((seen, restored)),
                    _ => {}
                },
                Err(RecvTimeoutError::Timeout) if self.exit_code().is_none() => {}
                Err(_) => break,
            }
        }
    }

    /// Frida can hang a target that ends while it is loaded.
    fn finish_exit(&self) {
        if let Some(process) = &self.process {
            process.finish_exit(DETACH_TIMEOUT);
        }
    }

    fn stop(&mut self) -> WbResult<()> {
        self.find_frida();
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        if let Some(stdin) = session.stdin.as_mut() {
            let _ = stdin.write_all(b"end\n").and_then(|()| stdin.flush());
        }
        self.take_rest();
        let mut session = self.session.take().expect("the helper was started");
        // The helper ends once its input does.
        session.stdin = None;
        wait_or_kill(&mut session.child);
        if self.exit_code().is_some() {
            self.finish_exit();
            return Ok(());
        }
        let restart = |message: String| {
            TypedFailure::new(
                "NativeDetachFailed",
                message,
                "restart the target before relying on it",
            )
        };
        if let Some((_, false)) = self.bye {
            return Err(restart(format!(
                "the code of process {} is not as it was before the hook",
                self.pid
            )));
        }
        // The threads of Frida can end a moment after the helper.
        let deadline = Instant::now() + DETACH_TIMEOUT;
        loop {
            if self.exit_code().is_some() {
                self.finish_exit();
                return Ok(());
            }
            if self.thread_homes().is_disjoint(&session.homes) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(restart(format!("Frida still runs in process {}", self.pid)));
            }
            std::thread::sleep(TICK);
        }
    }
}

impl NativeProbe for FridaProbe {
    fn kind(&self) -> &'static str {
        "frida_interceptor"
    }

    fn attach(&mut self, plan: &NativeWatchPlan) -> WbResult<()> {
        if self.session.is_some() {
            return Err(TypedFailure::invalid_argument(
                "the probe is attached already",
                "detach it first",
            ));
        }
        if plan.access() != NativeAccess::Execute {
            return Err(TypedFailure::invalid_argument(
                "a function entry can only be probed for being executed",
                "watch data with `mem native watch`",
            ));
        }
        *self = Self::new(std::mem::take(&mut self.helper), self.pid, self.cancelled);
        self.start(plan).map_err(|failure| {
            // A hook that stayed matters more than why there is no probe.
            match self.detach() {
                Ok(()) => failure,
                Err(mut stuck) => {
                    stuck.message = format!("{}; before that: {}", stuck.message, failure.message);
                    stuck
                }
            }
        })
    }

    fn poll(&mut self, wait: Duration) -> WbResult<ProbePoll> {
        let Some(session) = &self.session else {
            return Err(TypedFailure::invalid_argument(
                "the probe is not attached",
                "attach it first",
            ));
        };
        match session.lines.recv_timeout(wait) {
            Ok(text) => match self.parse(&text)? {
                Line::Hit(raw) => match self.hit(&raw) {
                    Some(hit) => {
                        self.delivered += 1;
                        Ok(ProbePoll::Hit(Box::new(hit)))
                    }
                    None => {
                        self.undelivered += 1;
                        Err(self.malformed("a hit that cannot be read"))
                    }
                },
                Line::Fail { message, .. } => {
                    Err(failed(format!("the hook could not go on: {message}")))
                }
                Line::Bye { seen, restored } => {
                    self.bye = Some((seen, restored));
                    Err(failed("the hook ended by itself".into()))
                }
                Line::Ready { .. } => Err(self.malformed("a second start")),
            },
            Err(RecvTimeoutError::Timeout) => {
                Ok(self.exit_code().map_or(ProbePoll::Idle, ProbePoll::Exited))
            }
            Err(RecvTimeoutError::Disconnected) => match self.wait_for_exit() {
                Some(code) => Ok(ProbePoll::Exited(code)),
                None => {
                    let said = self.helper_error();
                    Err(failed(format!("the helper lost the target: {said}")))
                }
            },
        }
    }

    fn detach(&mut self) -> WbResult<()> {
        let result = self.stop();
        self.process = None;
        result
    }

    fn dropped(&self) -> u64 {
        match self.bye {
            Some((seen, _)) => seen.saturating_sub(self.delivered),
            None => self.undelivered,
        }
    }
}

impl Drop for FridaProbe {
    fn drop(&mut self) {
        let _ = self.detach();
    }
}

fn failed(message: String) -> TypedFailure {
    TypedFailure::new(
        "NativeProbeFailed",
        message,
        "check that the target is still running and probe again",
    )
}

fn address(text: &str) -> Option<u64> {
    u64::from_str_radix(text.strip_prefix("0x")?, 16).ok()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let digit = |byte: u8| (byte as char).to_digit(16).map(|digit| digit as u8);
    text.as_bytes()
        .chunks(2)
        .map(|pair| match pair {
            [high, low] => Some(digit(*high)? << 4 | digit(*low)?),
            _ => None,
        })
        .collect()
}

fn wait_or_kill(child: &mut Child) {
    let deadline = Instant::now() + DETACH_TIMEOUT;
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Windows closes the handle however this process ends, and then ends what is in the job.
fn kill_on_close_job() -> std::io::Result<OwnedHandle> {
    unsafe {
        let job = OwnedHandle::from_raw_handle(CreateJobObjectW(None, PCWSTR::null())?.0);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            HANDLE(job.as_raw_handle()),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        )?;
        Ok(job)
    }
}
