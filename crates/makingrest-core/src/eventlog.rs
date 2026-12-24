//! The event log: one JSON object per line, appended and flushed as each thing happens, so
//! the record of a run survives the process being killed.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
    /// A check was changed with `update_check`: `task`, `step`, the `old` and `new`
    /// verifier, whether it was `malformed` or `stale` (`problem`), the `reason`, and
    /// whether the new one passed right then (`passes_now`).
    CheckUpdated,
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
    /// The requirement ledger changed. `action` is `derived` (with the `requirements`, when
    /// an older run had none), `audit` (the finish audit), or `accepted` (the person took
    /// the run as it was). `items` holds each requirement's id, status, note, and evidence.
    /// An audit that asked the model has `replied` set and the call's `usage`.
    Requirements,
    /// The person changed a setting of the run while it went: `executor` is the model
    /// executors run on from the next handoff.
    Settings,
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

    /// The events from `seq` on, one at a time, until `each` answers false. A log on disk
    /// reads only as far as that, rather than parsing the rest of a long log into memory.
    fn scan_from(
        &self,
        seq: u64,
        each: &mut dyn FnMut(Event) -> bool,
    ) -> Result<(), EventLogError> {
        for event in self.read_from(seq)? {
            if !each(event) {
                break;
            }
        }
        Ok(())
    }

    /// The first event at or after `seq`.
    fn first_from(&self, seq: u64) -> Result<Option<Event>, EventLogError> {
        let mut found = None;
        self.scan_from(seq, &mut |event| {
            found = Some(event);
            false
        })?;
        Ok(found)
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

/// Event log stored as JSON lines in a file. Each append is written and flushed to the
/// operating system before it returns, which is all a killed process needs. Forcing it
/// onto the disk as well, which only a power cut needs, happens for the events a resume
/// depends on and otherwise at most every `SYNC_EVERY`.
#[derive(Debug)]
pub struct JsonlEventLog {
    path: PathBuf,
    file: File,
    next_seq: u64,
    synced: Instant,
}

const SYNC_EVERY: Duration = Duration::from_secs(2);

/// Events written to the disk at once, not on the next timed sync.
fn sync_now(kind: EventKind) -> bool {
    matches!(
        kind,
        EventKind::RunStarted
            | EventKind::RunEnded
            | EventKind::RunResumed
            | EventKind::Checkpoint
            | EventKind::Compaction
            | EventKind::Requirements
            | EventKind::CheckUpdated
    )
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
            synced: Instant::now(),
        })
    }

    /// Opens an existing log to keep appending to it.
    pub fn open(path: &Path) -> Result<Self, EventLogError> {
        repair_trailing_line(path)?;
        // Only the last sequence number is needed, so nothing is kept but the count.
        let mut next_seq = 0;
        scan_events(path, 0, |_, _| true, |event| next_seq = event.seq + 1)?;
        let file = OpenOptions::new()
            .append(true)
            .open(path)
            .map_err(|e| io_error(path, e))?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            next_seq,
            synced: Instant::now(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Makes the end of a log safe to append to after a crash. A complete event that merely
/// lacks its newline gets one; an incomplete trailing fragment is cut away. Complete bad
/// lines earlier in the file are left for the ordinary reader to report as corrupt.
fn repair_trailing_line(path: &Path) -> Result<(), EventLogError> {
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .open(path)
        .map_err(|e| io_error(path, e))?;
    let len = file.metadata().map_err(|e| io_error(path, e))?.len();
    if len == 0 {
        return Ok(());
    }
    file.seek(SeekFrom::End(-1))
        .map_err(|e| io_error(path, e))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last).map_err(|e| io_error(path, e))?;
    if last[0] == b'\n' {
        return Ok(());
    }

    // Find the beginning of the last line without reading the whole log.
    const CHUNK: u64 = 64 * 1024;
    let mut start = 0u64;
    let mut end = len;
    let mut buf = vec![0u8; CHUNK as usize];
    'back: while end > 0 {
        let from = end.saturating_sub(CHUNK);
        let n = (end - from) as usize;
        file.seek(SeekFrom::Start(from))
            .map_err(|e| io_error(path, e))?;
        file.read_exact(&mut buf[..n])
            .map_err(|e| io_error(path, e))?;
        for i in (0..n).rev() {
            if buf[i] == b'\n' {
                start = from + i as u64 + 1;
                break 'back;
            }
        }
        end = from;
    }
    file.seek(SeekFrom::Start(start))
        .map_err(|e| io_error(path, e))?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).map_err(|e| io_error(path, e))?;
    if serde_json::from_slice::<Event>(&tail).is_ok() {
        file.write_all(b"\n")
            .and_then(|()| file.flush())
            .map_err(|e| io_error(path, e))?;
    } else {
        // Windows does not allow truncation through a handle opened in append mode.
        drop(file);
        OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|file| file.set_len(start))
            .map_err(|e| io_error(path, e))?;
    }
    Ok(())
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
            .map_err(|e| io_error(&self.path, e))?;
        if sync_now(kind) || self.synced.elapsed() >= SYNC_EVERY {
            self.file.sync_data().map_err(|e| io_error(&self.path, e))?;
            self.synced = Instant::now();
        }
        self.next_seq += 1;
        Ok(seq)
    }

    fn len(&self) -> u64 {
        self.next_seq
    }

    fn read_from(&self, seq: u64) -> Result<Vec<Event>, EventLogError> {
        read_events_from(&self.path, seq)
    }

    fn scan_from(
        &self,
        seq: u64,
        each: &mut dyn FnMut(Event) -> bool,
    ) -> Result<(), EventLogError> {
        scan_events_while(&self.path, seq, |_, _| true, each)
    }
}

