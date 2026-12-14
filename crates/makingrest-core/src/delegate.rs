//! A planner model that hands the hands-on work to a cheaper executor model.
//!
//! A run with an executor gives its own model, the planner, two more tools: `update_plan`
//! to write the plan down and `delegate` to hand one piece of it to the executor. The
//! planner loses `write_file` and `edit_file`, so the edits are the executor's. Each
//! `delegate` call runs a whole supervised run with the executor model, with a contract
//! made from the task and the checks the planner gave, and its own memory capture and
//! stuck ladder. Its events go into the planner's log wrapped as `Executor` events, so the
//! run reads as one story and a resume of the planner skips them. When the executor's run
//! ends, the planner gets a report: how it ended, its summary, which checks passed, and
//! which files changed.

use crate::eventlog::{Event, EventKind, EventLog, EventLogError};
use crate::usage::TokenTotals;
use makingrest_models::ToolSpec;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PLAN_TOOL: &str = "update_plan";
pub const DELEGATE_TOOL: &str = "delegate";
/// The executor's tool for asking the planner a question.
pub const ASK_TOOL: &str = "ask_planner";
/// Questions one executor run may ask the planner with `ask_planner`. The stuck ladder's
/// own consult does not count against it.
pub const PLANNER_QUESTIONS: u32 = 3;
/// Most characters of `git diff` shown to the planner.
const DIFF_CHARS: usize = 6_000;
/// The diff shown when the executor's checks passed: enough to review, since a passing
/// handoff rarely needs the whole change read line by line by the larger model.
const DIFF_CHARS_PASSED: usize = 2_500;
/// Most characters of the planner's advice passed on to the executor.
const ADVICE_CHARS: usize = 4_000;
/// Most characters of a failing check's output quoted in a report, from its end.
const CHECK_OUTPUT_CHARS: usize = 1_500;
/// Tools the planner does not get.
pub const EXECUTOR_ONLY: &[&str] = &["write_file", "edit_file"];
/// Most steps one handed off piece of work may take when nothing else says.
pub const DEFAULT_EXECUTOR_STEPS: u32 = 40;
const MAX_PLAN_STEPS: usize = 30;
const MAX_TITLE_CHARS: usize = 200;
const MAX_DETAIL_CHARS: usize = 2_000;
/// Most changed files listed in a report.
const CHANGED_FILES_SHOWN: usize = 40;
/// Most characters of the executor's summary quoted in a report.
const SUMMARY_CHARS: usize = 3_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
}

impl StepStatus {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "skipped" => Self::Skipped,
            _ => return None,
        })
    }
}

/// One step of the planner's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// Shell commands that show the step is done.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
    /// The files or folders only this step changes. Steps that own separate files can
    /// run side by side.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owns: Vec<String>,
    /// The concrete changes, in order: the executor's own plan for this step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    /// Earlier steps, counted from 1, whose results this one needs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<u32>,
    pub status: StepStatus,
}

impl PlanStep {
    fn settled(&self) -> bool {
        matches!(self.status, StepStatus::Done | StepStatus::Skipped)
    }
}

/// Whether a step can be handed out now: it waits, and every step it needs is done.
pub fn ready(plan: &[PlanStep], index: usize) -> bool {
    let Some(step) = plan.get(index) else {
        return false;
    };
    step.status == StepStatus::Pending
        && step
            .needs
            .iter()
            .all(|n| plan.get(*n as usize - 1).is_some_and(PlanStep::settled))
}

/// Whether step `a` needs step `b`, directly or through others. Indexes count from 0.
fn depends_on(plan: &[PlanStep], a: usize, b: usize) -> bool {
    let mut seen = vec![false; plan.len()];
    let mut stack = vec![a];
    while let Some(i) = stack.pop() {
        for n in &plan[i].needs {
            let j = *n as usize - 1;
            if j == b {
                return true;
            }
            if j < plan.len() && !seen[j] {
                seen[j] = true;
                stack.push(j);
            }
        }
    }
    false
}

/// Whether two waiting steps could ever run side by side: neither needs the other and
/// their files do not overlap.
fn could_pair(plan: &[PlanStep], a: usize, b: usize) -> bool {
    if depends_on(plan, a, b) || depends_on(plan, b, a) {
        return false;
    }
    let keys = |s: &PlanStep| -> Vec<String> {
        s.owns
            .iter()
            .filter_map(|p| crate::parallel::claim_key(p))
            .collect()
    };
    let (ka, kb) = (keys(&plan[a]), keys(&plan[b]));
    !ka.is_empty()
        && !kb.is_empty()
        && !ka
            .iter()
            .any(|x| kb.iter().any(|y| crate::parallel::claims_overlap(x, y)))
}

/// A lean step's action is at least this long: long enough to name a file and a change.
pub const MIN_ACTION_CHARS: usize = 25;
/// A lean step has at most this many actions; more is two steps.
pub const MAX_LEAN_ACTIONS: usize = 8;
/// A step's briefing, its `detail`, is at least this long.
pub const MIN_STEP_BRIEF_CHARS: usize = 60;
/// The plan's `brief` for every executor is at least this long.
pub const MIN_PLAN_BRIEF_CHARS: usize = 120;

/// A lean step owns at most this many files or folders.
pub const MAX_STEP_OWNS: usize = 6;

