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

use crate::delegate::{self, DelegateArgs};
use crate::eventlog::{Event, EventKind};
use crate::usage::TokenTotals;
use makingrest_models::ToolSpec;
use serde_json::{Value, json};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const PARALLEL_TOOL: &str = "delegate_parallel";
/// Most executor runs at once.
pub const MAX_PARALLEL: usize = 3;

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
    /// RE mode, so the executor gets the reverse engineering tools and shares the
    /// planner's evidence store.
    pub re: bool,
}

/// Starts executor runs in their own processes. The command line provides it.
pub trait Launcher {
    fn launch(&self, launch: &ExecutorLaunch) -> Result<Box<dyn ExecutorProcess>, String>;
    /// Asks a run started by an earlier process, which may still be going, to stop.
    fn stop_run(&self, run_id: &str);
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

/// Reads a JSON lines event log as it grows, a whole line at a time.
#[derive(Debug)]
pub struct LogTail {
    path: PathBuf,
    offset: u64,
    partial: String,
}

impl LogTail {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            offset: 0,
            partial: String::new(),
        }
    }

    /// The events written since the last call. A line still being written waits for the
    /// next call. A missing file reads as nothing yet.
    pub fn read_new(&mut self) -> Vec<Event> {
        let Ok(mut file) = std::fs::File::open(&self.path) else {
            return Vec::new();
        };
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }
        let mut bytes = Vec::new();
        let Ok(read) = file.read_to_end(&mut bytes) else {
            return Vec::new();
        };
        self.offset += read as u64;
        self.partial.push_str(&String::from_utf8_lossy(&bytes));
        let mut events = Vec::new();
        while let Some(end) = self.partial.find('\n') {
            let line: String = self.partial.drain(..=end).collect();
            if let Ok(event) = serde_json::from_str::<Event>(line.trim()) {
                events.push(event);
            }
        }
        events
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
    pub tokens: TokenTotals,
    /// Questions it asked the planner that were answered.
    pub asked: u32,
}

impl ChildSummary {
    pub fn from_events(events: &[Event]) -> Self {
        let mut summary = ChildSummary {
            tokens: crate::usage::totals_from_events(events),
            ..ChildSummary::default()
        };
        for event in events {
            let d = &event.data;
            match event.kind {
                EventKind::RunEnded => {
                    summary.end = d["end"].as_str().map(str::to_string);
                    summary.detail = d["detail"].as_str().map(str::to_string);
                    summary.steps = d["steps"].as_u64().unwrap_or(0) as u32;
                }
                EventKind::Verification => {
                    let id = d["task"].as_u64().unwrap_or(0);
                    let line = delegate::CheckLine {
                        description: d["check"].as_str().unwrap_or("").to_string(),
                        passed: d["passed"] == true,
                        output: d["output"].as_str().map(str::to_string),
                    };
                    match summary.checks.iter_mut().find(|(t, _)| *t == id) {
                        Some((_, old)) => *old = line,
                        None => summary.checks.push((id, line)),
                    }
                }
                EventKind::ToolResult if d["name"] == delegate::ASK_TOOL && d["ok"] == true => {
                    summary.asked += 1;
                }
                _ => {}
            }
        }
        summary
    }

    pub fn done(&self) -> bool {
        matches!(self.end.as_deref(), Some("verified" | "finished"))
    }
}

/// What the planner's prompt says when it can hand out work side by side.
pub fn prompt_note() -> String {
    format!(
        "Work side by side when you can: if two to {MAX_PARALLEL} plan steps touch different files and neither needs the other's result, hand them out in one {PARALLEL_TOOL} call rather than one delegate call after another. They then run at the same time, which is faster. Each executor works in its own copy of the repository, and their changes are merged into the working tree when all are done. Changes to the same lines cannot both be merged, so split the work by file, and use delegate for a step that needs an earlier step's result. Each piece is checked on its own, so run the goal's checks afterwards."
    )
}

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: PARALLEL_TOOL.into(),
        description: format!(
            "Hand two to {MAX_PARALLEL} independent pieces of work to executors that run at the same time, each in its own copy of the repository. Write each task as you would for delegate. When all are done, their changes are applied to the working tree one after another, and you get one report per task saying how it went and whether its changes applied."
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
                            "task": {"type": "string", "description": "The work, written for someone who has not seen this conversation."},
                            "checks": {"type": "array", "items": {"type": "string"}, "description": "Shell commands that must exit 0 for this piece to count as done."},
                            "step": {"type": "integer", "description": "The plan step this carries out, counted from 1."},
                            "max_steps": {"type": "integer", "description": "Most model calls this executor may make."}
                        },
                        "required": ["task"]
                    }
                }
            },
            "required": ["tasks"]
        }),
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
    for (i, item) in items.iter().enumerate() {
        let ask = delegate::parse_delegate(item, plan_len)
            .map_err(|message| format!("task {}: {message}", i + 1))?;
        if let Some(step) = ask.step
            && asks.iter().any(|a: &DelegateArgs| a.step == Some(step))
        {
            return Err(format!("two tasks carry out plan step {step}"));
        }
        asks.push(ask);
    }
    Ok(asks)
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
    fn tasks_are_read_and_checked() {
        let two = json!({"tasks": [
            {"task": "Write a.txt", "step": 1},
            {"task": "Write b.txt", "checks": ["test -f b.txt"], "step": 2},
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
        let many = json!({"tasks": [{"task": "a"}, {"task": "b"}, {"task": "c"}, {"task": "d"}]});
        assert!(parse_parallel(&many, 0).unwrap_err().contains("at most 3"));
        let blank = json!({"tasks": [{"task": "a"}, {"task": " "}]});
        assert!(
            parse_parallel(&blank, 0)
                .unwrap_err()
                .starts_with("task 2:")
        );
        let same = json!({"tasks": [{"task": "a", "step": 1}, {"task": "b", "step": 1}]});
        assert!(parse_parallel(&same, 1).unwrap_err().contains("step 1"));
        assert!(parse_parallel(&json!({}), 0).is_err());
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
    fn the_executor_works_where_the_planner_does() {
        let tree = Path::new("trees").join("x1");
        assert_eq!(workdir_in(&tree, ""), tree);
        assert_eq!(workdir_in(&tree, "app/src/"), tree.join("app/src"));
    }
}
