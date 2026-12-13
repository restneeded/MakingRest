//! What the agent has tried and how it went: the per run ledger that stops a loop.
//!
//! A record in the store answers "what do we know about this failure". This answers the
//! question that matters while a run is stuck: "have we just tried this, and did it do
//! anything". The two are different, and the second one has to be answered fast and
//! exactly, because it is what turns the third identical attempt into a refusal instead
//! of another wasted step.
//!
//! Each attempt carries:
//!
//! * the exact action, by key, so an identical repeat can be recognized;
//! * the goal it was aimed at, so "what worked for this check" can be answered later;
//! * how it went: it failed, it ran and changed nothing, or it worked;
//! * how many times it has been tried and how many of those did anything.
//!
//! A repeat that has already failed is refused before it runs, with the reason and the
//! record to look at. A repeat that succeeded before is not refused; it is pointed at as
//! the thing that worked. Nothing here is deleted, so a resumed run and a later run can
//! both see the whole history.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

/// How many times an action may be tried without working before an identical repeat is
/// refused. Two identical failures in a row predict the third, so the third attempt is
/// the one refused.
pub const REPEAT_LIMIT: u32 = 2;
/// How many times an action may be tried and seen to change nothing before an identical
/// repeat is refused. A click that lands and does nothing is the most common way an
/// agent loops, and two of them in a row is enough to call it.
pub const NO_EFFECT_LIMIT: u32 = 2;
/// Most attempts kept in the ledger. The oldest are dropped first; records in the store
/// keep the full history.
pub const LEDGER_MAX: usize = 400;
/// Most characters of an attempt's description and error kept in the ledger. The ledger
/// is saved with the run state after every step, so a long command or error would be
/// written again and again; the key still tells attempts apart exactly.
pub const LEDGER_TEXT_MAX: usize = 300;

fn clip(text: &str) -> String {
    if text.chars().count() <= LEDGER_TEXT_MAX {
        text.to_string()
    } else {
        let mut cut: String = text.chars().take(LEDGER_TEXT_MAX).collect();
        cut.push('…');
        cut
    }
}

/// What happened when an action ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// It ran and changed something.
    Worked,
    /// It ran and changed nothing it should have changed.
    NoEffect,
    /// It failed, or was refused before it ran.
    Failed,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Worked => "worked",
            Verdict::NoEffect => "no_effect",
            Verdict::Failed => "failed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "worked" => Verdict::Worked,
            "no_effect" => Verdict::NoEffect,
            "failed" => Verdict::Failed,
            _ => return None,
        })
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One action the agent tried, with everything that has been learned about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptEntry {
    /// The exact action: a hash of the tool and its arguments.
    pub key: String,
    /// A readable description, such as `shell: cargo build`.
    pub description: String,
    /// The check or goal this was aimed at, 0 when the run has no checks.
    #[serde(default)]
    pub criterion: u32,
    /// The step of the first try.
    pub first_step: u32,
    /// The step of the most recent try.
    pub last_step: u32,
    pub tries: u32,
    /// How many of those tries changed something.
    pub effects: u32,
    /// How many of those tries failed or were refused.
    pub failures: u32,
    /// How many of those tries ran and changed nothing.
    pub no_effects: u32,
    /// The fingerprint of the failure it produced, when it produced one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// The memory record that holds the detail, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<u64>,
    /// The error text of the most recent failure, already redacted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl AttemptEntry {
    fn new(key: String, description: String, criterion: u32, step: u32) -> Self {
        Self {
            key,
            description,
            criterion,
            first_step: step,
            last_step: step,
            tries: 0,
            effects: 0,
            failures: 0,
            no_effects: 0,
            fingerprint: None,
            record: None,
            error: None,
        }
    }

    /// How the most recent try went.
    pub fn verdict(&self) -> Verdict {
        if self.no_effects > 0 && self.no_effects >= self.failures {
            Verdict::NoEffect
        } else if self.failures > 0 {
            Verdict::Failed
        } else {
            Verdict::Worked
        }
    }

    /// Whether an identical repeat of this action should be refused, and why.
    ///
    /// A repeat is refused once the same exact action has been tried `REPEAT_LIMIT` times
    /// and not once worked. `REPEAT_LIMIT` is 2, so the third identical attempt is the one
    /// refused: two identical failures in a row predict the third, and that step is better
    /// spent on something else.
    pub fn refusal(&self) -> Option<Refusal> {
        if self.effects > 0 || self.tries < REPEAT_LIMIT {
            return None;
        }
        let kind = if self.no_effects >= self.failures {
            RefusalKind::NoEffect
        } else {
            RefusalKind::RepeatedFailure
        };
        Some(Refusal {
            kind,
            tries: self.tries,
            steps: (self.first_step, self.last_step),
            fingerprint: self.fingerprint.clone(),
            record: self.record,
            error: self.error.clone(),
        })
    }
}