/// What makes a plan too vague to hand out side by side: a waiting step that does not
/// say which files it changes or claims the whole project or too much of it, that has no
/// concrete actions or no check, and a plan of three or more waiting steps of which no
/// two could ever run at the same time. The first step may be a look-around with no
/// `owns`, actions, or check while nothing is done yet.
pub fn vague_steps(plan: &[PlanStep]) -> Vec<String> {
    let started = plan.iter().any(|s| s.status != StepStatus::Pending);
    let mut problems = Vec::new();
    for (i, step) in plan.iter().enumerate() {
        if step.status != StepStatus::Pending {
            continue;
        }
        let n = i + 1;
        if step.owns.is_empty() {
            if i > 0 || started {
                problems.push(format!("step {n} (\"{}\") has no `owns`", step.title));
            }
            continue;
        }
        if let Some(broad) = step
            .owns
            .iter()
            .find(|p| crate::parallel::claim_key(p).is_none())
        {
            problems.push(format!(
                "step {n} owns `{broad}`, which is the whole project or outside it"
            ));
        } else if step.owns.len() > MAX_STEP_OWNS {
            problems.push(format!(
                "step {n} owns {} paths; a lean step owns {MAX_STEP_OWNS} or fewer",
                step.owns.len()
            ));
        }
        if step.detail.chars().count() < MIN_STEP_BRIEF_CHARS {
            problems.push(format!(
                "step {n} (\"{}\") needs `detail`, its executor's briefing: why the step exists, how it connects to the other areas (what it uses and what uses it), the conventions to follow, and what to avoid",
                step.title
            ));
        }
        if step.actions.len() > MAX_LEAN_ACTIONS {
            problems.push(format!(
                "step {n} has {} actions; a lean step has {MAX_LEAN_ACTIONS} or fewer, so split it into steps for separate files",
                step.actions.len()
            ));
        } else if step.actions.len() < 2 {
            problems.push(format!(
                "step {n} (\"{}\") needs `actions`: two or more concrete changes in order, each naming the file and what to add or change in it",
                step.title
            ));
        } else if let Some(short) = step
            .actions
            .iter()
            .find(|a| a.chars().count() < MIN_ACTION_CHARS)
        {
            problems.push(format!(
                "step {n}'s action \"{short}\" is too vague: name the file, the function or section, and the change"
            ));
        }
        if step.checks.is_empty() {
            problems.push(format!("step {n} has no check"));
        }
    }
    let waiting: Vec<usize> = (0..plan.len())
        .filter(|&i| plan[i].status == StepStatus::Pending && !plan[i].owns.is_empty())
        .collect();
    if waiting.len() >= 3
        && !waiting
            .iter()
            .enumerate()
            .any(|(x, &a)| waiting[x + 1..].iter().any(|&b| could_pair(plan, a, b)))
    {
        problems.push(
            "no two of its steps can ever run at the same time, because each needs another or shares files with it. Divide the work by area so that steps own separate files and need only the steps that truly come first".to_string(),
        );
    }
    problems
}

/// One piece of work handed to the executor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Delegation {
    /// Counted from 1 within the run.
    pub number: u32,
    /// The executor run's id in the task store.
    pub run_id: String,
    pub task: String,
    /// The plan step it carries out, counted from 1.
    pub step: Option<u32>,
    /// How it ended. None while it runs, or when the process was killed during it.
    pub outcome: Option<String>,
    pub steps: u32,
    pub tokens: TokenTotals,
    /// The git worktree it worked in, when it ran beside others with `delegate_parallel`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// The files or folders it was given, when it had an area.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub owns: Vec<String>,
    /// What it said it did, short, for the executors that come after it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// What the planner asked for in a `delegate` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegateArgs {
    pub task: String,
    pub checks: Vec<String>,
    pub step: Option<u32>,
    pub max_steps: Option<u32>,
    /// The files or folders the task alone may change, when it runs side by side.
    pub owns: Vec<String>,
}

/// The executor's events, written into the planner's log.
pub struct ExecutorLog<'p> {
    parent: &'p mut dyn EventLog,
    executor: u32,
}

impl<'p> ExecutorLog<'p> {
    pub fn new(parent: &'p mut dyn EventLog, executor: u32) -> Self {
        Self { parent, executor }
    }
}

fn kind_name(kind: EventKind) -> Value {
    serde_json::to_value(kind).unwrap_or(Value::Null)
}

impl EventLog for ExecutorLog<'_> {
    fn append(&mut self, kind: EventKind, data: Value) -> Result<u64, EventLogError> {
        self.parent
            .append(EventKind::Executor, wrap(self.executor, kind, data))
    }

    fn len(&self) -> u64 {
        self.parent.len()
    }

    /// This executor's events from `seq` on, unwrapped.
    fn read_from(&self, seq: u64) -> Result<Vec<Event>, EventLogError> {
        Ok(self
            .parent
            .read_from(seq)?
            .into_iter()
            .filter_map(|e| {
                unwrap(&e)
                    .filter(|(n, _)| *n == self.executor)
                    .map(|(_, e)| e)
            })
            .collect())
    }
}

/// The data of an `Executor` event that carries executor `number`'s own event.
pub fn wrap(number: u32, kind: EventKind, data: Value) -> Value {
    json!({"executor": number, "kind": kind_name(kind), "data": data})
}

/// The executor event inside an `Executor` event, with its executor number.
pub fn unwrap(event: &Event) -> Option<(u32, Event)> {
    if event.kind != EventKind::Executor {
        return None;
    }
    let number = event.data["executor"].as_u64()? as u32;
    let kind: EventKind = serde_json::from_value(event.data["kind"].clone()).ok()?;
    Some((
        number,
        Event {
            seq: event.seq,
            at_ms: event.at_ms,
            kind,
            data: event.data["data"].clone(),
        },
    ))
}

