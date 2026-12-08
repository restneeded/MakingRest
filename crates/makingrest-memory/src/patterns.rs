//! Recognizing a loop from the attempt ledger, and saying what to do about it.
//!
//! A stuck detector that only counts repeats tells the model "you are stuck". That is
//! true and useless. This module looks at what the ledger actually holds and names the
//! shape of the loop, because each shape has a different way out:
//!
//! * the same exact action over and over, which is what a refusal is for;
//! * different wording into the same failure, where the answer is a different approach,
//!   not a different phrasing;
//! * actions that all change nothing, where the window is probably not showing what the
//!   model thinks it is, and the answer is to look again;
//! * a check that has failed many times while nothing about the working tree or the
//!   screen has moved, where the answer is to change something or to stop.

use crate::attempts::{AttemptEntry, Ledger, RefusalKind};
use serde::{Deserialize, Serialize};
use std::fmt;

/// A shape of loop the ledger shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Pattern {
    /// One exact action, tried `tries` times, that never worked.
    SameAction {
        description: String,
        tries: u32,
        refusal: RefusalKind,
    },
    /// `approaches` different actions that all ended in the same failure.
    SameFailure {
        fingerprint: String,
        approaches: usize,
        /// A short description of each, oldest first.
        examples: Vec<String>,
    },
    /// `actions` different actions that all ran and changed nothing.
    NothingMoves {
        actions: usize,
        examples: Vec<String>,
    },
    /// The same failure again and again while nothing else changed.
    NoProgress {
        fingerprint: Option<String>,
        repeats: u32,
    },
}

impl Pattern {
    pub fn label(&self) -> &'static str {
        match self {
            Pattern::SameAction { .. } => "same_action",
            Pattern::SameFailure { .. } => "same_failure",
            Pattern::NothingMoves { .. } => "nothing_moves",
            Pattern::NoProgress { .. } => "no_progress",
        }
    }

    /// What the model should do about it, in one or two sentences.
    pub fn advice(&self) -> String {
        match self {
            Pattern::SameAction {
                description, tries, ..
            } => format!(
                "`{description}` has been tried {tries} times and has not worked. Do not run it again. Read the last output or take a screenshot, work out why it does not work, and change the thing that is causing it."
            ),
            Pattern::SameFailure {
                approaches,
                examples,
                ..
            } => format!(
                "{approaches} different attempts have all ended in the same failure. The wording is changing and the outcome is not, so this is not a matter of trying it slightly differently. Change the approach: a different tool, a different file, a different way of reaching the same end. What was tried: {}.",
                examples.join("; ")
            ),
            Pattern::NothingMoves { actions, examples } => format!(
                "{actions} different actions have all run and changed nothing. The window is probably not showing what you think it is: it may be covered, may have a dialog open, or may need focus. Take a screenshot and read the ui_tree before acting again. What was tried: {}.",
                examples.join("; ")
            ),
            Pattern::NoProgress { repeats, .. } => format!(
                "The same failure has come back {repeats} times and nothing about the working folder or the screen has changed. Something has to change before this can pass. If you cannot see what to change, say so and call finish with what blocked you rather than trying again."
            ),
        }
    }
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.advice())
    }
}

/// How many distinct approaches into one failure count as a loop.
pub const SAME_FAILURE_MIN: usize = 3;
/// How many distinct actions that changed nothing count as a loop.
pub const NOTHING_MOVES_MIN: usize = 3;
/// How many times one failure has to repeat with nothing moving to count as no progress.
pub const NO_PROGRESS_MIN: usize = 3;

fn short(description: &str) -> String {
    let flat = description.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= 90 {
        flat
    } else {
        format!("{}...", flat.chars().take(90).collect::<String>())
    }
}

/// What the ledger shows about the check the run is working on. `criterion` is the check
/// id, or 0 for a run with no checks. `unchanged_steps` is how long the working folder
/// and the screen have both been the same, from the stuck detector.
pub fn detect(ledger: &Ledger, criterion: u32, unchanged_steps: u32) -> Vec<Pattern> {
    let mut out = Vec::new();
    let entries: Vec<&AttemptEntry> = ledger
        .entries()
        .iter()
        .filter(|e| e.criterion == criterion || criterion == 0)
        .collect();

    // One exact action that never worked.
    for entry in &entries {
        if let Some(refusal) = entry.refusal() {
            out.push(Pattern::SameAction {
                description: entry.description.clone(),
                tries: entry.tries,
                refusal: refusal.kind,
            });
        }
    }

    // Different actions into the same failure.
    let mut by_fingerprint: Vec<(String, Vec<&AttemptEntry>)> = Vec::new();
    for entry in &entries {
        let Some(fp) = entry.fingerprint.as_deref() else {
            continue;
        };
        if entry.effects > 0 {
            continue;
        }
        match by_fingerprint.iter_mut().find(|(f, _)| f == fp) {
            Some((_, group)) => group.push(entry),
            None => by_fingerprint.push((fp.to_string(), vec![entry])),
        }
    }
    for (fingerprint, group) in &by_fingerprint {
        if group.len() >= SAME_FAILURE_MIN {
            out.push(Pattern::SameFailure {
                fingerprint: fingerprint.clone(),
                approaches: group.len(),
                examples: group
                    .iter()
                    .take(4)
                    .map(|e| short(&e.description))
                    .collect(),
            });
        }
    }

    // Actions that all changed nothing.
    let inert: Vec<&&AttemptEntry> = entries
        .iter()
        .filter(|e| e.no_effects > 0 && e.effects == 0)
        .collect();
    if inert.len() >= NOTHING_MOVES_MIN {
        out.push(Pattern::NothingMoves {
            actions: inert.len(),
            examples: inert
                .iter()
                .take(4)
                .map(|e| short(&e.description))
                .collect(),
        });
    }

    // The same failure again, with nothing moving in between.
    if unchanged_steps >= NO_PROGRESS_MIN as u32
        && let Some((fingerprint, group)) = by_fingerprint
            .iter()
            .max_by_key(|(_, group)| group.iter().map(|e| e.tries).sum::<u32>())
    {
        let repeats: u32 = group.iter().map(|e| e.tries).sum();
        if repeats >= NO_PROGRESS_MIN as u32 {
            out.push(Pattern::NoProgress {
                fingerprint: Some(fingerprint.clone()),
                repeats,
            });
        }
    }

    out
}

