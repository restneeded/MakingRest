//! Shell commands left running in the background: `shell` with `background` set starts
//! one, `job_output` reads what it printed, and `job_kill` ends it.
//!
//! A job runs in a shell of its own, not in one of the PowerShells kept for foreground
//! commands (see `pshost`), since those take one command at a time.
//!
//! Jobs belong to the run's `ToolContext` and its clones, so an executor working in this
//! process shares its planner's. When the last clone goes, as when a run ends, is stopped,
//! or fails, every job and every program a job started is ended, so a run that is resumed
//! starts with none. A stop also ends running jobs at once. If this process is killed, the
//! system ends them on Windows (see `killtree::TreeGuard`).

use crate::failure::ToolFailure;
use crate::killtree::{self, Survivor, TreeGuard};
use crate::shell::{Capper, Prepared, cap_arg, run_failure, shell_command, spawn};
use crate::{Cancel, Tool, ToolContext, ToolResult, object_schema, string_arg};
use makingrest_models::ToolSpec;
use serde_json::{Value, json};
use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// Jobs that may run at once. Each holds a shell of its own.
const MAX_RUNNING: usize = 8;
/// Output kept per stream until it is read. Longer output keeps its start and its end.
const UNREAD_CAP: usize = 256 * 1024;
/// The longest `job_output` waits for a job to end.
const MAX_WAIT: Duration = Duration::from_secs(30);
/// How long after a job ended its last output may still be arriving. A program it left
/// running can hold a stream open for good, so the end of the stream is not waited for.
const DRAIN_LIMIT: Duration = Duration::from_secs(2);
/// How long a job that was told to end may take to do so.
const KILL_LIMIT: Duration = Duration::from_secs(3);
/// How often a job is checked for its end while a call waits on it.
const POLL: Duration = Duration::from_millis(25);
/// How often a job nobody is waiting on is checked for its end and for a stop.
const WATCH: Duration = Duration::from_millis(200);

/// A panic elsewhere must not keep a job from being ended.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The background jobs of one run. Clones share them.
#[derive(Clone, Default)]
pub struct Jobs(Arc<Registry>);

impl fmt::Debug for Jobs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Jobs({})", lock(&self.0.jobs).len())
    }
}

#[derive(Default)]
struct Registry {
    /// Every job started, in order: `job-1` is the first. Ended ones stay, so their
    /// output can still be read and ids are never used twice.
    jobs: Mutex<Vec<Arc<Job>>>,
}

impl Drop for Registry {
    fn drop(&mut self) {
        for job in lock(&self.jobs).iter() {
            let _ = job.end(End::Stopped);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// The command ended on its own, with its exit code if it had one.
    Exited(Option<i32>),
    /// `job_kill` ended it.
    Killed,
    /// The run was stopped or ended.
    Stopped,
}

impl fmt::Display for End {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            End::Exited(Some(code)) => write!(f, "ended with exit code {code}"),
            End::Exited(None) => f.write_str("ended without an exit code"),
            End::Killed => f.write_str("was ended by job_kill"),
            End::Stopped => f.write_str("was ended because the run was asked to stop"),
        }
    }
}

struct Job {
    id: String,
    command: String,
    started: Instant,
    process: Mutex<Process>,
    out: Arc<Mutex<Stream>>,
    err: Arc<Mutex<Stream>>,
}

struct Process {
    /// Kept after it ended: while it is held, its process id is not given to another.
    child: Child,
    guard: TreeGuard,
    script: Option<PathBuf>,
    end: Option<(End, Instant)>,
    /// What an earlier kill could not end.
    left: Vec<Survivor>,
    /// Makes the command's state unreadable, as when the system refuses to tell it.
    #[cfg(test)]
    unreadable: bool,
}

impl Process {
    /// Notes whether the command has ended on its own. An error says that this could not
    /// be read, not that anything is wrong with the command.
    fn check(&mut self) -> io::Result<Option<(End, Instant)>> {
        #[cfg(test)]
        if self.unreadable {
            return Err(io::Error::other("made unreadable"));
        }
        if self.end.is_none()
            && let Some(status) = self.child.try_wait()?
        {
            self.ended(End::Exited(status.code()));
        }
        Ok(self.end)
    }

    fn ended(&mut self, end: End) {
        self.end = Some((end, Instant::now()));
        if let Some(script) = self.script.take() {
            let _ = std::fs::remove_file(script);
        }
    }
}

