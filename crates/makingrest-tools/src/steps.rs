//! What changed since a step of the run: `diff_since`, and `read_file` with `since`.
//!
//! The toolbox keeps the text of the working directory's files as each step left it, in
//! memory, for as long as the process runs. It looks at the files once before the first
//! tool call and again after each call that may have changed any, so an edit, a shell
//! command, and a formatter are all seen, with or without git. A change made by something
//! else, such as an editor or a merged executor, counts for the step it is noticed in.
//!
//! Tools are not told the step they run in. The run's event log says it: the supervisor
//! writes each reply there, with its step, before it runs the reply's calls. Without a run
//! folder there are no steps, and nothing is kept.

use crate::failure::ToolFailure;
use crate::files::{Loaded, load_text};
use crate::search::{count_arg, shown_path, walk_files};
use crate::textdiff;
use crate::{Tool, ToolContext, ToolResult, normalize_path, object_schema};
use makingrest_models::ToolSpec;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Files over this size are watched, but their text is not kept.
const KEEP_FILE_MAX: u64 = 1024 * 1024;
/// The most text kept, all versions of all files together.
const KEEP_TOTAL: usize = 32 * 1024 * 1024;
/// The most files of the working directory watched.
const WATCH_FILES: usize = 20_000;
/// A file changed this close to when it was read may change again without its time moving,
/// so it is read again next time.
const RACY_NANOS: u128 = 3_000_000_000;
/// The most changed files `diff_since` names.
const LIST_FILES: usize = 200;
/// How far back in the event log the current step is looked for.
const LOG_TAIL_MAX: u64 = 16 * 1024 * 1024;

/// Which conversation a step belongs to: None for the run's own, or the number of an
/// executor that runs inside this process and counts its own steps.
type Lane = Option<u64>;

/// The step history of a run. Clones share it.
#[derive(Clone)]
pub struct StepHistory {
    state: Arc<Mutex<State>>,
    keep_total: usize,
}

impl Default for StepHistory {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            keep_total: KEEP_TOTAL,
        }
    }
}

impl fmt::Debug for StepHistory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StepHistory")
    }
}

#[derive(Default)]
struct State {
    started: bool,
    /// Counts looks at the files. A version belongs to the look that found it.
    tick: u64,
    lanes: HashMap<Lane, LaneSteps>,
    files: BTreeMap<String, Watched>,
    kept_bytes: usize,
    /// More files than `WATCH_FILES`, so some are not watched.
    too_many: bool,
}

struct LaneSteps {
    /// The look its first step started from.
    start: u64,
    /// The last look of each step.
    ends: BTreeMap<u32, u64>,
}

struct Watched {
    path: PathBuf,
    /// Met on a look around the working directory, so a look that did not meet it means
    /// it was not there. Any other file is known only from when a tool named it.
    walked: bool,
    versions: Vec<Version>,
}

struct Version {
    tick: u64,
    step: u32,
    len: u64,
    modified: u128,
    /// The time is old enough that a later change is sure to move it.
    settled: bool,
    body: Body,
}

#[derive(Clone, PartialEq)]
enum Body {
    Missing,
    Text(Arc<str>),
    Binary,
    /// Text that is not kept, for its size or for want of room.
    NotKept,
}

/// What a call may do to files, as far as the history needs to know.
enum Reach {
    Nothing,
    One(PathBuf),
    Anything,
}

fn reach(ctx: &ToolContext, tool: &str, args: &Value) -> Reach {
    let path = || {
        args.get("path")
            .and_then(Value::as_str)
            .and_then(|p| crate::resolve_in_workdir(&ctx.workdir, p).ok())
    };
    match tool {
        "write_file" | "edit_file" => path().map_or(Reach::Nothing, Reach::One),
        "read_file" | "grep" | "list_dir" | "diff_since" | "finish" | "web_search"
        | "web_fetch" | "git_status" | "git_diff" | "git_log" | "git_show" => Reach::Nothing,
        name if name.starts_with("re_") => Reach::Nothing,
        _ => Reach::Anything,
    }
}

