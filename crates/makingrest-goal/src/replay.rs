//! What the event logs say about each run, for rebuilding a lost task store.
//!
//! A run with a folder of its own has its own log. An executor that ran inside its
//! planner's process has none: its events are wrapped in `executor` events in the
//! planner's log, and its run id is the planner's with `-x<number>` added.

use crate::{CheckUpdate, RequirementStatus, RunStatus};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::Path;

/// One check as the log left it.
#[derive(Debug, Default)]
pub(crate) struct LoggedCheck {
    /// Event that passed it, or None while it does not pass.
    pub verified_event: Option<u64>,
    pub attempts: u32,
    pub last_output: Option<String>,
}

/// Where a requirement stood when the log last said.
#[derive(Debug)]
pub(crate) struct LoggedRequirement {
    pub status: RequirementStatus,
    pub note: Option<String>,
    pub evidence_event: Option<u64>,
}

#[derive(Debug)]
pub(crate) struct LoggedRun {
    /// The data of its `run_started` event.
    pub started: Value,
    pub started_ms: Option<i64>,
    /// When its last event that matters here was written.
    pub updated_ms: Option<i64>,
    /// How it ended. None for a run that was cut off, or resumed since it last ended.
    pub end: Option<(RunStatus, Option<String>)>,
    pub checks: BTreeMap<u32, LoggedCheck>,
    /// The checks changed since the run started, oldest first.
    pub check_updates: Vec<CheckUpdate>,
    /// The requirement ledger, by requirement id.
    pub ledger: BTreeMap<u32, LoggedRequirement>,
    /// The requirements themselves, when they were derived after the run started.
    pub requirements: Value,
}

/// Takes one event of a run into what is known about it. Events before the run's start
/// are ignored, and a new start replaces what an earlier run under the same id left.
fn add(run: &mut Option<LoggedRun>, kind: &str, mut data: Value, seq: u64, at_ms: Option<i64>) {
    if kind == "run_started" {
        if data["goal"].is_string() {
            *run = Some(LoggedRun {
                started: data,
                started_ms: at_ms,
                updated_ms: at_ms,
                end: None,
                checks: BTreeMap::new(),
                check_updates: Vec::new(),
                ledger: BTreeMap::new(),
                requirements: Value::Null,
            });
        }
        return;
    }
    let Some(run) = run else {
        return;
    };
    match kind {
        "run_resumed" => {
            run.end = None;
            // A resume can move the run to another folder.
            if data["workdir"].is_string() {
                run.started["workdir"] = data["workdir"].take();
            }
        }
        "run_ended" => {
            let status = RunStatus::from_end(data["end"].as_str().unwrap_or_default());
            run.end = Some((status, data["detail"].as_str().map(str::to_string)));
        }
        "verification" => {
            let Some(id) = data["task"].as_u64().and_then(|id| u32::try_from(id).ok()) else {
                return;
            };
            // Passing before an executor did anything verifies nothing.
            if data["already_passing"] == true {
                return;
            }
            let check = run.checks.entry(id).or_default();
            if data["passed"] == true {
                check.verified_event.get_or_insert(seq);
            } else {
                check.verified_event = None;
                check.attempts += 1;
                if let Value::String(output) = data["output"].take() {
                    check.last_output = Some(output);
                }
            }
        }
        "check_updated" => {
            let Ok(mut update) = serde_json::from_value::<CheckUpdate>(data) else {
                return;
            };
            update.event_seq = seq;
            update.at_ms = at_ms.unwrap_or(0).max(0) as u64;
            // What the old check showed says nothing about the new one.
            if let Some(check) = run.checks.get_mut(&update.task) {
                check.verified_event = None;
                check.last_output = None;
            }
            run.check_updates.push(update);
        }
        "requirements" => {
            if data["requirements"].is_array() {
                run.requirements = data["requirements"].take();
            }
            for item in data["items"].as_array().into_iter().flatten() {
                let id = item["id"].as_u64().and_then(|id| u32::try_from(id).ok());
                let status = item["status"].as_str().and_then(RequirementStatus::parse);
                if let (Some(id), Some(status)) = (id, status) {
                    run.ledger.insert(
                        id,
                        LoggedRequirement {
                            status,
                            note: item["note"].as_str().map(str::to_string),
                            evidence_event: item["evidence_event"].as_u64(),
                        },
                    );
                }
            }
        }
        _ => return,
    }
    run.updated_ms = at_ms.or(run.updated_ms);
}

/// Whether a line can hold an event `add` uses. Most of a long log is tool output and
/// messages, which this passes over without parsing. Quotes inside a string are escaped,
/// so these only match real keys.
fn matters(line: &[u8]) -> bool {
    const MARK: &[u8] = b"\"kind\":\"";
    const KINDS: [&[u8]; 6] = [
        b"check_updated\"",
        b"run_started\"",
        b"run_resumed\"",
        b"run_ended\"",
        b"verification\"",
        b"requirements\"",
    ];
    line.windows(MARK.len()).enumerate().any(|(at, window)| {
        window == MARK
            && KINDS
                .iter()
                .any(|kind| line[at + MARK.len()..].starts_with(kind))
    })
}

/// Reads one log: the run's own story, and that of each executor wrapped in it by number.
/// A line that is not valid is passed over, so damage in one place does not hide how the
/// run ended.
fn read_log(path: &Path) -> (Option<LoggedRun>, BTreeMap<u64, Option<LoggedRun>>) {
    let mut own = None;
    let mut executors = BTreeMap::new();
    let Ok(file) = std::fs::File::open(path) else {
        return (own, executors);
    };
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if !matters(&line) {
            continue;
        }
        let Ok(mut event) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let seq = event["seq"].as_u64().unwrap_or(0);
        let at_ms = event["at_ms"].as_i64();
        let mut data = event["data"].take();
        match event["kind"].as_str() {
            Some("executor") => {
                let Some(number) = data["executor"].as_u64() else {
                    continue;
                };
                let inner = data["data"].take();
                let kind = data["kind"].as_str().unwrap_or_default();
                add(
                    executors.entry(number).or_default(),
                    kind,
                    inner,
                    seq,
                    at_ms,
                );
            }
            Some(kind) => add(&mut own, kind, data, seq, at_ms),
            None => {}
        }
    }
    (own, executors)
}

/// Every run the logs under `runs_dir` tell of, by run id.
pub(crate) fn read_runs(runs_dir: &Path) -> BTreeMap<String, LoggedRun> {
    let mut runs = BTreeMap::new();
    let mut wrapped = Vec::new();
    let Ok(entries) = std::fs::read_dir(runs_dir) else {
        return runs;
    };
    for entry in entries.flatten() {
        let id = entry.file_name().to_string_lossy().into_owned();
        let (own, executors) = read_log(&entry.path().join("events.jsonl"));
        for (number, run) in executors {
            if let Some(run) = run {
                wrapped.push((format!("{id}-x{number}"), run));
            }
        }
        if let Some(run) = own {
            runs.insert(id, run);
        }
    }
    // An executor in its own process has its own log, which the planner's copy may lag.
    for (id, run) in wrapped {
        runs.entry(id).or_insert(run);
    }
    runs
}
