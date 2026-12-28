//! Handing several pieces of work to executors at once.
//!
//! `delegate_parallel` starts one executor run per task. Each works in its own git
//! worktree, made from a snapshot of the working tree (new files included), and in its
//! own process, so the runs share no model connection, database connection, or crash.
//! While they work, the planner copies their events into its own log as `Executor`
//! events, so the run view follows them live. When all have ended, each run's changes are
//! applied to the working tree in turn, finished runs first. A change that no longer
//! applies is saved as a patch and reported, and the planner can hand out a task that
//! reconciles it. Each run was checked in its own copy, so the combined tree has not been
//! checked as a whole until the planner runs the checks.
//!
//! A handoff with `background: true`, of one task or several, is a [`Job`]: the call
//! returns once its executors have started, and the planner goes on. `delegate_collect`
//! ends it, merging the changes and giving the report the planner would have waited for.
//! What a resume needs of a job is in the event log, and in the run state beside it.

use crate::delegate::{self, DelegateArgs, Delegation};
use crate::eventlog::{Event, EventKind, EventLog, EventLogError};
use crate::inbox;
use crate::usage::TokenTotals;
use makingrest_models::ToolSpec;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const PARALLEL_TOOL: &str = "delegate_parallel";
/// Shows how background jobs are doing. It never waits.
pub const STATUS_TOOL: &str = "delegate_status";
/// Gives a background job's report and merges its changes. It waits only when asked to.
pub const COLLECT_TOOL: &str = "delegate_collect";
/// Most executor runs at once, those of background jobs included.
pub const MAX_PARALLEL: usize = 10;
/// How long an executor asked to stop gets before its process is ended.
pub const STOP_GRACE: Duration = Duration::from_secs(20);
/// How often a run another process started is looked at to see whether it still goes.
const ADOPTED_LOOK: Duration = Duration::from_secs(2);

/// `action` of the `Memory` events that record a background job: it started (with the
/// `job` and its `delegations`), it ended (with its `report` and the `delegations` as they
/// ended), and the planner has it.
pub const JOB_STARTED: &str = "delegate_started";
pub const JOB_ENDED: &str = "delegate_ended";
pub const JOB_COLLECTED: &str = "delegate_collected";

/// One handoff that works in the background.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    /// `job-` and the number of its first executor run, which no other job has.
    pub id: String,
    /// The planner's step that handed it out.
    pub step: u32,
    /// When it was handed out, before its copy of the tree was taken.
    pub started_ms: u64,
    /// The commit its executors' copies were made from.
    pub base: String,
    pub executors: Vec<JobExecutor>,
    /// The log entry that holds its report, once its executors have ended and their
    /// changes were merged.
    pub ended_seq: Option<u64>,
    /// The planner was given the report.
    pub collected: bool,
}

/// One executor run of a background job. The rest of what is known is its `Delegation`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobExecutor {
    pub number: u32,
    /// Its own event log, when it started.
    pub events: Option<PathBuf>,
    /// Why it did not start.
    pub error: Option<String>,
}

impl Job {
    pub fn has(&self, number: u32) -> bool {
        self.executors.iter().any(|e| e.number == number)
    }
}

/// Brings `jobs` up to date with one more event of the planner's log, and `delegations`
/// with the executor runs of those jobs. The log is written before the run state is
/// saved, so after a kill it may know of a job, or how one ended, when the state does not.
pub fn note_job(jobs: &mut Vec<Job>, delegations: &mut Vec<Delegation>, event: &Event) {
    if event.kind != EventKind::Memory {
        return;
    }
    let d = &event.data;
    let mut note_runs = || {
        let runs: Vec<Delegation> =
            serde_json::from_value(d["delegations"].clone()).unwrap_or_default();
        for run in runs {
            match delegations.iter_mut().find(|k| k.number == run.number) {
                Some(known) if known.outcome.is_none() => *known = run,
                Some(_) => {}
                None => delegations.push(run),
            }
        }
    };
    match d["action"].as_str() {
        Some(JOB_STARTED) => {
            let Ok(job) = serde_json::from_value::<Job>(d["job"].clone()) else {
                return;
            };
            note_runs();
            if !jobs.iter().any(|j| j.id == job.id) {
                jobs.push(job);
            }
        }
        Some(JOB_ENDED) => {
            note_runs();
            if let Some(job) = jobs.iter_mut().find(|j| d["job"] == j.id.as_str()) {
                job.ended_seq = Some(event.seq);
            }
        }
        Some(JOB_COLLECTED) => {
            if let Some(job) = jobs.iter_mut().find(|j| d["job"] == j.id.as_str()) {
                job.collected = true;
            }
        }
        _ => {}
    }
}

