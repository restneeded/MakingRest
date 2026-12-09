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
    pub status: StepStatus,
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
}

/// What the planner asked for in a `delegate` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegateArgs {
    pub task: String,
    pub checks: Vec<String>,
    pub step: Option<u32>,
    pub max_steps: Option<u32>,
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
        self.parent.append(
            EventKind::Executor,
            json!({"executor": self.executor, "kind": kind_name(kind), "data": data}),
        )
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
pub fn planner_prompt(desktop: bool) -> String {
    let mut text = String::from(
        "## You are the planner\n\
         A second, cheaper model, the executor, does the hands-on work. You cannot write or edit files yourself: hand each piece of work to the executor with the delegate tool. You can read files, run shell commands to look around and to test, search memory, and run the checks.\n\
         1. Look at the goal and the project, then write a short plan with update_plan. Each step should be a piece of work the executor can finish in a few dozen tool calls.\n\
         2. Delegate one step at a time. The executor sees only the task you write, not this conversation, so name the files, the change, and how to tell it worked, and give checks (shell commands that must exit 0) whenever you can.\n\
         3. Read each report and look at what changed. Then move on, delegate a fix that says what went wrong, or revise the plan.\n\
         4. Use the shell only to look and to test, never to change files.\n\
         When the goal is met, call finish.",
    );
    if desktop {
        text.push_str("\nThe executor can see and use the approved windows; you cannot.");
    }
    text
}

pub fn planner_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: PLAN_TOOL.into(),
            description: "Write down or revise the plan. Send the whole list of steps each time, in order. Each step is one piece of work for the executor. Mark steps done or skipped as you decide; delegate marks the step it carries out as running, then done or failed.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "steps": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": {"type": "string", "description": "What the step does, in a few words."},
                                "detail": {"type": "string", "description": "Files and approach, if worth writing down."},
                                "checks": {"type": "array", "items": {"type": "string"}, "description": "Shell commands that exit 0 once the step is done."},
                                "status": {"type": "string", "enum": ["pending", "running", "done", "failed", "skipped"]}
                            },
                            "required": ["title"]
                        }
                    }
                },
                "required": ["steps"]
            }),
        },
        ToolSpec {
            name: DELEGATE_TOOL.into(),
            description: "Hand one piece of work to the executor, a cheaper model with the file, shell, and research tools. It sees only what you write here, so make the task stand on its own: what to change, in which files, and what done looks like. Give checks whenever you can: the executor keeps working until they pass. Returns a report of how it went and which files changed.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "The work, written for someone who has not seen this conversation."},
                    "checks": {"type": "array", "items": {"type": "string"}, "description": "Shell commands, run in the working directory, that must exit 0 for the work to count as done."},
                    "step": {"type": "integer", "description": "The plan step this carries out, counted from 1."},
                    "max_steps": {"type": "integer", "description": "Most model calls the executor may make on this piece of work."}
                },
                "required": ["task"]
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
    })
}

/// The goal the executor's run gets.
pub fn executor_goal(task: &str, overall: &str) -> String {
    format!(
        "{task}\n\nThis is one part of a larger goal that a planner is working through: {overall}\nDo only this part. When it is done, call finish with a short report: what you changed, in which files, and anything the planner should know, such as a problem you saw but did not fix."
    )
}

/// What the planner reads when the executor's run ends.
pub struct Report<'a> {
    pub number: u32,
    pub outcome: &'a str,
    pub detail: Option<&'a str>,
    pub steps: u32,
    /// (description, passed) for each check the executor's run had.
    pub checks: &'a [(String, bool)],
    /// `git status --short`, when the working directory is a git repository.
    pub changed: Option<&'a str>,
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
        if !self.checks.is_empty() {
            text.push_str("\n\nChecks:");
            for (description, passed) in self.checks {
                let mark = if *passed { "passed" } else { "not passing" };
                text.push_str(&format!("\n- {description}: {mark}"));
            }
        }
        match self.changed.map(str::trim) {
            Some("") => text.push_str("\n\nNo files changed in the working tree."),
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
        if !self.person.is_empty() {
            text.push_str("\n\nThe person sent messages while the executor worked:");
            for message in self.person {
                text.push_str(&format!("\n- {message}"));
            }
        }
        text
    }
}

/// The plan as the `Plan` event carries it.
pub fn plan_event(plan: &[PlanStep], why: &str) -> Value {
    json!({"why": why, "steps": plan})
}

#[cfg(test)]
mod tests {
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
        let checks = vec![
            ("cargo test".to_string(), true),
            ("cargo clippy".to_string(), false),
        ];
        let person = vec!["use tabs".to_string()];
        let text = Report {
            number: 3,
            outcome: "verified",
            detail: Some("Added the parser."),
            steps: 7,
            checks: &checks,
            changed: Some(" M src/parser.rs\n?? tests/parser.rs\n"),
            person: &person,
        }
        .text();
        assert!(text.starts_with("Executor run 3 ended as verified after 7 steps."));
        assert!(text.contains("Added the parser."));
        assert!(text.contains("- cargo test: passed"));
        assert!(text.contains("- cargo clippy: not passing"));
        assert!(text.contains("?? tests/parser.rs"));
        assert!(text.contains("- use tabs"));
        let quiet = Report {
            number: 1,
            outcome: "finished",
            detail: None,
            steps: 1,
            checks: &[],
            changed: Some(""),
            person: &[],
        }
        .text();
        assert!(quiet.contains("No files changed"));
    }
}