/// Why an identical repeat is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalKind {
    /// The action failed the same way every time.
    RepeatedFailure,
    /// The action ran and changed nothing, every time.
    NoEffect,
}

impl RefusalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RefusalKind::RepeatedFailure => "repeated_failure",
            RefusalKind::NoEffect => "no_effect",
        }
    }
}

impl fmt::Display for RefusalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The reason an identical repeat was refused, in enough detail for the model to act on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub kind: RefusalKind,
    pub tries: u32,
    /// The steps of the first and most recent try.
    pub steps: (u32, u32),
    pub fingerprint: Option<String>,
    pub record: Option<u64>,
    pub error: Option<String>,
}

impl Refusal {
    /// The message shown to the model in place of the action.
    pub fn message(&self, description: &str) -> String {
        let mut text = format!(
            "refused: `{}` has been tried {} times (steps {} to {}) and ",
            description, self.tries, self.steps.0, self.steps.1
        );
        text.push_str(match self.kind {
            RefusalKind::RepeatedFailure => "failed every time.",
            RefusalKind::NoEffect => "changed nothing every time.",
        });
        if let Some(error) = &self.error {
            let short: String = error.split_whitespace().collect::<Vec<_>>().join(" ");
            let short: String = short.chars().take(200).collect();
            text.push_str(&format!(" Last result: {short}"));
        }
        if let Some(record) = self.record {
            text.push_str(&format!(" See memory #{record}."));
        }
        text.push_str(" Try a clearly different approach, or look at the window or output again before repeating it.");
        text
    }
}

/// Everything the runtime has tried in this run, keyed by the exact action.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    entries: Vec<AttemptEntry>,
}