/// The prompt section that tells the planner how to work.
/// `desktop` is None without a screen, else whether executors may use the mouse and
/// keyboard.
pub fn planner_prompt(desktop: Option<bool>) -> String {
    let mut text = String::from(
        "## You are the planner\n\
         You orchestrate a team of executors. A second, cheaper model, the executor, does the hands-on work, and several can run at once, each in its own area of the project. Your job is that they never do each other's work or undo it, and that each one's work helps the rest: give every piece its own files, settle what the pieces share (names, function signatures, file formats, where things live) before you split the work, in a short first step or written into each task, and hand out the step that joins the pieces after them. Every executor is told what the team has done so far and who is working on what at the same time.\n\
         The executor does the hands-on work: it runs the commands, reads and edits the files, and makes the tool calls. You plan that work and check it. Besides the plan, delegate, memory, the checks, and finish, you have read_file and the shell for commands that only read (ls, cat, rg, git status, git diff, git log), to look at the project and check what the executor did. Anything that writes, builds, or runs the project goes to the executor.\n\
         1. Write a precise plan with update_plan, so that several executors work at once, each on its own small plan. First divide the project into areas that own separate files. Then give each step: `owns`, the few files or folders it alone changes; `actions`, its executor's plan, the concrete changes in order, each naming the file, the function or section, and exactly what to add or change (\"In src/net/client.rs, add `fn connect(addr: &str) -> Result<Conn>` that opens a TCP stream with a 5 second timeout\", not \"add networking\"); `checks` that pass only once it is done; and `needs`, the earlier steps whose results it truly uses, left out when it can start now. A step whose title needs \"and\" is two steps. When the areas share something (a type, a function signature, a file format, a folder layout), write it into each step's actions word for word, or make settling it the first step that the others need, so pieces written at the same time fit together. Put the step that joins the areas up last, needing them. If you need to know more about the project first, make the first step a short look-around task and plan the rest from its report.\n\
         2. Hand out every step that is ready at once: when two or more are ready and own separate files, in one side by side call, when that is offered; delegate alone only the one ready step. A step handed out with its number gets its actions as its executor's plan, and the task may be left out. The executor sees only the task and actions you write, not this conversation, so write it as instructions: the files, the change, the commands and tool calls to make in order, and how to tell it worked. Give checks (shell commands that must exit 0) whenever you can; the runtime runs them. A check must fail now and pass only once the work is done: one that already passes, such as testing that a file exists, proves nothing.\n\
         3. Read each report and the diff in it. When the report or the checks leave doubt, open the files it changed and see the work yourself; do not take its word for it. Then move on, delegate a fix that says what went wrong, or revise the plan.\n\
         4. When an executor run runs out of steps, the piece was too big: split it and hand out the first part. When it fails or gets stuck, you get a few shell commands that are not only reads to find out why. Use them to diagnose, then hand back a narrower task that says what you found. Do not take the work over. Change files yourself only when the executor's model keeps failing (rate limited or unreachable) rather than the work.\n\
         A plan is how you get to the goal, not the goal. When the goal asks you to plan first or to plan everything out, write the plan, then carry it out. Stop at a written plan only when the goal says to make a plan and not do the work.\n\
         When the goal is met, call finish.",
    );
    match desktop {
        Some(true) => text.push_str("\nThe executor can see the approved windows and use them with the mouse and keyboard; you cannot. For a game or another app that draws its own interface, tell it to use ui_tree, which reads the text on screen and lists it as elements it can click, and screenshots."),
        Some(false) => text.push_str("\nThe executor can see the approved windows but cannot use the mouse or keyboard in this run: it cannot click, type, or press keys in an app. Do not hand out tasks that need that. If the goal needs it, finish and say the run should be resumed with control."),
        None => {}
    }
    text
}

pub fn planner_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: PLAN_TOOL.into(),
            description: "Write down or revise the plan. Send the whole list of steps each time, in order. Each step is one small, precise piece of work for one executor: the files it owns, its actions (the executor's plan, concrete and in order), its checks, and the earlier steps it needs. Mark steps done or skipped as you decide; delegate marks the step it carries out as running, then done or failed.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": {"type": "string", "description": "What the step does, in a few words."},
                                "detail": {"type": "string", "description": "Its executor's briefing, as you would brief a new colleague: why this step exists, how it connects to the other areas (what it uses and what uses it), the conventions to follow, and what to avoid."},
                                "checks": {"type": "array", "items": {"type": "string"}, "description": "Shell commands that exit 0 once the step is done."},
                                "owns": {"type": "array", "items": {"type": "string"}, "description": "The few files or folders, relative to the working directory, that only this step changes. Steps that own separate files run side by side."},
                                "actions": {"type": "array", "items": {"type": "string"}, "description": "The executor's own plan for this step: the concrete changes in order, each naming the file and the function, type, or section, and exactly what to add or change. Sent to the executor as its plan."},
                                "needs": {"type": "array", "items": {"type": "integer"}, "description": "Earlier steps whose results this one needs. Leave it out when the step can start now; steps that need nothing and own separate files run at the same time."},
                                "status": {"type": "string", "enum": ["pending", "running", "done", "failed", "skipped"]}
                            },
                            "required": ["title"]
                        }
                    },
                    "brief": {"type": "string", "description": "What every executor is told before its step: what the project is and how it is laid out, the conventions its code follows, and the names, signatures, and formats the areas share. Left out, the last brief stays."}
                },
                "required": ["steps"]
            }),
        },
        ToolSpec {
            name: DELEGATE_TOOL.into(),
            description: "Hand one piece of work to the executor, a cheaper model with the file, shell, and research tools. It sees only what you write here, so make the task stand on its own: what to change, in which files, and what done looks like. Give checks whenever you can: the executor keeps working until they pass. Returns a report of how it went and which files changed. For independent pieces in different files, delegate_parallel runs them at the same time, when it is offered.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "The work, written for someone who has not seen this conversation. May be left out when step is given: the step's title and actions are sent."},
                    "checks": {"type": "array", "items": {"type": "string"}, "description": "Shell commands, run in the working directory, that must exit 0 for the work to count as done."},
                    "step": {"type": "integer", "description": "The plan step this carries out, counted from 1."},
                    "max_steps": {"type": "integer", "description": "Most model calls the executor may make on this piece of work."}
                },
                "required": []
            }),
        },
    ]
}

fn clip(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// Most actions kept for one step.
const MAX_STEP_ACTIONS: usize = 12;

/// A step's `needs`: earlier steps only, so the plan has no cycles.
fn needs(value: &Value, index: usize) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for n in value.as_array().into_iter().flatten() {
        let Some(n) = n.as_u64() else {
            return Err(format!("step {}: `needs` lists step numbers", index + 1));
        };
        if n == 0 || n as usize > index {
            return Err(format!(
                "step {} needs step {n}; a step can only need steps before it",
                index + 1
            ));
        }
        if !out.contains(&(n as u32)) {
            out.push(n as u32);
        }
    }
    Ok(out)
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Reads an `update_plan` call.
pub fn parse_plan(args: &Value) -> Result<Vec<PlanStep>, String> {
    let Some(items) = args.get("steps").and_then(Value::as_array) else {
        return Err("update_plan needs `steps`, a list of steps with a title each".into());
    };
    if items.is_empty() {
        return Err("the plan has no steps".into());
    }
    if items.len() > MAX_PLAN_STEPS {
        return Err(format!(
            "the plan has {} steps; keep it to {MAX_PLAN_STEPS} or fewer by making steps larger",
            items.len()
        ));
    }
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let title = item.get("title").and_then(Value::as_str).unwrap_or("").trim();
            if title.is_empty() {
                return Err(format!("step {} has no title", index + 1));
            }
            let status = match item.get("status").and_then(Value::as_str) {
                None => StepStatus::Pending,
                Some(text) => StepStatus::parse(text).ok_or_else(|| {
                    format!(
                        "step {} has status `{text}`; use pending, running, done, failed, or skipped",
                        index + 1
                    )
                })?,
            };
            Ok(PlanStep {
                title: clip(title, MAX_TITLE_CHARS),
                detail: clip(
                    item.get("detail").and_then(Value::as_str).unwrap_or(""),
                    MAX_DETAIL_CHARS,
                ),
                checks: strings(&item["checks"]),
                owns: strings(&item["owns"]),
                actions: strings(&item["actions"])
                    .into_iter()
                    .take(MAX_STEP_ACTIONS)
                    .map(|a| clip(&a, MAX_DETAIL_CHARS))
                    .collect(),
                needs: needs(&item["needs"], index)?,
                status,
            })
        })
        .collect()
}

