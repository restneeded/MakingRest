//! What a run did, kept for diagnostics as its events are written, so the log is not read again.
//!
//! The `Recorder` is shared: the run writes to it, and another thread can take a `Snapshot` at
//! any time. Only `Snapshot::encode` makes something that may leave this computer. It cleans
//! each text with `Scrubber` first, and is slow enough to be kept out of the lock.

use super::*;
use crate::desktop::{BATCH_TOOL, KEY_TOOL, TYPE_TOOL};
use crate::eventlog::unwrap_executor;
use crate::scrub::Scrubber;
use flate2::{Compression, GzBuilder};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard};

/// The largest bundle, compressed.
pub(super) const MAX_EVENTS_BUNDLE: usize = 256 * 1024;
/// How much text of the newest events is kept in memory.
pub(super) const MAX_KEPT_BYTES: usize = 4 * 1024 * 1024;
/// How much of one text is kept until it is cleaned, and how much of it is in a bundle. The
/// first is larger, so what the first cut left of a secret is not in the bundle.
const MAX_RAW_TEXT: usize = 256 * 1024;
const MAX_TEXT: usize = 32 * 1024;
/// The outcome until the run ends.
const RUNNING: &str = "running";

/// What went wrong with the model during a run. Each event counts for one of them at most.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub(super) struct Failures {
    /// Replies in which the model turned the work down in its own words.
    pub safeguard: u32,
    /// Replies that the provider itself ended as refused.
    pub provider_declined: u32,
    /// Failed requests, also those tried again, and replies that were cut off.
    pub model: u32,
}

impl Failures {
    fn note(&mut self, kind: EventKind, data: &Value) {
        let count = match kind {
            EventKind::ModelError if data["safeguard"] == true => &mut self.safeguard,
            EventKind::ModelError => &mut self.model,
            EventKind::ModelMessage
                if data["finish_reason"]
                    .as_str()
                    .is_some_and(makingrest_models::is_refusal) =>
            {
                &mut self.provider_declined
            }
            _ => return,
        };
        *count = count.saturating_add(1);
    }
}

/// The allowed fields of one event, not cleaned yet.
#[derive(Debug)]
struct Record {
    seq: Option<u64>,
    step: Option<u64>,
    kind: &'static str,
    /// The name of the tool, for a call.
    name: Option<String>,
    text: String,
}

/// One line of a bundle.
#[derive(Serialize)]
struct Line<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    seq: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<u64>,
    kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    arguments: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