impl Ledger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[AttemptEntry] {
        &self.entries
    }

    pub fn get(&self, key: &str) -> Option<&AttemptEntry> {
        self.entries.iter().find(|e| e.key == key)
    }

    /// Records that an action ran, and how it went. `fingerprint` and `record` are filled
    /// in for a failure; `error` is the redacted text of what went wrong.
    #[allow(clippy::too_many_arguments)]
    pub fn note(
        &mut self,
        key: &str,
        description: &str,
        criterion: u32,
        step: u32,
        verdict: Verdict,
        fingerprint: Option<&str>,
        record: Option<u64>,
        error: Option<&str>,
    ) {
        let index = match self.entries.iter().position(|e| e.key == key) {
            Some(i) => i,
            None => {
                self.entries.push(AttemptEntry::new(
                    key.to_string(),
                    clip(description),
                    criterion,
                    step,
                ));
                self.entries.len() - 1
            }
        };
        let entry = &mut self.entries[index];
        entry.description = clip(description);
        entry.criterion = criterion;
        entry.last_step = step;
        entry.tries += 1;
        match verdict {
            Verdict::Worked => entry.effects += 1,
            Verdict::NoEffect => entry.no_effects += 1,
            Verdict::Failed => entry.failures += 1,
        }
        if verdict != Verdict::Worked {
            if let Some(fp) = fingerprint {
                entry.fingerprint = Some(fp.to_string());
            }
            if let Some(id) = record {
                entry.record = Some(id);
            }
            if let Some(text) = error {
                entry.error = Some(clip(text));
            }
        }
        // Keep the newest attempts when the ledger is full.
        if self.entries.len() > LEDGER_MAX {
            let over = self.entries.len() - LEDGER_MAX;
            self.entries.drain(..over);
        }
    }

    /// Whether an identical repeat of this exact action must be refused, and why.
    pub fn refusal(&self, key: &str) -> Option<Refusal> {
        self.get(key).and_then(AttemptEntry::refusal)
    }

    /// The attempts that reached the same end state, whatever the exact action was. This
    /// is what catches a loop where the wording changes every step but the failure does
    /// not: `cargo build --verbose` after `cargo build` fails the same way.
    pub fn same_fingerprint(&self, fingerprint: &str) -> Vec<&AttemptEntry> {
        self.entries
            .iter()
            .filter(|e| e.fingerprint.as_deref() == Some(fingerprint))
            .collect()
    }

    /// How many distinct actions have ended in this failure. Two or more means the agent
    /// is varying the wording rather than the approach.
    pub fn approaches_into(&self, fingerprint: &str) -> usize {
        self.same_fingerprint(fingerprint).len()
    }

    /// The attempts aimed at one check, newest first, with how each went.
    pub fn for_criterion(&self, criterion: u32) -> Vec<&AttemptEntry> {
        let mut out: Vec<&AttemptEntry> = self
            .entries
            .iter()
            .filter(|e| e.criterion == criterion)
            .collect();
        out.sort_by_key(|e| std::cmp::Reverse(e.last_step));
        out
    }

    /// The attempts that worked, for one check. A later run, or a fresh context, is told
    /// these first: they are the closest thing to a plan that has been shown to work.
    pub fn worked_for(&self, criterion: u32) -> Vec<&AttemptEntry> {
        self.for_criterion(criterion)
            .into_iter()
            .filter(|e| e.effects > 0)
            .collect()
    }

    /// The attempts that did not work, for one check: everything tried and not once
    /// successful.
    pub fn dead_ends_for(&self, criterion: u32) -> Vec<&AttemptEntry> {
        self.for_criterion(criterion)
            .into_iter()
            .filter(|e| e.effects == 0)
            .collect()
    }

    /// A one line summary per attempt, newest first, for the model to read.
    pub fn render(&self, criterion: Option<u32>, max: usize) -> String {
        let mut entries: Vec<&AttemptEntry> = match criterion {
            Some(c) => self.for_criterion(c),
            None => {
                let mut all: Vec<&AttemptEntry> = self.entries.iter().collect();
                all.sort_by_key(|e| std::cmp::Reverse(e.last_step));
                all
            }
        };
        entries.truncate(max);
        if entries.is_empty() {
            return "(nothing tried yet)".into();
        }
        entries
            .iter()
            .map(|e| {
                let how = if e.effects > 0 && e.failures == 0 && e.no_effects == 0 {
                    "worked".to_string()
                } else if e.effects > 0 {
                    format!("worked {} of {} times", e.effects, e.tries)
                } else if e.no_effects > 0 {
                    format!("changed nothing, {} of {} times", e.no_effects, e.tries)
                } else {
                    format!("failed {} of {} times", e.failures, e.tries)
                };
                format!("- step {}: {} ({how})", e.last_step, e.description)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Counts by exact action, for tests and for the stuck report.
    pub fn counts(&self) -> HashMap<&str, (u32, u32)> {
        self.entries
            .iter()
            .map(|e| (e.key.as_str(), (e.tries, e.effects)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger_with(key: &str, verdict: Verdict, times: u32) -> Ledger {
        let mut l = Ledger::new();
        for step in 1..=times {
            l.note(
                key,
                "shell: cargo build",
                1,
                step,
                verdict,
                Some("fp"),
                Some(7),
                Some("link.exe not found"),
            );
        }
        l
    }

    #[test]
    fn an_action_that_always_fails_is_refused_on_its_third_try() {
        let l = ledger_with("abc", Verdict::Failed, 2);
        let refusal = l.refusal("abc").expect("the third try is refused");
        assert_eq!(refusal.kind, RefusalKind::RepeatedFailure);
        assert_eq!(refusal.tries, 2);
        assert_eq!(refusal.steps, (1, 2));
        assert_eq!(refusal.record, Some(7));
        let message = refusal.message("shell: cargo build");
        assert!(
            message.contains("2 times") && message.contains("memory #7"),
            "{message}"
        );
        // A different action is never refused because of this one.
        assert!(l.refusal("def").is_none());
        // One try is not a loop.
        let once = ledger_with("abc", Verdict::Failed, 1);
        assert!(once.refusal("abc").is_none());
    }

    #[test]
    fn an_action_that_never_changes_anything_is_refused_too() {
        let l = ledger_with("click", Verdict::NoEffect, 2);
        let refusal = l.refusal("click").expect("refused");
        assert_eq!(refusal.kind, RefusalKind::NoEffect);
        assert!(refusal.message("click x").contains("changed nothing"));
    }

    #[test]
    fn an_action_that_worked_once_is_never_refused() {
        let mut l = Ledger::new();
        l.note(
            "k",
            "edit a.rs",
            1,
            1,
            Verdict::Failed,
            Some("fp"),
            None,
            None,
        );
        l.note(
            "k",
            "edit a.rs",
            1,
            2,
            Verdict::Failed,
            Some("fp"),
            None,
            None,
        );
        // Two failures would refuse a third try, but the third one works.
        l.note("k", "edit a.rs", 1, 3, Verdict::Worked, None, None, None);
        assert!(
            l.refusal("k").is_none(),
            "it worked, so repeating it is allowed"
        );
        l.note(
            "k",
            "edit a.rs",
            1,
            4,
            Verdict::Failed,
            Some("fp"),
            None,
            None,
        );
        l.note(
            "k",
            "edit a.rs",
            1,
            5,
            Verdict::Failed,
            Some("fp"),
            None,
            None,
        );
        assert!(l.refusal("k").is_none(), "one success keeps it allowed");
        assert_eq!(l.get("k").unwrap().tries, 5);
        assert_eq!(l.get("k").unwrap().effects, 1);
    }

    #[test]
    fn different_wording_into_the_same_failure_is_caught() {
        let mut l = Ledger::new();
        l.note(
            "a",
            "shell: cargo build",
            1,
            1,
            Verdict::Failed,
            Some("fp"),
            None,
            None,
        );
        l.note(
            "b",
            "shell: cargo build --verbose",
            1,
            2,
            Verdict::Failed,
            Some("fp"),
            None,
            None,
        );
        assert_eq!(l.approaches_into("fp"), 2);
        assert_eq!(l.same_fingerprint("fp").len(), 2);
        assert_eq!(l.approaches_into("other"), 0);
        // Each is still only tried once, so neither is refused on its own.
        assert!(l.refusal("a").is_none());
    }

    #[test]
    fn the_ledger_answers_what_worked_and_what_did_not_for_a_check() {
        let mut l = Ledger::new();
        l.note(
            "a",
            "edit a.rs",
            1,
            1,
            Verdict::Failed,
            Some("fp"),
            None,
            None,
        );
        l.note("b", "edit b.rs", 1, 2, Verdict::Worked, None, None, None);
        l.note(
            "c",
            "click Done",
            2,
            3,
            Verdict::NoEffect,
            Some("np"),
            None,
            None,
        );
        let worked: Vec<&str> = l
            .worked_for(1)
            .iter()
            .map(|e| e.description.as_str())
            .collect();
        assert_eq!(worked, ["edit b.rs"]);
        let dead: Vec<&str> = l
            .dead_ends_for(1)
            .iter()
            .map(|e| e.description.as_str())
            .collect();
        assert_eq!(dead, ["edit a.rs"]);
        // The click was for another check, so it does not show up under the first one.
        assert!(l.worked_for(2).is_empty());
        let rendered = l.render(Some(1), 10);
        assert!(rendered.contains("edit b.rs (worked)"), "{rendered}");
        assert!(
            rendered.contains("edit a.rs (failed 1 of 1 times)"),
            "{rendered}"
        );
        assert_eq!(l.render(Some(9), 10), "(nothing tried yet)");
    }

    #[test]
    fn a_full_ledger_keeps_the_newest_attempts() {
        let mut l = Ledger::new();
        for i in 0..(LEDGER_MAX as u32 + 10) {
            l.note(
                &format!("k{i}"),
                "x",
                1,
                i,
                Verdict::Failed,
                None,
                None,
                None,
            );
        }
        assert_eq!(l.len(), LEDGER_MAX);
        assert!(l.get("k0").is_none(), "the oldest went");
        assert!(l.get(&format!("k{}", LEDGER_MAX + 9)).is_some());
    }

    #[test]
    fn a_ledger_survives_being_saved_and_read_back() {
        let mut l = ledger_with("abc", Verdict::Failed, 3);
        l.note("def", "click Done", 2, 4, Verdict::Worked, None, None, None);
        let text = serde_json::to_string(&l).unwrap();
        let back: Ledger = serde_json::from_str(&text).unwrap();
        assert_eq!(back, l);
        assert_eq!(back.refusal("abc"), l.refusal("abc"));
        assert_eq!(Verdict::parse("no_effect"), Some(Verdict::NoEffect));
        assert_eq!(Verdict::parse("nonsense"), None);
    }
}