/// What an executor run started in its own process needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorLaunch {
    pub run_id: String,
    /// Which handed off piece of work it is, counted from 1 within the planner's run.
    pub number: u32,
    /// The planner's run id.
    pub parent_run: String,
    pub goal: String,
    pub checks: Vec<String>,
    pub max_steps: u32,
    pub max_secs: u64,
    /// Where it works: inside its own worktree.
    pub workdir: PathBuf,
    pub executor_spec: Option<String>,
    /// The planner's model, which answers the executor's questions.
    pub planner_spec: Option<String>,
    /// The memory project, so the run learns into the planner's project and not one named
    /// after the worktree folder.
    pub project: String,
    /// The planner's workbench mode, when the workbench is on. The executor gets the
    /// same mode, game, pinned menu template, and tool profile.
    pub workbench_mode: Option<makingrest_wbcore::Mode>,
    pub game_id: Option<String>,
    /// The selected game's install folder, shared read-only across worktrees.
    pub game_dir: Option<PathBuf>,
    pub menu_template: Option<String>,
    /// The planner's immutable menu snapshot. Executors copy these exact bytes rather
    /// than resolving the template id again after it may have changed or been deleted.
    pub menu_template_snapshot: Option<PathBuf>,
    pub profile: Option<makingrest_wbcore::ToolProfile>,
    /// The planner's compaction limit in tokens, so a limit set for this run alone
    /// reaches the executor too. The executor lowers it to fit its own model's window.
    pub compact_at: usize,
    /// What the executors beside it own, which its file tools leave alone.
    pub keep_out: Vec<String>,
    /// What it owns: the only files its file tools change.
    pub owns: Vec<String>,
}

/// Starts executor runs in their own processes. The command line provides it.
pub trait Launcher {
    fn launch(&self, launch: &ExecutorLaunch) -> Result<Box<dyn ExecutorProcess>, String>;
    /// Asks a run started by an earlier process, which may still be going, to stop.
    fn stop_run(&self, run_id: &str);
    /// Makes the model for executors run inside the planner's process, when the person
    /// changes the executor during a run.
    fn executor_model(
        &self,
        spec: &str,
    ) -> Result<Box<dyn makingrest_models::ModelProvider>, String> {
        let _ = spec;
        Err("this run cannot change its executor while it goes".into())
    }
    /// Makes the run's own model again, when the person changes the planner during a run.
    fn planner_model(&self, spec: &str) -> Result<PlannerModel, String> {
        let _ = spec;
        Err("this run cannot change its model while it goes".into())
    }
}

/// A model the person changed a run's planner to, with what its window allows.
pub struct PlannerModel {
    pub model: Box<dyn makingrest_models::ModelProvider>,
    /// Where the conversation is compacted with this model.
    pub compact_at_tokens: usize,
    /// Its context window in tokens, when known.
    pub context_window: Option<usize>,
}

/// An executor run going in another process.
pub trait ExecutorProcess {
    /// Its event log, which may not exist yet.
    fn events_path(&self) -> PathBuf;
    /// Whether the process has ended.
    fn finished(&mut self) -> bool;
    /// Asks it to stop at its next step, and ends it if it does not.
    fn stop(&mut self);
}

pub use crate::eventlog::LogTail;

/// An executor run that an earlier process of its planner started and that outlived it.
/// It is followed through its run folder.
struct Adopted {
    run_dir: PathBuf,
    events: PathBuf,
    looked: Instant,
    asked_to_stop: Option<Instant>,
    ended: bool,
}

/// Takes hold of the run whose event log is `events`, when it is still going.
fn adopt(events: &Path) -> Option<Box<dyn ExecutorProcess>> {
    let run_dir = events.parent().filter(|dir| inbox::is_live(dir))?;
    Some(Box::new(Adopted {
        run_dir: run_dir.to_path_buf(),
        events: events.to_path_buf(),
        looked: Instant::now(),
        asked_to_stop: None,
        ended: false,
    }))
}

impl ExecutorProcess for Adopted {
    fn events_path(&self) -> PathBuf {
        self.events.clone()
    }

    fn finished(&mut self) -> bool {
        // Looking asks the system for the process, which is too slow for every poll.
        if self.ended || self.looked.elapsed() < ADOPTED_LOOK {
            return self.ended;
        }
        if self
            .asked_to_stop
            .is_some_and(|at| at.elapsed() > STOP_GRACE)
        {
            inbox::end_process(&self.run_dir);
        }
        self.looked = Instant::now();
        // One that cannot be ended is not waited for without end.
        let given_up = self
            .asked_to_stop
            .is_some_and(|at| at.elapsed() > STOP_GRACE * 2);
        self.ended = given_up || !inbox::is_live(&self.run_dir);
        self.ended
    }

    fn stop(&mut self) {
        let _ = std::fs::write(self.run_dir.join(crate::paths::STOP_FILE), "");
        self.asked_to_stop.get_or_insert_with(Instant::now);
    }
}

impl Drop for Adopted {
    /// A planner that ends early, on an error, takes its executors with it.
    fn drop(&mut self) {
        if !self.ended {
            inbox::end_process(&self.run_dir);
        }
    }
}

