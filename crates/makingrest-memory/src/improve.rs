//! What the run learned, written back so the next run starts higher up.
//!
//! Every run ends with things in it that are worth more than a log line: checks that
//! went from failing to passing and what made them pass, failures that came back with
//! nothing working, and memory records whose advice was shown and helped or misled. This
//! module turns that into records and, where a change to the project itself is indicated,
//! into a proposal.
//!
//! A proposal is a concrete, reviewable change the runtime believes would help: a check
//! that has failed many times with nothing moving is usually a check that is asking for
//! something the goal cannot deliver, and a lesson that worked every time is worth making
//! easier to find. Proposals are never applied by the runtime. They are written to disk
//! next to the run and, with `--git-checkpoints`, offered as a commit. A person reads
//! them and decides.
//!
//! The rule that keeps this from being a way for a model to rewrite the project: the
//! runtime never edits a file, never changes a check, and never lowers a threshold on its
//! own. It writes down what it saw and what it suggests.

use crate::attempts::Ledger;
use crate::feedback::FeedbackMap;
use crate::{
    Evidence, FixOutcome, MemoryError, MemoryRecord, MemoryStore, Origin, RecordBody, RecordId,
    RecordKind, RecordMeta, Scope, Source, redact,
};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;

/// One thing the run learned that is worth keeping for the next run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Insight {
    /// A check went from failing to passing, and these attempts are what did it.
    CheckPassed {
        criterion: u32,
        description: String,
        /// What the runtime saw change between the failure and the pass.
        attempts: Vec<String>,
    },
    /// A check failed many times and nothing the agent tried changed anything.
    CheckNeverPassed {
        criterion: u32,
        description: String,
        /// How many different things were tried.
        approaches: usize,
        /// The distinct failures it produced.
        failures: Vec<String>,
    },
    /// A memory record was shown and its advice helped.
    AdviceHelped {
        record: u64,
        note: String,
        helped: u32,
    },
    /// A memory record was shown and the action failed anyway every time.
    AdviceMisled {
        record: u64,
        note: String,
        misled: u32,
    },
    /// The same action was tried many times and never worked.
    DeadEnd { description: String, tries: u32 },
}

impl Insight {
    pub fn label(&self) -> &'static str {
        match self {
            Insight::CheckPassed { .. } => "check_passed",
            Insight::CheckNeverPassed { .. } => "check_never_passed",
            Insight::AdviceHelped { .. } => "advice_helped",
            Insight::AdviceMisled { .. } => "advice_misled",
            Insight::DeadEnd { .. } => "dead_end",
        }
    }

    /// A one line statement of the insight, for the report and the log.
    pub fn summary(&self) -> String {
        match self {
            Insight::CheckPassed {
                criterion,
                description,
                attempts,
            } => format!(
                "check #{criterion} ({description}) passed after: {}",
                attempts.join("; ")
            ),
            Insight::CheckNeverPassed {
                criterion,
                description,
                approaches,
                ..
            } => format!(
                "check #{criterion} ({description}) never passed, across {approaches} different attempts"
            ),
            Insight::AdviceHelped {
                record,
                note,
                helped,
            } => format!("memory #{record} helped {helped} times: {note}"),
            Insight::AdviceMisled {
                record,
                note,
                misled,
            } => format!(
                "memory #{record} was shown {misled} times and the action failed each time: {note}"
            ),
            Insight::DeadEnd {
                description, tries, ..
            } => format!("`{description}` was tried {tries} times and never worked"),
        }
    }
}

impl fmt::Display for Insight {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.summary())
    }
}

/// A change to the project the runtime suggests, for a person to review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    /// A short title.
    pub title: String,
    /// Why the runtime believes this would help, with the evidence it has.
    pub reason: String,
    /// What to change, concretely enough to act on.
    pub change: String,
    /// Memory records that back it.
    pub records: Vec<u64>,
}

impl fmt::Display for Proposal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}\n  why: {}\n  change: {}",
            self.title, self.reason, self.change
        )
    }
}

/// Everything a run learned, gathered at the end.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Debrief {
    pub insights: Vec<Insight>,
    pub proposals: Vec<Proposal>,
    /// Memory records written or strengthened by the debrief.
    pub written: Vec<u64>,
}