/// One output stream: what has arrived and not been read yet.
struct Stream {
    unread: Capper,
    open: bool,
}

/// Collects `reader` until it ends, so the job never waits on a full pipe.
fn collect(mut reader: impl Read + Send + 'static) -> Arc<Mutex<Stream>> {
    let stream = Arc::new(Mutex::new(Stream {
        unread: Capper::new(UNREAD_CAP),
        open: true,
    }));
    let filled = Arc::clone(&stream);
    thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => lock(&filled).unread.push(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        lock(&filled).open = false;
    });
    stream
}

/// Why a job's state could not be told. Nothing was read, so asking again loses nothing.
fn wait_failure(id: &str, e: &io::Error) -> ToolFailure {
    ToolFailure::new(
        "WaitFailed",
        format!("could not tell whether {id} is still running: {e}"),
        "call job_output again; if it keeps failing, end the job with job_kill",
    )
    .retryable(true)
}

/// Why a job was not ended whole. `ended` says whether the command itself was.
fn kill_failure(id: &str, ended: bool, left: &[Survivor]) -> ToolFailure {
    if left.is_empty() {
        return ToolFailure::new(
            "KillFailed",
            format!("{id} was told to end and is still running"),
            "call job_kill again",
        )
        .retryable(true);
    }
    let pids: Vec<String> = left.iter().map(|p| p.pid.to_string()).collect();
    let state = if ended { "ended" } else { "is still running" };
    // The system says no each time, so the same call would not help.
    ToolFailure::new(
        "KillFailed",
        format!(
            "{id} {state}, but the system refused to end these processes of it: {}",
            pids.join(", ")
        ),
        "they likely run as administrator: go on without ending them, and say in your report that they must be closed by hand",
    )
}

impl Job {
    fn check(&self) -> io::Result<Option<(End, Instant)>> {
        lock(&self.process).check()
    }

    /// Whether the job counts as running. One whose state cannot be read does.
    fn is_running(&self) -> bool {
        !matches!(self.check(), Ok(Some(_)))
    }

    /// Ends the command and everything it started. For a job that had already ended this
    /// ends what it left running, and says how the job itself had ended.
    fn end(&self, how: End) -> Result<Option<End>, ToolFailure> {
        let mut process = lock(&self.process);
        let before = process.check().ok().flatten().map(|(end, _)| end);
        let mut left = std::mem::take(&mut process.left);
        left.extend(killtree::try_kill_tree(&mut process.child));
        left.sort_by_key(|p| p.pid);
        left.dedup();
        process.guard.end();
        // The system ends processes a moment after it is told to.
        let told = Instant::now();
        let ended = loop {
            let ended = before.is_some() || matches!(process.child.try_wait(), Ok(Some(_)));
            left.retain(Survivor::is_running);
            if (ended && left.is_empty()) || told.elapsed() >= KILL_LIMIT {
                break ended;
            }
            thread::sleep(POLL);
        };
        if ended && before.is_none() {
            process.ended(how);
        }
        process.left.clone_from(&left);
        if ended && left.is_empty() {
            Ok(before)
        } else {
            Err(kill_failure(&self.id, ended, &left))
        }
    }

    /// Follows the job until it ends, and ends it when the run is asked to stop.
    fn watch(&self, cancel: Option<&Cancel>) {
        while self.is_running() {
            if cancel.is_some_and(Cancel::is_set) {
                let _ = self.end(End::Stopped);
            }
            thread::sleep(WATCH);
        }
    }

    /// Waits until the job ends, for at most `limit`, or until the run is asked to stop.
    fn wait(&self, limit: Duration, cancel: Option<&Cancel>) -> io::Result<()> {
        let start = Instant::now();
        let mut last_cancel_check = start;
        while self.check()?.is_none() && start.elapsed() < limit {
            if last_cancel_check.elapsed() >= WATCH {
                last_cancel_check = Instant::now();
                if cancel.is_some_and(Cancel::is_set) {
                    break;
                }
            }
            thread::sleep(POLL);
        }
        Ok(())
    }