/// An executor run in another process, as its planner follows it.
pub struct Follower {
    pub number: u32,
    /// Its own event log, when it started.
    pub events: Option<PathBuf>,
    /// Why it did not start.
    pub error: Option<String>,
    /// What its events say so far, kept instead of the events themselves.
    pub summary: ChildSummary,
    /// The person stopped it on its own, with its stop file.
    pub person_stopped: bool,
    process: Option<Box<dyn ExecutorProcess>>,
    tail: Option<LogTail>,
    /// How many of its next events the planner's log has already, from before a resume.
    copied: usize,
    /// The planner asked it to stop.
    stopping: bool,
    ended: bool,
}

impl Follower {
    /// Follows a run that was just started, or keeps why it was not.
    pub fn new(number: u32, started: Result<Box<dyn ExecutorProcess>, String>) -> Self {
        let (process, error) = match started {
            Ok(process) => (Some(process), None),
            Err(error) => (None, Some(error)),
        };
        let events = process.as_ref().map(|p| p.events_path());
        Self {
            number,
            tail: events.clone().map(LogTail::new),
            events,
            error,
            summary: ChildSummary::default(),
            person_stopped: false,
            process,
            copied: 0,
            stopping: false,
            ended: false,
        }
    }

    /// Follows on a run an earlier process started, of whose events the planner's log has
    /// the first `copied`. One that ended meanwhile is read to its end.
    pub fn resumed(executor: &JobExecutor, copied: usize) -> Self {
        Self {
            number: executor.number,
            events: executor.events.clone(),
            error: executor.error.clone(),
            summary: ChildSummary::default(),
            person_stopped: false,
            process: executor.events.as_deref().and_then(adopt),
            tail: executor.events.clone().map(LogTail::new),
            copied,
            stopping: false,
            ended: false,
        }
    }

    pub fn ended(&self) -> bool {
        self.ended
    }

    /// Asks it to stop.
    pub fn stop(&mut self) {
        if let Some(process) = self.process.as_mut()
            && !std::mem::replace(&mut self.stopping, true)
        {
            process.stop();
        }
    }

    /// Copies its new events into the planner's log and sees whether it has ended.
    /// Returns whether there was anything new.
    pub fn poll(&mut self, log: &mut dyn EventLog) -> Result<bool, EventLogError> {
        if self.ended {
            return Ok(false);
        }
        // Asked before its events are read, so none it wrote last is missed.
        let finished = self.process.as_mut().is_none_or(|p| p.finished());
        // A stop file the planner did not write is the person stopping this one.
        let told = !self.stopping
            && self
                .events
                .as_deref()
                .and_then(Path::parent)
                .is_some_and(|dir| dir.join(crate::paths::STOP_FILE).exists());
        if told
            && !finished
            && !self.person_stopped
            && let Some(process) = self.process.as_mut()
        {
            // Asking it here as well ends the process if it does not stop by itself.
            self.person_stopped = true;
            process.stop();
        }
        let mut news = false;
        for event in self
            .tail
            .as_mut()
            .map(LogTail::read_new)
            .unwrap_or_default()
        {
            self.summary.add(&event);
            if self.copied > 0 {
                self.copied -= 1;
                continue;
            }
            news = true;
            log.append(
                EventKind::Executor,
                delegate::wrap(self.number, event.kind, event.data),
            )?;
        }
        if finished {
            self.person_stopped |= told && self.summary.end.as_deref() == Some("stopped");
            self.ended = true;
            self.process = None;
            news = true;
        }
        Ok(news)
    }

    /// How it ended, once it has.
    pub fn outcome(&self) -> &str {
        match (&self.error, &self.summary.end) {
            (Some(_), _) => "not_run",
            (None, Some(end)) => end,
            (None, None) => "not_ended",
        }
    }
}

/// What one executor run's own events say about how it went.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChildSummary {
    /// The `end` of its `RunEnded` event, when it got that far.
    pub end: Option<String>,
    pub detail: Option<String>,
    pub steps: u32,
    /// Each check by task id, as it last ran.
    pub checks: Vec<(u64, delegate::CheckLine)>,
    /// The checks it changed, each in a line with why.
    pub changed_checks: Vec<String>,
    pub tokens: TokenTotals,
    /// Questions it asked the planner that were answered.
    pub asked: u32,
    /// Replies its model has given so far.
    pub replies: u32,
    /// Its latest tool call, in a line.
    pub last_call: Option<String>,
}

impl ChildSummary {
    pub fn from_events(events: &[Event]) -> Self {
        let mut summary = ChildSummary::default();
        for event in events {
            summary.add(event);
        }
        summary
    }