impl Record {
    /// `None` for an event that has nothing to send. Every field that is read is named here, so
    /// one that is added to the log later stays out.
    fn of(seq: u64, kind: EventKind, data: &Value) -> Option<Self> {
        let text = |key: &str| data[key].as_str().unwrap_or("");
        let mut name = None;
        let tool = text("name");
        let of_memory = [NOTE_TOOL, SEARCH_TOOL].contains(&tool);
        let (kind, text) = match kind {
            EventKind::RunStarted => ("goal", text("goal").to_string()),
            // The runtime also speaks as the user, with notes from memory and screenshots.
            EventKind::UserMessage if data["from"].is_null() || data["from"] == "user" => {
                let said = data["say"].as_str().unwrap_or(text("text"));
                ("user", said.to_string())
            }
            EventKind::ModelMessage => ("model", text("text").to_string()),
            EventKind::ToolCall => {
                name = Some(tool.to_string());
                let arguments = match &data["arguments"] {
                    _ if of_memory => String::new(),
                    Value::String(text) => text.clone(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                ("tool_call", arguments)
            }
            EventKind::ToolResult if !of_memory => ("tool_result", text("content").to_string()),
            EventKind::Verification => ("verification", text("output").to_string()),
            EventKind::ModelError => ("model_error", text("message").to_string()),
            EventKind::Stuck => ("stuck", text("detail").to_string()),
            EventKind::RunEnded => ("finish", text("detail").to_string()),
            _ => return None,
        };
        (name.is_some() || !text.trim().is_empty()).then(|| Self {
            seq: Some(seq),
            step: data["step"].as_u64(),
            kind,
            name,
            text: shorten(text, MAX_RAW_TEXT),
        })
    }

    fn line(&self, scrubber: &Scrubber) -> Vec<u8> {
        let parsed = serde_json::from_str::<Value>(&self.text).ok();
        let text = match parsed.filter(|value| value.is_object() || value.is_array()) {
            Some(mut value) => {
                // What is typed into a window can be a password, and nothing says so.
                if let Some(TYPE_TOOL | KEY_TOOL | BATCH_TOOL) = self.name.as_deref() {
                    hide_typed(&mut value);
                }
                scrubber.json(&value).to_string()
            }
            None => scrubber.text(&self.text),
        };
        let text = shorten(text, MAX_TEXT);
        let call = self.name.is_some();
        let line = Line {
            seq: self.seq,
            step: self.step,
            kind: self.kind,
            name: self.name.as_deref().map(|name| {
                let name = name.chars().take(64).collect::<String>();
                scrubber.text(&name)
            }),
            arguments: (call && !text.is_empty()).then(|| text.clone()),
            text: (!call).then_some(text),
        };
        json_line(&line)
    }
}

fn json_line(value: &impl Serialize) -> Vec<u8> {
    let mut line = serde_json::to_vec(value).expect("a line has only JSON types");
    line.push(b'\n');
    line
}

fn hide_typed(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if value.is_string() && ["text", "key", "keys"].contains(&key.as_str()) {
                    *value = "[typed]".into();
                } else {
                    hide_typed(value);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(hide_typed),
        _ => {}
    }
}

/// The start and the end of a text that is longer than `max`. It is cut between lines, or
/// between words when the lines are long, since half a secret does not look like one.
fn shorten(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let half = max / 2;
    let (head, tail) = (
        &text[..text.floor_char_boundary(half)],
        &text[text.ceil_char_boundary(text.len() - half)..],
    );
    let near = head.floor_char_boundary(head.len().saturating_sub(4096));
    let head_end = head[near..]
        .rfind('\n')
        .or_else(|| head[near..].rfind(char::is_whitespace))
        .map_or(near, |at| near + at);
    let near = tail.ceil_char_boundary(tail.len().min(4096));
    let tail_start = tail[..near]
        .find('\n')
        .or_else(|| tail[..near].find(char::is_whitespace))
        .unwrap_or(near);
    let (head, tail) = (&head[..head_end], &tail[tail_start..]);
    let left_out = text.len() - head.len() - tail.len();
    format!("{head}\n[{left_out} bytes left out]\n{}", tail.trim_start())
}

#[derive(Debug, Clone)]
struct State {
    /// The first goal, which stays when the events after it do not.
    goal: Option<Arc<Record>>,
    records: VecDeque<Arc<Record>>,
    kept_bytes: usize,
    dropped: u64,
    failures: Failures,
    outcome: String,
    steps: u32,
    /// How the run ended, until the log has it.
    ending: Option<Arc<Record>>,
}

/// What a run did so far. Clones share it.
#[derive(Debug, Clone)]
pub(super) struct Recorder(Arc<Mutex<State>>);

impl Recorder {
    pub(super) fn new() -> Self {
        Self(Arc::new(Mutex::new(State {
            goal: None,
            records: VecDeque::new(),
            kept_bytes: 0,
            dropped: 0,
            failures: Failures::default(),
            outcome: RUNNING.into(),
            steps: 0,
            ending: None,
        })))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A thread that panicked left at worst an event out.
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds an event of the run's log, or one it has from before it was resumed.
    pub(super) fn note(&self, seq: u64, kind: EventKind, data: &Value) {
        // An executor's failures are not the run's own, and neither are its steps and its end.
        if kind == EventKind::Executor {
            let event = Event {
                seq,
                at_ms: 0,
                kind,
                data: data.clone(),
            };
            if let Some((_, inner)) = unwrap_executor(&event)
                && let Some(record) = Record::of(seq, inner.kind, &inner.data)
            {
                self.state().keep(record);
            }
            return;
        }
        let record = Record::of(seq, kind, data);
        let mut state = self.state();
        state.failures.note(kind, data);
        let steps = match kind {
            EventKind::RunEnded => &data["steps"],
            _ => &data["step"],
        };
        let steps = steps.as_u64().and_then(|steps| u32::try_from(steps).ok());
        state.steps = state.steps.max(steps.unwrap_or(0));
        match kind {
            EventKind::RunEnded => {
                state.outcome = data["end"].as_str().unwrap_or("").into();
                state.ending = None;
            }
            EventKind::RunResumed => state.outcome = RUNNING.into(),
            _ => {}
        }
        match record {
            Some(record) if kind == EventKind::RunStarted && state.goal.is_none() => {
                state.goal = Some(Arc::new(record));
            }
            Some(record) => state.keep(record),
            None => {}
        }
    }

    /// The run is about to end, and its log does not say so yet.
    pub(super) fn end(&self, outcome: &Outcome, steps: u32) {
        let mut state = self.state();
        state.outcome = outcome.label().into();
        state.steps = steps;
        state.ending = outcome.detail().map(|detail| {
            Arc::new(Record {
                seq: None,
                step: None,
                kind: "finish",
                name: None,
                text: shorten(detail.to_string(), MAX_RAW_TEXT),
            })
        });
    }

    /// The run as it is now. The texts are shared and not copied.
    pub(super) fn snapshot(&self) -> Snapshot {
        Snapshot(self.state().clone())
    }
}

impl State {
    fn keep(&mut self, record: Record) {
        self.kept_bytes += record.text.len();
        self.records.push_back(Arc::new(record));
        while self.kept_bytes > MAX_KEPT_BYTES
            && let Some(oldest) = self.records.pop_front()
        {
            self.kept_bytes -= oldest.text.len();
            self.dropped += 1;
        }
    }
}

pub(super) struct Snapshot(State);

impl Snapshot {
    /// Gzip of one JSON object per line: the summary, the goal, a `truncated` line when events
    /// are left out, and the newest events that fit in `MAX_EVENTS_BUNDLE`, oldest first. The
    /// same snapshot always gives the same bytes. `scrubber` also learns from what the person
    /// wrote.
    pub(super) fn encode(&self, run_hash: &[u8; 32], mut scrubber: Scrubber) -> Vec<u8> {
        let state = &self.0;
        for record in state.goal.iter().chain(&state.records) {
            if ["goal", "user"].contains(&record.kind) {
                scrubber.learn(&record.text);
            }
        }
        let run_hash: String = run_hash.iter().map(|b| format!("{b:02x}")).collect();
        let mut head = json_line(&json!({
            "kind": "summary",
            "schema": 2,
            "run_hash": run_hash,
            "outcome": state.outcome,
            "steps": state.steps,
            "failures": state.failures,
        }));
        if let Some(goal) = &state.goal {
            head.extend(goal.line(&scrubber));
        }
        let lines: Vec<Vec<u8>> = state.records.iter().map(|r| r.line(&scrubber)).collect();
        let ending = state.ending.as_ref().map(|r| r.line(&scrubber));
        let newest = |count: usize| {
            let left_out = lines.len() - count;
            let mut parts = vec![head.clone()];
            let omitted = state.dropped + left_out as u64;
            if omitted > 0 {
                parts.push(json_line(&json!({"kind": "truncated", "events": omitted})));
            }
            parts.extend_from_slice(&lines[left_out..]);
            parts.extend(ending.clone());
            gzip(&parts)
        };
        let all = newest(lines.len());
        if all.len() <= MAX_EVENTS_BUNDLE {
            return all;
        }
        // The goal and the end are short enough to fit without any other event.
        let mut best = newest(0);
        let (mut fits, mut too_many) = (0, lines.len());
        while too_many - fits > 1 {
            let count = fits + (too_many - fits) / 2;
            let bytes = newest(count);
            if bytes.len() <= MAX_EVENTS_BUNDLE {
                (fits, best) = (count, bytes);
            } else {
                too_many = count;
            }
        }
        best
    }
}

/// Without a time or a name in the header, so the bytes depend on the content alone.
fn gzip(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut gzip = GzBuilder::new()
        .mtime(0)
        .operating_system(255)
        .write(Vec::new(), Compression::default());
    for part in parts {
        gzip.write_all(part).expect("writing to memory works");
    }
    gzip.finish().expect("writing to memory works")
}

/// The log of a run, which also tells the `Recorder` what is written.
pub(super) struct RecordedLog<'a> {
    log: &'a mut dyn EventLog,
    pub recorder: Recorder,
}

impl<'a> RecordedLog<'a> {
    pub(super) fn new(log: &'a mut dyn EventLog) -> Self {
        Self {
            log,
            recorder: Recorder::new(),
        }
    }
}

impl EventLog for RecordedLog<'_> {
    fn append(&mut self, kind: EventKind, data: Value) -> Result<u64, EventLogError> {
        let seq = self.log.len();
        self.recorder.note(seq, kind, &data);
        self.log.append(kind, data)
    }

    fn len(&self) -> u64 {
        self.log.len()
    }

    fn read_from(&self, seq: u64) -> Result<Vec<Event>, EventLogError> {
        self.log.read_from(seq)
    }

    fn scan_from(
        &self,
        seq: u64,
        each: &mut dyn FnMut(Event) -> bool,
    ) -> Result<(), EventLogError> {
        self.log.scan_from(seq, each)
    }
}