    /// How the job is doing, and what it printed since the last time this was asked.
    /// When its state cannot be told, the output is left for the next time.
    fn read(&self, cap: usize) -> io::Result<String> {
        let mut text = match self.check()? {
            None => format!(
                "{} is still running after {}s",
                self.id,
                self.started.elapsed().as_secs()
            ),
            Some((end, at)) => {
                let open = || lock(&self.out).open || lock(&self.err).open;
                while open() && at.elapsed() < DRAIN_LIMIT {
                    thread::sleep(POLL);
                }
                format!("{} {end}", self.id)
            }
        };
        let mut quiet = true;
        for (name, stream) in [("stdout", &self.out), ("stderr", &self.err)] {
            let mut stream = lock(stream);
            let open = stream.open;
            let new = stream.unread.take(cap, open);
            if !new.is_empty() {
                quiet = false;
                text.push_str(&format!("\n\n{name}:\n{new}"));
            }
        }
        if quiet {
            text.push_str("\n\n(no new output)");
        }
        Ok(text)
    }

    /// One line naming the job, for a call that named none that exists.
    fn line(&self) -> String {
        let state = match self.check() {
            Ok(Some((end, _))) => end.to_string(),
            Ok(None) => "is running".to_string(),
            Err(_) => "is in a state that cannot be read".to_string(),
        };
        let mut command = self
            .command
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if let Some((at, _)) = command.char_indices().nth(80) {
            command.truncate(at);
            command.push_str("...");
        }
        format!("{} {state}: {command}", self.id)
    }
}

impl Jobs {
    /// Starts `command` in `cwd` and returns what the model is told, with the job's id.
    pub(crate) fn start(
        &self,
        command: &str,
        cwd: &Path,
        cancel: Option<Cancel>,
        run_id: Option<&str>,
    ) -> Result<String, ToolFailure> {
        // Held until the job is in the list, so calls at the same time get ids of their
        // own and cannot pass the limit together.
        let mut jobs = lock(&self.0.jobs);
        let running: Vec<&Arc<Job>> = jobs.iter().filter(|job| job.is_running()).collect();
        if running.len() >= MAX_RUNNING {
            let running: Vec<String> = running.iter().map(|job| job.line()).collect();
            // Nothing was started, and a place comes free when any of them ends.
            return Err(ToolFailure::new(
                "TooManyJobs",
                format!(
                    "not started: {MAX_RUNNING} background jobs are already running\n{}",
                    running.join("\n")
                ),
                "end one with job_kill, or wait for one to finish with job_output and `wait_secs`",
            )
            .retryable(true));
        }
        let Prepared {
            command: mut cmd,
            script,
        } = shell_command(command, run_id).map_err(|e| run_failure(&e))?;
        let mut child = spawn(&mut cmd, cwd).map_err(|e| {
            if let Some(script) = &script {
                let _ = std::fs::remove_file(script);
            }
            run_failure(&e)
        })?;
        let guard = TreeGuard::new(&child);
        let out = collect(child.stdout.take().expect("stdout is piped"));
        let err = collect(child.stderr.take().expect("stderr is piped"));
        let id = format!("job-{}", jobs.len() + 1);
        let job = Arc::new(Job {
            id: id.clone(),
            command: command.to_string(),
            started: Instant::now(),
            process: Mutex::new(Process {
                child,
                guard,
                script,
                end: None,
                left: Vec::new(),
                #[cfg(test)]
                unreadable: false,
            }),
            out,
            err,
        });
        jobs.push(Arc::clone(&job));
        drop(jobs);
        thread::spawn(move || job.watch(cancel.as_ref()));
        // Memory takes a shell result that gives no exit code for a command that worked,
        // and starting one says nothing about that, so this opens by saying so.
        Ok(format!(
            "exit code not known yet: the command is running in the background as {id}. Read its output with job_output and end it with job_kill."
        ))
    }

    /// The job a call names with `job_id`.
    fn find(&self, args: &Value) -> Result<Arc<Job>, ToolFailure> {
        let id = string_arg(args, "job_id").map_err(|e| {
            ToolFailure::invalid_argument(
                e,
                "set `job_id` to the id shell returned, such as `job-1`",
            )
        })?;
        let jobs = lock(&self.0.jobs);
        if let Some(job) = jobs.iter().find(|job| job.id == id.trim()) {
            return Ok(Arc::clone(job));
        }
        if jobs.is_empty() {
            return Err(ToolFailure::new(
                "JobNotFound",
                format!("there is no job `{id}`: none was started in this session of the run"),
                "start one with shell and `background` set to true",
            ));
        }
        let known: Vec<String> = jobs.iter().map(|job| job.line()).collect();
        Err(ToolFailure::new(
            "JobNotFound",
            format!(
                "there is no job `{id}`. The jobs are:\n{}",
                known.join("\n")
            ),
            "use the id of one of the jobs listed",
        ))
    }
}