    /// Takes in one more of its events. The planner follows an executor this way, a
    /// line at a time, so it keeps this summary and not every event the executor wrote,
    /// which on a long piece of work is a great deal of tool output.
    pub fn add(&mut self, event: &Event) {
        let summary = self;
        let d = &event.data;
        match event.kind {
            EventKind::ModelMessage => {
                summary.tokens.add_logged(&d["usage"]);
                summary.replies += 1;
            }
            EventKind::ToolCall => {
                let args: Value =
                    serde_json::from_str(d["arguments"].as_str().unwrap_or("")).unwrap_or_default();
                let name = d["name"].as_str().unwrap_or_default();
                summary.last_call = Some(crate::supervisor::describe_call(name, &args));
            }
            EventKind::RunEnded => {
                summary.end = d["end"].as_str().map(str::to_string);
                summary.detail = d["detail"].as_str().map(str::to_string);
                summary.steps = d["steps"].as_u64().unwrap_or(0) as u32;
            }
            EventKind::Verification => {
                let id = d["task"].as_u64().unwrap_or(0);
                let line = delegate::CheckLine {
                    description: d["check"].as_str().unwrap_or("").to_string(),
                    passed: d["passed"] == true && d["already_passing"] != true,
                    output: d["output"].as_str().map(str::to_string),
                };
                match summary.checks.iter_mut().find(|(t, _)| *t == id) {
                    Some((_, old)) => *old = line,
                    None => summary.checks.push((id, line)),
                }
            }
            EventKind::CheckUpdated => {
                if let Ok(update) =
                    serde_json::from_value::<makingrest_goal::CheckUpdate>(d.clone())
                {
                    summary.changed_checks.push(update.describe());
                }
            }
            EventKind::ToolResult if d["name"] == delegate::ASK_TOOL && d["ok"] == true => {
                summary.asked += 1;
            }
            _ => {}
        }
    }

    pub fn done(&self) -> bool {
        matches!(self.end.as_deref(), Some("verified" | "finished"))
    }
}

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: PARALLEL_TOOL.into(),
        description: format!(
            "Hand two to {MAX_PARALLEL} independent pieces of work to executors that run at the same time, each in its own copy of the repository. Split as finely as the files allow: more, smaller pieces finish sooner. Write each task as you would for delegate, with its own `kind` and `owns`; no two tasks own the same file, and each executor can change only the files it owns. An `outcome` task without `owns` changes nothing and reports. When all are done, the changes to each one's own files are applied to the working tree one after another, and you get one report per task saying how it went and whether its changes applied."
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "tasks": {
                    "type": "array",
                    "minItems": 2,
                    "maxItems": MAX_PARALLEL,
                    "items": {
                        "type": "object",
                        "properties": {
                            "task": {"type": "string", "description": "What this executor does, in a line."},
                            "kind": {"type": "string", "enum": ["edit", "outcome"], "description": "As for delegate. edit, the default: you know the changes, and `actions` names each one exactly. outcome: the cause or the fix is still to be found, and `actions` says what to establish."},
                            "owns": {"type": "array", "items": {"type": "string"}, "description": "The few files or folders, relative to the working directory, that only this executor changes. No two tasks may overlap. Left out for an outcome task that only reports."},
                            "detail": {"type": "string", "description": "For an edit, its briefing, as for a new colleague: why this work exists, how it connects to the other areas (what it uses and what uses it), the conventions to follow, and what to avoid. For an outcome, the symptom, what is known, and what is ruled out."},
                            "actions": {"type": "array", "items": {"type": "string"}, "description": "Its plan. For an edit, two to eight concrete changes in order, each naming the file and the function, type, or section, and exactly what to add or change. For an outcome, one to eight things to find out or make true. Shown to the person as the executor's plan."},
                            "checks": {"type": "array", "items": {"type": "string"}, "description": "Shell commands that must exit 0 for this piece to count as done. Left out for an outcome task that only reports."},
                            "step": {"type": "integer", "description": "The phase of your plan this is part of, counted from 1. Several tasks may share a phase."},
                            "max_steps": {"type": "integer", "description": "Only to let a large piece run longer than the configured number of steps before you check in on it. It cannot give fewer: a smaller number is raised to the configured one. Usually left out."},
                            "task_phase": delegate::task_phase_property()
                        },
                        "required": []
                    }
                },
                "background": background_property()
            },
            "required": ["tasks"]
        }),
    }
}

/// The argument that makes a handoff a background job.
fn background_property() -> Value {
    json!({"type": "boolean", "description": format!("Return at once with a job id while the work goes on, for work that takes long while you have something else to do. Get its report and its changes later with {COLLECT_TOOL}. It never has the screen.")})
}

/// Whether a handoff's arguments ask for the background: the call itself does, or one of
/// its tasks does. They go out as one job, so one that must not be waited for takes the
/// others along.
pub fn in_background(args: &Value) -> bool {
    args["background"] == true
        || args["tasks"]
            .as_array()
            .is_some_and(|tasks| tasks.iter().any(|t| t["background"] == true))
}