/// Reads a `delegate` call. A step the plan does not have is refused.
pub fn parse_delegate(args: &Value, plan_len: usize) -> Result<DelegateArgs, String> {
    let task = args
        .get("task")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if task.is_empty() {
        return Err("delegate needs `task`: the work, written so it stands on its own".into());
    }
    let step = args.get("step").and_then(Value::as_u64).map(|n| n as u32);
    if let Some(n) = step
        && (n == 0 || n as usize > plan_len)
    {
        return Err(if plan_len == 0 {
            format!(
                "there is no plan yet, so there is no step {n}. Write one with update_plan, or leave step out"
            )
        } else {
            format!("the plan has steps 1 to {plan_len}, not {n}")
        });
    }
    Ok(DelegateArgs {
        task: task.to_string(),
        checks: strings(&args["checks"]),
        step,
        max_steps: args
            .get("max_steps")
            .and_then(Value::as_u64)
            .map(|n| n.clamp(1, u32::MAX as u64) as u32),
        owns: Vec::new(),
    })
}

/// Files a patch touches, relative to the repository's top: the `b/` side of each
/// `diff --git` line, or the `a/` side for a deleted file.
pub fn patch_files(patch: &str) -> Vec<String> {
    let mut files = Vec::new();
    for line in patch.lines() {
        let Some(rest) = line.strip_prefix("diff --git a/") else {
            continue;
        };
        let file = match rest.split_once(" b/") {
            Some((_, b)) => b,
            None => rest,
        };
        let file = file.trim().trim_matches('"').to_string();
        if !files.contains(&file) {
            files.push(file);
        }
    }
    files
}

/// The files in `changed` (relative to the working directory) that lie outside every
/// path in `owns`.
pub fn outside_area(changed: &[String], owns: &[String]) -> Vec<String> {
    let keys: Vec<String> = owns
        .iter()
        .filter_map(|p| crate::parallel::claim_key(p))
        .collect();
    if keys.is_empty() {
        return Vec::new();
    }
    changed
        .iter()
        .filter(|file| {
            crate::parallel::claim_key(file).is_none_or(|f| {
                !keys
                    .iter()
                    .any(|k| f == *k || f.starts_with(&format!("{k}/")))
            })
        })
        .cloned()
        .collect()
}

/// Why a check cannot pass whatever the executor does, judged from what it printed when
/// it ran before the handoff, or None when it may just be waiting for the work.
///
/// Only failures of the check itself count: a program that is not installed, a module run
/// with `-m` that is missing, or a syntax error in the check's own code. A failing test,
/// or a missing file the task is meant to create, is what a check is for.
/// A mistake in how a check is written that makes it fail however good the work is, seen
/// without running it. Checks run through PowerShell on Windows, so a check that starts
/// `powershell -Command "..."` with a `$` inside the double quotes has its variables
/// replaced by the outer shell before the inner one runs.
pub fn check_pitfall(command: &str) -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let lower = command.to_ascii_lowercase();
    let inner_shell = ["powershell", "pwsh"].iter().any(|s| lower.contains(s));
    if !inner_shell {
        return None;
    }
    let at = lower.find("-command \"").or_else(|| lower.find("-c \""))?;
    let quoted = &command[at..];
    let body_start = quoted.find('"').map_or(quoted.len(), |i| i + 1);
    let body = &quoted[body_start..];
    let body = &body[..body.find('"').unwrap_or(body.len())];
    let expands = body.char_indices().any(|(i, c)| {
        c == '$' && body[i + 1..].starts_with(|n: char| n.is_ascii_alphabetic() || n == '_' || n == '(')
    });
    expands.then(|| {
        "it starts PowerShell inside PowerShell with `$` inside double quotes, so the outer shell replaces the variables before the inner one sees them. Write the check as plain PowerShell without the extra `powershell -Command`, or put the inner code in single quotes".to_string()
    })
}

pub fn broken_check(command: &str, output: &str) -> Option<String> {
    let lower = output.to_lowercase();
    // `python -m pytest` with no pytest installed.
    let words: Vec<&str> = command.split_whitespace().collect();
    for pair in words.windows(2) {
        if pair[0] == "-m" {
            let module = pair[1].trim_matches(['"', '\'']).to_lowercase();
            if lower.contains(&format!("no module named {module}"))
                || lower.contains(&format!("no module named '{module}'"))
            {
                return Some(format!("the module `{module}` is not installed"));
            }
        }
    }
    // The program the check runs is not installed. A path, such as ./build.sh, may be
    // a script the task creates, so only a bare program name counts.
    let program = words
        .first()
        .map(|w| w.trim_matches(['"', '\'']))
        .unwrap_or("");
    let bare = !program.is_empty() && !program.contains(['/', '\\']) && !program.starts_with('.');
    let not_found = lower.contains("is not recognized as")
        || lower.contains("command not found")
        || lower.contains(": not found")
        || lower.contains("not found in path");
    if bare && not_found && lower.contains(&program.to_lowercase()) {
        return Some(format!("`{program}` is not installed or not on the PATH"));
    }
    // The check's own code does not parse: python -c with bad syntax, or a command the
    // shell cannot read.
    if lower.contains("file \"<string>\"") && lower.contains("syntaxerror") {
        return Some("the Python code in the check has a syntax error".into());
    }
    if lower.contains("parsererror") {
        return Some("the shell cannot parse the check".into());
    }
    None
}