/// Reads what a background job printed.
pub struct JobOutput;

impl JobOutput {
    fn run(ctx: &ToolContext, args: &Value) -> Result<String, ToolFailure> {
        let job = ctx.jobs.find(args)?;
        // Settled before anything is read, so a bad argument does not lose output.
        let cap = cap_arg(args, ctx.output_cap)?;
        let wait = match args.get("wait_secs") {
            None | Some(Value::Null) => Duration::ZERO,
            Some(secs) => secs.as_u64().map(Duration::from_secs).ok_or_else(|| {
                ToolFailure::invalid_argument(
                    format!("`wait_secs` must be a whole number of seconds, not {secs}"),
                    format!(
                        "set `wait_secs` to a number from 0 to {}, or leave it out",
                        MAX_WAIT.as_secs()
                    ),
                )
            })?,
        };
        let wait = wait.min(MAX_WAIT).min(ctx.shell_timeout);
        job.wait(wait, ctx.cancel.as_ref())
            .and_then(|()| job.read(cap))
            .map_err(|e| wait_failure(&job.id, &e))
    }
}

impl Tool for JobOutput {
    fn name(&self) -> &'static str {
        "job_output"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description:
                "What a background shell job printed since the last read, and if it still runs."
                    .into(),
            parameters: object_schema(
                json!({
                    "job_id": { "type": "string" },
                    "wait_secs": { "type": "integer", "minimum": 0, "maximum": MAX_WAIT.as_secs(), "description": "Wait this long for it to end first." },
                    "cap": { "type": "string", "description": "As for shell, up to `256K`." }
                }),
                &["job_id"],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        Self::run(ctx, args).map_or_else(ToolResult::from, ToolResult::ok)
    }
}

/// Ends a background job and everything it started.
pub struct JobKill;

impl JobKill {
    fn run(ctx: &ToolContext, args: &Value) -> Result<String, ToolFailure> {
        let job = ctx.jobs.find(args)?;
        Ok(match job.end(End::Killed)? {
            None => format!(
                "{} and everything it started were ended. job_output still returns output it printed that was not read.",
                job.id
            ),
            Some(end) => format!(
                "{} had already finished: it {end}. Any program it left running was ended.",
                job.id
            ),
        })
    }
}

