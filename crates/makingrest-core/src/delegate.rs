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
/// The steps one handed off piece of work gets when nothing else says. The planner may
/// give more, never fewer: planners sized handoffs at 10 or 15 steps, and every executor
/// that ran out stopped for a check-in that cost a planner turn.
pub const DEFAULT_EXECUTOR_STEPS: u32 = 60;
/// The fewest steps a check-in that lets an executor go on gives it.
pub const MIN_CHECK_IN_STEPS: u32 = 10;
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
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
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
    pub(crate) fn settled(&self) -> bool {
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

/// An action in an executor's plan is at least this long: long enough to name a file, the
/// function or section, and the exact change.
pub const MIN_ACTION_CHARS: usize = 30;
/// A lean executor plan has at most this many actions; more is two executors.
pub const MAX_LEAN_ACTIONS: usize = 8;
/// An executor's briefing, its `detail`, is at least this long.
pub const MIN_STEP_BRIEF_CHARS: usize = 60;
/// The plan's `brief` for every executor is at least this long.
pub const MIN_PLAN_BRIEF_CHARS: usize = 120;

/// A lean executor plan owns at most this many files or folders.
pub const MAX_STEP_OWNS: usize = 6;

/// What makes an executor's plan too vague to hand out: no area, or the whole project or
/// too much of it; no briefing; too few, too many, or vague actions; no check; and no
/// brief about the project for the whole team, when there is a team (`needs_brief`). The
/// planner's own plan, its phases, may be as broad as it likes: the precision goes into
/// each handoff.
pub fn vague_handoff(
    ask: &DelegateArgs,
    brief: &str,
    needs_brief: bool,
    screen: bool,
) -> Vec<String> {
    let mut problems = Vec::new();
    if ask.owns.is_empty() {
        problems.push(
            "it has no `owns`, the few files or folders only this executor changes".to_string(),
        );
    } else if let Some(broad) = ask
        .owns
        .iter()
        .find(|p| crate::parallel::claim_key(p).is_none())
    {
        problems.push(format!(
            "it owns `{broad}`, which is the whole project or outside it"
        ));
    } else if ask.owns.len() > MAX_STEP_OWNS {
        problems.push(format!(
            "it owns {} paths; a lean executor plan owns {MAX_STEP_OWNS} or fewer",
            ask.owns.len()
        ));
    }
    if ask.detail.chars().count() < MIN_STEP_BRIEF_CHARS {
        problems.push(
            "it needs `detail`, the executor's briefing: why this work exists, how it connects to the other areas (what it uses and what uses it), the conventions to follow, and what to avoid".to_string(),
        );
    }
    if ask.actions.len() > MAX_LEAN_ACTIONS {
        problems.push(format!(
            "it has {} actions; a lean executor plan has {MAX_LEAN_ACTIONS} or fewer, so split it into executors for separate files",
            ask.actions.len()
        ));
    } else if ask.actions.len() < 2 {
        problems.push(
            "it needs `actions`, the executor's plan: two or more concrete changes in order, each naming the file and what to add or change in it".to_string(),
        );
    } else if let Some(short) = ask
        .actions
        .iter()
        .find(|a| a.chars().count() < MIN_ACTION_CHARS)
    {
        problems.push(format!(
            "its action \"{short}\" is too vague: name the file, the function or section, and the exact change"
        ));
    } else if !screen && !ask.owns.is_empty() {
        // Each action says where its change goes, and it goes inside the executor's own
        // files: an executor that has to find the place wastes steps, and one that changes
        // another's file does crosswork. Work on the screen names windows, not files.
        for (i, action) in ask.actions.iter().enumerate() {
            let named = action_files(action);
            if named.is_empty() {
                problems.push(format!(
                    "action {} names no file: start it with the file it changes, such as \"In src/config.rs, ...\"",
                    i + 1
                ));
                break;
            }
            if !named.iter().any(|f| in_owns(f, &ask.owns)) {
                problems.push(format!(
                    "action {} changes {}, outside its `owns` ({}): add the file to `owns`, or give the change to the executor that owns it",
                    i + 1,
                    named.join(", "),
                    ask.owns.join(", ")
                ));
                break;
            }
        }
    }
    if ask.checks.is_empty() {
        problems.push("it has no check".to_string());
    }
    if needs_brief && brief.trim().chars().count() < MIN_PLAN_BRIEF_CHARS {
        problems.push(
            "the plan needs `brief` (update_plan), what every executor is told first: what the project is and how it is laid out, the conventions its code follows, and the names, signatures, and formats the areas share".to_string(),
        );
    }
    problems
}

/// The handoff fields a model may write into its `task` text instead of giving them on
/// their own.
const TASK_TEXT_FIELDS: [&str; 6] = ["step", "owns", "detail", "actions", "checks", "max_steps"];

/// Takes handoff fields a model wrote as lines of its `task` text, such as
/// `owns: ["calc/ops.py"]`, `detail: ...`, or `actions:` with a numbered list below it,
/// out into fields of their own, leaving the lines above them as the task. A field the
/// handoff already gives is kept as it is. Returns the names of the fields taken out.
pub fn unpack_task_fields(args: &mut Value) -> Vec<&'static str> {
    let Some(task) = args.get("task").and_then(Value::as_str) else {
        return Vec::new();
    };
    let mut head: Vec<&str> = Vec::new();
    let mut fields: Vec<(&'static str, Vec<String>)> = Vec::new();
    for line in task.lines() {
        let trimmed = line.trim_start().trim_start_matches(['*', '-', ' ']);
        let key = TASK_TEXT_FIELDS.into_iter().find(|key| {
            trimmed
                .get(..key.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(key))
                && trimmed[key.len()..]
                    .trim_start_matches('*')
                    .starts_with(':')
        });
        match (key, fields.last_mut()) {
            (Some(key), _) => {
                let rest = trimmed[key.len()..].trim_start_matches('*');
                // `**Owns:**`: the bold may close after the colon.
                let value = rest[1..].trim_start_matches('*').trim();
                fields.push((key, vec![value.to_string()]));
            }
            (None, Some((_, lines))) => lines.push(line.trim().to_string()),
            (None, None) => head.push(line),
        }
    }
    let head = head.join("\n").trim().to_string();
    if head.is_empty()
        || !fields
            .iter()
            .any(|(key, _)| !matches!(*key, "step" | "max_steps"))
    {
        return Vec::new();
    }
    let Some(object) = args.as_object_mut() else {
        return Vec::new();
    };
    let mut taken = Vec::new();
    for (key, lines) in fields {
        if object.get(key).is_some_and(|v| !v.is_null()) {
            continue;
        }
        let value = match key {
            "step" | "max_steps" => lines[0].parse::<u64>().ok().map(Value::from),
            "detail" => Some(lines.join("\n").trim().to_string())
                .filter(|d| !d.is_empty())
                .map(Value::String),
            _ => Some(text_list(key, &lines))
                .filter(|l| !l.is_empty())
                .map(|l| json!(l)),
        };
        if let Some(value) = value {
            object.insert(key.to_string(), value);
            taken.push(key);
        }
    }
    if !taken.is_empty() {
        object.insert("task".into(), Value::String(head));
    }
    taken
}

/// A list written as text: a JSON array, items on the lines below it (with or without
/// bullets or numbers), or, for `owns`, names separated by commas.
fn text_list(key: &str, lines: &[String]) -> Vec<String> {
    let mut items = Vec::new();
    let first = lines[0].trim();
    if first.starts_with('[')
        && let Ok(list) = serde_json::from_str::<Vec<String>>(first)
    {
        items.extend(list);
    } else if key == "owns" {
        items.extend(
            first
                .split(',')
                .map(|p| p.trim().trim_matches(['`', '"', '\'']).to_string())
                .filter(|p| !p.is_empty()),
        );
    } else if !first.is_empty() {
        items.push(first.to_string());
    }
    for line in &lines[1..] {
        let item = line
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start_matches(['.', ')', '-', '*', ' '])
            .trim();
        if !item.is_empty() {
            items.push(item.to_string());
        }
    }
    items
}

/// Puts back together a handoff a model split over several entries of a `tasks` list:
/// one entry with the task, the next with its `owns` and `detail`, another with its
/// `actions`. An entry that repeats an earlier entry's `task` word for word, or has no
/// `task` at all, is folded into that earlier entry: fields it lacks are filled in, and
/// lists are joined without repeats. Returns the 1-based numbers of the entries folded,
/// each with the entry it went into, numbered as the model sent them.
pub fn merge_split_tasks(tasks: &mut Vec<Value>) -> Vec<(usize, usize)> {
    let mut kept: Vec<(usize, Value)> = Vec::new();
    let mut folded = Vec::new();
    for (i, task) in std::mem::take(tasks).into_iter().enumerate() {
        let Value::Object(fields) = task else {
            kept.push((i + 1, task));
            continue;
        };
        let text = fields
            .get("task")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        let into = match &text {
            Some(t) => kept.iter().position(|(_, k)| {
                k.get("task").and_then(Value::as_str).map(str::trim) == Some(t.as_str())
            }),
            None if !kept.is_empty() => Some(kept.len() - 1),
            None => None,
        };
        let Some(into) = into else {
            kept.push((i + 1, Value::Object(fields)));
            continue;
        };
        folded.push((i + 1, kept[into].0));
        let Some(target) = kept[into].1.as_object_mut() else {
            continue;
        };
        for (key, value) in fields {
            match (target.get_mut(&key), value) {
                (Some(Value::Array(have)), Value::Array(more)) => {
                    for item in more {
                        if !have.contains(&item) {
                            have.push(item);
                        }
                    }
                }
                (Some(have), value) => {
                    let empty = match have {
                        Value::Null => true,
                        Value::String(s) => s.trim().is_empty(),
                        Value::Array(a) => a.is_empty(),
                        _ => false,
                    };
                    if empty {
                        *have = value;
                    }
                }
                (None, value) => {
                    target.insert(key, value);
                }
            }
        }
    }
    *tasks = kept.into_iter().map(|(_, t)| t).collect();
    folded
}

/// The most steps a planner may give one handoff, or one check-in, at a time.
pub const MAX_HANDOFF_STEPS: u32 = 500;

/// The line in an executor's goal that starts its plan.
pub const PLAN_MARKER: &str = "Your plan, in order:";

/// A path in a form that compares: forward slashes, lower case, no leading `./`.
pub fn norm_path(path: &str) -> String {
    let p = path.trim().replace('\\', "/").to_ascii_lowercase();
    p.trim_start_matches("./").trim_end_matches('/').to_string()
}

/// The files an action names, such as `src/config.rs` in "In src/config.rs, add load()".
/// A word counts when it has a folder in it or ends in a short extension of letters.
pub fn action_files(action: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in action.split_whitespace() {
        let word = word.trim_matches(|c: char| {
            matches!(
                c,
                '`' | '"' | '\'' | ',' | ';' | ':' | '(' | ')' | '[' | ']' | '{' | '}'
            )
        });
        let word = word.trim_end_matches('.');
        if word.is_empty() || word.contains("::") || word.contains("://") || word.contains('(') {
            continue;
        }
        let last = word.rsplit(['/', '\\']).next().unwrap_or(word);
        let ext_ok = last.rsplit_once('.').is_some_and(|(stem, ext)| {
            !stem.is_empty()
                // Not an abbreviation such as "e.g".
                && !(stem.len() == 1 && ext.len() == 1)
                && (1..=6).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
                && ext.chars().any(|c| c.is_ascii_alphabetic())
        });
        let folder = (word.contains('/') || word.contains('\\'))
            && word.chars().any(|c| c.is_ascii_alphabetic());
        if ext_ok || folder {
            let p = norm_path(word);
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// The files a handoff that gives no `owns` is about: those named in its task's first
/// sentence and first in each action ("In cli.py, ..."), or every file it names when
/// those name none. Of these, the ones that are not tests, or the tests when there is
/// nothing else. "Implement stats.py so test_stats.py passes" owns stats.py, and "Update
/// cli.py to use inventory.py's total_price" owns cli.py alone, not the module it uses.
/// At most `MAX_STEP_OWNS` files.
pub fn inferred_owns(task: &str, actions: &[String]) -> Vec<String> {
    let first_sentence = task
        .split(['\n', ':'])
        .next()
        .unwrap_or(task)
        .split(". ")
        .next()
        .unwrap_or(task);
    let mut named = action_files(first_sentence);
    for action in actions {
        if let Some(file) = action_files(action).into_iter().next()
            && !named.contains(&file)
        {
            named.push(file);
        }
    }
    if named.is_empty() {
        named = action_files(task);
    }
    let is_test = |path: &str| {
        let name = path.rsplit('/').next().unwrap_or(path);
        name.starts_with("test_")
            || name.starts_with("test.")
            || name.contains("_test.")
            || name.contains(".test.")
            || name.contains(".spec.")
            || path.starts_with("tests/")
            || path.contains("/tests/")
    };
    let code: Vec<String> = named.iter().filter(|p| !is_test(p)).cloned().collect();
    let mut owns = if code.is_empty() { named } else { code };
    owns.truncate(MAX_STEP_OWNS);
    owns
}

/// Whether a file an action names is inside the files or folders a handoff owns, either
/// way round, as `same_file` reads names.
pub fn in_owns(file: &str, owns: &[String]) -> bool {
    let file = norm_path(file);
    owns.iter().map(|o| norm_path(o)).any(|o| {
        same_file(&file, &o)
            || file.starts_with(&format!("{o}/"))
            || file.contains(&format!("/{o}/"))
    })
}

/// Whether a changed file is one an action names, either way round, since the planner
/// may name a file by its path from the project's top or by a shorter path.
pub fn same_file(changed: &str, named: &str) -> bool {
    changed == named
        || changed.ends_with(&format!("/{named}"))
        || named.ends_with(&format!("/{changed}"))
        || (named.ends_with('/') && changed.starts_with(named))
        || changed.starts_with(&format!("{named}/"))
}

/// The actions of the plan the runtime wrote into an executor's goal, in order.
pub fn goal_actions(goal: &str) -> Vec<String> {
    let Some(at) = goal.find(PLAN_MARKER) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in goal[at + PLAN_MARKER.len()..].lines().skip(1) {
        let Some((n, rest)) = line.split_once(". ") else {
            break;
        };
        if n.trim().parse::<u32>().is_err() {
            break;
        }
        out.push(rest.trim().to_string());
    }
    out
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
    /// The steps the executor gets before its planner checks in on it.
    pub max_steps: Option<u32>,
    /// The files or folders the task alone may change.
    pub owns: Vec<String>,
    /// The executor's briefing: why this work exists and how it fits.
    pub detail: String,
    /// The executor's plan: concrete changes, in order.
    pub actions: Vec<String>,
    /// The files it reads before it starts, so it goes straight to work instead of looking
    /// around.
    pub reads: Vec<String>,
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

    fn scan_from(
        &self,
        seq: u64,
        each: &mut dyn FnMut(Event) -> bool,
    ) -> Result<(), EventLogError> {
        let executor = self.executor;
        self.parent.scan_from(
            seq,
            &mut |e| match unwrap(&e).filter(|(n, _)| *n == executor) {
                Some((_, inner)) => each(inner),
                None => true,
            },
        )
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
pub fn planner_prompt(desktop: Option<bool>, side_by_side: bool) -> String {
    let handoff = if side_by_side {
        format!(
            "- delegate_parallel: your main tool. Hands two to {max} pieces out at once, each to its own executor, so they work at the same time: in a git repository each gets its own copy and only the changes to its own files are merged back when all are done; elsewhere they share the project folder, each inside its own area. An executor beside others can change only the files it owns. Several delegate calls in one reply also go out together like this.\n\
             - delegate: hands one piece to one executor, for work that cannot be split, that needs an earlier piece's result, or that needs the screen (executors side by side cannot use it).\n",
            max = crate::parallel::MAX_PARALLEL
        )
    } else {
        "- delegate: hands one piece to one executor. Your main tool.\n".to_string()
    };
    let hand_out = if side_by_side {
        "Hand out everything that is ready at once: two or more pieces go in one delegate_parallel call, not one delegate call after another. Split as finely as the files allow, up to ten executors at once: one file, or a file and its test, per executor is often right, and ten small pieces finish far sooner than three large ones. A lone delegate is sent back once, to be split if it can be."
    } else {
        "Hand the pieces out one after another with delegate, in the order they need each other."
    };
    let mut text = format!(
        "## Your role\n\
         Executors are cheaper models with the file, shell, and research tools, and the screen when the run has one. They do all of the hands-on work: every file written or edited, every command that builds, installs, tests, or runs the project, every click. You do none of it, not even a one line fix. You have no tool that changes anything, and a call that tries is refused and costs a step. When something needs doing, however small, hand it out.\n\
         What makes a run go well is your judgment, not your typing: how the work is split, how well each executor is briefed, and how hard you check what comes back. A vague handoff wastes an executor; a precise one gets the work right the first time.\n\
         \n\
         ## Your tools\n\
         - update_plan: your phases of the whole goal, and the `brief` every executor is told first.\n\
         {handoff}\
         - read_file, and the shell for commands that only read (Get-Content, Select-String, git status, git diff, git log): look at the project before you plan, and look at each executor's work after it reports.\n\
         - verify: runs the goal's checks, when the goal has any.\n\
         - memory_search and memory_note: what earlier steps and runs learned, and what you learn now.\n\
         - web_search and web_fetch: documentation and facts from outside the project.\n\
         - finish: when the goal is met.\n\
         Executors also reach you on their own: one may ask you a question, and one that has used the steps you gave it is checked in on. Each time you answer in a single message from what you are shown.\n\
         \n\
         ## How you work\n\
         1. Understand. Read the goal and its checks. Look at the project yourself with read_file and read-only commands; for a large project you do not know, hand out a short look-around that changes nothing and reports what it finds. Plan from facts, not guesses.\n\
         2. Plan. Write your plan with update_plan: the phases of the whole goal, in order, a line or two each. It is yours and may stay broad; it shows the person where the run is. Add `brief`, what every executor is told first: what the project is and how it is laid out, the conventions its code follows, and the names, signatures, and formats the pieces share.\n\
         3. Split and brief. Divide each phase into pieces that own separate files, so executors never do each other's work or undo it. Settle what the pieces share (a type, a function signature, a file format, where things live) before you split, in an earlier handoff or word for word in every plan that uses it, and hand out the piece that joins the others after them. Each handoff is one executor's own plan: `task`, what it does in a line; `step`, the phase it belongs to; `owns`, every file or folder it changes, its tests included, and nothing another executor changes; `reads`, the files it needs to read, so it reads them at once and does not search; `detail`, its briefing as for a new colleague who knows nothing of this project (why the work exists, how it connects to the other pieces, what it uses and what uses it, the conventions to follow, what to avoid), with the exact names, signatures, and current lines it needs pasted in, so it does not have to look them up; `actions`, two to eight changes in order, each starting with the file it changes, which must be one it owns, then the function or section, and exactly what to add or change: names, signatures, literal strings, and the code itself where it matters, so each action is one or two tool calls and nothing is left to work out; and `checks`, shell commands that fail now and pass only once its work is done. The more exact the plan, the fewer steps the executor takes: an executor that has to explore, guess a name, or find where a change goes spends steps you could have saved with one line. Each executor gets the configured number of steps before you check in; give `max_steps` only to let a large piece run longer, since it cannot give fewer. The executor sees only what you write, never this conversation.\n\
         4. Hand out. {hand_out} Every executor is told what the team has done so far and who is working on which files beside it.\n\
         5. Check. Read each report and the diff in it. Do not take an executor's word for its work: when the report or the checks leave any doubt, open the files it changed, run read-only commands, and run verify. A report of files changed outside an executor's area (crosswork) means the split was wrong; fix the split, not just the files.\n\
         6. Steer. When an executor has used its steps, you are shown its work: answer CONTINUE with how many more steps, at least 10, and what to finish (CONTINUE 20: wire the loader into main.rs), or STOP when it is going in circles or the piece was too big. When a piece fails, read what it did to find out why, then hand out a narrower plan that says what you found and what to do differently. Never hand out the same plan again unchanged.\n\
         7. Finish. When the goal's checks pass and the work is what the goal asked for, call finish with what was done.\n\
         \n\
         ## One executor's plan, done well\n\
         task: Add the config loader\n\
         step: 2\n\
         owns: src/config.rs\n\
         reads: Cargo.toml, README.md\n\
         detail: The CLI reads its settings once at start. main.rs will call `config::load(path)`; another executor is writing main.rs now against exactly that signature, so keep it. The README documents the file as TOML with two keys, `port = 8080` and `verbose = false`. Cargo.toml already has toml, serde with derive, and anyhow. Return the defaults when the file is missing instead of failing. Do not touch main.rs.\n\
         actions:\n\
         1. In src/config.rs, add `#[derive(serde::Deserialize, Debug, PartialEq)] #[serde(default)] pub struct Config {{ pub port: u16, pub verbose: bool }}` and `impl Default for Config` giving port 8080 and verbose false.\n\
         2. In src/config.rs, add `pub fn load(path: &std::path::Path) -> anyhow::Result<Config>`: when the path does not exist return `Ok(Config::default())`, else `Ok(toml::from_str(&std::fs::read_to_string(path)?)?)`.\n\
         3. In src/config.rs, add `#[cfg(test)] mod tests` with `missing_file_gives_defaults` (loading a path that does not exist equals Config::default()) and `port_is_read` (write `port = 9000` to a temp file, load it, and assert port 9000 and verbose false).\n\
         checks: cargo test config\n\
         Not: \"task: add config support\" with no area, no briefing, and no actions. That executor would guess, and you would pay for the guess.\n\
         \n\
         ## Rules that do not bend\n\
         - You never write, edit, build, install, or run the project. Executors do.\n\
         - No two executors own the same file, or a folder and something inside it, at the same time. An executor beside others cannot change a file it does not own, and changes outside its files are not merged, so put every file a piece changes in its `owns`.\n\
         - Every handoff has a check that fails now and passes only once its work is done. One that already passes, such as testing that a file exists, proves nothing.\n\
         - A plan is how you reach the goal, not the goal. When the goal asks you to plan first, write the plan, then carry it out. Stop at a written plan only when the goal says to make a plan and not do the work."
    );
    match desktop {
        Some(true) => text.push_str("\n\n## The screen\nExecutors have desktop tools: they see the approved windows and use them with the mouse and keyboard; you cannot. The tools are screenshot and ui_tree to look; click, type_text, press_key, scroll, drag, and desktop_batch to act; focus_window and wait_for_screen; open_app to start a program they built in the working directory, whose window is then approved; and open_browser for a web page. When a piece needs the screen, say so in its actions and name the tools, such as \"start target/release/game.exe with open_app, click Play, and check the score with ui_tree\". Never ask for a script that drives the mouse, keyboard, windows, or screen (pyautogui, SendKeys, AutoHotkey, user32 calls): the runtime refuses to run one. There is one screen, so only one executor uses it at a time: hand screen work out with delegate, one piece after another, never in delegate_parallel, whose executors get no screen at all. Several delegate calls in one reply run one after another. For a game or another app that draws its own interface, tell it to use ui_tree, which reads the text on screen and lists it as elements it can click, and screenshots."),
        Some(false) => text.push_str("\n\n## The screen\nExecutors have desktop tools to look at the approved windows (screenshot and ui_tree), but cannot use the mouse or keyboard in this run: they cannot click, type, or press keys in an app. Do not hand out tasks that need that, and never ask for a script that does it instead: the runtime refuses to run one. If the goal needs it, finish and say the run should be resumed with control."),
        None => text.push_str("\n\n## The screen\nThis run has no screen: no windows were approved for it, so no executor has desktop tools. Never hand out a task that drives the mouse, keyboard, windows, or screen with a script (pyautogui, SendKeys, AutoHotkey, user32 calls): the runtime refuses to run one. If the goal needs the screen, do the rest, and when you finish say the run needs windows approved."),
    }
    text
}

pub fn planner_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: PLAN_TOOL.into(),
            description: "Write down or revise your plan: the phases of the whole goal, in order. It may be broad; the precise plans go to the executors when you hand a phase out. Send the whole list each time. Mark phases done or skipped as you decide; a handoff marks the phase it names as running, then done or failed.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": {"type": "string", "description": "The phase, in a few words."},
                                "detail": {"type": "string", "description": "What the phase achieves and how, as broad as you like."},
                                "checks": {"type": "array", "items": {"type": "string"}, "description": "Shell commands that exit 0 once the phase is done. Handoffs for the phase that give no checks get these."},
                                "owns": {"type": "array", "items": {"type": "string"}, "description": "Optional: the files or folders the phase changes."},
                                "needs": {"type": "array", "items": {"type": "integer"}, "description": "Earlier phases whose results this one needs."},
                                "status": {"type": "string", "enum": ["pending", "running", "done", "failed", "skipped"]}
                            },
                            "required": ["title"]
                        }
                    },
                    "brief": {"type": "string", "description": "What every executor is told before its own plan: what the project is and how it is laid out, the conventions its code follows, and the names, signatures, and formats the areas share. Left out, the last brief stays."}
                },
                "required": ["steps"]
            }),
        },
        ToolSpec {
            name: DELEGATE_TOOL.into(),
            description: "Hand one piece of work to an executor, a cheaper model with the file, shell, and research tools, with its own precise plan. It sees only what you write here: its area, its briefing, its actions in order, and its checks. The executor keeps working until the checks pass. Returns a report of how it went and which files changed. For pieces in separate files, delegate_parallel runs them at the same time, when it is offered.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "What this executor does, in a line."},
                    "owns": {"type": "array", "items": {"type": "string"}, "description": "Every file or folder, relative to the working directory, that this executor changes, its tests included, and that no other executor changes."},
                    "detail": {"type": "string", "description": "Its briefing, as for a new colleague: why this work exists, how it connects to the other areas (what it uses and what uses it), the conventions to follow, and what to avoid."},
                    "actions": {"type": "array", "items": {"type": "string"}, "description": "Its plan: two to eight changes in order, each starting with the file it changes (one it owns), then the function, type, or section, and exactly what to add or change, with names, signatures, and code where it matters, so each is one or two tool calls. Shown to the person as the executor's plan."},
                    "reads": {"type": "array", "items": {"type": "string"}, "description": "The files it needs to read before it starts, which it reads all at once instead of searching. Put the exact lines it needs in `detail` when they are short."},
                    "checks": {"type": "array", "items": {"type": "string"}, "description": "Shell commands, run in the working directory, that must exit 0 for the work to count as done."},
                    "step": {"type": "integer", "description": "The phase of your plan this is part of, counted from 1."},
                    "max_steps": {"type": "integer", "description": "Only to let a large piece run longer than the configured number of steps before you check in on it. It cannot give fewer: a smaller number is raised to the configured one. Usually left out."}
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
/// Files a handoff may name for its executor to read first.
const MAX_READS: usize = 12;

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

/// Checks as the planner wrote them, each made runnable where it can be without asking:
/// see [`plain_check`].
fn check_strings(value: &Value) -> Vec<String> {
    strings(value)
        .into_iter()
        .map(|c| plain_check(&c))
        .collect()
}

/// A check written as `powershell -Command "..."` with variables inside the double
/// quotes, unwrapped to the code inside. Checks already run through PowerShell, where the
/// outer shell would fill in the variables before the inner one ran, so the check could
/// never pass; run as plain PowerShell it does what was meant. Anything that cannot be
/// unwrapped cleanly (more after the closing quote, quotes or escapes inside) is left as
/// written, for [`check_pitfall`] to explain.
pub fn plain_check(command: &str) -> String {
    if check_pitfall(command).is_none() {
        return command.to_string();
    }
    let lower = command.to_ascii_lowercase();
    let Some(at) = lower.find("-command \"").or_else(|| lower.find("-c \"")) else {
        return command.to_string();
    };
    let mut prefix = command[..at].split_whitespace();
    let program = prefix
        .next()
        .unwrap_or("")
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let shell = matches!(program.trim_end_matches(".exe"), "powershell" | "pwsh");
    if !shell || command[..at].contains(['"', '\'', '`']) {
        return command.to_string();
    }
    let open = command[at..]
        .find('"')
        .map_or(command.len(), |i| at + i + 1);
    let rest = command[open..].trim_end();
    let Some(body) = rest.strip_suffix('"') else {
        return command.to_string();
    };
    if body.contains(['"', '`']) || body.trim().is_empty() {
        return command.to_string();
    }
    body.trim().to_string()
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
                checks: check_strings(&item["checks"]),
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
    // A step number with no plan at all says nothing, so it is left out rather than
    // refused: the handoff stands on its own.
    let step = args
        .get("step")
        .and_then(Value::as_u64)
        .map(|n| n as u32)
        .filter(|_| plan_len > 0);
    if let Some(n) = step
        && (n == 0 || n as usize > plan_len)
    {
        return Err(format!("the plan has steps 1 to {plan_len}, not {n}"));
    }
    Ok(DelegateArgs {
        task: task.to_string(),
        checks: check_strings(&args["checks"]),
        step,
        max_steps: args
            .get("max_steps")
            .and_then(Value::as_u64)
            .map(|n| n.clamp(1, MAX_HANDOFF_STEPS as u64) as u32),
        owns: strings(&args["owns"]),
        detail: clip(
            args.get("detail").and_then(Value::as_str).unwrap_or(""),
            MAX_DETAIL_CHARS,
        ),
        actions: strings(&args["actions"])
            .into_iter()
            .take(MAX_STEP_ACTIONS)
            .map(|a| clip(&a.replace('\n', " "), MAX_DETAIL_CHARS))
            .collect(),
        reads: strings(&args["reads"])
            .into_iter()
            .take(MAX_READS)
            .collect(),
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
        c == '$'
            && body[i + 1..].starts_with(|n: char| n.is_ascii_alphabetic() || n == '_' || n == '(')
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
    /// The checks it changed while it worked, each in a line with why.
    pub changed_checks: &'a [String],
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
            "model_failed" => text.push_str("\n\nThe executor's model failed, not the work: the provider turned the requests away, so nothing was tried. Delegating again may fail the same way. Hand it out once more; if it fails again, finish and say the executor's model is not answering, with what is left to do."),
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
        if !self.changed_checks.is_empty() {
            text.push_str("\n\nIt changed its checks while it worked. See that each still shows what you asked for:");
            for change in self.changed_checks {
                text.push_str(&format!("\n- {change}"));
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
                if passed {
                    DIFF_CHARS_PASSED
                } else {
                    DIFF_CHARS
                },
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
         A planner model handed you this task. It knows the whole goal and the plan; you see only your task. Your plan is meant to be exact, so work fast: read the files it names all in one reply, then make its changes in order, sending calls that do not depend on each other together in one reply. Do not explore the project beyond what a step needs, and do not run your checks over and over: they are run when you call finish. If something about the task is unclear, or you are unsure which of two approaches it wants, ask it with {ASK_TOOL} instead of guessing. Each question costs a call to a larger model, so you get {PLANNER_QUESTIONS} for this task: ask when it matters, not to confirm what you can check yourself. When you finish, the planner reads your summary and looks at what changed."
    )
}

/// The tool an executor marks its own plan with.
pub const MARK_TOOL: &str = "mark_step";

/// What an executor is told about its plan, and the tool it marks it with.
pub fn mark_prompt() -> String {
    format!(
        "## Your plan\nWhen your task comes with a plan, it is listed under \"Your plan, in order\" (after a fresh start, under \"Your plan so far\", with how each step stands) and the person watches it. Work through it in order and keep it true to where you are: when you start a step, mark it running with {MARK_TOOL}, and when you finish one, mark it done, in the same reply as your next call. Marking a later step settles the ones before it as done. Mark a step failed or skipped with a word why in your report."
    )
}

pub fn mark_spec() -> ToolSpec {
    ToolSpec {
        name: MARK_TOOL.into(),
        description: "Mark where you are in your plan: the step you start as running, the ones you finish as done, or failed or skipped. Marking a later step settles the earlier open ones as done. Send it alongside your other calls.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "steps": {"type": "array", "items": {"type": "integer"}, "description": "Step numbers, counted from 1."},
                "status": {"type": "string", "enum": ["done", "failed", "skipped", "running", "pending"], "description": "Left out, done."}
            },
            "required": ["steps"]
        }),
    }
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
    /// The executor's plan as it has marked it, one line a step.
    pub plan: &'a [String],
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
        if !self.plan.is_empty() {
            text.push_str("## Its plan, as it has marked it\n");
            for line in self.plan {
                text.push_str(&format!("{line}\n"));
            }
            text.push('\n');
        }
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

/// Splits a patch, whose paths are from the repository's top, into the files inside an
/// executor's `owns` (relative to `prefix`, where the working directory sits in the
/// repository) and the rest. Returns the patch of its own files, the patch of the rest,
/// and the rest's file names relative to the working directory. With no `owns`, all of
/// it is its own.
pub fn split_patch(patch: &str, owns: &[String], prefix: &str) -> (String, String, Vec<String>) {
    if owns.is_empty() {
        return (patch.to_string(), String::new(), Vec::new());
    }
    let prefix = prefix.trim_matches('/');
    let mut mine = String::new();
    let mut rest = String::new();
    let mut strays = Vec::new();
    for chunk in file_chunks(patch) {
        let files: Vec<String> = patch_files(chunk)
            .into_iter()
            .map(|f| match f.strip_prefix(&format!("{prefix}/")) {
                Some(inside) if !prefix.is_empty() => inside.to_string(),
                _ => f,
            })
            .collect();
        let outside = outside_area(&files, owns);
        if outside.is_empty() {
            mine.push_str(chunk);
        } else {
            rest.push_str(chunk);
            for f in outside {
                if !strays.contains(&f) {
                    strays.push(f);
                }
            }
        }
    }
    (mine, rest, strays)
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
        assert_eq!(
            outside_area(&files, &["src/UI/".to_string()]),
            vec!["README.md"]
        );
        assert!(outside_area(&files, &["src/ui".into(), "README.md".into()]).is_empty());
        // No area, nothing to compare against.
        assert!(outside_area(&files, &[]).is_empty());
    }

    #[test]
    fn a_patch_splits_into_an_executors_own_files_and_the_rest() {
        let patch = "diff --git a/app/src/ui/menu.rs b/app/src/ui/menu.rs\n--- a/app/src/ui/menu.rs\n+++ b/app/src/ui/menu.rs\n@@ -1 +1 @@\n-a\n+b\ndiff --git a/app/Cargo.lock b/app/Cargo.lock\n--- a/app/Cargo.lock\n+++ b/app/Cargo.lock\n@@ -1 +1 @@\n-x\n+y\n";
        let (mine, rest, strays) = split_patch(patch, &["src/ui".to_string()], "app");
        assert!(
            mine.contains("menu.rs") && !mine.contains("Cargo.lock"),
            "{mine}"
        );
        assert!(
            rest.contains("Cargo.lock") && !rest.contains("menu.rs"),
            "{rest}"
        );
        assert_eq!(strays, vec!["Cargo.lock"]);
        let (all, none, _) = split_patch(patch, &[], "app");
        assert_eq!(all, patch);
        assert!(none.is_empty());
    }

    #[test]
    fn the_planner_prompt_names_only_read_commands_that_are_installed() {
        for side_by_side in [false, true] {
            let prompt = planner_prompt(None, side_by_side);
            assert!(
                prompt.contains("only read (Get-Content, Select-String, git status"),
                "{prompt}"
            );
            assert!(
                !prompt
                    .split(|c: char| !c.is_alphanumeric())
                    .any(|w| w == "rg"),
                "{prompt}"
            );
        }
    }

    #[test]
    fn every_action_names_a_file_the_executor_owns() {
        let brief = "x".repeat(MIN_PLAN_BRIEF_CHARS);
        let ask = |actions: Value| {
            parse_delegate(
                &json!({
                    "task": "Add the loader",
                    "owns": ["src/config.rs", "tests/"],
                    "detail": "d".repeat(MIN_STEP_BRIEF_CHARS),
                    "actions": actions,
                    "checks": ["cargo test config"],
                    "reads": ["src/main.rs"],
                }),
                0,
            )
            .unwrap()
        };
        let good = ask(json!([
            "In src/config.rs, add pub fn load(path: &Path) -> Result<Config>.",
            "In tests/config.rs, add a test that loads a file setting port 9000.",
        ]));
        assert_eq!(good.reads, vec!["src/main.rs"]);
        assert!(
            vague_handoff(&good, &brief, true, false).is_empty(),
            "{:?}",
            vague_handoff(&good, &brief, true, false)
        );
        let nameless = ask(json!([
            "In src/config.rs, add pub fn load(path: &Path) -> Result<Config>.",
            "Add a test that loads a file which sets the port to 9000.",
        ]));
        assert!(
            vague_handoff(&nameless, &brief, true, false)[0].contains("action 2 names no file")
        );
        // On the screen, actions name windows rather than files.
        assert!(vague_handoff(&nameless, &brief, true, true).is_empty());
        let elsewhere = ask(json!([
            "In src/config.rs, add pub fn load(path: &Path) -> Result<Config>.",
            "In src/main.rs, call config::load at the start of main and keep the result.",
        ]));
        let found = vague_handoff(&elsewhere, &brief, true, false);
        assert!(
            found[0].contains("action 2 changes src/main.rs, outside its `owns`"),
            "{found:?}"
        );
    }

    #[test]
    fn a_phased_plan_is_free_but_each_executor_plan_is_precise() {
        // The planner's phases need no area, actions, or checks.
        let phases = parse_plan(&json!({"steps": [
            {"title": "Look around"},
            {"title": "Build the networking and the menus"},
            {"title": "Join it up", "needs": [2]},
        ]}))
        .unwrap();
        assert_eq!(phases.len(), 3);
        assert!(!ready(&phases, 2));

        let brief = "A Rust CLI. ".repeat(12);
        let good = json!({
            "task": "Add the config loader",
            "owns": ["src/config.rs"],
            "detail": "The loader feeds start(); keep the config format the CLI already writes.",
            "actions": [
                "In src/config.rs, add fn load() that reads the config file",
                "In src/config.rs, return the defaults when the file is missing",
            ],
            "checks": ["cargo test config"],
            "step": 2,
        });
        let ask = parse_delegate(&good, 3).unwrap();
        assert_eq!(ask.owns, vec!["src/config.rs"]);
        assert_eq!(ask.actions.len(), 2);
        assert!(
            vague_handoff(&ask, &brief, true, false).is_empty(),
            "{:?}",
            vague_handoff(&ask, &brief, true, false)
        );
        // No brief for the team.
        assert!(vague_handoff(&ask, "", true, false)[0].contains("needs `brief`"));

        let with = |key: &str, value: Value| {
            let mut v = good.clone();
            v[key] = value;
            vague_handoff(&parse_delegate(&v, 3).unwrap(), &brief, true, false)
        };
        assert!(with("owns", json!([]))[0].contains("no `owns`"));
        assert!(with("owns", json!(["./"]))[0].contains("whole project"));
        assert!(
            with("owns", json!(["a", "b", "c", "d", "e", "f", "g"]))[0].contains("owns 7 paths")
        );
        assert!(with("detail", json!("do the loader"))[0].contains("needs `detail`"));
        assert!(
            with("actions", json!(["In src/config.rs, add fn load()"]))[0]
                .contains("needs `actions`")
        );
        let vague = with(
            "actions",
            json!(["add config", "In src/config.rs, export load()"]),
        );
        assert!(
            vague[0].contains("\"add config\" is too vague"),
            "{vague:?}"
        );
        let fat: Vec<String> = (0..9)
            .map(|i| format!("In src/config.rs, add helper number {i}"))
            .collect();
        assert!(with("actions", json!(fat))[0].contains("has 9 actions"));
        assert!(with("checks", json!([]))[0].contains("no check"));
    }

    #[test]
    fn an_action_names_its_files() {
        assert_eq!(
            action_files(
                "In src/config.rs, add `pub fn load(path: &Path)` that reads Config.toml."
            ),
            vec!["src/config.rs", "config.toml"]
        );
        assert_eq!(
            action_files("In `src\\net\\client.rs`, call Config::default()"),
            vec!["src/net/client.rs"]
        );
        assert!(action_files("Bump the version to 1.2 and add e.g. a test").is_empty());
        assert!(same_file("crates/app/src/config.rs", "src/config.rs"));
        assert!(same_file("src/ui/menu.rs", "src/ui"));
        assert!(!same_file("src/config.rs", "src/main.rs"));
    }

    #[test]
    fn an_executor_goal_carries_its_plan() {
        let goal = executor_goal(
            &format!(
                "Add the loader\n\n{PLAN_MARKER}\n1. In src/config.rs, add load()\n2. In src/main.rs, call it\n\nThe team: alone."
            ),
            "Build the tool",
        );
        assert_eq!(
            goal_actions(&goal),
            vec!["In src/config.rs, add load()", "In src/main.rs, call it"]
        );
        assert!(goal_actions("Add the loader").is_empty());
    }

    #[test]
    fn a_step_can_only_need_earlier_steps() {
        let plan =
            |needs: Value| json!({"steps": [{"title": "a"}, {"title": "b", "needs": needs}]});
        assert_eq!(parse_plan(&plan(json!([1]))).unwrap()[1].needs, vec![1]);
        assert!(
            parse_plan(&plan(json!([2])))
                .unwrap_err()
                .contains("only need steps before it")
        );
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

    #[test]
    fn a_nested_powershell_check_is_unwrapped_instead_of_refused() {
        let nested = r#"powershell -NoProfile -Command "if (!(Test-Path internal/ARCHITECTURE.md)) { exit 1 }; $h=Get-ChildItem internal/include/arc/*.h; if ($h.Count -lt 6) { exit 1 }; Select-String -Path internal/include/arc/*.h -Pattern 'namespace arc' -Quiet""#;
        let inner = "if (!(Test-Path internal/ARCHITECTURE.md)) { exit 1 }; $h=Get-ChildItem internal/include/arc/*.h; if ($h.Count -lt 6) { exit 1 }; Select-String -Path internal/include/arc/*.h -Pattern 'namespace arc' -Quiet";
        let ask =
            parse_delegate(&json!({"task": "Write the headers", "checks": [nested]}), 0).unwrap();
        if cfg!(windows) {
            assert_eq!(ask.checks, vec![inner.to_string()]);
            // What comes out passes the pitfall check, so the handoff goes out first time.
            assert!(check_pitfall(&ask.checks[0]).is_none());
            assert_eq!(
                plain_check(
                    r#"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe -ExecutionPolicy Bypass -c "$x = 1; exit $x""#
                ),
                "$x = 1; exit $x"
            );
            // Plan steps' checks get the same.
            let plan = parse_plan(&json!({"steps": [{"title": "a", "checks": [nested]}]})).unwrap();
            assert_eq!(plan[0].checks, vec![inner.to_string()]);
        } else {
            assert_eq!(ask.checks, vec![nested.to_string()]);
        }
        // Left alone: no variables, single quotes, or more after the closing quote.
        for keep in [
            r#"pwsh -c "Write-Output hi""#,
            r#"powershell -NoProfile -Command 'Test-Path out.txt'"#,
            r#"powershell -Command "$a = 1" ; echo done"#,
            r#"powershell -Command "$a = \"x\"""#,
        ] {
            assert_eq!(plain_check(keep), keep, "{keep}");
        }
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
    fn a_delegate_call_needs_a_task_and_a_step_the_plan_has_if_any() {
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
        // With no plan, a step number says nothing and is left out.
        let planless = parse_delegate(&json!({"task": "x", "step": 1}), 0).unwrap();
        assert_eq!(planless.step, None);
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
            changed_checks: &["check #1 was changed".to_string()],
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
        assert!(text.contains("- check #1 was changed"));
        assert!(text.contains("```diff\n--- a/src/parser.rs"));
        assert!(text.contains("+fn parse() {}"));
        assert!(text.contains("asked you 2 question(s)"));
        let quiet = Report {
            number: 1,
            outcome: "finished",
            detail: None,
            steps: 1,
            checks: &[],
            changed_checks: &[],
            changed: Some(""),
            diff: None,
            asked: 0,
            person: &[],
        }
        .text();
        assert!(quiet.contains("No files changed"));
        assert!(!quiet.contains("```diff"));
        assert!(!quiet.contains("question"));
        assert!(!quiet.contains("changed its checks"));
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
            plan: &[
                "1. Read the parser [done]".to_string(),
                "2. Fix empty input [running]".to_string(),
            ],
            recent: &recent,
            failures: &failures,
            changed: Some(" M src/parser.rs"),
            diff: Some("+fn parse() {}"),
        }
        .prompt();
        assert!(text.contains("You cannot call tools here"));
        assert!(text.contains("Fix the parser."));
        assert!(text.contains("## Its plan, as it has marked it\n1. Read the parser [done]\n2. Fix empty input [running]\n"));
        assert!(text.contains("## Its question\nShould empty input be an error?"));
        assert!(text.contains("- shell: cargo test (failed)"));
        assert!(text.contains("- verify #1: cargo test: assertion failed"));
        assert!(text.contains(" M src/parser.rs"));
        assert!(text.contains("```diff\n+fn parse() {}\n```"));
        let stuck = Consult {
            goal: "Fix the parser.",
            why: "the executor looks stuck",
            question: None,
            plan: &[],
            recent: &[],
            failures: &[],
            changed: None,
            diff: None,
        }
        .prompt();
        assert!(!stuck.contains("## Its question"));
        assert!(!stuck.contains("## Its plan"));
        assert!(!stuck.contains("## Diff"));
    }

    #[test]
    fn a_handoff_without_owns_owns_the_code_files_it_names() {
        assert_eq!(
            inferred_owns(
                "Implement stats.py mean(), median() to pass all test_stats.py tests. Do not edit test_stats.py.",
                &[]
            ),
            vec!["stats.py"]
        );
        assert_eq!(
            inferred_owns(
                "Fix the failing test",
                &["In tests/test_io.py, fix the fixture path".into()]
            ),
            vec!["tests/test_io.py"]
        );
        assert!(inferred_owns("Make it faster", &[]).is_empty());
        // The file the task is about, not the module it uses.
        assert_eq!(
            inferred_owns(
                "Update cli.py to use inventory.total_price instead of inventory.calc_total. cli.py imports inventory.py and calls it.",
                &[]
            ),
            vec!["cli.py"]
        );
        assert_eq!(
            inferred_owns(
                "Finish the rename",
                &["In report.py, import total_price from inventory.py".into()]
            ),
            vec!["report.py"]
        );
        assert_eq!(
            inferred_owns("Fix two bugs: pager.py rounds down", &[]),
            vec!["pager.py"]
        );
    }

    #[test]
    fn fields_written_into_the_task_text_are_taken_out() {
        // As one model wrote a whole handoff into `task`.
        let mut args = json!({"task": "Add power function to calc/ops.py and make tests pass\nstep: 1\nowns: [\"calc/ops.py\"]\ndetail: The project is a small Python module.\nIts lint wants docstrings.\nactions:\n1. In calc/ops.py, add power(a, b).\n2. In calc/ops.py, give it a docstring.\nchecks:\n- python check.py test_power\nmax_steps: 10"});
        let taken = unpack_task_fields(&mut args);
        assert_eq!(
            taken,
            vec!["step", "owns", "detail", "actions", "checks", "max_steps"]
        );
        assert_eq!(
            args["task"],
            "Add power function to calc/ops.py and make tests pass"
        );
        assert_eq!(args["owns"], json!(["calc/ops.py"]));
        assert_eq!(
            args["detail"],
            "The project is a small Python module.\nIts lint wants docstrings."
        );
        assert_eq!(
            args["actions"],
            json!([
                "In calc/ops.py, add power(a, b).",
                "In calc/ops.py, give it a docstring."
            ])
        );
        assert_eq!(args["checks"], json!(["python check.py test_power"]));
        assert_eq!(args["step"], 1);
        assert_eq!(args["max_steps"], 10);

        // Bold markdown keys, names separated by commas, and a field given on its own.
        let mut args = json!({"task": "Rename it\n**Owns:** cli.py, report.py\n**Detail:** keep the old name out", "detail": "given"});
        assert_eq!(unpack_task_fields(&mut args), vec!["owns"]);
        assert_eq!(args["owns"], json!(["cli.py", "report.py"]));
        assert_eq!(args["detail"], "given");
        assert_eq!(args["task"], "Rename it");

        // Plain prose, and a task that is all fields, stay as they are.
        let mut args = json!({"task": "Fix the pager: it shows one page too few"});
        assert!(unpack_task_fields(&mut args).is_empty());
        let mut args = json!({"task": "owns: a.py\ndetail: x"});
        assert!(unpack_task_fields(&mut args).is_empty());
        assert_eq!(args["task"], "owns: a.py\ndetail: x");
    }

    #[test]
    fn a_handoff_split_over_several_entries_is_put_back_together() {
        // How one model sent a single handoff: the task, then its area and briefing
        // under the same task, then its actions with no task at all.
        let mut tasks = vec![
            json!({"task": "Add modulo to calc/ops.py"}),
            json!({"task": "Add modulo to calc/ops.py", "owns": ["calc/ops.py"], "detail": "why"}),
            json!({"actions": ["In calc/ops.py, add modulo", "Run python check.py"], "checks": ["python check.py"]}),
            json!({"task": "Write the docs", "owns": ["README.md"]}),
            json!({"task": "Write the docs", "owns": ["README.md", "docs/"]}),
        ];
        let folded = merge_split_tasks(&mut tasks);
        assert_eq!(folded, vec![(2, 1), (3, 1), (5, 4)]);
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0]["owns"], json!(["calc/ops.py"]));
        assert_eq!(tasks[0]["detail"], "why");
        assert_eq!(tasks[0]["actions"].as_array().unwrap().len(), 2);
        assert_eq!(tasks[0]["checks"], json!(["python check.py"]));
        assert_eq!(tasks[1]["owns"], json!(["README.md", "docs/"]));
        // Separate tasks are left alone.
        let mut apart = vec![
            json!({"task": "a", "owns": ["a"]}),
            json!({"task": "b", "owns": ["b"]}),
        ];
        assert!(merge_split_tasks(&mut apart).is_empty());
        assert_eq!(apart.len(), 2);
    }
}