/// What the plan's `brief` lacks, if anything, for a plan of two or more waiting steps.
pub fn brief_problem(plan: &[PlanStep], brief: &str) -> Option<String> {
    let waiting = plan
        .iter()
        .filter(|s| s.status == StepStatus::Pending && !s.owns.is_empty())
        .count();
    (waiting >= 2 && brief.trim().chars().count() < MIN_PLAN_BRIEF_CHARS).then(|| {
        "the plan needs `brief`, what every executor is told before its step: what the project is and how it is laid out, the conventions its code follows, and the names, signatures, and formats the areas share".to_string()
    })
}

/// The goal the executor's run gets.
pub fn executor_goal(task: &str, overall: &str) -> String {
    format!(
        "{task}\n\nThis is one part of a larger goal that a planner is working through: {overall}\nDo only this part. When it is done, call finish with a short report: what you changed, in which files, and anything the planner should know, such as a problem you saw but did not fix."
    )
}

/// One of the executor's checks as the report shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckLine {
    pub description: String,
    pub passed: bool,
    /// What the check printed the last time it ran, shown when it is not passing.
    pub output: Option<String>,
}

/// The end of `text`, where a failure's cause usually is.
fn tail_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let rest: String = text.chars().skip(count - max).collect();
    format!("…{rest}")
}

/// What the planner reads when the executor's run ends.
pub struct Report<'a> {
    pub number: u32,
    pub outcome: &'a str,
    pub detail: Option<&'a str>,
    pub steps: u32,
    /// Each check the executor's run had.
    pub checks: &'a [CheckLine],
    /// `git status --short`, when the working directory is a git repository.
    pub changed: Option<&'a str>,
    /// `git diff HEAD`, so the planner can review the change without reading every file.
    pub diff: Option<&'a str>,
    /// How many questions the executor asked the planner.
    pub asked: u32,
    /// What the person said to the executor while it worked.
    pub person: &'a [String],
}

impl Report<'_> {
    pub fn text(&self) -> String {
        let mut text = format!(
            "Executor run {} ended as {} after {} steps.",
            self.number, self.outcome, self.steps
        );
        if let Some(detail) = self.detail.map(str::trim).filter(|d| !d.is_empty()) {
            text.push_str("\n\nIts report:\n");
            text.push_str(&clip(detail, SUMMARY_CHARS));
        }
        match self.outcome {
            "model_failed" => text.push_str("\n\nThe executor's model failed, not the work: the provider turned the requests away, so nothing was tried. Delegating again may fail the same way. Try once more, and if it fails again, make the change yourself with the shell."),
            "step_budget" | "wall_clock" | "stuck" | "model_stopped" | "context_exhausted" => text.push_str("\n\nThe work is not done. Read the failing output and the diff below, work out what is still wrong, then delegate a narrower task that names it and says how to fix it. Leave the editing to the executor."),
            _ => {}
        }
        if !self.checks.is_empty() {
            text.push_str("\n\nChecks:");
            for check in self.checks {
                let mark = if check.passed {
                    "passed"
                } else {
                    "not passing"
                };
                text.push_str(&format!("\n- {}: {mark}", check.description));
                if let Some(output) = check
                    .output
                    .as_deref()
                    .map(str::trim)
                    .filter(|o| !check.passed && !o.is_empty())
                {
                    text.push_str(&format!(
                        "\n  Last output:\n```\n{}\n```",
                        tail_chars(output, CHECK_OUTPUT_CHARS)
                    ));
                }
            }
        }
        // Only the end is trimmed: a status line starts with a space that is part of its
        // status code.
        match self.changed.map(str::trim_end) {
            Some(changed) if changed.trim().is_empty() => {
                text.push_str("\n\nNo files changed in the working tree.")
            }
            Some(changed) => {
                let lines: Vec<&str> = changed.lines().collect();
                text.push_str("\n\nChanged files (git status):\n");
                text.push_str(&lines[..lines.len().min(CHANGED_FILES_SHOWN)].join("\n"));
                if lines.len() > CHANGED_FILES_SHOWN {
                    text.push_str(&format!(
                        "\n… and {} more",
                        lines.len() - CHANGED_FILES_SHOWN
                    ));
                }
            }
            None => {}
        }
        if let Some(diff) = self.diff.map(str::trim).filter(|d| !d.is_empty()) {
            let passed = matches!(self.outcome, "verified" | "finished");
            text.push_str("\n\nWhat this handoff changed in tracked files (review it before you move on):\n```diff\n");
            text.push_str(&diff_excerpt_max(
                diff,
                if passed { DIFF_CHARS_PASSED } else { DIFF_CHARS },
            ));
            text.push_str("\n```");
        }
        if self.asked > 0 {
            text.push_str(&format!(
                "\n\nThe executor asked you {} question(s) along the way.",
                self.asked
            ));
        }
        if !self.person.is_empty() {
            text.push_str("\n\nThe person sent messages while the executor worked:");
            for message in self.person {
                text.push_str(&format!("\n- {message}"));
            }
        }
        text
    }
}

/// What the executor reads about the planner, after its own system prompt.
pub fn executor_prompt() -> String {
    format!(
        "## You are the executor\n\
         A planner model handed you this task. It knows the whole goal and the plan; you see only your task. If something about the task is unclear, or you are unsure which of two approaches it wants, ask it with {ASK_TOOL} instead of guessing. Each question costs a call to a larger model, so you get {PLANNER_QUESTIONS} for this task: ask when it matters, not to confirm what you can check yourself. When you finish, the planner reads your summary and looks at what changed."
    )
}

pub fn executor_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: ASK_TOOL.into(),
        description: format!(
            "Ask the planner, the model that handed you this task, a question. It sees your task, the larger goal, what you did recently, the open failures, and the diff, so say what you need to know, not the background. At most {PLANNER_QUESTIONS} questions for this task."
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "question": {"type": "string", "description": "What you need the planner to decide or explain."}
            },
            "required": ["question"]
        }),
    }]
}