/// The advice for every pattern found, as text for the model. Empty when there is none.
pub fn advice(patterns: &[Pattern]) -> String {
    patterns
        .iter()
        .map(|p| format!("- {}", p.advice()))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attempts::Verdict;

    fn fail(l: &mut Ledger, key: &str, desc: &str, fp: &str, times: u32) {
        for step in 1..=times {
            l.note(key, desc, 1, step, Verdict::Failed, Some(fp), None, None);
        }
    }

    #[test]
    fn the_same_action_again_is_named_as_such() {
        let mut l = Ledger::new();
        fail(&mut l, "a", "shell: cargo build", "fp", 3);
        let found = detect(&l, 1, 0);
        assert_eq!(found.len(), 1);
        assert!(matches!(&found[0], Pattern::SameAction { tries: 3, .. }));
        assert_eq!(found[0].label(), "same_action");
        assert!(found[0].advice().contains("Do not run it again"));
    }

    #[test]
    fn different_wording_into_one_failure_is_a_different_problem() {
        let mut l = Ledger::new();
        fail(&mut l, "a", "shell: cargo build", "fp", 1);
        fail(&mut l, "b", "shell: cargo build --verbose", "fp", 1);
        fail(&mut l, "c", "shell: cargo build -p demo", "fp", 1);
        let found = detect(&l, 1, 0);
        let same = found
            .iter()
            .find(|p| matches!(p, Pattern::SameFailure { .. }))
            .expect("three approaches into one failure");
        let Pattern::SameFailure { approaches, .. } = same else {
            unreachable!()
        };
        assert_eq!(*approaches, 3);
        assert!(same.advice().contains("Change the approach"));
        // Two approaches is not yet a pattern.
        let mut two = Ledger::new();
        fail(&mut two, "a", "x", "fp", 1);
        fail(&mut two, "b", "y", "fp", 1);
        assert!(detect(&two, 1, 0).is_empty());
    }

    #[test]
    fn actions_that_change_nothing_point_at_the_window() {
        let mut l = Ledger::new();
        for (i, desc) in ["click (10, 10)", "click (20, 20)", "click Done"]
            .iter()
            .enumerate()
        {
            l.note(
                &format!("k{i}"),
                desc,
                1,
                i as u32 + 1,
                Verdict::NoEffect,
                Some("np"),
                None,
                None,
            );
        }
        let found = detect(&l, 1, 0);
        let inert = found
            .iter()
            .find(|p| matches!(p, Pattern::NothingMoves { .. }))
            .expect("nothing moves");
        assert!(inert.advice().contains("Take a screenshot"));
        assert!(inert.advice().contains("ui_tree"));
    }

    #[test]
    fn no_progress_needs_the_failure_to_repeat_while_nothing_moves() {
        let mut l = Ledger::new();
        fail(&mut l, "a", "shell: cargo test", "fp", 1);
        fail(&mut l, "b", "shell: cargo test -- --nocapture", "fp", 1);
        fail(&mut l, "c", "shell: cargo nextest", "fp", 1);
        // Three attempts into one failure, but the folder and screen kept changing.
        assert!(
            !detect(&l, 1, 0)
                .iter()
                .any(|p| matches!(p, Pattern::NoProgress { .. }))
        );
        // The same, with nothing having moved for five steps.
        let found = detect(&l, 1, 5);
        let stalled = found
            .iter()
            .find(|p| matches!(p, Pattern::NoProgress { .. }))
            .expect("no progress");
        assert!(stalled.advice().contains("Something has to change"));
    }

    #[test]
    fn patterns_are_scoped_to_the_check_they_belong_to() {
        let mut l = Ledger::new();
        for i in 0..3 {
            l.note(
                &format!("k{i}"),
                "click",
                2,
                i + 1,
                Verdict::NoEffect,
                Some("np"),
                None,
                None,
            );
        }
        assert!(detect(&l, 1, 0).is_empty(), "check 1 has nothing");
        assert!(!detect(&l, 2, 0).is_empty());
        // Criterion 0 means a run with no checks, where everything counts.
        assert!(!detect(&l, 0, 0).is_empty());
    }

    #[test]
    fn an_action_that_worked_is_not_a_pattern() {
        let mut l = Ledger::new();
        fail(&mut l, "a", "shell: cargo build", "fp", 2);
        l.note(
            "a",
            "shell: cargo build",
            1,
            3,
            Verdict::Worked,
            None,
            None,
            None,
        );
        assert!(detect(&l, 1, 0).is_empty());
        assert!(advice(&[]).is_empty());
    }
}
