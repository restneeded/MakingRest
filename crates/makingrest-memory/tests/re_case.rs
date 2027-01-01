//! Investigation cases: persistence, revisions, evidence links, and limits.

use makingrest_memory::{
    RE_CASE_CHANGES, RE_CASE_ITEMS, RE_CASE_LINKS, ReCase, ReCaseChange, ReCaseError, ReCaseStance,
    ReCaseStatus, ReEvidence, SqliteStore,
};
use std::sync::{Arc, Barrier};

const GAME: &str = "a3f1c0de00000000000000000000000000000000000000000000000000000001";
const OTHER: &str = "b4e2d1ef00000000000000000000000000000000000000000000000000000002";

fn evidence(store: &SqliteStore, target: &str, id: &str) {
    store
        .re_add_evidence(&ReEvidence {
            target_hash: target.into(),
            evidence_id: id.into(),
            tool: "re_inspect".into(),
            summary: "seen".into(),
            handle: None,
            run_id: None,
        })
        .unwrap();
}

fn hypothesis(id: &str) -> ReCaseChange<'_> {
    ReCaseChange::AddHypothesis { id, text: "text" }
}

fn link<'a>(id: &'a str, evidence: &'a str, stance: ReCaseStance) -> ReCaseChange<'a> {
    ReCaseChange::LinkEvidence {
        id,
        evidence,
        stance,
    }
}

fn invalid(result: Result<ReCase, ReCaseError>, part: &str) {
    match result {
        Err(ReCaseError::Invalid(why)) => assert!(why.contains(part), "{why}"),
        other => panic!("expected an invalid argument about {part}: {other:?}"),
    }
}

#[test]
fn a_case_survives_reopening_with_everything_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let store = SqliteStore::open(&path).unwrap();
    evidence(&store, GAME, "ev_aa");
    store
        .re_record_spill("rs_0123456789ab", "x.json", "re_search", Some(GAME), 10)
        .unwrap();
    store
        .re_record_spill("rs_0123456789ac", "y.json", "query", None, 10)
        .unwrap();
    let made = store
        .re_create_case(GAME, " who writes health ", Some("run-1"))
        .unwrap();
    assert!(made.case_id.starts_with("case_"));
    assert_eq!(
        (made.revision, made.title.as_str()),
        (1, "who writes health")
    );

    let action = "  re_decompile {\"address\": \"0x1010\"}\n";
    let changed = store
        .re_update_case(
            &made.case_id,
            1,
            &[
                hypothesis("h1"),
                ReCaseChange::AddCandidate {
                    id: "c1",
                    text: "take_damage at 0x1010",
                },
                link("h1", "ev_aa", ReCaseStance::Support),
                link("h1", "ev_aa", ReCaseStance::Refute),
                link("h1", "rs_0123456789ab", ReCaseStance::Refute),
                link("c1", "rs_0123456789ac", ReCaseStance::Refute),
                ReCaseChange::SetStatus {
                    id: "h1",
                    status: ReCaseStatus::Supported,
                },
                ReCaseChange::SetStatus {
                    id: "c1",
                    status: ReCaseStatus::Eliminated,
                },
                ReCaseChange::CompleteStage("triage"),
                ReCaseChange::SetNextAction(Some(action)),
            ],
            Some("run-2"),
        )
        .unwrap();
    assert_eq!(changed.revision, 2);
    drop(store);

    let store = SqliteStore::open(&path).unwrap();
    let case = store.re_case(&made.case_id).unwrap();
    assert_eq!(case, changed);
    assert_eq!(case.run_id.as_deref(), Some("run-2"));
    let (h1, c1) = (&case.document.hypotheses[0], &case.document.candidates[0]);
    assert_eq!(h1.status, ReCaseStatus::Supported);
    assert_eq!(h1.supports, ["ev_aa"]);
    assert_eq!(h1.refutes, ["ev_aa", "rs_0123456789ab"]);
    assert_eq!(c1.status, ReCaseStatus::Eliminated);
    assert_eq!(case.document.completed_stages, ["triage"]);
    assert_eq!(case.document.next_action.as_deref(), Some(action));

    // What already stands changes nothing, so no other writer is turned away for it.
    let same = store
        .re_update_case(
            &made.case_id,
            2,
            &[
                link("h1", "ev_aa", ReCaseStance::Support),
                ReCaseChange::CompleteStage("triage"),
            ],
            None,
        )
        .unwrap();
    assert_eq!(same, case);
}