/// The tools for background jobs. `specs` holds the planner's other tools, of which
/// `delegate` is offered the background too.
pub fn offer_background(specs: &mut Vec<ToolSpec>) {
    for spec in specs.iter_mut() {
        if spec.name == delegate::DELEGATE_TOOL
            && let Some(properties) = spec.parameters["properties"].as_object_mut()
        {
            properties.insert("background".into(), background_property());
        }
    }
    let job = json!({"type": "string", "description": "The job's id, such as job-3. May be left out when only one is not collected yet."});
    specs.push(ToolSpec {
        name: STATUS_TOOL.into(),
        description: "See how your background jobs are doing: which executors still work, what each did last, and which jobs have ended and wait to be collected. It returns at once.".into(),
        parameters: json!({
            "type": "object",
            "properties": {"job": job},
            "additionalProperties": false
        }),
    });
    specs.push(ToolSpec {
        name: COLLECT_TOOL.into(),
        description: "Get a background job's report and put its changes in the working tree. While its executors still work it only says so, unless you ask it to wait. Collecting a job again gives the same report and changes nothing.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "job": job,
                "wait": {"type": "boolean", "description": "Wait until the job has ended. Use it when you have nothing else to do meanwhile."},
                "stop": {"type": "boolean", "description": "Stop the job's executors first, when their work is no longer needed or goes wrong. What they changed in their own files so far is kept."}
            },
            "additionalProperties": false
        }),
    });
}

/// What the planner is told about working in the background.
pub fn background_prompt() -> String {
    format!(
        "## Work in the background\n\
         A handoff normally makes you wait for its report. With `background: true`, {} and {PARALLEL_TOOL} return at once with a job id, and the executors work on while you review evidence, plan, and hand out the next pieces. Use it for work that takes long, such as a long test, when you have something useful to do meanwhile.\n\
         - {STATUS_TOOL}: how your jobs are doing. It never waits, so do not call it over and over.\n\
         - {COLLECT_TOOL}: a job's report, and its changes put in the working tree. It waits for a job that still works only with `wait: true`; use that once nothing else is left to do.\n\
         Each {} call with `background: true` is a job of its own, and one {PARALLEL_TOOL} call is one job. A job works on a copy of the tree as it was when you handed it out, so it does not see or test what changes after that. Until you collect it, its changes are not in the working tree, no other handoff may own its files, and you cannot finish. At most {MAX_PARALLEL} executors work at once, those in the background included, and none of those has the screen.",
        delegate::DELEGATE_TOOL,
        delegate::DELEGATE_TOOL
    )
}

/// What an executor working side by side is told about its area. It goes after its
/// plan, as a lone executor's area does, so the plan comes first in what it reads.
pub fn area_text(owns: &[String]) -> String {
    if owns.is_empty() {
        return "You own no files. Other executors may be changing the project at the same time, and you work in a copy of your own, of which nothing is merged: what counts is your report.".into();
    }
    format!(
        "You own only these files and folders: {}. Other executors are working on the rest of the project at the same time, so do not change anything outside them. If the task needs a change elsewhere, say so in your report instead.",
        owns.join(", ")
    )
}

/// Puts a `tasks` list that a model sent as a string of JSON back into a list. It is read
/// once, and only a string that holds a list is changed: anything else stays as it was
/// sent, for `parse_parallel` to refuse.
pub fn decode_tasks(args: &mut Value) {
    if let Some(tasks) = args.get_mut("tasks")
        && let Some(text) = tasks.as_str()
        && let Ok(items) = serde_json::from_str::<Vec<Value>>(text)
    {
        *tasks = Value::Array(items);
    }
}

/// Reads a `delegate_parallel` call.
pub fn parse_parallel(args: &Value, plan_len: usize) -> Result<Vec<DelegateArgs>, String> {
    let Some(items) = args.get("tasks").and_then(Value::as_array) else {
        return Err(format!(
            "{PARALLEL_TOOL} needs `tasks`: a list of 2 to {MAX_PARALLEL} tasks"
        ));
    };
    if items.len() < 2 {
        return Err(format!(
            "{PARALLEL_TOOL} takes 2 to {MAX_PARALLEL} tasks. For one, use delegate"
        ));
    }
    if items.len() > MAX_PARALLEL {
        return Err(format!(
            "{PARALLEL_TOOL} takes at most {MAX_PARALLEL} tasks at once, not {}",
            items.len()
        ));
    }
    let mut asks = Vec::new();
    let mut claims: Vec<(usize, String, String)> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let ask = delegate::parse_delegate(item, plan_len)
            .map_err(|message| format!("task {}: {message}", i + 1))?;
        if ask.owns.is_empty() && !ask.report_only {
            return Err(format!(
                "task {}: give `owns`, the files or folders only this task may change, so the tasks cannot collide, or set `kind` to \"outcome\" when it should only find something out and report",
                i + 1
            ));
        }
        for path in &ask.owns {
            let key = claim_key(path).ok_or_else(|| {
                format!(
                    "task {}: `{path}` is not a file or folder inside the working directory; name the parts this task changes",
                    i + 1
                )
            })?;
            if let Some((j, other, _)) = claims
                .iter()
                .find(|(j, _, k)| *j != i && claims_overlap(k, &key))
            {
                return Err(format!(
                    "tasks {} and {} overlap: `{other}` and `{path}`. Split the work so no file is owned twice, or hand the overlapping part out with delegate after the others",
                    j + 1,
                    i + 1
                ));
            }
            claims.push((i, path.clone(), key));
        }
        asks.push(ask);
    }
    Ok(asks)
}