impl Tool for JobKill {
    fn name(&self) -> &'static str {
        "job_kill"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "End a background shell job and every program it started.".into(),
            parameters: object_schema(json!({ "job_id": { "type": "string" } }), &["job_id"]),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        Self::run(ctx, args).map_or_else(ToolResult::from, ToolResult::ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Toolbox;
    use crate::failure::check;
    use std::sync::atomic::{AtomicBool, Ordering};

    const LONG: Duration = Duration::from_secs(30);

    fn setup() -> (tempfile::TempDir, ToolContext, Toolbox) {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        (dir, ctx, Toolbox::standard())
    }

    fn sleep(secs: u32) -> String {
        if cfg!(windows) {
            format!("Start-Sleep -Seconds {secs}")
        } else {
            format!("sleep {secs}")
        }
    }

    /// Starts `command` as a job and returns its id.
    fn start(tools: &Toolbox, ctx: &ToolContext, command: &str) -> String {
        let args = json!({ "command": command, "background": true }).to_string();
        let started = tools.call(ctx, "shell", &args);
        assert!(started.ok, "{}", started.content);
        started
            .content
            .split_whitespace()
            .map(|word| word.trim_end_matches('.'))
            .find(|word| word.starts_with("job-"))
            .expect("a job id")
            .to_string()
    }

    fn output(tools: &Toolbox, ctx: &ToolContext, id: &str, wait: u64) -> String {
        let args = json!({ "job_id": id, "wait_secs": wait }).to_string();
        let read = tools.call(ctx, "job_output", &args);
        assert!(read.ok, "{}", read.content);
        read.content
    }

    fn kill(tools: &Toolbox, ctx: &ToolContext, id: &str) -> ToolResult {
        tools.call(ctx, "job_kill", &json!({ "job_id": id }).to_string())
    }

    fn find(ctx: &ToolContext, id: &str) -> Arc<Job> {
        ctx.jobs.find(&json!({ "job_id": id })).unwrap()
    }

    /// Reads until `done` holds for everything read so far.
    fn read_until(
        tools: &Toolbox,
        ctx: &ToolContext,
        id: &str,
        done: impl Fn(&str) -> bool,
    ) -> String {
        let start = Instant::now();
        let mut all = String::new();
        while !done(&all) {
            assert!(start.elapsed() < LONG, "gave up after reading: {all}");
            all.push_str(&output(tools, ctx, id, 0));
            thread::sleep(Duration::from_millis(50));
        }
        all
    }

    #[test]
    fn a_background_command_returns_its_job_id_without_waiting() {
        let (_dir, mut ctx, tools) = setup();
        // A timeout this short would end it if it applied.
        ctx.shell_timeout = Duration::from_secs(1);
        let begun = Instant::now();
        let args = json!({ "command": sleep(60), "background": true }).to_string();
        let started = tools.call(&ctx, "shell", &args);
        assert!(started.ok, "{}", started.content);
        assert!(begun.elapsed() < Duration::from_secs(5));
        assert!(started.content.contains("job-1"), "{}", started.content);
        // Memory reads the word after `exit code`: this must not pass for a success.
        assert!(started.content.starts_with("exit code not known yet"));
        thread::sleep(Duration::from_millis(1500));
        assert!(output(&tools, &ctx, "job-1", 0).contains("still running"));
        assert!(kill(&tools, &ctx, "job-1").ok);
    }

    #[test]
    fn output_is_read_once_while_running_and_after_the_end() {
        let (dir, ctx, tools) = setup();
        // The command goes on only once the first output was read.
        let command = if cfg!(windows) {
            "'first'; while (-not (Test-Path go)) { Start-Sleep -Milliseconds 50 }; 'second'; [Console]::Error.WriteLine('oops'); exit 3"
        } else {
            "echo first; while [ ! -e go ]; do sleep 0.05; done; echo second; echo oops >&2; exit 3"
        };
        let id = start(&tools, &ctx, command);
        let first = read_until(&tools, &ctx, &id, |all| all.contains("first"));
        assert!(first.contains("still running"), "{first}");
        let again = output(&tools, &ctx, &id, 0);
        assert!(again.contains("still running"), "{again}");
        assert!(again.contains("(no new output)"), "{again}");

        std::fs::write(dir.path().join("go"), "").unwrap();
        let last = output(&tools, &ctx, &id, 30);
        assert!(last.contains("ended with exit code 3"), "{last}");
        assert!(last.contains("stdout:\nsecond"), "{last}");
        assert!(last.contains("stderr:\noops"), "{last}");
        assert!(!last.contains("first"), "{last}");
        // Asked again it says the same, without the output.
        let after = output(&tools, &ctx, &id, 30);
        assert!(after.contains("ended with exit code 3"), "{after}");
        assert!(after.contains("(no new output)"), "{after}");
    }

    #[test]
    fn a_wait_is_short_and_ends_with_the_run() {
        let (_dir, mut ctx, tools) = setup();
        let id = start(&tools, &ctx, &sleep(60));
        let begun = Instant::now();
        assert!(output(&tools, &ctx, &id, 1).contains("still running"));
        assert!(begun.elapsed() >= Duration::from_secs(1));
        assert!(begun.elapsed() < Duration::from_secs(10));
        // Only the reading call is told to stop here; the job was started without it.
        ctx.cancel = Some(Cancel::new(|| true));
        let begun = Instant::now();
        output(&tools, &ctx, &id, 30);
        assert!(begun.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn unknown_ids_and_bad_arguments_are_explained() {
        let (_dir, ctx, tools) = setup();
        for tool in ["job_output", "job_kill"] {
            let none = tools.call(&ctx, tool, r#"{"job_id": "job-1"}"#);
            check::error(&none, "JobNotFound", false);
            assert!(none.content.contains("none was started"));
            for args in ["{}", r#"{"job_id": 1}"#] {
                check::error(&tools.call(&ctx, tool, args), "InvalidArgument", false);
            }
        }
        let id = start(&tools, &ctx, "echo kept");
        for tool in ["job_output", "job_kill"] {
            let wrong = tools.call(&ctx, tool, r#"{"job_id": "job-9"}"#);
            check::error(&wrong, "JobNotFound", false);
            assert!(wrong.content.contains("no job `job-9`"));
            assert!(wrong.content.contains("job-1") && wrong.content.contains("echo kept"));
        }
        let bad = tools.call(
            &ctx,
            "shell",
            r#"{"command": "echo x", "background": "yes"}"#,
        );
        check::error(&bad, "InvalidArgument", false);
        assert!(bad.content.contains("`background` must be true or false"));
        // A call refused for its arguments takes no output with it.
        output(&tools, &ctx, &id, 0);
        let id = start(&tools, &ctx, "echo kept");
        find(&ctx, &id).wait(LONG, None).unwrap();
        for args in [
            json!({ "job_id": id, "cap": "lots" }),
            json!({ "job_id": id, "wait_secs": "soon" }),
            json!({ "job_id": id, "wait_secs": -1 }),
        ] {
            let refused = tools.call(&ctx, "job_output", &args.to_string());
            check::error(&refused, "InvalidArgument", false);
        }
        assert!(output(&tools, &ctx, &id, 0).contains("kept"));
    }

    #[test]
    fn killing_a_finished_job_says_how_it_ended() {
        let (_dir, ctx, tools) = setup();
        let id = start(&tools, &ctx, "exit 4");
        assert!(output(&tools, &ctx, &id, 30).contains("ended with exit code 4"));
        let late = kill(&tools, &ctx, &id);
        assert!(late.ok, "{}", late.content);
        assert!(late.content.contains("already finished"));
        assert!(late.content.contains("exit code 4"));

        let id = start(&tools, &ctx, &sleep(60));
        assert!(!kill(&tools, &ctx, &id).content.contains("already"));
        assert!(kill(&tools, &ctx, &id).content.contains("already finished"));
        assert!(output(&tools, &ctx, &id, 0).contains("ended by job_kill"));
    }

    #[test]
    fn jobs_run_at_once_and_keep_their_output_apart() {
        let (_dir, ctx, tools) = setup();
        let ids: Vec<String> = thread::scope(|scope| {
            let started: Vec<_> = (0..4)
                .map(|n| {
                    let (ctx, tools) = (&ctx, &tools);
                    scope.spawn(move || {
                        let command = format!("echo from-{n}; {}", sleep(60));
                        (n, start(tools, ctx, &command))
                    })
                })
                .collect();
            let mut ids = vec![String::new(); 4];
            for thread in started {
                let (n, id) = thread.join().unwrap();
                ids[n] = id;
            }
            ids
        });
        let mut distinct = ids.clone();
        distinct.sort();
        assert_eq!(distinct, ["job-1", "job-2", "job-3", "job-4"]);
        // The foreground still works beside them, and does not disturb them.
        assert!(
            tools
                .call(&ctx, "shell", r#"{"command": "echo front"}"#)
                .content
                .contains("front")
        );
        for (n, id) in ids.iter().enumerate() {
            let text = read_until(&tools, &ctx, id, |all| all.contains("from-"));
            assert!(text.contains(&format!("from-{n}")), "{id}: {text}");
            assert_eq!(text.matches("from-").count(), 1, "{id}: {text}");
        }
        assert!(kill(&tools, &ctx, &ids[0]).ok);
        assert!(output(&tools, &ctx, &ids[1], 0).contains("still running"));
    }

    #[test]
    fn only_so_many_jobs_run_at_once() {
        let (_dir, ctx, tools) = setup();
        for _ in 0..MAX_RUNNING {
            start(&tools, &ctx, &sleep(60));
        }
        let args = json!({ "command": "echo more", "background": true }).to_string();
        let refused = tools.call(&ctx, "shell", &args);
        check::error(&refused, "TooManyJobs", true);
        assert!(refused.content.contains("already running"));
        assert!(kill(&tools, &ctx, "job-1").ok);
        assert_eq!(
            start(&tools, &ctx, "echo more"),
            format!("job-{}", MAX_RUNNING + 1)
        );
    }

    #[test]
    fn long_output_is_capped_and_the_next_read_starts_after_it() {
        let (dir, ctx, tools) = setup();
        let command = if cfg!(windows) {
            "1..5000 | ForEach-Object { \"line $_\" }; while (-not (Test-Path go)) { Start-Sleep -Milliseconds 50 }; 'the end'"
        } else {
            "seq 1 5000 | sed 's/^/line /'; while [ ! -e go ]; do sleep 0.05; done; echo the end"
        };
        let id = start(&tools, &ctx, command);
        let job = find(&ctx, &id);
        let begun = Instant::now();
        // "line N" and a line break for each, with one or two bytes for the break.
        while lock(&job.out).unread.total() < 48_000 {
            assert!(begun.elapsed() < LONG);
            thread::sleep(Duration::from_millis(50));
        }
        thread::sleep(Duration::from_millis(500));
        let args = json!({ "job_id": id, "cap": "1K" }).to_string();
        let capped = tools.call(&ctx, "job_output", &args).content;
        assert!(capped.contains("stdout:\nline 1"), "{capped}");
        assert!(capped.contains("bytes left out"), "{capped}");
        assert!(capped.trim_end().ends_with("line 5000"), "{capped}");
        assert!(capped.len() < 1300, "{}", capped.len());
        std::fs::write(dir.path().join("go"), "").unwrap();
        let rest = output(&tools, &ctx, &id, 30);
        assert!(rest.contains("stdout:\nthe end"), "{rest}");
        assert!(!rest.contains("line"), "{rest}");
    }

    #[test]
    fn taking_output_keeps_split_characters_whole_and_counts_what_is_cut() {
        let mut unread = Capper::new(1000);
        let bytes = "caf\u{e9} \u{4e2d}".as_bytes();
        unread.push(&bytes[..4]);
        assert_eq!(unread.take(1000, true), "caf");
        unread.push(&bytes[4..7]);
        assert_eq!(unread.take(1000, true), "\u{e9} ");
        unread.push(&bytes[7..]);
        assert_eq!(unread.take(1000, true), "\u{4e2d}");
        assert_eq!(unread.take(1000, true), "");
        // What is cut off for good is shown, not held.
        unread.push(&bytes[..4]);
        assert_eq!(unread.take(1000, false), "caf\u{fffd}");
        // More than it holds, then cut further by the read: the note counts both.
        unread.push(&[b'a'; 2000]);
        unread.push(&[b'z'; 3000]);
        let text = unread.take(100, true);
        assert_eq!(text.matches('a').count(), 75);
        assert_eq!(text.matches('z').count(), 25);
        assert!(text.contains("[... 4900 bytes left out ...]"), "{text}");
        // A cap over what it holds is no larger than what it holds.
        unread.push(&[b'q'; 5000]);
        assert_eq!(unread.take(usize::MAX, true).matches('q').count(), 1000);
    }

    #[test]
    fn a_job_that_cannot_be_started_is_an_envelope_and_takes_no_id() {
        let (dir, ctx, tools) = setup();
        let mut gone = ctx.clone();
        gone.workdir = dir.path().join("gone");
        let args = json!({ "command": "echo x", "background": true }).to_string();
        check::error(&tools.call(&gone, "shell", &args), "LaunchFailed", false);
        // The folder can also go between that check and the start.
        let late = ctx
            .jobs
            .start("echo x", &gone.workdir, None, None)
            .unwrap_err();
        check::error(&late.into(), "LaunchFailed", false);
        assert_eq!(start(&tools, &ctx, "echo x"), "job-1");
    }

    #[test]
    fn a_job_whose_state_cannot_be_read_says_so_and_keeps_its_output() {
        let (_dir, ctx, tools) = setup();
        let id = start(&tools, &ctx, "echo kept");
        let job = find(&ctx, &id);
        job.wait(LONG, None).unwrap();
        lock(&job.process).unreadable = true;
        let args = json!({ "job_id": id, "wait_secs": 30 }).to_string();
        let begun = Instant::now();
        check::error(&tools.call(&ctx, "job_output", &args), "WaitFailed", true);
        assert!(begun.elapsed() < Duration::from_secs(10));
        lock(&job.process).unreadable = false;
        assert!(output(&tools, &ctx, &id, 0).contains("kept"));
        // A job in that state can still be ended.
        let id = start(&tools, &ctx, &sleep(60));
        let job = find(&ctx, &id);
        lock(&job.process).unreadable = true;
        assert!(kill(&tools, &ctx, &id).ok);
        lock(&job.process).unreadable = false;
        assert!(output(&tools, &ctx, &id, 0).contains("ended by job_kill"));
    }

    #[test]
    fn a_job_that_will_not_end_is_retryable() {
        let stuck = kill_failure("job-1", false, &[]);
        let value = check::error(&stuck.into(), "KillFailed", true);
        assert!(value["message"].as_str().unwrap().contains("still running"));
    }

    #[test]
    fn a_stop_ends_running_jobs() {
        let (_dir, mut ctx, tools) = setup();
        let stop = Arc::new(AtomicBool::new(false));
        let asked = Arc::clone(&stop);
        ctx.cancel = Some(Cancel::new(move || asked.load(Ordering::SeqCst)));
        let id = start(&tools, &ctx, &sleep(60));
        assert!(output(&tools, &ctx, &id, 0).contains("still running"));
        stop.store(true, Ordering::SeqCst);
        read_until(&tools, &ctx, &id, |all| all.contains("asked to stop"));
    }

    /// Jobs that start programs of their own, and what becomes of those.
    #[cfg(windows)]
    mod trees {
        use super::*;

        /// Starts a program that outlives the shell's own command, and prints its id.
        const CHILD: &str = "(Start-Process ping.exe -ArgumentList '-n','120','127.0.0.1' -WindowStyle Hidden -PassThru).Id";

        fn alive(pid: u32) -> bool {
            killtree::working_set(pid).is_some_and(|bytes| bytes > 0)
        }

        fn assert_ends(pid: u32) {
            let begun = Instant::now();
            while alive(pid) {
                assert!(
                    begun.elapsed() < Duration::from_secs(10),
                    "{pid} is still running"
                );
                thread::sleep(Duration::from_millis(50));
            }
        }

        /// The id the job printed for the program it started.
        fn child_pid(tools: &Toolbox, ctx: &ToolContext, id: &str) -> u32 {
            let pid = |all: &str| all.lines().find_map(|line| line.trim().parse::<u32>().ok());
            let text = read_until(tools, ctx, id, |all| pid(all).is_some());
            let pid = pid(&text).unwrap();
            assert!(alive(pid), "{pid} did not start");
            pid
        }

        #[test]
        fn a_kill_ends_what_the_job_started() {
            let (_dir, ctx, tools) = setup();
            let id = start(&tools, &ctx, &format!("{CHILD}; {}", sleep(60)));
            let pid = child_pid(&tools, &ctx, &id);
            let begun = Instant::now();
            let killed = kill(&tools, &ctx, &id);
            assert!(killed.ok, "{}", killed.content);
            assert!(begun.elapsed() < Duration::from_secs(10));
            assert_ends(pid);
        }

        #[test]
        fn a_kill_that_leaves_a_process_behind_names_it() {
            let (_dir, ctx, tools) = setup();
            let id = start(&tools, &ctx, &sleep(60));
            // This process stands in for one the system will not end. It is only looked
            // at: a kill ends what the job itself started, and this is not that.
            let me = std::process::id();
            let job = find(&ctx, &id);
            lock(&job.process).left = vec![Survivor::of(me)];
            for _ in 0..2 {
                let value = check::error(&kill(&tools, &ctx, &id), "KillFailed", false);
                let message = value["message"].as_str().unwrap();
                assert!(message.contains("job-1 ended"), "{message}");
                assert!(message.contains(&me.to_string()), "{message}");
            }
            // The command itself did end, and once nothing is left the kill has worked.
            assert!(output(&tools, &ctx, &id, 0).contains("ended by job_kill"));
            lock(&job.process).left.clear();
            assert!(kill(&tools, &ctx, &id).ok);
        }

        #[test]
        fn a_kill_ends_what_a_finished_job_left_running() {
            let (_dir, ctx, tools) = setup();
            let id = start(&tools, &ctx, CHILD);
            let pid = child_pid(&tools, &ctx, &id);
            assert!(output(&tools, &ctx, &id, 30).contains("exit code 0"));
            assert!(alive(pid), "a program outlives the command that started it");
            assert!(kill(&tools, &ctx, &id).content.contains("already finished"));
            assert_ends(pid);
        }

        #[test]
        fn jobs_end_with_the_last_context_that_holds_them() {
            let (_dir, ctx, tools) = setup();
            let executor = ctx.clone();
            let running = start(&tools, &executor, &format!("{CHILD}; {}", sleep(60)));
            let finished = start(&tools, &executor, CHILD);
            let pids = [
                child_pid(&tools, &executor, &running),
                child_pid(&tools, &executor, &finished),
            ];
            drop(executor);
            assert!(output(&tools, &ctx, &running, 0).contains("still running"));
            assert!(pids.into_iter().all(alive));
            drop(ctx);
            pids.into_iter().for_each(assert_ends);
        }
    }
}