/// Reads a JSON lines event log as it grows, a whole line at a time.
#[derive(Debug)]
pub struct LogTail {
    path: PathBuf,
    offset: u64,
    /// The bytes of a line still being written. Kept as bytes, since a read can end in
    /// the middle of a character.
    pub(crate) partial: Vec<u8>,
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
                        let (outer, inner) = line_kinds(text);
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

/// The executor event inside an `Executor` event, with its executor number.
pub fn unwrap_executor(event: &Event) -> Option<(u32, Event)> {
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

/// Reads every event in a log file. A last line that was cut off mid write (no newline at
/// the end and not valid JSON) is skipped, since that is what a crash during append leaves.
/// Any other bad line is an error.
pub fn read_events(path: &Path) -> Result<Vec<Event>, EventLogError> {
    read_events_from(path, 0)
}

/// Where the reading of each log last stopped: the next sequence number and the byte it
/// starts at. A window that refreshes a long run reads only what was added since.
static RESUME_AT: Mutex<Option<HashMap<PathBuf, (u64, u64)>>> = Mutex::new(None);

/// The events with `seq >= from`, read from where an earlier read of the same log ended
/// when it ended at or before `from`.
pub fn read_events_from(path: &Path, from: u64) -> Result<Vec<Event>, EventLogError> {
    let mut events = Vec::new();
    scan_events(path, from, |_, _| true, |event| events.push(event))?;
    Ok(events)
}

/// At most `max` events from sequence number `from` on, and whether it stopped because it
/// had that many, in which case there may be more. A window showing a long run reads it a
/// page at a time this way, so no one read hands it the whole log at once. The place
/// after the page is remembered, so reading the next page does not start the file over.
pub fn read_events_page(
    path: &Path,
    from: u64,
    max: usize,
) -> Result<(Vec<Event>, bool), EventLogError> {
    let mut events = Vec::new();
    let max = max.max(1);
    scan_events_while(
        path,
        from,
        |_, _| true,
        |event| {
            events.push(event);
            events.len() < max
        },
    )?;
    let full = events.len() >= max;
    Ok((events, full))
}

/// The last `max` events of a log, found by reading the file backwards from its end, so
/// the newest part of a long run costs the same however long the run has gone on.
/// A line cut off mid write at the end is left out, as when reading forwards.
pub fn read_events_tail(path: &Path, max: usize) -> Result<Vec<Event>, EventLogError> {
    let max = max.max(1);
    let mut file = File::open(path).map_err(|e| io_error(path, e))?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    // Where the last `max` lines begin: just after the newline that ends the line
    // before them. The newline that ends the last line does not count.
    const CHUNK: u64 = 64 * 1024;
    let mut start = 0u64;
    let mut end = len;
    let mut seen = 0usize;
    let mut buf = vec![0u8; CHUNK as usize];
    'back: while end > 0 {
        let from = end.saturating_sub(CHUNK);
        let n = (end - from) as usize;
        file.seek(SeekFrom::Start(from))
            .map_err(|e| io_error(path, e))?;
        std::io::Read::read_exact(&mut file, &mut buf[..n]).map_err(|e| io_error(path, e))?;
        for i in (0..n).rev() {
            let at = from + i as u64;
            if buf[i] == b'\n' && at + 1 < len {
                seen += 1;
                if seen == max {
                    start = at + 1;
                    break 'back;
                }
            }
        }
        end = from;
    }
    file.seek(SeekFrom::Start(start))
        .map_err(|e| io_error(path, e))?;
    let mut events = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|e| io_error(path, e))?;
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        // A broken line is skipped: this is for showing, and the rest still is.
        if let Ok(event) = serde_json::from_str::<Event>(text) {
            events.push(event);
        }
    }
    Ok(events)
}