impl Debrief {
    pub fn is_empty(&self) -> bool {
        self.insights.is_empty() && self.proposals.is_empty()
    }

    /// A report for a person, in plain lines.
    pub fn render(&self) -> String {
        let mut out = String::from("What this run learned:\n");
        if self.insights.is_empty() {
            out.push_str("- nothing new\n");
        }
        for insight in &self.insights {
            out.push_str(&format!("- {}\n", insight.summary()));
        }
        if !self.proposals.is_empty() {
            out.push_str("\nSuggested changes to this project, for you to review:\n");
            for proposal in &self.proposals {
                out.push_str(&format!("- {}\n", proposal.title));
                out.push_str(&format!("  why: {}\n", proposal.reason));
                out.push_str(&format!("  change: {}\n", proposal.change));
                if !proposal.records.is_empty() {
                    let ids: Vec<String> =
                        proposal.records.iter().map(|id| format!("#{id}")).collect();
                    out.push_str(&format!("  evidence: {}\n", ids.join(", ")));
                }
            }
        }
        out
    }
}

/// What the debrief is given: the checks and how they went, the ledger, and what memory
/// showed and whether it helped.
pub struct DebriefInput<'a> {
    pub run_id: &'a str,
    pub goal: &'a str,
    pub scope: Scope,
    /// (check id, description, whether it passed, how many times it failed).
    pub checks: &'a [(u32, String, bool, u32)],
    pub ledger: &'a Ledger,
    pub feedback: &'a FeedbackMap,
    pub records: &'a [MemoryRecord],
}

/// Reads the run and says what it learned. Nothing is written; `write_back` does that.
pub fn analyse(input: &DebriefInput<'_>) -> Debrief {
    let mut insights = Vec::new();
    let mut proposals = Vec::new();

    for (id, description, passed, failures) in input.checks {
        let worked = input.ledger.worked_for(*id);
        let dead = input.ledger.dead_ends_for(*id);
        if *passed && !worked.is_empty() {
            let attempts: Vec<String> = worked
                .iter()
                .map(|e| e.description.clone())
                .collect::<Vec<_>>()
                .dedup_preserving_order();
            insights.push(Insight::CheckPassed {
                criterion: *id,
                description: description.clone(),
                attempts,
            });
        }
        if !*passed && dead.len() >= 2 {
            let mut failures_seen: Vec<String> = Vec::new();
            for entry in &dead {
                if let Some(fp) = &entry.fingerprint
                    && !failures_seen.contains(fp)
                {
                    failures_seen.push(fp.clone());
                }
            }
            insights.push(Insight::CheckNeverPassed {
                criterion: *id,
                description: description.clone(),
                approaches: dead.len(),
                failures: failures_seen,
            });
            if *failures >= 5 {
                proposals.push(Proposal {
                    title: format!("Check #{id} may be asking for something this goal cannot deliver"),
                    reason: format!(
                        "It failed {failures} times across {} different attempts and none of them changed the outcome. Either the check is wrong for this goal, or the goal needs something outside the working folder.",
                        dead.len()
                    ),
                    change: format!(
                        "Read the check for #{id} (\"{description}\") and decide whether it is the right check. If it is, the goal needs a way to satisfy it; if it is not, change the check. Memory has the attempts that did not work."
                    ),
                    records: dead.iter().filter_map(|e| e.record).collect(),
                });
            }
        }
    }

    for (id, feedback) in input.feedback {
        let Some(record) = input.records.iter().find(|r| r.id.0 == *id) else {
            continue;
        };
        let note: String = record.body.note.chars().take(160).collect();
        if feedback.helped >= 2 {
            insights.push(Insight::AdviceHelped {
                record: *id,
                note: note.clone(),
                helped: feedback.helped,
            });
        }
        if feedback.misled >= 2 && feedback.helped == 0 {
            insights.push(Insight::AdviceMisled {
                record: *id,
                note: note.clone(),
                misled: feedback.misled,
            });
            proposals.push(Proposal {
                title: format!("Memory #{id} has not helped and should be looked at"),
                reason: format!(
                    "It was shown {} times and the action failed every time. It may be out of date, or it may be about a different situation.",
                    feedback.misled
                ),
                change: format!(
                    "Run `makingrest memory --id {id}` and decide whether it is still true. Retiring it stops it being shown; `makingrest memory --add` writes a better one."
                ),
                records: vec![*id],
            });
        }
    }

    for entry in input.ledger.entries() {
        if entry.effects == 0 && entry.tries >= 3 {
            insights.push(Insight::DeadEnd {
                description: entry.description.clone(),
                tries: entry.tries,
            });
        }
    }

    Debrief {
        insights,
        proposals,
        written: Vec::new(),
    }
}

