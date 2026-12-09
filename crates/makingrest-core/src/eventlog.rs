//! The event log: one JSON object per line, appended and flushed as each thing happens, so
//! the record of a run survives the process being killed.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// What kind of thing happened in a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    RunStarted,
    UserMessage,
    ModelMessage,
    ToolCall,
    ToolResult,
    ModelError,
    RunEnded,
    /// A killed or stopped run was started again with `makingrest resume`.
    RunResumed,
    /// A check from the goal contract ran.
    Verification,
    /// A check passed (or the run started) and the state was saved, with an optional git
    /// commit.
    Checkpoint,
    /// Something was written to memory or checked against it.
    Memory,
    /// A stuck signal fired and the runtime took a rung of the escalation ladder.
    Stuck,
    /// The conversation was replaced by a shorter one: by token limit compaction, or by a
    /// fresh context restart on the stuck ladder. `messages` holds the new user messages.
    Compaction,
    /// A desktop action ran or was refused, or the stop switch fired.
    Desktop,
    /// The planner wrote or changed its plan, or a step's status changed. `steps` holds
    /// the whole plan.
    Plan,
    /// An event of an executor run, kept in the planner's log so the run reads as one
    /// story. `executor` numbers the handed off piece of work, `kind` and `data` are the
    /// executor's own event. Replay and the planner's token totals skip these.
    Executor,
    /// An executor asked the planner model for help, with the `ask_planner` tool or from
    /// the stuck ladder. `why`, `question`, the planner's `answer` (or `error`), and the
    /// planner's `usage`. It sits inside an `Executor` event, and its tokens count as the
    /// planner's.
    Advice,
}

/// One line of the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    /// Milliseconds since the Unix epoch.
    pub at_ms: u64,
    pub kind: EventKind,
    pub data: Value,
}

#[derive(Debug)]
pub enum EventLogError {
    Io(String),
    Corrupt { line: usize, message: String },
}

impl fmt::Display for EventLogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EventLogError::Io(m) => write!(f, "event log I/O error: {m}"),
            EventLogError::Corrupt { line, message } => {
                write!(f, "event log line {line} is not valid: {message}")
            }
        }
    }
}

impl std::error::Error for EventLogError {}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// An append only record of everything a run did.
pub trait EventLog {
    fn append(&mut self, kind: EventKind, data: Value) -> Result<u64, EventLogError>;
    fn len(&self) -> u64;
    fn read_from(&self, seq: u64) -> Result<Vec<Event>, EventLogError>;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Event log that lives in memory only. Used in tests.
#[derive(Debug, Default)]
pub struct InMemoryEventLog {
    events: Vec<Event>,
}

impl InMemoryEventLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> &[Event] {
        &self.events
    }
}

impl EventLog for InMemoryEventLog {
    fn append(&mut self, kind: EventKind, data: Value) -> Result<u64, EventLogError> {
        let seq = self.events.len() as u64;
        self.events.push(Event {
            seq,
            at_ms: now_ms(),
            kind,
            data,
        });
        Ok(seq)
    }

    fn len(&self) -> u64 {
        self.events.len() as u64
    }

    fn read_from(&self, seq: u64) -> Result<Vec<Event>, EventLogError> {
        Ok(self.events.iter().skip(seq as usize).cloned().collect())
    }
}

/// Event log stored as JSON lines in a file. Each append is written, flushed, and synced
/// before it returns.
#[derive(Debug)]
pub struct JsonlEventLog {
    path: PathBuf,
    file: File,
    next_seq: u64,
}

