//! Stuck detection and the escalation ladder from docs/design/memory.md.
//!
//! Stuck is something the runtime measures, not something the model reports. Three
//! signals, all configurable:
//!
//! * The same failure fingerprint shows up `repeat_count` times within `repeat_window`
//!   steps while working on the same check.
//! * No progress: neither the working tree hash nor, when the run can see the screen, the
//!   screen hash of the approved window has changed for `no_progress_steps` steps while a
//!   check is still open, and no step took a successful action it had not taken before
//!   (so reading and surveying count as progress).
//! * Too many steps on one check: more than twice the median of the checks already
//!   passed in this run (once at least two have passed, and never under half of
//!   `criterion_step_cap`), or `criterion_step_cap`.
//!
//! When a signal fires the runtime climbs one rung. After each rung the signals wait
//! `cooldown_steps` steps and start counting again, so every rung gets a fair chance
//! before the next one.

use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StuckConfig {
    pub repeat_count: usize,
    pub repeat_window: u32,
    pub no_progress_steps: u32,
    pub criterion_step_cap: u32,
    pub cooldown_steps: u32,
}

impl Default for StuckConfig {
    fn default() -> Self {
        Self {
            repeat_count: 3,
            repeat_window: 10,
            no_progress_steps: 5,
            criterion_step_cap: 100,
            cooldown_steps: 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StuckSignal {
    RepeatedFailure { fingerprint: String, count: usize },
    NoProgress { steps: u32 },
    TooManySteps { steps: u32, limit: u32 },
}

impl StuckSignal {
    /// The fingerprint behind the signal, when there is one.
    pub fn fingerprint(&self) -> Option<&str> {
        match self {
            StuckSignal::RepeatedFailure { fingerprint, .. } => Some(fingerprint),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            StuckSignal::RepeatedFailure { .. } => "repeated_failure",
            StuckSignal::NoProgress { .. } => "no_progress",
            StuckSignal::TooManySteps { .. } => "too_many_steps",
        }
    }
}

impl fmt::Display for StuckSignal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StuckSignal::RepeatedFailure { fingerprint, count } => {
                write!(
                    f,
                    "the same failure ({fingerprint}) happened {count} times in a short span"
                )
            }
            StuckSignal::NoProgress { steps } => {
                write!(
                    f,
                    "nothing in the working directory or on screen changed for {steps} steps"
                )
            }
            StuckSignal::TooManySteps { steps, limit } => {
                write!(
                    f,
                    "this check has taken {steps} steps, more than the limit of {limit}"
                )
            }
        }
    }
}

/// What the signals have seen. Saved with the run so a resume keeps counting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StuckState {
    /// (step, check id, fingerprint) for recent failures.
    failures: Vec<(u32, u32, String)>,
    unchanged_steps: u32,
    last_tree: Option<String>,
    #[serde(default)]
    last_screen: Option<String>,
    /// Steps spent since the last check passed.
    criterion_steps: u32,
    /// Steps each passed check took.
    verified_step_counts: Vec<u32>,
    /// No signal fires before this step.
    quiet_until: u32,
}

impl StuckState {
    pub fn note_failure(&mut self, step: u32, criterion: u32, fingerprint: &str) {
        self.failures
            .push((step, criterion, fingerprint.to_string()));
        if self.failures.len() > 64 {
            self.failures.remove(0);
        }
    }

    /// An action the runtime refused because it had already been tried and had not
    /// worked. It did not run, so it produces no new failure, but it is a sign the run is
    /// going round in circles and it counts toward the repeated failure signal.
    pub fn note_repeat(&mut self, step: u32, criterion: u32) {
        let Some(last) = self.failures.last().map(|(_, _, fp)| fp.clone()) else {
            return;
        };
        self.note_failure(step, criterion, &last);
    }

    /// Called once per step with the current working tree hash, the screen hash when the
    /// run can see the screen, and whether the step took a successful action it had not
    /// taken before. A step counts as unchanged only when both hashes match the previous
    /// step and it learned nothing new.
    pub fn note_step(&mut self, tree_hash: &str, screen_hash: Option<&str>, learned: bool) {
        self.criterion_steps += 1;
        let tree_same = self.last_tree.as_deref() == Some(tree_hash);
        let screen_same = screen_hash.is_none_or(|s| self.last_screen.as_deref() == Some(s));
        if tree_same && screen_same && !learned {
            self.unchanged_steps += 1;
        } else {
            self.unchanged_steps = 0;
        }
        self.last_tree = Some(tree_hash.to_string());
        if let Some(s) = screen_hash {
            self.last_screen = Some(s.to_string());
        }
    }