/// Writes what the run learned into memory, so the next run is told it before it starts.
///
/// A check that passed is written as a lesson naming what made it pass. A check that
/// never passed is written as a failure record, so the next run is briefed about it
/// before it spends the same steps. Nothing is written twice: a record that already
/// exists for the same thing is left alone.
pub fn write_back<S: MemoryStore + ?Sized>(
    store: &mut S,
    input: &DebriefInput<'_>,
    debrief: &mut Debrief,
) -> Result<(), MemoryError> {
    for insight in debrief.insights.clone() {
        let (body, reason) = match &insight {
            Insight::CheckPassed {
                criterion,
                description,
                attempts,
            } => (
                RecordBody {
                    kind: RecordKind::Lesson,
                    source: Source::Runtime,
                    scope: input.scope.clone(),
                    platforms: vec![],
                    fingerprint: None,
                    context: format!("check #{criterion}: {description}"),
                    error: None,
                    note: redact(&format!(
                        "On goal \"{}\", check #{criterion} (\"{description}\") passed after: {}.",
                        input.goal,
                        attempts.join("; ")
                    ))
                    .as_str()
                    .to_string(),
                    attempted_fix: Some(redact(&attempts.join("\n")).as_str().to_string()),
                    outcome: FixOutcome::Worked,
                    evidence: vec![Evidence::Run(input.run_id.to_string())],
                    linked: vec![],
                    meta: RecordMeta::new(Origin::WinCheck),
                },
                format!("check #{criterion} passed"),
            ),
            Insight::CheckNeverPassed {
                criterion,
                description,
                approaches,
                failures,
            } => (
                RecordBody {
                    kind: RecordKind::Failure,
                    source: Source::Runtime,
                    scope: input.scope.clone(),
                    platforms: vec![],
                    fingerprint: None,
                    context: format!("check #{criterion}: {description}"),
                    error: None,
                    note: redact(&format!(
                        "On goal \"{}\", check #{criterion} (\"{description}\") did not pass in this run, across {approaches} different attempts. The failures seen were: {}.",
                        input.goal,
                        if failures.is_empty() {
                            "none recorded".to_string()
                        } else {
                            failures.join(", ")
                        }
                    ))
                    .as_str()
                    .to_string(),
                    attempted_fix: None,
                    outcome: FixOutcome::Untried,
                    evidence: vec![Evidence::Run(input.run_id.to_string())],
                    linked: vec![],
                    meta: RecordMeta::new(Origin::RuntimeFailure),
                },
                format!("check #{criterion} never passed"),
            ),
            // The other insights are about records that already exist, and about attempts
            // that the ledger and the failure records already hold.
            _ => continue,
        };
        // Nothing is written twice: the same context and kind in this scope is enough.
        let existing = store.query(&crate::Query {
            text: body.context.clone(),
            scope: Some(input.scope.clone()),
            kinds: vec![body.kind],
            max_tokens: usize::MAX,
            ..crate::Query::default()
        })?;
        if existing.iter().any(|r| r.body.context == body.context) {
            continue;
        }
        let id = store.record(body)?;
        debrief.written.push(id.0);
        let _ = reason;
    }
    Ok(())
}