#[test]
fn cases_and_their_evidence_stay_with_their_target() {
    let store = SqliteStore::in_memory().unwrap();
    evidence(&store, OTHER, "ev_other");
    evidence(&store, OTHER, "ev_both");
    evidence(&store, GAME, "ev_both");
    store
        .re_record_spill("rs_0123456789ab", "x.json", "re_search", Some(OTHER), 10)
        .unwrap();
    let first = store.re_create_case(GAME, "same title", None).unwrap();
    let second = store.re_create_case(GAME, "same title", None).unwrap();
    let other = store.re_create_case(OTHER, "same title", None).unwrap();
    assert_ne!(first.case_id, second.case_id);
    assert_eq!(store.re_cases_for(GAME, 10).unwrap().len(), 2);
    assert_eq!(store.re_cases_for(GAME, 1).unwrap().len(), 1);
    assert_eq!(store.re_cases_for(OTHER, 10).unwrap(), [other]);

    let id = first.case_id.as_str();
    store
        .re_update_case(id, 1, &[hypothesis("h")], None)
        .unwrap();
    for bad in ["ev_other", "rs_0123456789ab", "ev_none", "rs_000000000000"] {
        let result = store.re_update_case(
            id,
            2,
            &[
                hypothesis("rolled_back"),
                link("h", bad, ReCaseStance::Support),
            ],
            None,
        );
        assert!(
            matches!(result, Err(ReCaseError::UnknownEvidence(_))),
            "{bad}: {result:?}"
        );
    }
    // Nothing of a failed update is kept.
    let case = store.re_case(id).unwrap();
    assert_eq!((case.revision, case.document.hypotheses.len()), (2, 1));
    store
        .re_update_case(id, 2, &[link("h", "ev_both", ReCaseStance::Support)], None)
        .unwrap();
}

#[test]
fn a_stale_writer_and_unknown_ids_are_turned_away() {
    let store = SqliteStore::in_memory().unwrap();
    let id = store.re_create_case(GAME, "t", None).unwrap().case_id;
    store
        .re_update_case(&id, 1, &[hypothesis("h1")], None)
        .unwrap();
    for wrong in [0, 1, 3] {
        match store.re_update_case(&id, wrong, &[hypothesis("h2")], None) {
            Err(ReCaseError::Stale {
                expected, current, ..
            }) => assert_eq!((expected, current), (wrong, 2)),
            other => panic!("{other:?}"),
        }
    }
    assert!(matches!(
        store.re_case("case_none"),
        Err(ReCaseError::UnknownCase(_))
    ));
    assert!(matches!(
        store.re_update_case("case_none", 1, &[hypothesis("h")], None),
        Err(ReCaseError::UnknownCase(_))
    ));
    let missing = ReCaseChange::SetStatus {
        id: "h9",
        status: ReCaseStatus::Refuted,
    };
    assert!(matches!(
        store.re_update_case(&id, 2, &[missing], None),
        Err(ReCaseError::UnknownItem { .. })
    ));
    assert_eq!(store.re_case(&id).unwrap().document.hypotheses.len(), 1);
}