    /// A check passed: its step count joins the median and the counters start over.
    pub fn criterion_verified(&mut self) {
        self.verified_step_counts.push(self.criterion_steps);
        self.criterion_steps = 0;
        self.failures.clear();
        self.unchanged_steps = 0;
    }

    /// After a rung acts: clear the windows and stay quiet for a few steps.
    pub fn cool_down(&mut self, step: u32, config: &StuckConfig) {
        self.failures.clear();
        self.unchanged_steps = 0;
        self.quiet_until = step + config.cooldown_steps;
    }

    /// Steps allowed on one check before the third signal fires.
    pub fn step_limit(&self, config: &StuckConfig) -> u32 {
        if self.verified_step_counts.len() >= 2 {
            let mut counts = self.verified_step_counts.clone();
            counts.sort_unstable();
            let median = counts[counts.len() / 2];
            // Quick early checks would otherwise leave a hard one a handful of steps.
            (median * 2)
                .max(config.criterion_step_cap / 2)
                .max(1)
                .min(config.criterion_step_cap)
        } else {
            config.criterion_step_cap
        }
    }

    /// Steps spent since the last check passed.
    pub fn criterion_steps(&self) -> u32 {
        self.criterion_steps
    }

    /// How long the working folder and the screen have both been the same.
    pub fn unchanged_steps(&self) -> u32 {
        self.unchanged_steps
    }

    pub fn check(&self, step: u32, criterion: u32, config: &StuckConfig) -> Option<StuckSignal> {
        if step < self.quiet_until {
            return None;
        }
        let window_start = step.saturating_sub(config.repeat_window.saturating_sub(1));
        let recent: Vec<&String> = self
            .failures
            .iter()
            .filter(|(s, c, _)| *s >= window_start && *c == criterion)
            .map(|(_, _, fp)| fp)
            .collect();
        for fingerprint in &recent {
            let count = recent.iter().filter(|other| *other == fingerprint).count();
            if count >= config.repeat_count {
                return Some(StuckSignal::RepeatedFailure {
                    fingerprint: fingerprint.to_string(),
                    count,
                });
            }
        }
        if self.unchanged_steps >= config.no_progress_steps {
            return Some(StuckSignal::NoProgress {
                steps: self.unchanged_steps,
            });
        }
        let limit = self.step_limit(config);
        if self.criterion_steps > limit {
            return Some(StuckSignal::TooManySteps {
                steps: self.criterion_steps,
                limit,
            });
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rung {
    /// Ask memory about the repeating failure and the goal, and show the answer.
    Consult,
    /// Refuse identical repeats of approaches memory is confident do not work.
    Forbid,
    /// Ask the model for a clearly different approach.
    TryAnother,
    /// Drop the transcript and start over from a short brief.
    FreshContext,
    /// Return to the last git checkpoint, then start over from a short brief.
    Rollback,
    /// Ask the planner model what to do. Only an executor's run has a planner.
    AskPlanner,
    /// Stop and report to a person.
    Stop,
}

impl Rung {
    pub fn label(self) -> &'static str {
        match self {
            Rung::Consult => "consult",
            Rung::Forbid => "forbid",
            Rung::TryAnother => "try_another",
            Rung::FreshContext => "fresh_context",
            Rung::Rollback => "rollback",
            Rung::AskPlanner => "ask_planner",
            Rung::Stop => "stop",
        }
    }
}

/// The ladder in order. "Try another way" gets two attempts.
pub const LADDER: [Rung; 7] = [
    Rung::Consult,
    Rung::Forbid,
    Rung::TryAnother,
    Rung::TryAnother,
    Rung::FreshContext,
    Rung::Rollback,
    Rung::Stop,
];

/// The ladder of an executor's run. An executor has few steps, so its first rung checks
/// memory and asks the planner together. The planner knows the whole goal and can
/// re-plan, so after that the executor hands the problem back instead of restarting or
/// rolling back on its own.
pub const EXECUTOR_LADDER: [Rung; 4] =
    [Rung::AskPlanner, Rung::Forbid, Rung::TryAnother, Rung::Stop];

/// Where a run is on the ladder for the check it is working on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ladder {
    /// How many rungs have been taken.
    pub taken: usize,
    /// A fresh context restart happened and no check has passed since.
    pub fresh_context_open: bool,
}

impl Ladder {
    /// Takes the next rung. Once at the top it keeps answering `Stop`.
    pub fn climb(&mut self) -> Rung {
        self.climb_on(&LADDER)
    }