/// What the planner is shown when an executor asks it for help. It is a single call
/// with no tools, so everything the planner needs is in it.
pub struct Consult<'a> {
    /// The executor's goal: its task and the goal it belongs to.
    pub goal: &'a str,
    /// Why the planner is asked: the executor's question, or that it is stuck.
    pub why: &'a str,
    pub question: Option<&'a str>,
    /// The executor's recent actions, newest first.
    pub recent: &'a [String],
    /// Failures that are still open, each with its error.
    pub failures: &'a [String],
    pub changed: Option<&'a str>,
    pub diff: Option<&'a str>,
}

impl Consult<'_> {
    pub fn prompt(&self) -> String {
        let mut text = String::from(
            "You are the planner of a run. You handed a task to the executor, a cheaper model, and it needs your help. You cannot call tools here: answer from what is below. Be concrete and short: say what to do next, naming the files, commands, or change, and what to stop doing if it is going in circles. If the task as written cannot work, say so plainly and say what the executor should do instead.\n\n",
        );
        text.push_str(&format!("## The executor's task\n{}\n\n", self.goal.trim()));
        text.push_str(&format!("## Why you are asked\n{}\n", self.why.trim()));
        if let Some(question) = self.question.map(str::trim).filter(|q| !q.is_empty()) {
            text.push_str(&format!("\n## Its question\n{question}\n"));
        }
        if !self.recent.is_empty() {
            text.push_str("\n## What it did recently, newest first\n");
            for action in self.recent {
                text.push_str(&format!("- {action}\n"));
            }
        }
        if !self.failures.is_empty() {
            text.push_str("\n## Failures still open\n");
            for failure in self.failures {
                text.push_str(&format!("- {failure}\n"));
            }
        }
        match self.changed.map(str::trim_end) {
            Some(changed) if changed.trim().is_empty() => {
                text.push_str("\n## Changed files\nNone yet.\n")
            }
            Some(changed) => {
                let lines: Vec<&str> = changed.lines().take(CHANGED_FILES_SHOWN).collect();
                text.push_str(&format!(
                    "\n## Changed files (git status)\n{}\n",
                    lines.join("\n")
                ));
            }
            None => {}
        }
        if let Some(diff) = self.diff.map(str::trim).filter(|d| !d.is_empty()) {
            text.push_str(&format!(
                "\n## Diff\n```diff\n{}\n```\n",
                diff_excerpt(diff)
            ));
        }
        text
    }
}

/// The planner's advice as the executor gets it.
pub fn advice_note(why: &str, answer: &str) -> String {
    format!(
        "The planner answered ({why}):\n{}",
        clip(answer, ADVICE_CHARS)
    )
}

/// The start of a diff, cut at a line end, with a note of how much was left out.
pub fn diff_excerpt(diff: &str) -> String {
    diff_excerpt_max(diff, DIFF_CHARS)
}

fn diff_excerpt_max(diff: &str, max: usize) -> String {
    let diff = diff.trim();
    if diff.chars().count() <= max {
        return diff.to_string();
    }
    let cut: String = diff.chars().take(max).collect();
    let cut = match cut.rfind('\n') {
        Some(at) => &cut[..at],
        None => cut.as_str(),
    };
    let left = diff.lines().count().saturating_sub(cut.lines().count());
    format!("{cut}\n… {left} more lines of diff not shown")
}

/// The files of `after` (a `git diff`) whose changes are new or different since
/// `before`, so a report shows what one handoff did, not every change since the last
/// commit again.
pub fn diff_since(before: Option<&str>, after: &str) -> String {
    let Some(before) = before else {
        return after.to_string();
    };
    let old: std::collections::HashSet<&str> = file_chunks(before).into_iter().collect();
    file_chunks(after)
        .into_iter()
        .filter(|chunk| !old.contains(chunk))
        .collect()
}

/// A `git diff` split into one piece per file.
fn file_chunks(diff: &str) -> Vec<&str> {
    let mut starts: Vec<usize> = diff
        .match_indices("diff --git ")
        .map(|(at, _)| at)
        .filter(|&at| at == 0 || diff.as_bytes()[at - 1] == b'\n')
        .collect();
    if starts.first() != Some(&0) {
        starts.insert(0, 0);
    }
    starts
        .iter()
        .zip(starts.iter().skip(1).chain(std::iter::once(&diff.len())))
        .map(|(&a, &b)| &diff[a..b])
        .filter(|chunk| !chunk.trim().is_empty())
        .collect()
}

