//! Metrics that say whether memory is earning its place, computed from the store and from
//! facts the caller reads out of a run's event log. Nothing here calls a model.
//!
//! The definitions follow "Metrics and evals" in docs/memory-v2.md. Until the canonical
//! key exists (phase 1), a failure is matched to earlier records by fingerprint only.

use crate::{Fingerprint, MemoryError, RecordId, Scope, SqliteStore};
use std::collections::HashSet;

/// A failure seen in a run, with the records the model had been shown before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFailure {
    pub fingerprint: Fingerprint,
    /// Records injected earlier in the same run, in any phase.
    pub shown_before: Vec<RecordId>,
}

/// How often a run hit a failure memory already knew about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepeatStats {
    /// Distinct failure fingerprints in the run.
    pub distinct_failures: u32,
    /// Those that match a record written before the run started.
    pub repeats: u32,
    /// Repeats where a matching record had been shown before the failure.
    pub warned_repeats: u32,
}

impl RepeatStats {
    /// Repeats over distinct failures. None when the run had no failures.
    pub fn repeat_rate(&self) -> Option<f64> {
        (self.distinct_failures > 0).then_some(self.repeats as f64 / self.distinct_failures as f64)
    }

    /// The share of repeats that happened even though memory had warned about them.
    /// None when there were no repeats.
    pub fn warned_repeat_rate(&self) -> Option<f64> {
        (self.repeats > 0).then_some(self.warned_repeats as f64 / self.repeats as f64)
    }

    pub fn add(&mut self, other: RepeatStats) {
        self.distinct_failures += other.distinct_failures;
        self.repeats += other.repeats;
        self.warned_repeats += other.warned_repeats;
    }
}

/// Counts repeats for one run. `failures` is in log order. Only the first failure with
/// each fingerprint counts, with what had been shown before it.
pub fn repeat_stats(
    store: &SqliteStore,
    scope: &Scope,
    run_started_ms: i64,
    failures: &[RunFailure],
) -> Result<RepeatStats, MemoryError> {
    let mut seen = HashSet::new();
    let mut stats = RepeatStats::default();
    for failure in failures {
        if !seen.insert(failure.fingerprint.as_str().to_string()) {
            continue;
        }
        stats.distinct_failures += 1;
        let known = store.known_before(scope, &failure.fingerprint, run_started_ms)?;
        if known.is_empty() {
            continue;
        }
        stats.repeats += 1;
        if known.iter().any(|id| failure.shown_before.contains(id)) {
            stats.warned_repeats += 1;
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::{
        Evidence, FixOutcome, MemoryStore, PlatformTag, RecordBody, RecordKind, RedactedText,
        Source,
    };
    use std::sync::Arc;

    fn failure(scope: Scope, fp: &str) -> RecordBody {
        RecordBody {
            kind: RecordKind::Failure,
            source: Source::Runtime,
            scope,
            platforms: vec![PlatformTag::current()],
            fingerprint: Some(Fingerprint::from_normalized(fp)),
            context: "cargo build".into(),
            error: Some(RedactedText::from_redacted("boom")),
            note: "fails".into(),
            attempted_fix: None,
            outcome: FixOutcome::Untried,
            evidence: vec![Evidence::Run("run-1".into())],
            linked: vec![],
            meta: crate::RecordMeta::new(crate::Origin::RuntimeFailure),
        }
    }

    fn seen(fp: &str, shown: &[RecordId]) -> RunFailure {
        RunFailure {
            fingerprint: Fingerprint::from_normalized(fp),
            shown_before: shown.to_vec(),
        }
    }

    #[test]
    fn repeats_count_only_records_from_before_the_run_in_the_same_project() {
        let clock = ManualClock::new(1_000);
        let mut store = SqliteStore::in_memory()
            .unwrap()
            .with_clock(Arc::new(clock.clone()));
        let project = Scope::Project("demo".into());
        let old = store.record(failure(project.clone(), "fp:old")).unwrap();
        store
            .record(failure(Scope::Project("other".into()), "fp:elsewhere"))
            .unwrap();
        clock.set(5_000);
        store.record(failure(project.clone(), "fp:new")).unwrap();

        let failures = vec![
            seen("fp:old", &[]),
            seen("fp:old", &[old]),
            seen("fp:new", &[]),
            seen("fp:elsewhere", &[]),
        ];
        let stats = repeat_stats(&store, &project, 2_000, &failures).unwrap();
        assert_eq!(
            stats,
            RepeatStats {
                distinct_failures: 3,
                repeats: 1,
                warned_repeats: 0,
            }
        );
        assert_eq!(stats.repeat_rate(), Some(1.0 / 3.0));
        assert_eq!(stats.warned_repeat_rate(), Some(0.0));

        let warned = repeat_stats(&store, &project, 2_000, &[seen("fp:old", &[old])]).unwrap();
        assert_eq!(warned.warned_repeat_rate(), Some(1.0));
    }

    #[test]
    fn rates_are_none_without_failures_or_repeats() {
        let stats = RepeatStats::default();
        assert_eq!(stats.repeat_rate(), None);
        assert_eq!(stats.warned_repeat_rate(), None);
    }

    #[test]
    fn injections_round_trip_and_health_counts_by_scope() {
        let mut store = SqliteStore::in_memory().unwrap();
        let project = Scope::Project("demo".into());
        let a = store.record(failure(project.clone(), "fp:a")).unwrap();
        let b = store.record(failure(Scope::Global, "fp:b")).unwrap();
        store
            .log_injection("run-1", 3, crate::InjectionPhase::Step, &[(a, 20), (b, 7)])
            .unwrap();
        store
            .log_injection("run-2", 1, crate::InjectionPhase::Start, &[(a, 20)])
            .unwrap();
        let rows = store.injections_for_run("run-1").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].record, a);
        assert_eq!(rows[0].step, 3);
        assert_eq!(rows[0].phase, crate::InjectionPhase::Step);
        assert_eq!(rows[1].tokens, 7);
        assert_eq!(rows[1].followed, None);

        let all = store.health(None).unwrap();
        assert_eq!(all.total, 2);
        assert_eq!(all.active, 2);
        assert_eq!(all.by_scope.get("global"), Some(&1));
        let one = store.health(Some(&project)).unwrap();
        assert_eq!(one.total, 1);
    }

    #[test]
    fn only_the_newest_runs_keep_their_injection_rows() {
        let mut store = SqliteStore::in_memory().unwrap();
        let a = store
            .record(failure(Scope::Project("demo".into()), "fp:a"))
            .unwrap();
        let runs = crate::tidy::INJECTION_RUNS_KEPT + 5;
        for n in 0..runs {
            store
                .log_injection(
                    &format!("run-{n}"),
                    1,
                    crate::InjectionPhase::Step,
                    &[(a, 5)],
                )
                .unwrap();
        }
        store.compact_storage().unwrap();
        assert!(store.injections_for_run("run-0").unwrap().is_empty());
        assert!(store.injections_for_run("run-4").unwrap().is_empty());
        assert_eq!(store.injections_for_run("run-5").unwrap().len(), 1);
        assert_eq!(
            store
                .injections_for_run(&format!("run-{}", runs - 1))
                .unwrap()
                .len(),
            1
        );
    }
}