/// The two kinds on a line without parsing it: the event's own and, for an `executor`
/// event, the wrapped one, which is the last `"kind":"` on the line because `kind` sorts
/// last in the wrapper and the wrapper is the last field of the event. A quote inside a
/// string is escaped, so these markers only ever match real keys.
pub(crate) fn line_kinds(line: &str) -> (&str, &str) {
    const MARK: &str = "\"kind\":\"";
    let kind_at = |at: usize| {
        let rest = &line[at + MARK.len()..];
        &rest[..rest.find('"').unwrap_or(0)]
    };
    let outer = line.find(MARK).map_or("", kind_at);
    let inner = if outer == "executor" {
        line.rfind(MARK).map_or("", kind_at)
    } else {
        ""
    };
    (outer, inner)
}

/// The sequence number at the start of a line, `{"seq":N,`, without parsing the rest.
fn line_seq(line: &str) -> Option<u64> {
    let rest = line.strip_prefix("{\"seq\":")?;
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    rest[..end].parse().ok()
}

/// Streams the events with `seq >= from` to `each`, parsing only the lines `wanted` says
/// yes to, given the line's kinds (see `line_kinds`). The file is read a line at a time.
pub fn scan_events(
    path: &Path,
    from: u64,
    wanted: impl Fn(&str, &str) -> bool,
    mut each: impl FnMut(Event),
) -> Result<(), EventLogError> {
    scan_events_while(path, from, wanted, |event| {
        each(event);
        true
    })
}

/// `scan_events`, stopping after the first event `each` answers false for.
pub fn scan_events_while(
    path: &Path,
    from: u64,
    wanted: impl Fn(&str, &str) -> bool,
    mut each: impl FnMut(Event) -> bool,
) -> Result<(), EventLogError> {
    let mut resume_at = None;
    if from > 0 {
        let guard = RESUME_AT.lock().unwrap_or_else(|e| e.into_inner());
        resume_at = guard
            .as_ref()
            .and_then(|m| m.get(path))
            .copied()
            .filter(|&(next, _)| next <= from);
    }
    if let Some(at) = resume_at
        && scan_from(path, from, Some(at), &wanted, &mut each)?
    {
        // The line at the saved place is the event it should be; nothing new to read.
        return Ok(());
    }
    scan_from(path, from, None, &wanted, &mut each).map(|_| ())
}