/// The plan as the `Plan` event carries it.
pub fn plan_event(plan: &[PlanStep], why: &str) -> Value {
    json!({"why": why, "steps": plan})
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_patch_names_its_files_and_strays_are_found() {
        let patch = "diff --git a/src/ui/menu.rs b/src/ui/menu.rs\n--- a/src/ui/menu.rs\n+++ b/src/ui/menu.rs\ndiff --git a/README.md b/README.md\n";
        let files = patch_files(patch);
        assert_eq!(files, vec!["src/ui/menu.rs", "README.md"]);
        assert_eq!(outside_area(&files, &["src/UI/".to_string()]), vec!["README.md"]);
        assert!(outside_area(&files, &["src/ui".into(), "README.md".into()]).is_empty());
        // No area, nothing to compare against.
        assert!(outside_area(&files, &[]).is_empty());
    }

    #[test]
    fn plans_must_be_precise_and_divided_by_area() {
        let act = vec![
            "In src/x.rs, add fn load() that reads the config file".to_string(),
            "In src/x.rs, call load() from start() before the loop".to_string(),
        ];
        let step = |title: &str, owns: &[&str], needs: &[u32]| PlanStep {
            title: title.into(),
            detail: "The loader feeds start(); keep the config format the CLI already writes.".into(),
            checks: vec!["cargo test".into()],
            owns: owns.iter().map(|s| s.to_string()).collect(),
            actions: act.clone(),
            needs: needs.to_vec(),
            status: StepStatus::Pending,
        };
        let mut look = step("look", &[], &[]);
        look.actions.clear();
        look.checks.clear();
        let plan = vec![
            look.clone(),
            step("ui", &["src/ui"], &[]),
            step("net", &["src/net"], &[]),
            step("join", &["src/main.rs"], &[2, 3]),
        ];
        assert!(vague_steps(&plan).is_empty(), "{:?}", vague_steps(&plan));
        assert_eq!(crate::parallel::independent_steps(&plan), vec![2, 3]);
        // Step 4 is not ready until 2 and 3 are done.
        assert!(!ready(&plan, 3));
        let mut done = plan.clone();
        done[1].status = StepStatus::Done;
        done[2].status = StepStatus::Done;
        assert!(ready(&done, 3));

        // No area, the whole project, too many paths.
        let broad = vec![step("all", &["./"], &[]), step("more", &[], &[])];
        assert_eq!(vague_steps(&broad).len(), 2, "{:?}", vague_steps(&broad));
        let many = vec![step("x", &["a", "b", "c", "d", "e", "f", "g"], &[])];
        assert!(vague_steps(&many)[0].contains("owns 7 paths"));
        // No actions, vague actions, no check.
        let mut thin = step("thin", &["src/a"], &[]);
        thin.actions = vec!["add networking".into(), "In src/a/lib.rs, export the client".into()];
        thin.checks.clear();
        let problems = vague_steps(&[thin]);
        assert!(problems[0].contains("\"add networking\" is too vague"), "{problems:?}");
        assert!(problems[1].contains("no check"));
        let mut bare = step("bare", &["src/a"], &[]);
        bare.actions.clear();
        assert!(vague_steps(&[bare])[0].contains("needs `actions`"));
        // No briefing for its executor, or too much for one step.
        let mut unbriefed = step("unbriefed", &["src/a"], &[]);
        unbriefed.detail = "do the loader".into();
        assert!(vague_steps(&[unbriefed])[0].contains("needs `detail`"));
        let mut fat = step("fat", &["src/a"], &[]);
        fat.actions = (0..9).map(|i| format!("In src/a/lib.rs, add helper number {i}")).collect();
        assert!(vague_steps(&[fat])[0].contains("has 9 actions"));
        // Two or more areas need a brief for the whole team.
        assert!(brief_problem(&plan, "").unwrap().contains("needs `brief`"));
        assert!(brief_problem(&plan, &"A Rust CLI. ".repeat(12)).is_none());
        // A chain where nothing can run at the same time is refused.
        let chain = vec![
            step("a", &["src/a"], &[]),
            step("b", &["src/b"], &[1]),
            step("c", &["src/c"], &[2]),
        ];
        assert!(vague_steps(&chain)[0].contains("no two of its steps"));
        // Steps whose areas overlap are not handed out together.
        let nested = vec![step("ui", &["src"], &[]), step("menu", &["src/ui/menu.rs"], &[])];
        assert!(crate::parallel::independent_steps(&nested).is_empty());
    }

    #[test]
    fn a_step_can_only_need_earlier_steps() {
        let plan = |needs: Value| json!({"steps": [{"title": "a"}, {"title": "b", "needs": needs}]});
        assert_eq!(parse_plan(&plan(json!([1]))).unwrap()[1].needs, vec![1]);
        assert!(parse_plan(&plan(json!([2]))).unwrap_err().contains("only need steps before it"));
        assert!(parse_plan(&plan(json!(["x"]))).is_err());
    }

    #[test]
    fn a_nested_powershell_with_variables_in_double_quotes_is_caught() {
        let bad = r#"powershell -NoProfile -Command "$l = Get-Content a.log -Tail 400; if ($l -match 'ok') { exit 0 } else { exit 1 }""#;
        let fine = r#"powershell -NoProfile -Command 'Test-Path out.txt'"#;
        let plain = "$l = Get-Content a.log; if ($l -match 'ok') { exit 0 } else { exit 1 }";
        if cfg!(windows) {
            assert!(check_pitfall(bad).unwrap().contains("outer shell"));
        } else {
            assert!(check_pitfall(bad).is_none());
        }
        assert!(check_pitfall(fine).is_none());
        assert!(check_pitfall(plain).is_none());
        assert!(check_pitfall(r#"pwsh -c "Write-Output hi""#).is_none());
    }
    use super::*;
    use crate::eventlog::InMemoryEventLog;

    #[test]
    fn a_plan_is_read_with_its_checks_and_statuses() {
        let plan = parse_plan(&json!({"steps": [
            {"title": "Add the parser", "checks": ["cargo test parser", " "]},
            {"title": "Wire it up", "detail": "in main.rs", "status": "done"},
        ]}))
        .unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].checks, vec!["cargo test parser"]);
        assert_eq!(plan[0].status, StepStatus::Pending);
        assert_eq!(plan[1].status, StepStatus::Done);
        assert_eq!(plan[1].detail, "in main.rs");
        assert!(parse_plan(&json!({"steps": []})).is_err());
        assert!(parse_plan(&json!({"steps": [{"title": " "}]})).is_err());
        assert!(parse_plan(&json!({"steps": [{"title": "a", "status": "later"}]})).is_err());
    }

    #[test]
    fn a_delegate_call_needs_a_task_and_a_step_the_plan_has() {
        let args = parse_delegate(
            &json!({"task": " Add a test ", "checks": ["cargo test"], "step": 2, "max_steps": 10}),
            3,
        )
        .unwrap();
        assert_eq!(args.task, "Add a test");
        assert_eq!(args.checks, vec!["cargo test"]);
        assert_eq!(args.step, Some(2));
        assert_eq!(args.max_steps, Some(10));
        assert!(parse_delegate(&json!({"task": ""}), 3).is_err());
        assert!(parse_delegate(&json!({"task": "x", "step": 4}), 3).is_err());
        assert!(parse_delegate(&json!({"task": "x", "step": 1}), 0).is_err());
    }

    #[test]
    fn executor_events_are_wrapped_in_the_planners_log_and_read_back_unwrapped() {
        let mut parent = InMemoryEventLog::new();
        parent.append(EventKind::RunStarted, json!({})).unwrap();
        {
            let mut log = ExecutorLog::new(&mut parent, 2);
            let seq = log
                .append(EventKind::ModelMessage, json!({"step": 1, "text": "hi"}))
                .unwrap();
            assert_eq!(seq, 1);
            assert_eq!(log.len(), 2);
            let mine = log.read_from(0).unwrap();
            assert_eq!(mine.len(), 1);
            assert_eq!(mine[0].kind, EventKind::ModelMessage);
            assert_eq!(mine[0].data["text"], "hi");
        }
        let wrapped = &parent.events()[1];
        assert_eq!(wrapped.kind, EventKind::Executor);
        assert_eq!(wrapped.data["executor"], 2);
        assert_eq!(wrapped.data["kind"], "model_message");
        assert!(unwrap(&parent.events()[0]).is_none());
    }

    #[test]
    fn the_report_says_how_it_ended_what_passed_and_what_changed() {
        let check = |description: &str, passed: bool, output: &str| CheckLine {
            description: description.to_string(),
            passed,
            output: Some(output.to_string()),
        };
        let checks = vec![
            check("cargo test", true, "test result: ok"),
            check("cargo clippy", false, "warning: unused variable `x`"),
        ];
        let person = vec!["use tabs".to_string()];
        let text = Report {
            number: 3,
            outcome: "step_budget",
            detail: Some("Added the parser."),
            steps: 7,
            checks: &checks,
            changed: Some(" M src/parser.rs\n?? tests/parser.rs\n"),
            diff: Some("--- a/src/parser.rs\n+++ b/src/parser.rs\n+fn parse() {}\n"),
            asked: 2,
            person: &person,
        }
        .text();
        assert!(text.starts_with("Executor run 3 ended as step_budget after 7 steps."));
        assert!(text.contains("Added the parser."));
        assert!(text.contains("The work is not done."));
        assert!(text.contains("- cargo test: passed"));
        assert!(text.contains("- cargo clippy: not passing"));
        // A failing check's output is quoted; a passing one's is not.
        assert!(text.contains("warning: unused variable `x`"));
        assert!(!text.contains("test result: ok"));
        assert!(text.contains("?? tests/parser.rs"));
        assert!(text.contains("- use tabs"));
        assert!(text.contains("```diff\n--- a/src/parser.rs"));
        assert!(text.contains("+fn parse() {}"));
        assert!(text.contains("asked you 2 question(s)"));
        let quiet = Report {
            number: 1,
            outcome: "finished",
            detail: None,
            steps: 1,
            checks: &[],
            changed: Some(""),
            diff: None,
            asked: 0,
            person: &[],
        }
        .text();
        assert!(quiet.contains("No files changed"));
        assert!(!quiet.contains("```diff"));
        assert!(!quiet.contains("question"));
    }

    #[test]
    fn checks_that_cannot_pass_are_told_apart_from_checks_still_failing() {
        let pytest = "C:\\Python39\\python.exe: No module named pytest";
        assert!(broken_check("python -m pytest test_math.py -v", pytest).is_some());
        // The module the task is meant to write is just not there yet.
        let missing = "ModuleNotFoundError: No module named 'mathutil'";
        assert!(broken_check("python -m unittest test_math", missing).is_none());
        let ps = "ruff : The term 'ruff' is not recognized as a name of a cmdlet, function";
        assert!(broken_check("ruff check .", ps).is_some());
        assert!(broken_check("./build.sh", "bash: ./build.sh: command not found").is_none());
        let syntax = "  File \"<string>\", line 1\n    try: x\nSyntaxError: invalid syntax";
        assert!(broken_check("python -c \"try: x\"", syntax).is_some());
        let failing = "AssertionError: 3 != 4\nFAILED (failures=1)";
        assert!(broken_check("python -m unittest -q", failing).is_none());
    }

    #[test]
    fn a_report_shows_only_what_its_handoff_changed() {
        let a = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n+one\n";
        let b = "diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n+two\n";
        let a2 = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n+one\n+three\n";
        let before = format!("{a}{b}");
        // b.rs is as it was; a.rs changed again and c.rs is new.
        let c = "diff --git a/c.rs b/c.rs\n+++ b/c.rs\n+four\n";
        let after = format!("{a2}{b}{c}");
        assert_eq!(diff_since(Some(&before), &after), format!("{a2}{c}"));
        assert_eq!(diff_since(Some(&before), &before), "");
        assert_eq!(diff_since(None, &after), after);
    }

    #[test]
    fn a_long_diff_is_cut_at_a_line_end_with_a_count() {
        let diff: String = (0..2_000).map(|i| format!("+line {i}\n")).collect();
        let shown = diff_excerpt(&diff);
        assert!(shown.chars().count() < diff.chars().count());
        assert!(shown.starts_with("+line 0\n"));
        let last = shown.lines().last().unwrap();
        assert!(last.starts_with("… ") && last.ends_with("more lines of diff not shown"));
        // Every line before the note is whole.
        let before: Vec<&str> = shown.lines().collect();
        assert!(before[before.len() - 2].starts_with("+line "));
        assert_eq!(diff_excerpt("+one\n"), "+one");
    }

    #[test]
    fn the_planner_is_asked_with_everything_it_needs_in_one_message() {
        let recent = vec!["shell: cargo test (failed)".to_string()];
        let failures = vec!["verify #1: cargo test: assertion failed".to_string()];
        let text = Consult {
            goal: "Fix the parser.\n\nThis is part of a larger goal: ship 1.0",
            why: "the executor asked a question",
            question: Some("Should empty input be an error?"),
            recent: &recent,
            failures: &failures,
            changed: Some(" M src/parser.rs"),
            diff: Some("+fn parse() {}"),
        }
        .prompt();
        assert!(text.contains("You cannot call tools here"));
        assert!(text.contains("Fix the parser."));
        assert!(text.contains("## Its question\nShould empty input be an error?"));
        assert!(text.contains("- shell: cargo test (failed)"));
        assert!(text.contains("- verify #1: cargo test: assertion failed"));
        assert!(text.contains(" M src/parser.rs"));
        assert!(text.contains("```diff\n+fn parse() {}\n```"));
        let stuck = Consult {
            goal: "Fix the parser.",
            why: "the executor looks stuck",
            question: None,
            recent: &[],
            failures: &[],
            changed: None,
            diff: None,
        }
        .prompt();
        assert!(!stuck.contains("## Its question"));
        assert!(!stuck.contains("## Diff"));
    }
}
