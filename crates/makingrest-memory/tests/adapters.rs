//! Memory v2 phase 7: the optional embedding term and the retrieval tuning. The
//! `Embedder` trait is off by default and adds one relevance term when attached. See
//! "Retrieval and the injection budget" and phase 7 in docs/memory-v2.md.

use makingrest_memory::{
    Confidence, Embedder, FixOutcome, ManualClock, Origin, Query, RecordBody, RecordId, RecordKind,
    RecordMeta, RetrievalTuning, SCORE_FLOOR, Scope, Source, SqliteStore, cosine,
};
use std::collections::BTreeMap;
use std::sync::Arc;

const DAY: i64 = 86_400_000;
const PROJECT: &str = "p1";

fn fresh() -> SqliteStore {
    SqliteStore::in_memory()
        .unwrap()
        .with_clock(Arc::new(ManualClock::new(1_000 * DAY)))
}

fn body(scope: Scope, trigger: &str, action: &str) -> RecordBody {
    RecordBody {
        kind: RecordKind::Lesson,
        source: Source::Runtime,
        scope,
        platforms: vec![],
        fingerprint: None,
        context: trigger.into(),
        error: None,
        note: action.into(),
        attempted_fix: None,
        outcome: FixOutcome::Untried,
        evidence: vec![],
        linked: vec![],
        meta: RecordMeta::new(Origin::Note),
    }
}

fn add(store: &mut SqliteStore, scope: Scope, trigger: &str, action: &str) -> RecordId {
    store
        .record_with_confidence(body(scope, trigger, action), Confidence::new(0.7))
        .unwrap()
}

fn query(text: &str) -> Query {
    Query {
        text: text.into(),
        scope: Some(Scope::Project(PROJECT.into())),
        max_records: 5,
        max_tokens: 1_000,
        ..Query::default()
    }
}

/// A toy embedder: a vector of counts for a few words.
struct Words;

impl Embedder for Words {
    fn embed(&self, text: &str) -> Option<Vec<f32>> {
        let text = text.to_lowercase();
        Some(
            ["proxy", "network", "timeout", "seed"]
                .iter()
                .map(|w| text.matches(w).count() as f32)
                .collect(),
        )
    }
}

#[test]
fn the_embedder_is_off_by_default_and_only_adds_a_term_when_attached() {
    let mut store = fresh();
    let a = add(
        &mut store,
        Scope::Project(PROJECT.into()),
        "npm install hangs behind the proxy",
        "set the network timeout higher",
    );
    let b = add(
        &mut store,
        Scope::Project(PROJECT.into()),
        "npm install fails with a seed mismatch",
        "delete the lock file",
    );
    let q = query("npm install hangs on the proxy timeout");
    let off: Vec<(RecordId, f64)> = store
        .retrieve(&q)
        .unwrap()
        .iter()
        .map(|s| (s.record.id, s.score))
        .collect();
    assert_eq!(off.iter().map(|x| x.0).collect::<Vec<_>>(), vec![a, b]);

    store.set_embedder(Some(Arc::new(Words)));
    let on: BTreeMap<RecordId, f64> = store
        .retrieve(&q)
        .unwrap()
        .iter()
        .map(|s| (s.record.id, s.score))
        .collect();
    let off: BTreeMap<RecordId, f64> = off.into_iter().collect();
    // The record that shares the query's meaning gains; the other one gains nothing.
    assert!(on[&a] > off[&a], "{on:?} {off:?}");
    assert!((on[&b] - off[&b]).abs() < 1e-9, "{on:?} {off:?}");

    store.set_embedder(None);
    let back: BTreeMap<RecordId, f64> = store
        .retrieve(&q)
        .unwrap()
        .iter()
        .map(|s| (s.record.id, s.score))
        .collect();
    assert_eq!(back, off);
}

#[test]
fn cosine_is_bounded_and_safe_on_odd_input() {
    assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-9);
    assert_eq!(cosine(&[1.0, 0.0], &[0.0, 1.0]), 0.0);
    assert_eq!(cosine(&[1.0, 0.0], &[-1.0, 0.0]), 0.0);
    assert_eq!(cosine(&[], &[]), 0.0);
    assert_eq!(cosine(&[1.0], &[1.0, 2.0]), 0.0);
    assert_eq!(cosine(&[0.0, 0.0], &[1.0, 2.0]), 0.0);
}

#[test]
fn the_default_tuning_is_the_spec_constants() {
    let tuning = RetrievalTuning::default();
    assert_eq!(tuning.floor, SCORE_FLOOR);
    assert_eq!(fresh().tuning(), tuning);
}