/// A claimed path in a form that compares: forward slashes, lower case, no `./`, no
/// trailing slash, cut at the first wildcard. None for the whole tree or a path that
/// leaves it.
pub(crate) fn claim_key(path: &str) -> Option<String> {
    let mut p = path.trim().replace('\\', "/").to_lowercase();
    if let Some(at) = p.find(['*', '?', '[']) {
        p.truncate(at);
    }
    let parts: Vec<&str> = p
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if parts.is_empty() || parts.contains(&"..") || p.starts_with('/') || p.contains(':') {
        return None;
    }
    Some(parts.join("/"))
}

/// Whether two claims touch: the same path, or one inside the other.
pub(crate) fn claims_overlap(a: &str, b: &str) -> bool {
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}

/// Ready plan steps, counted from 1, that own separate files and could be handed out at
/// once: the first ready step with `owns`, then each later one that overlaps none chosen
/// so far, up to MAX_PARALLEL. Empty when fewer than two qualify.
pub fn independent_steps(plan: &[delegate::PlanStep]) -> Vec<u32> {
    let mut chosen: Vec<u32> = Vec::new();
    let mut claimed: Vec<String> = Vec::new();
    for (i, step) in plan.iter().enumerate() {
        if !delegate::ready(plan, i) || step.owns.is_empty() {
            continue;
        }
        let keys: Vec<String> = step.owns.iter().filter_map(|p| claim_key(p)).collect();
        if keys.len() != step.owns.len() {
            continue;
        }
        if keys
            .iter()
            .any(|k| claimed.iter().any(|c| claims_overlap(c, k)))
        {
            continue;
        }
        claimed.extend(keys);
        chosen.push(i as u32 + 1);
        if chosen.len() == MAX_PARALLEL {
            break;
        }
    }
    if chosen.len() < 2 {
        chosen.clear();
    }
    chosen
}