/// Writes the debrief next to the run, so a person can read it without a database.
pub fn save(debrief: &Debrief, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(debrief)
        .map_err(|e| format!("could not write the debrief: {e}"))?;
    std::fs::write(path, json).map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// Keeps the first occurrence of each item, in order.
trait DedupKeepingOrder {
    fn dedup_preserving_order(self) -> Vec<String>;
}

impl DedupKeepingOrder for Vec<String> {
    fn dedup_preserving_order(self) -> Vec<String> {
        let mut out: Vec<String> = Vec::with_capacity(self.len());
        for item in self {
            if !out.contains(&item) {
                out.push(item);
            }
        }
        out
    }
}

/// The record ids a debrief wrote, for logging.
pub fn written_ids(debrief: &Debrief) -> Vec<RecordId> {
    debrief.written.iter().map(|id| RecordId(*id)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attempts::Verdict;
    use crate::feedback::Feedback;
    use crate::{Confidence, RecordStatus};

    fn scope() -> Scope {
        Scope::Project("demo".into())
    }

    fn record(id: u64, note: &str) -> MemoryRecord {
        MemoryRecord {
            id: RecordId(id),
            body: RecordBody {
                kind: RecordKind::Lesson,
                source: Source::Runtime,
                scope: scope(),
                platforms: vec![],
                fingerprint: None,
                context: "check #1: cargo test".into(),
                error: None,
                note: note.into(),
                attempted_fix: None,
                outcome: FixOutcome::Untried,
                evidence: vec![],
                linked: vec![],
                meta: crate::RecordMeta::new(crate::Origin::WinCheck),
            },
            confidence: Confidence::new(0.6),
            confirmations: 1,
            contradictions: 0,
            feedback: crate::Feedback::default(),
            status: RecordStatus::Active,
            superseded_by: None,
            created_at: std::time::UNIX_EPOCH,
            updated_at: std::time::UNIX_EPOCH,
            project_id: Some("demo".into()),
            game_id: None,
            target_hash: None,
            ckey: None,
            pinned: false,
            distinct_runs: 0,
            last_used_at: None,
            tokens: 0,
        }
    }

    fn ledger() -> Ledger {
        let mut l = Ledger::new();
        l.note(
            "a",
            "edit src/lib.rs",
            1,
            2,
            Verdict::Failed,
            Some("fp1"),
            Some(3),
            None,
        );
        l.note(
            "b",
            "edit src/main.rs",
            1,
            4,
            Verdict::Worked,
            None,
            None,
            None,
        );
        l.note(
            "c",
            "shell: cargo test",
            1,
            5,
            Verdict::Failed,
            Some("fp2"),
            Some(4),
            None,
        );
        l.note(
            "d",
            "shell: cargo test --release",
            1,
            6,
            Verdict::Failed,
            Some("fp2"),
            Some(5),
            None,
        );
        l
    }

    #[test]
    fn a_passing_check_becomes_a_lesson_naming_what_worked() {
        let checks = vec![(1u32, "cargo test".to_string(), true, 3u32)];
        let feedback = FeedbackMap::new();
        let input = DebriefInput {
            run_id: "run-1",
            goal: "make the tests pass",
            scope: scope(),
            checks: &checks,
            ledger: &ledger(),
            feedback: &feedback,
            records: &[],
        };
        let mut debrief = analyse(&input);
        let passed = debrief
            .insights
            .iter()
            .find(|i| matches!(i, Insight::CheckPassed { .. }))
            .expect("the passing check is an insight");
        let Insight::CheckPassed { attempts, .. } = passed else {
            unreachable!()
        };
        assert_eq!(attempts, &["edit src/main.rs".to_string()]);
        assert!(passed.summary().contains("passed after"));
        assert!(
            debrief.proposals.is_empty(),
            "a check that passed needs no change"
        );

        let mut store = crate::SqliteStore::in_memory().unwrap();
        write_back(&mut store, &input, &mut debrief).unwrap();
        assert_eq!(debrief.written.len(), 1);
        let written = store.get(RecordId(debrief.written[0])).unwrap();
        assert_eq!(written.body.kind, RecordKind::Lesson);
        assert!(
            written.body.note.contains("edit src/main.rs"),
            "{}",
            written.body.note
        );
        // Writing again does not duplicate it.
        let mut again = analyse(&input);
        write_back(&mut store, &input, &mut again).unwrap();
        assert!(again.written.is_empty());
    }

    #[test]
    fn a_check_that_never_passed_is_written_down_and_proposed_for_review() {
        let checks = vec![(1u32, "cargo clippy".to_string(), false, 7u32)];
        let feedback = FeedbackMap::new();
        let input = DebriefInput {
            run_id: "run-1",
            goal: "keep clippy clean",
            scope: scope(),
            checks: &checks,
            ledger: &ledger(),
            feedback: &feedback,
            records: &[],
        };
        let mut debrief = analyse(&input);
        assert!(
            debrief
                .insights
                .iter()
                .any(|i| matches!(i, Insight::CheckNeverPassed { approaches: 3, .. }))
        );
        assert_eq!(
            debrief.proposals.len(),
            1,
            "seven failures earns a proposal"
        );
        assert!(debrief.proposals[0].reason.contains("7 times"));
        assert!(!debrief.proposals[0].records.is_empty());

        let mut store = crate::SqliteStore::in_memory().unwrap();
        write_back(&mut store, &input, &mut debrief).unwrap();
        let written = store.get(RecordId(debrief.written[0])).unwrap();
        assert_eq!(written.body.kind, RecordKind::Failure);
        assert!(written.body.note.contains("did not pass"));
    }

    #[test]
    fn advice_that_kept_misleading_becomes_a_proposal_not_a_silent_change() {
        let checks = Vec::new();
        let mut feedback = FeedbackMap::new();
        feedback.insert(
            9,
            Feedback {
                shown: 3,
                helped: 0,
                misled: 3,
            },
        );
        let records = vec![record(9, "always run cargo clean first")];
        let input = DebriefInput {
            run_id: "run-1",
            goal: "build",
            scope: scope(),
            checks: &checks,
            ledger: &Ledger::new(),
            feedback: &feedback,
            records: &records,
        };
        let debrief = analyse(&input);
        assert!(
            debrief
                .insights
                .iter()
                .any(|i| matches!(i, Insight::AdviceMisled { record: 9, .. }))
        );
        assert_eq!(debrief.proposals.len(), 1);
        assert!(
            debrief.proposals[0]
                .change
                .contains("makingrest memory --id 9")
        );
        // A record that also helped is not proposed for retirement.
        let mut mixed = FeedbackMap::new();
        mixed.insert(
            9,
            Feedback {
                shown: 4,
                helped: 2,
                misled: 2,
            },
        );
        let input = DebriefInput {
            feedback: &mixed,
            ..input
        };
        let debrief = analyse(&input);
        assert!(debrief.proposals.is_empty());
        assert!(
            debrief
                .insights
                .iter()
                .any(|i| matches!(i, Insight::AdviceHelped { .. }))
        );
    }

    #[test]
    fn a_dead_end_is_reported_without_a_proposal() {
        let mut l = Ledger::new();
        for step in 1..=4 {
            l.note(
                "a",
                "click (10, 10)",
                0,
                step,
                Verdict::NoEffect,
                Some("np"),
                None,
                None,
            );
        }
        let checks = Vec::new();
        let feedback = FeedbackMap::new();
        let input = DebriefInput {
            run_id: "run-1",
            goal: "press the button",
            scope: scope(),
            checks: &checks,
            ledger: &l,
            feedback: &feedback,
            records: &[],
        };
        let debrief = analyse(&input);
        assert!(
            debrief
                .insights
                .iter()
                .any(|i| matches!(i, Insight::DeadEnd { tries: 4, .. }))
        );
        assert!(debrief.proposals.is_empty());
        let text = debrief.render();
        assert!(text.contains("What this run learned"), "{text}");
        assert!(text.contains("never worked"), "{text}");
    }

    #[test]
    fn a_debrief_survives_being_saved_and_read_back() {
        let checks = vec![(1u32, "cargo test".to_string(), true, 1u32)];
        let feedback = FeedbackMap::new();
        let input = DebriefInput {
            run_id: "run-1",
            goal: "make the tests pass",
            scope: scope(),
            checks: &checks,
            ledger: &ledger(),
            feedback: &feedback,
            records: &[],
        };
        let debrief = analyse(&input);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("debrief.json");
        save(&debrief, &path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let back: Debrief = serde_json::from_str(&text).unwrap();
        assert_eq!(back, debrief);
        assert!(Debrief::default().is_empty());
        assert!(written_ids(&debrief).is_empty());
    }
}