    /// Takes the next rung of `ladder`, which ends with `Stop`.
    pub fn climb_on(&mut self, ladder: &[Rung]) -> Rung {
        let rung = ladder[self.taken.min(ladder.len() - 1)];
        self.taken = (self.taken + 1).min(ladder.len());
        rung
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_repeats_in_the_window_fire() {
        let config = StuckConfig::default();
        let mut state = StuckState::default();
        state.note_failure(1, 1, "fp");
        state.note_failure(4, 1, "fp");
        assert_eq!(state.check(4, 1, &config), None);
        state.note_failure(15, 1, "fp");
        assert_eq!(
            state.check(15, 1, &config),
            None,
            "the first two are out of the window"
        );
        state.note_failure(16, 1, "fp");
        state.note_failure(17, 2, "fp");
        state.note_failure(18, 1, "fp");
        assert_eq!(
            state.check(18, 1, &config),
            Some(StuckSignal::RepeatedFailure {
                fingerprint: "fp".into(),
                count: 3
            })
        );
        state.cool_down(18, &config);
        assert_eq!(state.check(19, 1, &config), None);
    }

    #[test]
    fn no_progress_and_step_limits_fire() {
        let config = StuckConfig::default();
        let mut state = StuckState::default();
        state.note_step("a", None, false);
        for _ in 0..5 {
            state.note_step("a", None, false);
        }
        assert_eq!(
            state.check(6, 1, &config),
            Some(StuckSignal::NoProgress { steps: 5 })
        );

        let mut state = StuckState::default();
        for (steps, tree) in [(4, "x"), (6, "y")] {
            for n in 0..steps {
                state.note_step(&format!("{tree}{n}"), None, false);
            }
            state.criterion_verified();
        }
        // Twice the median is 12, but a check always gets half the cap.
        assert_eq!(state.step_limit(&config), 50);
        for n in 0..51 {
            state.note_step(&format!("z{n}"), None, false);
        }
        assert_eq!(
            state.check(70, 3, &config),
            Some(StuckSignal::TooManySteps {
                steps: 51,
                limit: 50
            })
        );

        // Checks that took longer raise the limit, up to the cap.
        let mut state = StuckState::default();
        for (steps, tree) in [(35, "x"), (40, "y")] {
            for n in 0..steps {
                state.note_step(&format!("{tree}{n}"), None, false);
            }
            state.criterion_verified();
        }
        assert_eq!(state.step_limit(&config), 80);
        for (steps, tree) in [(70, "p"), (90, "q")] {
            for n in 0..steps {
                state.note_step(&format!("{tree}{n}"), None, false);
            }
            state.criterion_verified();
        }
        assert_eq!(state.step_limit(&config), 100);
    }

    #[test]
    fn a_changing_screen_counts_as_progress() {
        let config = StuckConfig::default();
        let mut state = StuckState::default();
        for n in 0..8 {
            state.note_step("same tree", Some(&format!("screen {n}")), false);
        }
        assert_eq!(state.check(8, 1, &config), None);
        for _ in 0..6 {
            state.note_step("same tree", Some("still"), false);
        }
        assert_eq!(
            state.check(14, 1, &config),
            Some(StuckSignal::NoProgress { steps: 5 })
        );
    }

    #[test]
    fn reading_something_new_counts_as_progress() {
        let config = StuckConfig::default();
        let mut state = StuckState::default();
        // A read-only survey: nothing changes, but every step learns something new.
        for _ in 0..10 {
            state.note_step("same tree", None, true);
        }
        assert_eq!(state.check(10, 1, &config), None);
        // Going over the same ground again is not progress.
        for _ in 0..5 {
            state.note_step("same tree", None, false);
        }
        assert_eq!(
            state.check(15, 1, &config),
            Some(StuckSignal::NoProgress { steps: 5 })
        );
    }

    #[test]
    fn the_ladder_climbs_in_order_and_stops_at_the_top() {
        let mut ladder = Ladder::default();
        let rungs: Vec<Rung> = (0..9).map(|_| ladder.climb()).collect();
        assert_eq!(&rungs[..7], &LADDER);
        assert_eq!(rungs[7], Rung::Stop);
        ladder.reset();
        assert_eq!(ladder.climb(), Rung::Consult);

        let mut ladder = Ladder::default();
        let rungs: Vec<Rung> = (0..5).map(|_| ladder.climb_on(&EXECUTOR_LADDER)).collect();
        assert_eq!(&rungs[..4], &EXECUTOR_LADDER);
        assert_eq!(rungs[4], Rung::Stop);
    }
}