/// Where an executor works inside its worktree: the same place the planner's working
/// directory has inside the repository.
pub fn workdir_in(tree: &Path, prefix: &str) -> PathBuf {
    let prefix = prefix.trim_end_matches('/');
    if prefix.is_empty() {
        tree.to_path_buf()
    } else {
        tree.join(prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn side_by_side_tasks_must_own_separate_paths() {
        let task = |owns: Value| json!({"task": "work", "owns": owns});
        let ok = json!({"tasks": [task(json!(["src/ui"])), task(json!(["src\\net\\client.cpp", "docs/net.md"]))]});
        let asks = parse_parallel(&ok, 0).unwrap();
        assert_eq!(asks[0].owns, vec!["src/ui"]);
        // A folder and a file inside it, in another spelling, overlap.
        let inside =
            json!({"tasks": [task(json!(["src/UI/"])), task(json!(["./src/ui/menu.cpp"]))]});
        assert!(parse_parallel(&inside, 0).unwrap_err().contains("overlap"));
        let same = json!({"tasks": [task(json!(["a.cpp"])), task(json!(["b.cpp", "a.cpp"]))]});
        assert!(
            parse_parallel(&same, 0)
                .unwrap_err()
                .contains("tasks 1 and 2 overlap")
        );
        // A glob claims its folder.
        let glob = json!({"tasks": [task(json!(["src/*.cpp"])), task(json!(["src/main.cpp"]))]});
        assert!(parse_parallel(&glob, 0).is_err());
        // Prefixes of names are not folders.
        let names = json!({"tasks": [task(json!(["src/net"])), task(json!(["src/network"]))]});
        assert!(parse_parallel(&names, 0).is_ok());
        for bad in [json!([]), json!(["."]), json!(["../x"]), json!(["C:/x"])] {
            let t = json!({"tasks": [task(bad), task(json!(["b"]))]});
            assert!(parse_parallel(&t, 0).is_err());
        }
    }

    #[test]
    fn a_task_that_only_reports_needs_no_files_of_its_own() {
        let find = json!({"task": "Find the leak in a.cpp", "kind": "outcome"});
        let two = json!({"tasks": [find, {"task": "Write b.txt", "owns": ["b.txt"]}]});
        let asks = parse_parallel(&two, 0).unwrap();
        assert!(asks[0].report_only && asks[0].owns.is_empty());
        assert!(!asks[1].report_only);
        // An edit without files is told both ways to put it right.
        let edit = json!({"tasks": [{"task": "Fix it"}, find]});
        let said = parse_parallel(&edit, 0).unwrap_err();
        assert!(
            said.contains("task 1: give `owns`") && said.contains("\"outcome\""),
            "{said}"
        );
        let task = &spec().parameters["properties"]["tasks"]["items"]["properties"];
        assert_eq!(task["kind"]["enum"], json!(["edit", "outcome"]));
    }

    #[test]
    fn tasks_are_read_and_checked() {
        let two = json!({"tasks": [
            {"task": "Write a.txt", "step": 1, "owns": ["a.txt"]},
            {"task": "Write b.txt", "checks": ["test -f b.txt"], "step": 2, "owns": ["b.txt"]},
        ]});
        let asks = parse_parallel(&two, 2).unwrap();
        assert_eq!(asks.len(), 2);
        assert_eq!(asks[1].checks, vec!["test -f b.txt"]);

        let one = json!({"tasks": [{"task": "a"}]});
        assert!(
            parse_parallel(&one, 0)
                .unwrap_err()
                .contains("use delegate")
        );
        let many: Vec<Value> = (0..=MAX_PARALLEL)
            .map(|i| json!({"task": i.to_string()}))
            .collect();
        let many = json!({ "tasks": many });
        assert!(
            parse_parallel(&many, 0)
                .unwrap_err()
                .contains(&format!("at most {MAX_PARALLEL}"))
        );
        let blank = json!({"tasks": [{"task": "a", "owns": ["a"]}, {"task": " ", "owns": ["b"]}]});
        assert!(
            parse_parallel(&blank, 0)
                .unwrap_err()
                .starts_with("task 2:")
        );
        // Several executors may share one phase of the planner's plan.
        let same = json!({"tasks": [{"task": "a", "step": 1, "owns": ["a"]}, {"task": "b", "step": 1, "owns": ["b"]}]});
        assert_eq!(parse_parallel(&same, 1).unwrap().len(), 2);
        assert!(parse_parallel(&json!({}), 0).is_err());
    }

    #[test]
    fn a_task_list_sent_as_a_string_is_decoded_once() {
        let list = json!([{"task": "a", "owns": ["a"]}, {"task": "b", "owns": ["b"]}]);
        let native = json!({"tasks": list, "background": true});
        let mut args = json!({"tasks": list.to_string(), "background": true});
        decode_tasks(&mut args);
        assert_eq!(args, native);
        decode_tasks(&mut args);
        assert_eq!(args, native);

        // Anything but a string that holds a list is left alone and refused as before.
        let missing = parse_parallel(&json!({}), 0).unwrap_err();
        let twice = Value::String(list.to_string()).to_string();
        for other in [
            json!("[{\"task\": \"a\""),
            json!("write a and b"),
            json!(""),
            json!("{\"task\": \"a\", \"owns\": [\"a\"]}"),
            json!(twice),
            json!({"task": "a"}),
            json!(null),
            json!(2),
        ] {
            let sent = json!({ "tasks": other });
            let mut args = sent.clone();
            decode_tasks(&mut args);
            assert_eq!(args, sent);
            assert_eq!(parse_parallel(&args, 0).unwrap_err(), missing);
        }
        for mut args in [json!({}), json!(null), json!("[]")] {
            let sent = args.clone();
            decode_tasks(&mut args);
            assert_eq!(args, sent);
        }
    }

    #[test]
    fn a_tail_reads_whole_lines_as_they_arrive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut tail = LogTail::new(path.clone());
        assert!(tail.read_new().is_empty(), "no file yet");
        let event = |seq: u64| {
            serde_json::to_string(&Event {
                seq,
                at_ms: 0,
                kind: EventKind::RunStarted,
                data: json!({"n": seq}),
            })
            .unwrap()
        };
        let mut file = std::fs::File::create(&path).unwrap();
        let first = event(0);
        let second = event(1);
        write!(file, "{first}\n{}", &second[..10]).unwrap();
        file.flush().unwrap();
        let got = tail.read_new();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].seq, 0);
        writeln!(file, "{}", &second[10..]).unwrap();
        file.flush().unwrap();
        let got = tail.read_new();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].seq, 1);
        assert!(tail.read_new().is_empty());

        // A read that ends inside a character keeps it whole.
        let text = serde_json::to_string(&Event {
            seq: 2,
            at_ms: 0,
            kind: EventKind::ModelMessage,
            data: json!({"text": "caf\u{e9} \u{2192} done"}),
        })
        .unwrap();
        let bytes = text.as_bytes();
        let cut = text.find('\u{e9}').unwrap() + 1;
        file.write_all(&bytes[..cut]).unwrap();
        file.flush().unwrap();
        assert!(tail.read_new().is_empty());
        file.write_all(&bytes[cut..]).unwrap();
        file.write_all(b"\n").unwrap();
        file.flush().unwrap();
        let got = tail.read_new();
        assert_eq!(got[0].data["text"], "caf\u{e9} \u{2192} done");

        // A line longer than one block of reading, and lines skipped unparsed.
        let long = serde_json::to_string(&Event {
            seq: 3,
            at_ms: 0,
            kind: EventKind::ToolResult,
            data: json!({"content": "z".repeat(3 << 20)}),
        })
        .unwrap();
        writeln!(file, "{long}\n{}", event(4)).unwrap();
        file.flush().unwrap();
        let mut seen = Vec::new();
        tail.read_new_each(|outer, _| outer != "tool_result", |e| seen.push(e.seq));
        assert_eq!(seen, [4]);
        assert_eq!(tail.partial.capacity(), 0);
    }

    #[test]
    fn a_childs_events_say_how_it_went() {
        let ev = |kind: EventKind, data: Value| Event {
            seq: 0,
            at_ms: 0,
            kind,
            data,
        };
        let events = vec![
            ev(
                EventKind::Verification,
                json!({"task": 1, "check": "test -f a", "passed": false, "output": "no"}),
            ),
            ev(
                EventKind::ModelMessage,
                json!({"usage": {"prompt_tokens": 10, "completion_tokens": 2}}),
            ),
            ev(
                EventKind::ToolResult,
                json!({"name": "ask_planner", "ok": true}),
            ),
            ev(
                EventKind::Verification,
                json!({"task": 1, "check": "test -f a", "passed": true, "output": ""}),
            ),
            ev(
                EventKind::RunEnded,
                json!({"end": "verified", "detail": "made a", "steps": 3}),
            ),
        ];
        let summary = ChildSummary::from_events(&events);
        assert!(summary.done());
        assert_eq!(summary.steps, 3);
        assert_eq!(summary.detail.as_deref(), Some("made a"));
        assert_eq!(summary.checks.len(), 1);
        assert!(summary.checks[0].1.passed);
        assert_eq!(summary.tokens.input, 10);
        assert_eq!(summary.asked, 1);
        assert!(!ChildSummary::from_events(&events[..3]).done());
    }

    #[test]
    fn jobs_are_read_back_from_the_log() {
        let job = Job {
            id: "job-2".into(),
            step: 4,
            started_ms: 9,
            base: "abc".into(),
            executors: vec![JobExecutor {
                number: 2,
                events: Some(PathBuf::from("x2/events.jsonl")),
                error: None,
            }],
            ..Job::default()
        };
        let delegation = Delegation {
            number: 2,
            run_id: "r-x2".into(),
            ..Delegation::default()
        };
        let ended = Delegation {
            outcome: Some("finished".into()),
            ..delegation.clone()
        };
        let events: Vec<Event> = [
            json!({"action": JOB_STARTED, "job": job, "delegations": [delegation]}),
            json!({"action": JOB_ENDED, "job": "job-2", "report": "done", "delegations": [ended]}),
            json!({"action": JOB_COLLECTED, "job": "job-2"}),
            json!({"action": JOB_ENDED, "job": "job-9"}),
        ]
        .into_iter()
        .enumerate()
        .map(|(seq, data)| Event {
            seq: seq as u64,
            at_ms: 0,
            kind: EventKind::Memory,
            data,
        })
        .collect();
        let read = |events: &[Event], mut jobs: Vec<Job>| {
            let mut handed = Vec::new();
            for event in events {
                note_job(&mut jobs, &mut handed, event);
            }
            (jobs, handed)
        };
        let (jobs, handed) = read(&events[..1], Vec::new());
        assert_eq!(jobs, vec![job.clone()]);
        assert_eq!(handed, vec![delegation]);
        let (jobs, handed) = read(&events, Vec::new());
        assert_eq!(handed, vec![ended]);
        assert_eq!((jobs[0].ended_seq, jobs[0].collected), (Some(1), true));
        // A job the run state already knows is brought up to date, not listed twice.
        let (jobs, _) = read(&events[..2], vec![job]);
        assert_eq!(jobs.len(), 1);
        assert_eq!((jobs[0].ended_seq, jobs[0].collected), (Some(1), false));
    }

    #[test]
    fn the_background_is_asked_for_by_the_call_or_by_one_of_its_tasks() {
        assert!(in_background(&json!({"task": "a", "background": true})));
        assert!(!in_background(&json!({"task": "a"})));
        let tasks = |a: bool, b: bool| json!({"tasks": [{"background": a}, {"background": b}]});
        assert!(in_background(&tasks(true, true)));
        assert!(in_background(&tasks(true, false)));
        assert!(!in_background(&tasks(false, false)));
        assert!(!in_background(&json!({"tasks": []})));
    }

    #[test]
    fn the_executor_works_where_the_planner_does() {
        let tree = Path::new("trees").join("x1");
        assert_eq!(workdir_in(&tree, ""), tree);
        assert_eq!(workdir_in(&tree, "app/src/"), tree.join("app/src"));
    }
}
