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
pub const MAX_PARALLEL: usize = 10;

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
    pub menu_template: Option<String>,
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

/// Reads a JSON lines event log as it grows, a whole line at a time.
#[derive(Debug)]
pub struct LogTail {
    path: PathBuf,
    offset: u64,
    /// The bytes of a line still being written. Kept as bytes, since a read can end in
    /// the middle of a character.
    partial: Vec<u8>,
}

impl LogTail {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            offset: 0,
            partial: Vec::new(),
        }
    }

    /// The events written since the last call. A line still being written waits for the
    /// next call. A missing file reads as nothing yet.
    pub fn read_new(&mut self) -> Vec<Event> {
        self.read_new_where(|_, _| true)
    }

    /// How far into the file it has read, in bytes.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// `read_new`, parsing only the lines `wanted` accepts. It is given each new line's
    /// kind and, for an executor's event, the kind it wraps, read without parsing the
    /// line, so a reader that needs a few kinds passes over the rest for almost nothing.
    pub fn read_new_where(&mut self, wanted: impl FnMut(&str, &str) -> bool) -> Vec<Event> {
        let mut events = Vec::new();
        self.read_new_each(wanted, |event| events.push(event));
        events
    }

    /// `read_new_where`, handing each event to `each` as it is read. The file is read a
    /// block at a time, so a long log read for the first time is never all in memory.
    pub fn read_new_each(
        &mut self,
        mut wanted: impl FnMut(&str, &str) -> bool,
        mut each: impl FnMut(Event),
    ) {
        const BLOCK: u64 = 1 << 20;
        let Ok(mut file) = std::fs::File::open(&self.path) else {
            return;
        };
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        loop {
            let read = match (&mut file).take(BLOCK).read_to_end(&mut self.partial) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            self.offset += read as u64;
            let mut start = 0;
            while let Some(end) = self.partial[start..].iter().position(|&b| b == b'\n') {
                let line = self.partial[start..start + end].trim_ascii();
                let parse = match std::str::from_utf8(line) {
                    Ok(text) => {
                        let (outer, inner) = crate::eventlog::line_kinds(text);
                        wanted(outer, inner)
                    }
                    Err(_) => true,
                };
                if parse && let Ok(event) = serde_json::from_slice::<Event>(line) {
                    each(event);
                }
                start += end + 1;
            }
            self.partial.drain(..start);
        }
        // Between reads it holds only a line still being written, usually nothing. A
        // block's worth kept for every log followed, as the app does for each run it
        // lists, came to a gigabyte with a few hundred long runs.
        self.partial.shrink_to_fit();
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
            EventKind::ModelMessage => summary.tokens.add_logged(&d["usage"]),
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
            "Hand two to {MAX_PARALLEL} independent pieces of work to executors that run at the same time, each in its own copy of the repository. Split as finely as the files allow: more, smaller pieces finish sooner. Write each task as you would for delegate, with its own `owns`; no two tasks own the same file, and each executor can change only the files it owns. When all are done, the changes to each one's own files are applied to the working tree one after another, and you get one report per task saying how it went and whether its changes applied."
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
                            "owns": {"type": "array", "items": {"type": "string"}, "description": "The few files or folders, relative to the working directory, that only this executor changes. No two tasks may overlap."},
                            "detail": {"type": "string", "description": "Its briefing, as for a new colleague: why this work exists, how it connects to the other areas (what it uses and what uses it), the conventions to follow, and what to avoid."},
                            "actions": {"type": "array", "items": {"type": "string"}, "description": "Its plan: two to eight concrete changes in order, each naming the file and the function, type, or section, and exactly what to add or change. Shown to the person as the executor's plan."},
                            "checks": {"type": "array", "items": {"type": "string"}, "description": "Shell commands that must exit 0 for this piece to count as done."},
                            "step": {"type": "integer", "description": "The phase of your plan this is part of, counted from 1. Several tasks may share a phase."},
                            "max_steps": {"type": "integer", "description": "Only to let a large piece run longer than the configured number of steps before you check in on it. It cannot give fewer: a smaller number is raised to the configured one. Usually left out."}
                        },
                        "required": []
                    }
                }
            },
            "required": ["tasks"]
        }),
    }
}

/// What an executor working side by side is told about its area. It goes after its
/// plan, as a lone executor's area does, so the plan comes first in what it reads.
pub fn area_text(owns: &[String]) -> String {
    format!(
        "You own only these files and folders: {}. Other executors are working on the rest of the project at the same time, so do not change anything outside them. If the task needs a change elsewhere, say so in your report instead.",
        owns.join(", ")
    )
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
        let mut ask = delegate::parse_delegate(item, plan_len)
            .map_err(|message| format!("task {}: {message}", i + 1))?;
        let owns: Vec<String> = item
            .get("owns")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if owns.is_empty() {
            return Err(format!(
                "task {}: give `owns`, the files or folders only this task may change, so the tasks cannot collide",
                i + 1
            ));
        }
        for path in &owns {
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
        ask.owns = owns;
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
    fn the_executor_works_where_the_planner_does() {
        let tree = Path::new("trees").join("x1");
        assert_eq!(workdir_in(&tree, ""), tree);
        assert_eq!(workdir_in(&tree, "app/src/"), tree.join("app/src"));
    }
}
