//! The reply the model is writing right now, so the run view can show it as it streams.
//!
//! While a reply streams in, the run keeps `<run folder>/draft.json` up to date, at most a
//! few times a second, and removes it when the reply is complete. The event log only gets
//! the finished reply; this file is for watching and is never read back by the run.

use crate::eventlog::now_ms;
use makingrest_models::LiveDelta;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How often the file is rewritten while a reply streams.
const WRITE_EVERY: Duration = Duration::from_millis(250);
/// The most of the thinking and of the text kept, in characters, counted from the end.
const TAIL_CHARS: usize = 4_000;

/// What `draft.json` holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftView {
    pub step: u32,
    /// The end of the reasoning so far.
    pub thinking: String,
    /// The end of the visible reply so far.
    pub text: String,
    /// The tools the reply has started to call, in order.
    pub tools: Vec<String>,
    /// How many characters of arguments the current tool call has so far. A large one is
    /// usually a file being written.
    pub tool_input_chars: usize,
    pub updated_ms: u64,
    /// Which handed off piece of work is writing, when an executor is. None for the
    /// run's own model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<u32>,
    /// The planner is answering an executor's question, rather than the executor writing
    /// its own step.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub consult: bool,
}

pub fn draft_path(run_dir: &Path) -> PathBuf {
    run_dir.join("draft.json")
}

/// Reads the reply being written, if one is.
pub fn read(run_dir: &Path) -> Option<DraftView> {
    let text = fs::read_to_string(draft_path(run_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Builds up one reply from its pieces and keeps the file in step with it.
#[derive(Debug)]
pub struct Draft {
    path: Option<PathBuf>,
    view: DraftView,
    written: Option<Instant>,
    dirty: bool,
}

impl Draft {
    /// A draft for `step`. With no run folder nothing is written.
    pub fn new(run_dir: Option<&Path>, step: u32) -> Self {
        Self {
            path: run_dir.map(draft_path),
            view: DraftView {
                step,
                ..DraftView::default()
            },
            written: None,
            dirty: false,
        }
    }

    /// Marks the draft as an executor's, for the run view.
    pub fn for_executor(mut self, executor: Option<u32>) -> Self {
        self.view.executor = executor;
        self
    }

    /// Marks the draft as the planner answering an executor.
    pub fn consulting(mut self) -> Self {
        self.view.consult = true;
        self
    }

    /// Starts over, for a new try after an error.
    pub fn restart(&mut self) {
        self.view = DraftView {
            step: self.view.step,
            executor: self.view.executor,
            consult: self.view.consult,
            ..DraftView::default()
        };
        self.dirty = true;
        self.write();
    }

    pub fn add(&mut self, delta: LiveDelta) {
        match delta {
            LiveDelta::Thinking(piece) => push_tail(&mut self.view.thinking, &piece),
            LiveDelta::Text(piece) => push_tail(&mut self.view.text, &piece),
            LiveDelta::ToolStart(name) => {
                self.view.tools.push(name);
                self.view.tool_input_chars = 0;
            }
            LiveDelta::ToolInput(piece) => self.view.tool_input_chars += piece.chars().count(),
        }
        self.dirty = true;
        if self.written.is_none_or(|at| at.elapsed() >= WRITE_EVERY) {
            self.write();
        }
    }

    pub fn view(&self) -> &DraftView {
        &self.view
    }

    fn write(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        if !self.dirty {
            return;
        }
        self.view.updated_ms = now_ms();
        let Ok(text) = serde_json::to_string(&self.view) else {
            return;
        };
        // Written aside and renamed, so a reader never sees half a file. Failing to
        // write only means the view shows less; the run goes on.
        let temp = path.with_extension("json.tmp");
        if fs::write(&temp, text).is_ok() && fs::rename(&temp, path).is_err() {
            let _ = fs::remove_file(&temp);
        }
        self.written = Some(Instant::now());
        self.dirty = false;
    }
}

impl Drop for Draft {
    /// The reply is complete or failed, so there is nothing left to watch.
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = fs::remove_file(path);
        }
    }
}

fn push_tail(text: &mut String, piece: &str) {
    text.push_str(piece);
    let count = text.chars().count();
    if count > TAIL_CHARS {
        let cut = text
            .char_indices()
            .nth(count - TAIL_CHARS)
            .map_or(0, |(i, _)| i);
        text.drain(..cut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_streaming_reply_is_written_for_the_view_and_removed_when_done() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut draft = Draft::new(Some(dir.path()), 7);
            draft.add(LiveDelta::Thinking("Look at the ".into()));
            // The first piece is written at once; the next ones wait for the interval.
            assert_eq!(read(dir.path()).unwrap().thinking, "Look at the ");
            draft.add(LiveDelta::Thinking("tests.".into()));
            draft.add(LiveDelta::Text("Running them.".into()));
            draft.add(LiveDelta::ToolStart("shell".into()));
            draft.add(LiveDelta::ToolInput("{\"command\":".into()));
            std::thread::sleep(WRITE_EVERY);
            draft.add(LiveDelta::ToolInput("\"cargo test\"}".into()));
            let view = read(dir.path()).unwrap();
            assert_eq!(view.step, 7);
            assert_eq!(view.thinking, "Look at the tests.");
            assert_eq!(view.text, "Running them.");
            assert_eq!(view.tools, ["shell"]);
            assert_eq!(view.tool_input_chars, 24);

            draft.restart();
            assert_eq!(read(dir.path()).unwrap().text, "");
        }
        assert!(read(dir.path()).is_none());
        assert!(!draft_path(dir.path()).exists());
    }

    #[test]
    fn only_the_end_of_a_long_reply_is_kept() {
        let mut draft = Draft::new(None, 1);
        draft.add(LiveDelta::Text("é".repeat(TAIL_CHARS)));
        draft.add(LiveDelta::Text("end".into()));
        let text = &draft.view().text;
        assert_eq!(text.chars().count(), TAIL_CHARS);
        assert!(text.ends_with("éend"));
    }
}