impl StepHistory {
    /// Runs a tool call and keeps what it changed.
    pub(crate) fn around(
        &self,
        ctx: &ToolContext,
        tool: &str,
        args: &Value,
        call: impl FnOnce() -> ToolResult,
    ) -> ToolResult {
        let Some((lane, step)) = current_step(ctx) else {
            return call();
        };
        let reach = reach(ctx, tool, args);
        {
            let mut state = self.lock();
            state.begin(ctx, lane, step, self.keep_total);
            if let Reach::One(path) = &reach {
                state.look_at(path, step, self.keep_total);
            }
        }
        let result = call();
        let mut state = self.lock();
        match &reach {
            Reach::Nothing => {}
            Reach::One(path) => state.look_at(path, step, self.keep_total),
            Reach::Anything => state.look_around(ctx, step, self.keep_total),
        }
        state.end(lane, step);
        result
    }

    /// Keeps the text of a file that was just read, so a file the working directory's
    /// watch leaves out can be compared with it later.
    pub(crate) fn note_read(&self, ctx: &ToolContext, path: &Path) {
        if let Some((_, step)) = current_step(ctx) {
            let mut state = self.lock();
            if state.started {
                state.look_at(path, step, self.keep_total);
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What changed in one file since the start of step `since`.
    pub(crate) fn file_since(
        &self,
        ctx: &ToolContext,
        path: &Path,
        requested: &str,
        since: usize,
        max_chars: usize,
    ) -> Result<String, ToolFailure> {
        let (lane, step) = current_step(ctx).ok_or_else(no_steps)?;
        let since = check_step(since, step)?;
        let mut state = self.lock();
        state.begin(ctx, lane, step, self.keep_total);
        let key = file_key(path);
        if state.files.contains_key(&key) {
            state.look_at(path, step, self.keep_total);
        } else {
            // It may have been made since the last look.
            state.look_around(ctx, step, self.keep_total);
        }
        let base = state.base(lane, since);
        let Some(file) = state.files.get(&key) else {
            return Err(if path.exists() {
                ToolFailure::new(
                    "NoEarlierText",
                    format!(
                        "no earlier text of `{requested}` is kept: it was not read before in this session"
                    ),
                    "read it without `since`, or the part you need with `lines`",
                )
            } else {
                ToolFailure::new(
                    "NotFound",
                    format!("could not read `{requested}`: there is no such file"),
                    "check the path; list_dir shows what a folder holds",
                )
            });
        };
        let (old, new) = file.between(base.tick);
        if new.body == Body::Missing {
            return Err(ToolFailure::new(
                "NotFound",
                format!(
                    "`{requested}` does not exist now{}",
                    if old.is_some_and(|v| v.body != Body::Missing) {
                        format!("; it was deleted since step {since}")
                    } else {
                        String::new()
                    }
                ),
                "check the path; diff_since names the files that were deleted",
            ));
        }
        let mut notes = base.note();
        let first = &file.versions[0];
        if old.is_none() && !file.walked && first.step > since {
            notes.push_str(&format!(
                "[`{requested}` was first read at step {}, so this shows changes since then]\n",
                first.step
            ));
        }
        match file.change(base.tick) {
            None => Ok(format!(
                "{notes}`{requested}` has not changed since step {since}: any of it you read then is still current."
            )),
            Some(change) => {
                let mut text = format!(
                    "{notes}`{requested}` since the start of step {since} ({}):\n",
                    change.summary
                );
                push_capped(&mut text, &change.text, max_chars, || {
                    "read the part you need with `lines`".into()
                });
                Ok(text)
            }
        }
    }

    /// What changed in the working directory since the start of step `since`.
    fn all_since(&self, ctx: &ToolContext, since: usize) -> Result<String, ToolFailure> {
        let (lane, step) = current_step(ctx).ok_or_else(no_steps)?;
        let since = check_step(since, step)?;
        let mut state = self.lock();
        state.begin(ctx, lane, step, self.keep_total);
        state.look_around(ctx, step, self.keep_total);
        let base = state.base(lane, since);
        let workdir = normalize_path(&ctx.workdir);
        let changes: Vec<(String, Change)> = state
            .files
            .values()
            .filter(|f| f.path.starts_with(&workdir) && !in_run_dir(ctx, &f.path))
            .filter_map(|f| {
                let change = f.change(base.tick)?;
                Some((shown_path(&ctx.workdir, &f.path), change))
            })
            .collect();
        let mut text = base.note();
        if state.too_many {
            text.push_str(&format!(
                "[the working directory has more than {WATCH_FILES} files; changes in the rest are not seen]\n"
            ));
        }
        if changes.is_empty() {
            text.push_str(&format!("no files changed since step {since}"));
            return Ok(text);
        }
        text.push_str(&format!(
            "{} changed since the start of step {since} (this is step {step}):\n",
            match changes.len() {
                1 => "1 file".to_string(),
                n => format!("{n} files"),
            }
        ));
        for (path, change) in changes.iter().take(LIST_FILES) {
            text.push_str(&format!("{path}: {}\n", change.summary));
        }
        if changes.len() > LIST_FILES {
            text.push_str(&format!("[and {} more]\n", changes.len() - LIST_FILES));
        }
        let mut left_out = 0;
        for (path, change) in changes.iter().filter(|(_, c)| !c.text.is_empty()) {
            let room = ctx.output_cap.saturating_sub(text.len());
            if room < 200 {
                left_out += 1;
                continue;
            }
            text.push_str(&format!("\n--- {path}\n"));
            push_capped(&mut text, &change.text, room, || {
                format!("read_file `{path}` with `since` {since} shows this file's changes alone")
            });
        }
        if left_out > 0 {
            text.push_str(&format!(
                "\n[the changes of {left_out} more files are not shown. read_file with `since` {since} shows one file's.]"
            ));
        }
        Ok(text)
    }
}

fn no_steps() -> ToolFailure {
    ToolFailure::new(
        "StepsUnavailable",
        "this session keeps no steps, so there is nothing to compare with",
        "use git_diff, or read the file without `since`",
    )
}

fn check_step(since: usize, now: u32) -> Result<u32, ToolFailure> {
    u32::try_from(since)
        .ok()
        .filter(|s| *s <= now)
        .ok_or_else(|| {
            ToolFailure::invalid_argument(
                format!("step {since} has not happened yet: this is step {now}"),
                format!("give a step from 1 to {now}"),
            )
        })
}

/// Where a comparison starts.
struct Base {
    tick: u64,
    /// The first step seen, when the one asked for came before it.
    begins_at: Option<u32>,
}

impl Base {
    fn note(&self) -> String {
        self.begins_at.map_or(String::new(), |first| {
            format!(
                "[file history in this session begins at step {first}, so this shows changes since then]\n"
            )
        })
    }
}

impl State {
    /// Takes note of the step, after a first look at the files.
    fn begin(&mut self, ctx: &ToolContext, lane: Lane, step: u32, keep: usize) {
        if !self.started {
            self.started = true;
            self.look_around(ctx, step, keep);
        }
        // Everything an executor inside this process did is part of the run's own steps,
        // so the run's first step starts where the history does.
        let start = if lane.is_none() { 1 } else { self.tick };
        let tick = self.tick;
        let steps = self.lanes.entry(lane).or_insert_with(|| LaneSteps {
            start,
            ends: BTreeMap::new(),
        });
        steps.ends.entry(step).or_insert(tick);
    }

    fn end(&mut self, lane: Lane, step: u32) {
        let tick = self.tick;
        if let Some(steps) = self.lanes.get_mut(&lane) {
            steps.ends.insert(step, tick);
        }
    }

    /// The look that shows the files as they were when step `since` started: the last one
    /// of an earlier step.
    fn base(&self, lane: Lane, since: u32) -> Base {
        let Some(steps) = self.lanes.get(&lane) else {
            return Base {
                tick: 1,
                begins_at: None,
            };
        };
        let first = steps.ends.keys().next().copied().unwrap_or(since);
        Base {
            tick: steps
                .ends
                .range(..since)
                .next_back()
                .map_or(steps.start, |(_, tick)| *tick),
            begins_at: (since < first).then_some(first),
        }
    }

    /// Looks at every watched file for changes.
    fn look_around(&mut self, ctx: &ToolContext, step: u32, keep: usize) {
        self.tick += 1;
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let run_dir = ctx.run_dir.as_deref().map(normalize_path);
        self.too_many = false;
        let _ = walk_files(&normalize_path(&ctx.workdir), &mut |path, entry| {
            if run_dir.as_ref().is_some_and(|dir| path.starts_with(dir)) {
                return true;
            }
            if seen.len() >= WATCH_FILES {
                self.too_many = true;
                return false;
            }
            let key = file_key(path);
            if let Ok(meta) = entry.metadata() {
                self.look(&key, path, Some(&meta), step, keep);
                if let Some(file) = self.files.get_mut(&key) {
                    file.walked = true;
                }
            }
            seen.insert(key);
            true
        });
        // The files not met on the way: deleted, or in a place that is not walked.
        let rest: Vec<(String, PathBuf)> = self
            .files
            .iter()
            .filter(|(key, _)| !seen.contains(*key))
            .map(|(key, file)| (key.clone(), file.path.clone()))
            .collect();
        for (key, path) in rest {
            let meta = fs::metadata(&path).ok();
            self.look(&key, &path, meta.as_ref(), step, keep);
        }
    }

    /// Looks at one file for changes.
    fn look_at(&mut self, path: &Path, step: u32, keep: usize) {
        self.tick += 1;
        let meta = fs::metadata(path).ok();
        self.look(&file_key(path), path, meta.as_ref(), step, keep);
    }

    fn look(
        &mut self,
        key: &str,
        path: &Path,
        meta: Option<&fs::Metadata>,
        step: u32,
        keep: usize,
    ) {
        let last = self.files.get(key).and_then(|f| f.versions.last());
        let meta = meta.filter(|m| m.is_file());
        let (len, modified) = meta.map_or((0, 0), |m| (m.len(), modified_nanos(m)));
        if let Some(last) = last {
            let same = last.len == len && last.modified == modified;
            let done = match (&last.body, meta) {
                (Body::Missing, meta) => meta.is_none(),
                (_, None) => false,
                (Body::Text(_), _) => same && last.settled,
                // There is no text to compare, so reading it again would tell nothing.
                _ => same,
            };
            if done {
                return;
            }
        }
        // With no room left, the files of a very large folder are not even read.
        let no_room = last.is_none() && self.kept_bytes as u64 + len > keep as u64;
        // Read before the file is, so a write that lands meanwhile counts as too close.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let settled = modified != 0 && now.saturating_sub(modified) > RACY_NANOS;
        let body = match meta {
            None => Body::Missing,
            Some(_) if no_room => Body::NotKept,
            Some(_) => match load_text(path, KEEP_FILE_MAX) {
                Ok(Loaded::Text(text)) => Body::Text(text.into()),
                Ok(Loaded::Binary) => Body::Binary,
                Ok(Loaded::TooLarge) | Err(_) => Body::NotKept,
            },
        };
        let file = self
            .files
            .entry(key.to_string())
            .or_insert_with(|| Watched {
                path: path.to_path_buf(),
                walked: false,
                versions: Vec::new(),
            });
        if let Some(last) = file.versions.last_mut() {
            let same_stat = last.len == len && last.modified == modified;
            let unchanged = match (&last.body, &body) {
                (Body::Text(a), Body::Text(b)) => a == b,
                (Body::Missing, _) | (_, Body::Missing) => false,
                // Without the text to compare, the size and time have to do.
                _ => same_stat,
            };
            if unchanged {
                (last.len, last.modified, last.settled) = (len, modified, settled);
                return;
            }
        }
        let bytes = match &body {
            Body::Text(text) => text.len(),
            _ => 0,
        };
        file.versions.push(Version {
            tick: self.tick,
            step,
            len,
            modified,
            settled,
            body,
        });
        self.kept_bytes += bytes;
        if self.kept_bytes > keep {
            self.make_room(key, keep);
        }
    }

    /// Drops the oldest texts that newer ones replaced, and then the newest text of `key`,
    /// until what is kept fits.
    fn make_room(&mut self, key: &str, keep: usize) {
        let mut replaced: Vec<(u64, String, usize)> = self
            .files
            .iter()
            .flat_map(|(key, file)| {
                let old = file.versions.len().saturating_sub(1);
                file.versions[..old]
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| matches!(v.body, Body::Text(_)))
                    .map(|(i, v)| (v.tick, key.clone(), i))
            })
            .collect();
        replaced.sort();
        let newest = self.files.get(key).map_or(0, |f| f.versions.len() - 1);
        replaced.push((u64::MAX, key.to_string(), newest));
        for (_, key, index) in replaced {
            if self.kept_bytes <= keep {
                return;
            }
            if let Some(version) = self
                .files
                .get_mut(&key)
                .and_then(|f| f.versions.get_mut(index))
                && let Body::Text(text) = &version.body
            {
                self.kept_bytes -= text.len();
                version.body = Body::NotKept;
            }
        }
    }
}

impl Watched {
    /// The version at look `tick`, if the file was known by then, and the latest one.
    fn between(&self, tick: u64) -> (Option<&Version>, &Version) {
        let old = self.versions.iter().rev().find(|v| v.tick <= tick);
        (old, self.versions.last().expect("a file has a version"))
    }

    /// How the file differs from what it was at look `tick`, or None when it does not. A
    /// file not known by then is new when it was met on a look around, and otherwise is
    /// compared with the first text seen of it.
    fn change(&self, tick: u64) -> Option<Change> {
        let (old, new) = self.between(tick);
        let (was, was_tick) = match old {
            Some(version) => (&version.body, version.tick),
            None if self.walked => (&Body::Missing, 0),
            None => (&self.versions[0].body, self.versions[0].tick),
        };
        if was_tick == new.tick {
            return None;
        }
        let told = |summary: &str| {
            Some(Change {
                summary: summary.into(),
                text: String::new(),
            })
        };
        match (was, &new.body) {
            (Body::Missing, Body::Missing) => None,
            (_, Body::Missing) => told("deleted"),
            (Body::Missing, Body::Text(now)) => Some(Change {
                summary: format!("new, +{} lines", now.lines().count()),
                text: textdiff::unified("", now).map_or(String::new(), |d| d.text),
            }),
            (Body::Missing, _) => told(&format!("new, {} bytes", new.len)),
            (Body::Text(was), Body::Text(now)) => textdiff::unified(was, now).map(|diff| Change {
                summary: format!("+{} -{} lines", diff.added, diff.removed),
                text: diff.text,
            }),
            (_, Body::Binary) => told(&format!("changed, now a binary file of {} bytes", new.len)),
            _ => told("changed, but its earlier text is not kept, so the lines cannot be shown"),
        }
    }
}

struct Change {
    summary: String,
    /// The hunks, empty when there is nothing to show.
    text: String,
}

/// Adds as many whole lines of `body` as fit in `room` characters.
fn push_capped(text: &mut String, body: &str, room: usize, advice: impl Fn() -> String) {
    let mut used = 0;
    let mut lines = body.split_inclusive('\n');
    for line in lines.by_ref() {
        if used + line.len() > room {
            let more = 1 + lines.count();
            text.push_str(&format!(
                "[{more} more lines of this diff are not shown; {}]\n",
                advice()
            ));
            return;
        }
        used += line.len();
        text.push_str(line);
    }
}

fn in_run_dir(ctx: &ToolContext, path: &Path) -> bool {
    ctx.run_dir
        .as_deref()
        .is_some_and(|dir| path.starts_with(normalize_path(dir)))
}

/// One key for a file however its path is written. Windows ignores upper and lower case.
fn file_key(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/").to_lowercase()
    } else {
        text.into_owned()
    }
}

fn modified_nanos(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

/// The step being worked on, from the end of the run's event log.
fn current_step(ctx: &ToolContext) -> Option<(Lane, u32)> {
    let mut file = fs::File::open(ctx.run_dir.as_ref()?.join("events.jsonl")).ok()?;
    let len = file.metadata().ok()?.len();
    let mut take = 64 * 1024;
    loop {
        let from = len.saturating_sub(take);
        file.seek(SeekFrom::Start(from)).ok()?;
        let mut tail = Vec::new();
        (&mut file).take(take).read_to_end(&mut tail).ok()?;
        let mut lines: Vec<&[u8]> = tail.split(|b| *b == b'\n').collect();
        if from > 0 {
            // The first one starts before what was read.
            lines.remove(0);
        }
        if let Some(found) = lines.iter().rev().find_map(|line| step_of(line)) {
            return Some(found);
        }
        if from == 0 || take >= LOG_TAIL_MAX {
            return None;
        }
        take *= 4;
    }
}

/// The step of a reply, a call, or a result in the log. An executor's events in its
/// planner's log are wrapped in one that has its number.
fn step_of(line: &[u8]) -> Option<(Lane, u32)> {
    let mut event: Value = serde_json::from_slice(line).ok()?;
    let mut lane = None;
    if event["kind"] == "executor" {
        lane = Some(event["data"]["executor"].as_u64()?);
        event = event["data"].take();
    }
    if !["model_message", "tool_call", "tool_result"].contains(&event["kind"].as_str()?) {
        return None;
    }
    let step = u32::try_from(event["data"]["step"].as_u64()?).ok()?;
    Some((lane, step))
}

pub struct DiffSince;

impl Tool for DiffSince {
    fn name(&self) -> &'static str {
        "diff_since"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Show which files changed since a step of this run began, by edits or commands, with a diff of each.".into(),
            parameters: object_schema(
                json!({
                    "step": { "type": "integer" }
                }),
                &["step"],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        ToolResult::from_result(
            count_arg(args, "step")
                .and_then(|step| {
                    step.ok_or_else(|| {
                        ToolFailure::invalid_argument(
                            "missing argument `step`",
                            "set `step` to the step of this run to compare with, such as 1",
                        )
                    })
                })
                .and_then(|step| ctx.steps.all_since(ctx, step)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Toolbox;
    use std::io::Write;

    struct Run {
        dir: tempfile::TempDir,
        ctx: ToolContext,
        tools: Toolbox,
    }

    impl Run {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let work = dir.path().join("work");
            let run = dir.path().join("run");
            fs::create_dir_all(&work).unwrap();
            fs::create_dir_all(&run).unwrap();
            let mut ctx = ToolContext::new(&work);
            ctx.run_dir = Some(run);
            Self {
                dir,
                ctx,
                tools: Toolbox::standard(),
            }
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.ctx.workdir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn log(&self, event: Value) {
            let path = self.ctx.run_dir.as_ref().unwrap().join("events.jsonl");
            let mut log = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .unwrap();
            writeln!(log, "{event}").unwrap();
        }

        /// A call in `step`, which the log names first, as the supervisor does.
        fn at(&self, step: u32, tool: &str, args: Value) -> ToolResult {
            self.log(json!({"seq": 0, "at_ms": 0, "kind": "model_message", "data": {"step": step, "text": ""}}));
            self.log(json!({"seq": 1, "at_ms": 0, "kind": "memory", "data": {"step": 99}}));
            self.tools.call(&self.ctx, tool, &args.to_string())
        }

        fn ok(&self, step: u32, tool: &str, args: Value) -> String {
            let out = self.at(step, tool, args);
            assert!(out.ok, "{}", out.content);
            out.content
        }
    }

    fn long_file() -> String {
        (1..=3000)
            .map(|i| format!("local line_{i} = {i}\n"))
            .collect()
    }

    #[test]
    fn a_big_file_is_read_again_as_its_changes_only() {
        let run = Run::new();
        run.write("lua_bridge.cpp", &long_file());
        let whole = run.ok(1, "read_file", json!({"path": "lua_bridge.cpp"}));
        let same = run.ok(
            2,
            "read_file",
            json!({"path": "lua_bridge.cpp", "since": 1}),
        );
        assert_eq!(
            same,
            "`lua_bridge.cpp` has not changed since step 1: any of it you read then is still current."
        );
        run.ok(
            3,
            "edit_file",
            json!({"path": "lua_bridge.cpp", "old_text": "line_1500 = 1500\n", "new_text": "line_1500 = 7\n"}),
        );
        for step in 4..10 {
            let again = run.ok(
                step,
                "read_file",
                json!({"path": "lua_bridge.cpp", "since": 1}),
            );
            assert!(again.contains("+1 -1 lines"), "{again}");
            assert!(again.contains("-local line_1500 = 1500\n+local line_1500 = 7\n"));
            assert!(again.contains("@@ -1497,7 +1497,7 @@"));
            assert!(!again.contains("line_1400") && again.len() * 40 < whole.len());
        }
        // The step's own changes count, and later steps start after them.
        let own = run.ok(
            10,
            "read_file",
            json!({"path": "lua_bridge.cpp", "since": 3}),
        );
        assert!(own.contains("+local line_1500 = 7"));
        let after = run.ok(
            10,
            "read_file",
            json!({"path": "lua_bridge.cpp", "since": 4}),
        );
        assert!(after.contains("has not changed since step 4"), "{after}");
    }

    #[test]
    fn diff_since_shows_edits_commands_new_and_deleted_files() {
        let run = Run::new();
        run.write("a.txt", "one\ntwo\n");
        run.write("gone.txt", "bye\n");
        run.write("same.txt", "same\n");
        run.write("tool.bin", "\0\u{1}");
        assert_eq!(
            run.ok(1, "diff_since", json!({"step": 1})),
            "no files changed since step 1"
        );
        run.ok(
            2,
            "edit_file",
            json!({"path": "a.txt", "old_text": "two", "new_text": "2"}),
        );
        run.ok(
            3,
            "write_file",
            json!({"path": "sub/new.txt", "content": "fresh\n"}),
        );
        let ran = run.ok(
            4,
            "shell",
            json!({"command": if cfg!(windows) {
                "Remove-Item gone.txt; Set-Content -NoNewline -Encoding ascii a.txt \"one`n2`nthree`n\""
            } else {
                "rm gone.txt; printf 'one\\n2\\nthree\\n' > a.txt"
            }}),
        );
        assert!(!ran.contains("exit code 1"), "{ran}");
        let all = run.ok(5, "diff_since", json!({"step": 1}));
        assert_eq!(
            all,
            "3 files changed since the start of step 1 (this is step 5):\na.txt: +2 -1 lines\ngone.txt: deleted\nsub/new.txt: new, +1 lines\n\n--- a.txt\n@@ -1,2 +1,3 @@\n one\n-two\n+2\n+three\n\n--- sub/new.txt\n@@ -0,0 +1,1 @@\n+fresh\n"
        );
        let last = run.ok(5, "diff_since", json!({"step": 4}));
        assert!(
            last.contains("a.txt: +1 -0") && !last.contains("new.txt"),
            "{last}"
        );
        assert_eq!(
            run.ok(5, "diff_since", json!({"step": 5})),
            "no files changed since step 5"
        );
        // An edit that is taken back is no change.
        run.write("a.txt", "one\ntwo\n");
        let back = run.ok(6, "diff_since", json!({"step": 1}));
        assert!(!back.contains("a.txt:"), "{back}");
        // Changed by something other than a tool: it counts for the step that noticed it.
        run.write("same.txt", "SAME\n");
        let outside = run.ok(7, "diff_since", json!({"step": 7}));
        assert!(outside.contains("same.txt: +1 -1"), "{outside}");
    }

    #[test]
    fn steps_that_are_not_there_are_refused_or_explained() {
        let run = Run::new();
        run.write("a.txt", "one\n");
        // A resumed run's history starts where this process took over.
        run.ok(8, "read_file", json!({"path": "a.txt"}));
        run.ok(
            9,
            "write_file",
            json!({"path": "a.txt", "content": "two\n"}),
        );
        let early = run.ok(10, "diff_since", json!({"step": 2}));
        assert!(early.starts_with("[file history in this session begins at step 8"));
        assert!(early.contains("-one\n+two"), "{early}");
        for (args, why) in [
            (json!({"step": 11}), "has not happened yet"),
            (json!({"step": 0}), "`step`"),
            (json!({"step": "last"}), "`step`"),
            (json!({}), "missing argument `step`"),
        ] {
            let out = run.at(10, "diff_since", args.clone());
            assert!(!out.ok && out.content.contains(why), "{args}: {out:?}");
        }
        for (args, why) in [
            (json!({"path": "a.txt", "since": 0}), "`since`"),
            (json!({"path": "a.txt", "since": 11}), "has not happened"),
            (json!({"path": "nope.txt", "since": 9}), "nope.txt"),
            (
                json!({"path": "a.txt", "since": 9, "lines": "1-2"}),
                "on its own",
            ),
            (json!({"path": ".", "since": 9}), "diff_since"),
            (json!({"path": "../run/x", "since": 9}), "outside"),
        ] {
            let out = run.at(10, "read_file", args.clone());
            assert!(!out.ok && out.content.contains(why), "{args}: {out:?}");
        }
        // Without a run there are no steps.
        let ctx = ToolContext::new(&run.ctx.workdir);
        let out = run.tools.call(&ctx, "diff_since", r#"{"step": 1}"#);
        assert!(!out.ok && out.content.contains("keeps no steps"));
    }

    #[test]
    fn a_file_outside_the_watched_folders_is_compared_with_its_first_read() {
        let mut run = Run::new();
        let game = run.dir.path().join("game");
        fs::create_dir_all(&game).unwrap();
        let config = game.join("settings.ini");
        fs::write(&config, "fov=90\n").unwrap();
        run.ctx.game_dir = Some(game);
        let path = config.to_str().unwrap();
        let unread = run.at(1, "read_file", json!({"path": path, "since": 1}));
        assert!(!unread.ok && unread.content.contains("not read before"));
        run.ok(2, "read_file", json!({"path": path}));
        fs::write(&config, "fov=100\n").unwrap();
        let since = run.ok(3, "read_file", json!({"path": path, "since": 1}));
        assert!(
            since.contains("first read at step 2") && since.contains("-fov=90\n+fov=100"),
            "{since}"
        );
        assert_eq!(
            run.ok(3, "diff_since", json!({"step": 1})),
            "no files changed since step 1"
        );
    }

    #[test]
    fn an_executor_in_this_process_counts_its_own_steps() {
        let run = Run::new();
        run.write("a.txt", "one\n");
        run.ok(4, "read_file", json!({"path": "a.txt"}));
        let child = |step: u32, tool: &str, args: Value| {
            run.log(json!({"seq": 2, "at_ms": 0, "kind": "executor", "data": {"executor": 1, "kind": "model_message", "data": {"step": step}}}));
            let out = run.tools.call(&run.ctx, tool, &args.to_string());
            assert!(out.ok, "{}", out.content);
            out.content
        };
        child(
            1,
            "write_file",
            json!({"path": "a.txt", "content": "two\n"}),
        );
        child(2, "write_file", json!({"path": "b.txt", "content": "b\n"}));
        let own = child(3, "diff_since", json!({"step": 2}));
        assert!(own.contains("b.txt") && !own.contains("a.txt"), "{own}");
        // The planner handed the work out in its step 5, in which it called no tool here.
        let planner = run.ok(6, "diff_since", json!({"step": 5}));
        assert!(planner.starts_with("2 files changed"), "{planner}");
    }

    #[test]
    fn long_changes_are_cut_and_large_files_are_named_without_their_text() {
        let mut run = Run::new();
        run.ctx.output_cap = 2000;
        run.write("big.log", &"x".repeat(KEEP_FILE_MAX as usize + 1));
        run.ok(1, "read_file", json!({"path": "."}));
        run.write("big.log", &"y".repeat(KEEP_FILE_MAX as usize + 9));
        run.write("a.txt", &long_file());
        run.write("b.txt", &long_file());
        let all = run.ok(2, "diff_since", json!({"step": 1}));
        assert!(all.len() < 2600, "{}", all.len());
        assert!(all.contains("big.log: changed, but its earlier text is not kept"));
        assert!(all.contains("a.txt: new, +3000 lines"));
        assert!(
            all.contains("more lines of this diff are not shown") && all.contains("1 more files"),
            "{all}"
        );
    }

    #[test]
    fn old_texts_are_dropped_first_when_there_is_no_more_room() {
        let mut run = Run::new();
        run.ctx.steps.keep_total = 1000;
        run.write("a.txt", &"a".repeat(400));
        run.write("b.txt", &"b".repeat(400));
        run.write("c.txt", &"c".repeat(400));
        run.ok(1, "read_file", json!({"path": "a.txt"}));
        for step in 2..6 {
            let text = format!("{step}").repeat(400);
            run.ok(
                step,
                "write_file",
                json!({"path": "a.txt", "content": text}),
            );
        }
        let first = run.ok(6, "read_file", json!({"path": "a.txt", "since": 1}));
        assert!(first.contains("earlier text is not kept"), "{first}");
        let other = run.ok(6, "read_file", json!({"path": "b.txt", "since": 1}));
        assert!(other.contains("has not changed"));
        // The first look had no room for this one, so only that it changed is known.
        run.write("c.txt", "new");
        let last = run.ok(7, "read_file", json!({"path": "c.txt", "since": 1}));
        assert!(last.contains("earlier text is not kept"), "{last}");
        assert!(run.ctx.steps.lock().kept_bytes <= 1000);
    }
}