impl JsonlEventLog {
    /// Creates a new log file. Fails if the file already exists.
    pub fn create(path: &Path) -> Result<Self, EventLogError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| io_error(parent, e))?;
        }
        let file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(path)
            .map_err(|e| io_error(path, e))?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            next_seq: 0,
        })
    }

    /// Opens an existing log to keep appending to it.
    pub fn open(path: &Path) -> Result<Self, EventLogError> {
        let events = read_events(path)?;
        let next_seq = events.last().map_or(0, |e| e.seq + 1);
        let file = OpenOptions::new()
            .append(true)
            .open(path)
            .map_err(|e| io_error(path, e))?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            next_seq,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl EventLog for JsonlEventLog {
    fn append(&mut self, kind: EventKind, data: Value) -> Result<u64, EventLogError> {
        let seq = self.next_seq;
        let event = Event {
            seq,
            at_ms: now_ms(),
            kind,
            data,
        };
        let mut line = serde_json::to_string(&event)
            .map_err(|e| EventLogError::Io(format!("could not encode event: {e}")))?;
        line.push('\n');
        self.file
            .write_all(line.as_bytes())
            .and_then(|()| self.file.flush())
            .and_then(|()| self.file.sync_data())
            .map_err(|e| io_error(&self.path, e))?;
        self.next_seq += 1;
        Ok(seq)
    }

    fn len(&self) -> u64 {
        self.next_seq
    }

    fn read_from(&self, seq: u64) -> Result<Vec<Event>, EventLogError> {
        Ok(read_events(&self.path)?
            .into_iter()
            .filter(|e| e.seq >= seq)
            .collect())
    }
}

/// Reads every event in a log file. A last line that was cut off mid write (no newline at
/// the end and not valid JSON) is skipped, since that is what a crash during append leaves.
/// Any other bad line is an error.
pub fn read_events(path: &Path) -> Result<Vec<Event>, EventLogError> {
    let text = fs::read_to_string(path).map_err(|e| io_error(path, e))?;
    let ends_cleanly = text.is_empty() || text.ends_with('\n');
    let lines: Vec<&str> = text.split('\n').collect();
    let mut events = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Event>(line) {
            Ok(event) => events.push(event),
            Err(_) if !ends_cleanly && index == lines.len() - 1 => break,
            Err(e) => {
                return Err(EventLogError::Corrupt {
                    line: index + 1,
                    message: e.to_string(),
                });
            }
        }
    }
    Ok(events)
}

fn io_error(path: &Path, e: std::io::Error) -> EventLogError {
    EventLogError::Io(format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn memory_log_numbers_events_in_order() {
        let mut log = InMemoryEventLog::new();
        assert!(log.is_empty());
        assert_eq!(
            log.append(EventKind::UserMessage, json!({"text": "hi"}))
                .unwrap(),
            0
        );
        assert_eq!(
            log.append(EventKind::ToolCall, json!({"name": "shell"}))
                .unwrap(),
            1
        );
        let tail = log.read_from(1).unwrap();
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].kind, EventKind::ToolCall);
    }

    #[test]
    fn jsonl_log_survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs").join("r1").join("events.jsonl");
        {
            let mut log = JsonlEventLog::create(&path).unwrap();
            log.append(EventKind::RunStarted, json!({"goal": "g"}))
                .unwrap();
            log.append(EventKind::ToolCall, json!({"name": "shell"}))
                .unwrap();
        }
        let mut reopened = JsonlEventLog::open(&path).unwrap();
        assert_eq!(reopened.len(), 2);
        assert_eq!(reopened.append(EventKind::RunEnded, json!({})).unwrap(), 2);
        let events = read_events(&path).unwrap();
        let kinds: Vec<EventKind> = events.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            [
                EventKind::RunStarted,
                EventKind::ToolCall,
                EventKind::RunEnded
            ]
        );
        let first_line = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_string();
        assert!(first_line.contains(r#""kind":"run_started""#));
    }

    #[test]
    fn create_refuses_to_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        JsonlEventLog::create(&path).unwrap();
        assert!(JsonlEventLog::create(&path).is_err());
    }

    #[test]
    fn a_torn_last_line_is_skipped_but_a_bad_middle_line_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        {
            let mut log = JsonlEventLog::create(&path).unwrap();
            log.append(EventKind::RunStarted, json!({})).unwrap();
        }
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(br#"{"seq":1,"at_ms":5,"ki"#).unwrap();
        drop(file);
        assert_eq!(read_events(&path).unwrap().len(), 1);
        assert_eq!(JsonlEventLog::open(&path).unwrap().len(), 1);

        let bad = dir.path().join("bad.jsonl");
        fs::write(
            &bad,
            "not json\n{\"seq\":0,\"at_ms\":1,\"kind\":\"run_ended\",\"data\":{}}\n",
        )
        .unwrap();
        assert!(matches!(
            read_events(&bad),
            Err(EventLogError::Corrupt { line: 1, .. })
        ));
    }
}