#[test]
fn one_of_two_parallel_writers_wins_each_revision() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.db");
    let id = SqliteStore::open(&path)
        .unwrap()
        .re_create_case(GAME, "race", None)
        .unwrap()
        .case_id;
    for round in 1..=12u64 {
        let barrier = Arc::new(Barrier::new(2));
        let writers: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|who| {
                let store = SqliteStore::open(&path).unwrap();
                let (barrier, id) = (barrier.clone(), id.clone());
                std::thread::spawn(move || {
                    let item = format!("{who}{round}");
                    barrier.wait();
                    store.re_update_case(&id, round, &[hypothesis(&item)], None)
                })
            })
            .collect();
        let results: Vec<_> = writers.into_iter().map(|w| w.join().unwrap()).collect();
        let stale = |r: &Result<ReCase, ReCaseError>| matches!(r, Err(ReCaseError::Stale { .. }));
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "{results:?}"
        );
        assert_eq!(
            results.iter().filter(|r| stale(r)).count(),
            1,
            "{results:?}"
        );
    }
    let case = SqliteStore::open(&path).unwrap().re_case(&id).unwrap();
    assert_eq!((case.revision, case.document.hypotheses.len()), (13, 12));
}

#[test]
fn a_case_is_bounded() {
    let store = SqliteStore::in_memory().unwrap();
    let id = store.re_create_case(GAME, "t", None).unwrap().case_id;
    invalid(store.re_create_case(GAME, "  ", None), "title is empty");
    invalid(store.re_create_case(GAME, &"x".repeat(201), None), "title");
    let long = "x".repeat(20_000);
    for (bad, part) in [
        (hypothesis("has space"), "item id"),
        (hypothesis(""), "item id"),
        (hypothesis(&long), "item id"),
        (
            ReCaseChange::AddCandidate {
                id: "c",
                text: &long,
            },
            "item text",
        ),
        (ReCaseChange::CompleteStage(&long), "stage"),
        (ReCaseChange::SetNextAction(Some(&long)), "next_action"),
    ] {
        invalid(store.re_update_case(&id, 1, &[bad], None), part);
    }
    invalid(store.re_update_case(&id, 1, &[], None), "changes");
    let many = vec![ReCaseChange::SetNextAction(None); RE_CASE_CHANGES + 1];
    invalid(store.re_update_case(&id, 1, &many, None), "changes");

    let mut revision = 1;
    let mut update = |change: ReCaseChange<'_>| {
        let case = store.re_update_case(&id, revision, &[change], None)?;
        revision = case.revision;
        Ok(case)
    };
    for i in 0..RE_CASE_ITEMS {
        update(hypothesis(&format!("h{i}"))).unwrap();
        update(ReCaseChange::AddCandidate {
            id: &format!("c{i}"),
            text: "t",
        })
        .unwrap();
        update(ReCaseChange::CompleteStage(&format!("s{i}"))).unwrap();
    }
    invalid(update(hypothesis("more")), "hypotheses");
    invalid(
        update(ReCaseChange::AddCandidate {
            id: "more",
            text: "t",
        }),
        "candidates",
    );
    invalid(update(ReCaseChange::CompleteStage("more")), "stages");

    for i in 0..=RE_CASE_LINKS {
        evidence(&store, GAME, &format!("ev_{i}"));
    }
    for i in 0..RE_CASE_LINKS {
        let stance = if i % 2 == 0 {
            ReCaseStance::Support
        } else {
            ReCaseStance::Refute
        };
        update(link("h0", &format!("ev_{i}"), stance)).unwrap();
    }
    let last = format!("ev_{RE_CASE_LINKS}");
    invalid(update(link("h0", &last, ReCaseStance::Support)), "links");
}

#[test]
fn ids_are_unique_and_statuses_fit_the_item() {
    let store = SqliteStore::in_memory().unwrap();
    let id = store.re_create_case(GAME, "t", None).unwrap().case_id;
    let candidate = |id| ReCaseChange::AddCandidate { id, text: "t" };
    store
        .re_update_case(&id, 1, &[hypothesis("h"), candidate("c")], None)
        .unwrap();
    invalid(
        store.re_update_case(&id, 2, &[candidate("h")], None),
        "already used",
    );
    for (item, status) in [
        ("h", ReCaseStatus::Eliminated),
        ("h", ReCaseStatus::Confirmed),
        ("c", ReCaseStatus::Supported),
        ("c", ReCaseStatus::Refuted),
    ] {
        let change = ReCaseChange::SetStatus { id: item, status };
        invalid(
            store.re_update_case(&id, 2, &[change], None),
            "whose status",
        );
    }
}