/// One pass of `scan_events`, from a saved place when given. False when the line at that
/// place is not the event it should be, before anything was passed on.
fn scan_from(
    path: &Path,
    from: u64,
    resume_at: Option<(u64, u64)>,
    wanted: &impl Fn(&str, &str) -> bool,
    each: &mut impl FnMut(Event) -> bool,
) -> Result<bool, EventLogError> {
    let mut file = File::open(path).map_err(|e| io_error(path, e))?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut start = 0u64;
    let mut expect = None;
    if let Some((next, at)) = resume_at {
        if at > len {
            return Ok(false);
        }
        start = at;
        expect = Some(next);
    }
    file.seek(SeekFrom::Start(start))
        .map_err(|e| io_error(path, e))?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut offset = start;
    let mut number = 0usize;
    let mut resume = None;
    loop {
        line.clear();
        let n = reader.read_line(&mut line).map_err(|e| io_error(path, e))?;
        if n == 0 {
            break;
        }
        number += 1;
        let complete = line.ends_with('\n');
        let text = line.trim();
        if text.is_empty() {
            offset += n as u64;
            continue;
        }
        let quick = line_seq(text);
        if let Some(next) = expect.take()
            && quick != Some(next)
        {
            return Ok(false);
        }
        if quick.is_some_and(|seq| seq < from) {
            offset += n as u64;
            if complete {
                resume = Some((quick.unwrap_or(0) + 1, offset));
            }
            continue;
        }
        let (outer, inner) = line_kinds(text);
        if quick.is_some() && complete && !wanted(outer, inner) {
            offset += n as u64;
            resume = Some((quick.unwrap_or(0) + 1, offset));
            continue;
        }
        match serde_json::from_str::<Event>(text) {
            Ok(event) => {
                offset += n as u64;
                if complete {
                    resume = Some((event.seq + 1, offset));
                }
                if event.seq >= from && !each(event) {
                    break;
                }
            }
            // A last line cut off mid write is what a crash during append leaves.
            Err(_) if !complete => break,
            Err(e) => {
                return Err(EventLogError::Corrupt {
                    line: number,
                    message: e.to_string(),
                });
            }
        }
    }
    if let Some(resume) = resume {
        let mut guard = RESUME_AT.lock().unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        if map.len() > 4_096 {
            map.clear();
        }
        map.insert(path.to_path_buf(), resume);
    }
    Ok(true)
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
    fn the_tail_of_a_log_is_its_newest_events_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        {
            let mut log = JsonlEventLog::create(&path).unwrap();
            for i in 0..5000 {
                // Long lines, so the tail spans several of the chunks read backwards.
                log.append(
                    EventKind::ToolResult,
                    json!({"i": i, "pad": "x".repeat(i % 97)}),
                )
                .unwrap();
            }
        }
        let tail = read_events_tail(&path, 1200).unwrap();
        assert_eq!(tail.len(), 1200);
        assert_eq!(tail[0].seq, 3800);
        assert_eq!(tail.last().unwrap().seq, 4999);
        assert!(tail.windows(2).all(|w| w[1].seq == w[0].seq + 1));
        assert_eq!(read_events_tail(&path, 9000).unwrap().len(), 5000);
        // A last line cut off mid write is left out.
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"{\"seq\":5000,\"at_ms\":1,\"ki").unwrap();
        let cut = read_events_tail(&path, 10).unwrap();
        assert_eq!(cut.len(), 9);
        assert_eq!(cut.last().unwrap().seq, 4999);
        let empty = dir.path().join("empty.jsonl");
        fs::write(&empty, "").unwrap();
        assert!(read_events_tail(&empty, 10).unwrap().is_empty());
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
    fn reading_on_picks_up_only_new_events_and_survives_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut log = JsonlEventLog::create(&path).unwrap();
        for i in 0..5 {
            log.append(EventKind::ToolResult, json!({"content": format!("r{i}")}))
                .unwrap();
        }
        assert_eq!(read_events(&path).unwrap().len(), 5);
        log.append(EventKind::ModelMessage, json!({"text": "new"}))
            .unwrap();
        let fresh = read_events_from(&path, 5).unwrap();
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].data["text"], "new");
        assert!(read_events_from(&path, 6).unwrap().is_empty());
        // A different log at the same path is read from its start.
        drop(log);
        fs::remove_file(&path).unwrap();
        let mut other = JsonlEventLog::create(&path).unwrap();
        for i in 0..8 {
            other
                .append(EventKind::UserMessage, json!({"text": format!("u{i}")}))
                .unwrap();
        }
        let seven = read_events_from(&path, 6).unwrap();
        assert_eq!(seven.len(), 2);
        assert_eq!(seven[0].seq, 6);
        assert_eq!(JsonlEventLog::open(&path).unwrap().len(), 8);
    }

    #[test]
    fn a_long_log_is_read_a_page_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut log = JsonlEventLog::create(&path).unwrap();
        for i in 0..10 {
            log.append(EventKind::ToolResult, json!({"content": format!("r{i}")}))
                .unwrap();
        }
        let (first, more) = read_events_page(&path, 0, 4).unwrap();
        assert_eq!(
            first.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![0, 1, 2, 3]
        );
        assert!(more);
        let (second, more) = read_events_page(&path, 4, 4).unwrap();
        assert_eq!(second.first().map(|e| e.seq), Some(4));
        assert!(more);
        let (last, more) = read_events_page(&path, 8, 4).unwrap();
        assert_eq!(last.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![8, 9]);
        assert!(!more);
        // Reading on from a page's end picks up where it stopped.
        let (rest, _) = read_events_page(&path, 3, 100).unwrap();
        assert_eq!(rest.len(), 7);
        assert_eq!(read_events_from(&path, 0).unwrap().len(), 10);
    }

    #[test]
    fn lines_are_sorted_by_kind_without_parsing_them() {
        let wrapped = r#"{"seq":4,"at_ms":1,"kind":"executor","data":{"data":{"content":"say \"kind\":\"x\""},"executor":1,"kind":"tool_result"}}"#;
        assert_eq!(line_kinds(wrapped), ("executor", "tool_result"));
        assert_eq!(line_seq(wrapped), Some(4));
        let plain = r#"{"seq":12,"at_ms":1,"kind":"model_message","data":{}}"#;
        assert_eq!(line_kinds(plain), ("model_message", ""));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        fs::write(&path, format!("{wrapped}\n{plain}\n")).unwrap();
        let mut kept = Vec::new();
        scan_events(
            &path,
            0,
            |outer, inner| inner != "tool_result" && outer != "tool_result",
            |e| kept.push(e.seq),
        )
        .unwrap();
        assert_eq!(kept, vec![12]);
    }

    #[test]
    fn create_refuses_to_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        JsonlEventLog::create(&path).unwrap();
        assert!(JsonlEventLog::create(&path).is_err());
    }

    #[test]
    fn a_torn_last_line_is_recovered_on_reopen_but_a_bad_middle_line_is_an_error() {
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
        let mut reopened = JsonlEventLog::open(&path).unwrap();
        assert_eq!(reopened.len(), 1);
        assert_eq!(reopened.append(EventKind::RunEnded, json!({})).unwrap(), 1);
        let events = read_events(&path).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].kind, EventKind::RunEnded);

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
