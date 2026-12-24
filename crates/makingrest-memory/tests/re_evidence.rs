//! Reverse engineering evidence and crash records, keyed by target hash.

use makingrest_memory::{
    CrashSignature, FactOutcome, FixStatus, ManualClock, NewCrash, NewFact, ReEvidence, ReFact,
    ReFactKind, ReStatus, ReTarget, SqliteStore, normalize_key,
};
use std::sync::{Arc, Barrier};

const GAME: &str = "a3f1c0de00000000000000000000000000000000000000000000000000000001";
const OTHER: &str = "b4e2d1ef00000000000000000000000000000000000000000000000000000002";

fn target(hash: &str, path: &str) -> ReTarget {
    ReTarget {
        hash: hash.into(),
        path: path.into(),
        kind: "pe".into(),
        arch: Some("x86_64".into()),
        size: 4096,
    }
}

fn fact<'a>(kind: ReFactKind, key: &'a str, value: &'a str, status: ReStatus) -> NewFact<'a> {
    NewFact {
        target_hash: GAME,
        kind,
        key,
        value,
        status,
        evidence_id: None,
        run_id: Some("run-1"),
    }
}

#[test]
fn facts_are_deduplicated_by_target_kind_and_normalized_key() {
    let store = SqliteStore::in_memory().unwrap();
    store
        .re_upsert_target(&target(GAME, "C:\\Games\\game.exe"), Some("run-1"))
        .unwrap();
    let (id, first) = store
        .re_note_fact(&fact(
            ReFactKind::Symbol,
            "0x00401000",
            "sub_401000",
            ReStatus::Observed,
        ))
        .unwrap();
    assert_eq!(first, FactOutcome::Inserted);
    // The same address written another way is the same fact, and a stronger claim wins.
    let (same, second) = store
        .re_note_fact(&fact(
            ReFactKind::Symbol,
            "0x401000",
            "Player::Update",
            ReStatus::Inferred,
        ))
        .unwrap();
    assert_eq!((same, second), (id, FactOutcome::Updated));
    let (_, repeat) = store
        .re_note_fact(&fact(
            ReFactKind::Symbol,
            "0X401000",
            "Player::Update",
            ReStatus::Inferred,
        ))
        .unwrap();
    assert_eq!(repeat, FactOutcome::Kept);
    // The same key under another kind or target is a different fact.
    store
        .re_note_fact(&fact(
            ReFactKind::Offset,
            "0x401000",
            "entry",
            ReStatus::Observed,
        ))
        .unwrap();
    store
        .re_note_fact(&NewFact {
            target_hash: OTHER,
            ..fact(ReFactKind::Symbol, "0x401000", "main", ReStatus::Observed)
        })
        .unwrap();
    let symbols = store
        .re_facts(GAME, Some(ReFactKind::Symbol), None, 10)
        .unwrap();
    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0].value, "Player::Update");
    assert_eq!(symbols[0].key, "0x401000");
    assert_eq!(store.re_facts(GAME, None, None, 10).unwrap().len(), 2);
    assert_eq!(store.re_facts(OTHER, None, None, 10).unwrap().len(), 1);
    assert_eq!(normalize_key("  Player.HP  0x0010 "), "player.hp 0x10");
}

#[test]
fn a_confirmed_fact_keeps_its_value_until_refuted() {
    let store = SqliteStore::in_memory().unwrap();
    let layout = "+0x10 hp:f32, +0x18 pos:vec3";
    store
        .re_note_fact(&NewFact {
            evidence_id: Some("ev_aa"),
            ..fact(ReFactKind::Struct, "Player", layout, ReStatus::Confirmed)
        })
        .unwrap();
    let (_, weaker) = store
        .re_note_fact(&fact(
            ReFactKind::Struct,
            "player",
            "+0x14 hp:i32",
            ReStatus::Inferred,
        ))
        .unwrap();
    assert_eq!(weaker, FactOutcome::Kept);
    let kept = &store.re_facts(GAME, None, Some("hp"), 5).unwrap()[0];
    assert_eq!(kept.value, layout);
    assert_eq!(kept.evidence_id.as_deref(), Some("ev_aa"));
    let (_, refuted) = store
        .re_note_fact(&fact(
            ReFactKind::Struct,
            "Player",
            "hp is not at +0x10 in v1.2",
            ReStatus::Refuted,
        ))
        .unwrap();
    assert_eq!(refuted, FactOutcome::Updated);
    let now = &store.re_facts(GAME, None, None, 5).unwrap()[0];
    assert_eq!(now.status, ReStatus::Refuted);
    assert_eq!(now.evidence_id, None, "ev_aa supported the old claim");
    let first = &store.re_fact_history(now.id).unwrap()[0];
    assert_eq!(first.value, layout);
    assert_eq!(first.evidence_id.as_deref(), Some("ev_aa"));
}

#[test]
fn facts_sort_strongest_first_and_search_key_or_value() {
    let store = SqliteStore::in_memory().unwrap();
    store
        .re_note_fact(&fact(
            ReFactKind::Finding,
            "spawn",
            "enemies spawn every 3s",
            ReStatus::Observed,
        ))
        .unwrap();
    store
        .re_note_fact(&fact(
            ReFactKind::Symbol,
            "0x1400",
            "SpawnEnemy",
            ReStatus::Confirmed,
        ))
        .unwrap();
    store
        .re_note_fact(&fact(
            ReFactKind::Note,
            "old",
            "SpawnWave is dead code",
            ReStatus::Refuted,
        ))
        .unwrap();
    let all = store.re_facts(GAME, None, Some("spawn"), 10).unwrap();
    let statuses: Vec<ReStatus> = all.iter().map(|f| f.status).collect();
    assert_eq!(
        statuses,
        [ReStatus::Confirmed, ReStatus::Observed, ReStatus::Refuted]
    );
    assert!(
        all[0]
            .line()
            .starts_with("symbol 0x1400 = SpawnEnemy (confirmed")
    );
    assert_eq!(
        store
            .re_facts(GAME, None, Some("nothing"), 10)
            .unwrap()
            .len(),
        0
    );
}

#[test]
fn a_query_matches_the_words_of_a_dotted_key() {
    let store = SqliteStore::in_memory().unwrap();
    for (key, value, status) in [
        ("Player.health", "+0x10 f32", ReStatus::Observed),
        ("Player.health.max", "+0x14 f32", ReStatus::Confirmed),
        ("Player.ammo", "+0x18 i32", ReStatus::Confirmed),
        ("Player.old_health", "+0x1c f32", ReStatus::Refuted),
    ] {
        store
            .re_note_fact(&fact(ReFactKind::Offset, key, value, status))
            .unwrap();
    }
    let keys = |query: &str, limit: usize| -> Vec<String> {
        let found = store.re_facts(GAME, None, Some(query), limit).unwrap();
        found.into_iter().map(|fact| fact.key).collect()
    };
    let health = ["player.health.max", "player.health", "player.old_health"];
    for query in ["player health", "Health of the player", "player.health"] {
        assert_eq!(keys(query, 10), health, "{query}");
    }
    // The kind counts as a word too, so this finds more, after what matches all of it.
    assert_eq!(keys("player health offset", 2), health[..2]);
    // The limit cuts what matched, not what was read.
    assert_eq!(keys("ammo", 1), ["player.ammo"]);
    assert_eq!(keys("0x18", 10), ["player.ammo"]);
    // One word of two is not a match.
    assert!(keys("player mana", 10).is_empty());
}

#[test]
fn evidence_ids_are_indexed_once_per_target_and_found_from_any_target() {
    let store = SqliteStore::in_memory().unwrap();
    let ev = |target: &str, handle: Option<&str>| ReEvidence {
        target_hash: target.into(),
        evidence_id: "ev_0123".into(),
        tool: "procedure_pseudo_code".into(),
        summary: "Player::Update decompiled".into(),
        handle: handle.map(str::to_string),
        run_id: Some("run-1".into()),
    };
    assert!(store.re_add_evidence(&ev(GAME, None)).unwrap());
    assert!(!store.re_add_evidence(&ev(GAME, None)).unwrap());
    // A later sighting with a handle fills it in.
    assert!(
        !store
            .re_add_evidence(&ev(GAME, Some("rs_aaaaaaaaaaaa")))
            .unwrap()
    );
    assert!(store.re_add_evidence(&ev(OTHER, None)).unwrap());
    let found = store.re_find_evidence("ev_0123").unwrap().unwrap();
    assert_eq!(found.handle.as_deref(), Some("rs_aaaaaaaaaaaa"));
    assert_eq!(store.re_evidence_for(GAME, 10).unwrap().len(), 1);
    assert!(store.re_find_evidence("ev_none").unwrap().is_none());
    store
        .re_record_spill(
            "rs_aaaaaaaaaaaa",
            "C:\\run\\re\\rs_aaaaaaaaaaaa.json",
            "re_decompile",
            Some(GAME),
            90_000,
        )
        .unwrap();
    assert_eq!(
        store.re_spill_path("rs_aaaaaaaaaaaa").unwrap().as_deref(),
        Some("C:\\run\\re\\rs_aaaaaaaaaaaa.json")
    );
}

#[test]
fn crashes_are_counted_by_signature_and_keep_their_diagnosis() {
    let store = SqliteStore::in_memory().unwrap();
    let sig = CrashSignature {
        module: "C:\\Games\\Mods\\Plugin.DLL".into(),
        rva: 0x1a2b3c,
        exception_code: 0xc000_0005,
    };
    assert_eq!(sig.key(), "plugin.dll+0x1a2b3c:c0000005");
    let new = |dump: &'static str| NewCrash {
        signature: &sig,
        exception_name: "EXCEPTION_ACCESS_VIOLATION",
        target_hash: Some(GAME),
        dump_path: Some(dump),
        run_id: Some("run-1"),
    };
    let first = store.re_record_crash(&new("a.dmp")).unwrap();
    assert_eq!((first.count, first.fix_status), (1, FixStatus::Open));
    assert!(
        store
            .re_set_crash_diagnosis(
                &sig.key(),
                Some(GAME),
                Some("null Player* read at +0x10 after level unload"),
                FixStatus::Diagnosed
            )
            .unwrap()
    );
    let again = store.re_record_crash(&new("b.dmp")).unwrap();
    assert_eq!(again.id, first.id);
    assert_eq!(again.count, 2);
    assert_eq!(again.dump_path.as_deref(), Some("b.dmp"));
    assert_eq!(again.fix_status, FixStatus::Diagnosed);
    assert!(
        again
            .root_cause
            .as_deref()
            .unwrap()
            .contains("null Player*")
    );
    // Same place, another exception: another crash.
    let other = CrashSignature {
        exception_code: 0xc000_0409,
        ..sig.clone()
    };
    store
        .re_record_crash(&NewCrash {
            signature: &other,
            exception_name: "STATUS_STACK_BUFFER_OVERRUN",
            target_hash: Some(GAME),
            dump_path: None,
            run_id: None,
        })
        .unwrap();
    assert_eq!(store.re_crashes(Some(GAME), None, 10).unwrap().len(), 2);
    assert_eq!(
        store
            .re_crashes(None, Some("PLUGIN.dll"), 10)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        store.re_crashes(None, Some("other.dll"), 10).unwrap().len(),
        0
    );
    assert!(
        !store
            .re_set_crash_diagnosis("nope.dll+0x1:00000000", Some(GAME), None, FixStatus::Fixed)
            .unwrap()
    );
    let summary = store.re_target_summary(GAME).unwrap();
    assert_eq!((summary.crashes, summary.open_crashes), (2, 2));
}

#[test]
fn executors_sharing_the_file_see_each_others_findings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let planner = SqliteStore::open(&path).unwrap();
    let executor = SqliteStore::open(&path).unwrap();
    planner
        .re_upsert_target(&target(GAME, "game.exe"), Some("plan"))
        .unwrap();
    executor
        .re_note_fact(&NewFact {
            run_id: Some("exec-1"),
            ..fact(
                ReFactKind::Symbol,
                "0x2000",
                "Inventory::Add",
                ReStatus::Confirmed,
            )
        })
        .unwrap();
    let seen = planner.re_facts(GAME, None, None, 10).unwrap();
    assert_eq!(seen[0].value, "Inventory::Add");
    assert_eq!(seen[0].run_id.as_deref(), Some("exec-1"));
    drop((planner, executor));
    // And the next run, in a new process, still has them.
    let later = SqliteStore::open(&path).unwrap();
    assert_eq!(later.re_target_summary(GAME).unwrap().confirmed, 1);
}

#[test]
fn the_digest_lists_what_a_run_touched_and_nothing_otherwise() {
    let store = SqliteStore::in_memory().unwrap();
    assert!(store.re_digest_lines("run-1", None, 10).unwrap().is_empty());
    store
        .re_upsert_target(&target(GAME, "C:\\Games\\game.exe"), Some("run-1"))
        .unwrap();
    for i in 0..30 {
        let key = format!("0x{:x}", 0x1000 + i);
        let value = format!("fn_{i}");
        store
            .re_note_fact(&fact(ReFactKind::Symbol, &key, &value, ReStatus::Observed))
            .unwrap();
    }
    let lines = store.re_digest_lines("run-1", None, 8).unwrap();
    assert_eq!(lines.len(), 8);
    assert!(lines[0].starts_with("target game.exe sha256:a3f1c0de0000: 30 facts"));
    assert!(store.re_digest_lines("run-2", None, 8).unwrap().is_empty());
}

#[test]
fn the_digest_and_handles_put_the_newest_target_first() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(1_000));
    let store = SqliteStore::in_memory().unwrap().with_clock(clock.clone());
    let hashes = ["1a", "2b", "3c"].map(|byte| byte.repeat(32));
    for (i, hash) in hashes.iter().enumerate() {
        clock.advance(10);
        store
            .re_upsert_target(&target(hash, &format!("mod{i}.dll")), Some("run-1"))
            .unwrap();
        for n in 0..40 {
            store
                .re_note_fact(&NewFact {
                    target_hash: hash,
                    run_id: None,
                    ..fact(
                        ReFactKind::Offset,
                        &format!("m{i}.known{n}"),
                        "+0x1",
                        ReStatus::Confirmed,
                    )
                })
                .unwrap();
        }
        for (key, status) in [("found", ReStatus::Inferred), ("wrong", ReStatus::Refuted)] {
            store
                .re_note_fact(&NewFact {
                    target_hash: hash,
                    run_id: Some("run-1"),
                    ..fact(ReFactKind::Offset, &format!("m{i}.{key}"), "+0x2", status)
                })
                .unwrap();
        }
        let file = dir.path().join(format!("{i}.json"));
        std::fs::write(&file, "{}").unwrap();
        store
            .re_record_spill(
                &format!("rs_{i:012}"),
                &file.display().to_string(),
                &format!("re_decompile pseudocode fn{i}"),
                Some(hash),
                9_000,
            )
            .unwrap();
    }
    store
        .re_record_spill(
            "rs_ffffffffffff",
            "gone.json",
            "re_search",
            Some(&hashes[2]),
            1,
        )
        .unwrap();

    let lines = store.re_digest_lines("run-1", None, 8).unwrap();
    assert!(lines[0].starts_with("target mod2.dll"), "{lines:#?}");
    // What this run found comes before what was already known, and nothing refuted.
    assert!(lines[1].contains("m2.found"), "{lines:#?}");
    assert!(!lines.iter().any(|l| l.contains("wrong")), "{lines:#?}");
    // The older targets keep a line each.
    assert!(lines.iter().any(|l| l.starts_with("target mod1.dll")));
    assert!(lines.iter().any(|l| l.starts_with("target mod0.dll")));
    assert_eq!(lines.len(), 8);
    let active = store.re_digest_lines("run-1", Some(&hashes[0]), 8).unwrap();
    assert!(active[0].starts_with("target mod0.dll"), "{active:#?}");

    let handles = store.re_handle_lines("run-1", None, 10).unwrap();
    assert_eq!(
        handles[0],
        "rs_000000000002 re_decompile pseudocode fn2, 9 KB (mod2.dll)"
    );
    assert_eq!(handles.len(), 3, "a result whose file is gone is left out");
    assert_eq!(
        store.re_refuted_names("run-1", None, 2).unwrap(),
        ["offset m2.wrong (mod2.dll)", "offset m1.wrong (mod1.dll)"]
    );
    // Facts of a replaced build are not findings any more.
    store
        .re_mark_target_facts_stale(&hashes[2], "patched")
        .unwrap();
    let stale = store.re_digest_lines("run-1", None, 8).unwrap();
    assert!(!stale.iter().any(|l| l.contains("m2.")), "{stale:#?}");
}

#[test]
fn parallel_connections_cannot_weaken_or_duplicate_facts() {
    let dir = tempfile::tempdir().unwrap();
    for round in 0..12 {
        let path = dir.path().join(format!("race-{round}.db"));
        let confirmed_store = SqliteStore::open(&path).unwrap();
        let observed_store = SqliteStore::open(&path).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let confirmed_barrier = barrier.clone();
        let confirmed = std::thread::spawn(move || {
            confirmed_barrier.wait();
            confirmed_store.re_note_fact(&NewFact {
                target_hash: GAME,
                kind: ReFactKind::Symbol,
                key: "0x401000",
                value: "Player::Update",
                status: ReStatus::Confirmed,
                evidence_id: None,
                run_id: Some("confirmed-run"),
            })
        });
        let observed_barrier = barrier.clone();
        let observed = std::thread::spawn(move || {
            observed_barrier.wait();
            observed_store.re_note_fact(&NewFact {
                target_hash: GAME,
                kind: ReFactKind::Symbol,
                key: "0x00401000",
                value: "sub_401000",
                status: ReStatus::Observed,
                evidence_id: None,
                run_id: Some("observed-run"),
            })
        });
        confirmed.join().unwrap().unwrap();
        observed.join().unwrap().unwrap();

        let store = SqliteStore::open(&path).unwrap();
        let facts = store.re_facts(GAME, None, None, 10).unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].status, ReStatus::Confirmed);
        assert_eq!(facts[0].value, "Player::Update");
        // Observation provenance survives whichever connection wrote the current value.
        assert_eq!(store.re_facts_for_run("confirmed-run").unwrap().len(), 1);
        assert_eq!(store.re_facts_for_run("observed-run").unwrap().len(), 1);
    }
}

#[test]
fn fact_and_crash_provenance_survives_later_runs() {
    let store = SqliteStore::in_memory().unwrap();
    store
        .re_note_fact(&NewFact {
            run_id: Some("first-run"),
            ..fact(
                ReFactKind::Finding,
                "spawn",
                "first claim",
                ReStatus::Observed,
            )
        })
        .unwrap();
    store
        .re_note_fact(&NewFact {
            run_id: Some("second-run"),
            ..fact(
                ReFactKind::Finding,
                "spawn",
                "second claim",
                ReStatus::Inferred,
            )
        })
        .unwrap();
    assert_eq!(store.re_facts_for_run("first-run").unwrap().len(), 1);
    assert_eq!(store.re_facts_for_run("second-run").unwrap().len(), 1);

    let sig = CrashSignature {
        module: "game.dll".into(),
        rva: 0x1234,
        exception_code: 0xc000_0005,
    };
    for run in ["first-crash-run", "second-crash-run"] {
        store
            .re_record_crash(&NewCrash {
                signature: &sig,
                exception_name: "ACCESS_VIOLATION",
                target_hash: Some(GAME),
                dump_path: None,
                run_id: Some(run),
            })
            .unwrap();
    }
    assert_eq!(
        store.re_crashes_for_run("first-crash-run").unwrap().len(),
        1
    );
    assert_eq!(
        store.re_crashes_for_run("second-crash-run").unwrap().len(),
        1
    );
}

#[test]
fn identical_crash_signatures_on_different_builds_are_distinct() {
    let store = SqliteStore::in_memory().unwrap();
    let sig = CrashSignature {
        module: "game.dll".into(),
        rva: 0x1234,
        exception_code: 0xc000_0005,
    };
    let first = store
        .re_record_crash(&NewCrash {
            signature: &sig,
            exception_name: "ACCESS_VIOLATION",
            target_hash: Some(GAME),
            dump_path: None,
            run_id: Some("build-one"),
        })
        .unwrap();
    let second = store
        .re_record_crash(&NewCrash {
            signature: &sig,
            exception_name: "ACCESS_VIOLATION",
            target_hash: Some(OTHER),
            dump_path: None,
            run_id: Some("build-two"),
        })
        .unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(first.count, 1);
    assert_eq!(second.count, 1);
    assert_eq!(store.re_crashes(Some(GAME), None, 10).unwrap().len(), 1);
    assert_eq!(store.re_crashes(Some(OTHER), None, 10).unwrap().len(), 1);
    assert_eq!(
        store.re_crashes_for_run("build-one").unwrap()[0].id,
        first.id
    );
    assert_eq!(
        store.re_crashes_for_run("build-two").unwrap()[0].id,
        second.id
    );
}

fn claim<'a>(value: &'a str, status: ReStatus, evidence: Option<&'a str>) -> NewFact<'a> {
    NewFact {
        evidence_id: evidence,
        ..fact(ReFactKind::Offset, "Player.hp", value, status)
    }
}

fn only_fact(store: &SqliteStore) -> ReFact {
    let mut facts = store.re_facts(GAME, None, None, 10).unwrap();
    assert_eq!(facts.len(), 1);
    facts.remove(0)
}

#[test]
fn a_refuted_fact_needs_a_confirmation_with_new_evidence_to_return() {
    let store = SqliteStore::in_memory().unwrap();
    let note = |f: &NewFact<'_>| store.re_note_fact(f).unwrap();
    let (id, _) = note(&claim("+0x10", ReStatus::Confirmed, Some("ev_old")));
    note(&claim("+0x10", ReStatus::Refuted, Some("ev_refutes")));

    // Weaker claims are kept in the history, but do not undo the refutation.
    for status in [ReStatus::Observed, ReStatus::Inferred] {
        let (_, outcome) = note(&claim("+0x10", status, Some("ev_seen")));
        assert_eq!(outcome, FactOutcome::Kept);
        assert_eq!(only_fact(&store).status, ReStatus::Refuted);
    }
    // Neither does a confirmation without evidence, or with evidence the refutation
    // already answered. Those are conflicts.
    for evidence in [None, Some("ev_old"), Some("ev_refutes"), Some(" ")] {
        let (_, outcome) = note(&claim("+0x10", ReStatus::Confirmed, evidence));
        assert_eq!(outcome, FactOutcome::Conflict, "{evidence:?}");
        let now = only_fact(&store);
        assert_eq!(now.status, ReStatus::Refuted);
        assert_eq!(now.evidence_id.as_deref(), Some("ev_refutes"));
        assert!(now.conflict);
    }
    let (_, outcome) = note(&claim("+0x10", ReStatus::Confirmed, Some("ev_seen")));
    assert_eq!(outcome, FactOutcome::Updated);
    let now = only_fact(&store);
    assert_eq!(now.status, ReStatus::Confirmed);
    assert_eq!(now.evidence_id.as_deref(), Some("ev_seen"));
    assert!(!now.conflict, "the reversal settled it");
    let history = store.re_fact_history(id).unwrap();
    assert!(
        history
            .iter()
            .any(|r| r.status == ReStatus::Refuted && r.applied)
    );
    assert!(
        history
            .iter()
            .any(|r| r.status == ReStatus::Observed && !r.applied)
    );
}

#[test]
fn two_confirmed_values_keep_both_revisions_with_their_own_evidence() {
    let store = SqliteStore::in_memory().unwrap();
    let (id, _) = store
        .re_note_fact(&claim("+0x10", ReStatus::Confirmed, Some("ev_a")))
        .unwrap();
    let (same, outcome) = store
        .re_note_fact(&claim("+0x14", ReStatus::Confirmed, Some("ev_b")))
        .unwrap();
    assert_eq!((same, outcome), (id, FactOutcome::Conflict));
    let now = only_fact(&store);
    assert_eq!(now.value, "+0x14");
    assert_eq!(now.evidence_id.as_deref(), Some("ev_b"));
    assert!(now.conflict);
    assert!(now.line().ends_with("[conflict]"), "{}", now.line());

    let history = store.re_fact_history(id).unwrap();
    let kept: Vec<_> = history
        .iter()
        .map(|r| (r.value.as_str(), r.evidence_id.as_deref()))
        .collect();
    assert_eq!(kept, [("+0x10", Some("ev_a")), ("+0x14", Some("ev_b"))]);
    assert_eq!(history[0].conflicts_with, None);
    assert_eq!(history[1].conflicts_with, Some(history[0].id));

    // A person choosing a value settles the conflict; both revisions stay.
    assert!(store.re_set_fact_state(id, "confirm").unwrap());
    assert!(!only_fact(&store).conflict);
    assert_eq!(store.re_fact_history(id).unwrap().len(), 3);
}

#[test]
fn refuting_the_wrong_value_settles_a_conflict_and_leaves_the_right_one() {
    let store = SqliteStore::in_memory().unwrap();
    let note = |f: &NewFact<'_>| store.re_note_fact(f).unwrap().1;
    note(&claim("+0x10", ReStatus::Confirmed, Some("ev_a")));
    note(&claim("+0x14", ReStatus::Confirmed, Some("ev_b")));
    let refute = claim("+0x10", ReStatus::Refuted, Some("ev_c"));
    assert_eq!(note(&refute), FactOutcome::Updated);
    let settled = only_fact(&store);
    assert_eq!(settled.value, "+0x14");
    assert_eq!(settled.status, ReStatus::Confirmed);
    assert_eq!(settled.evidence_id.as_deref(), Some("ev_b"));
    assert!(!settled.conflict);
    assert_eq!(note(&refute), FactOutcome::Kept);
    // The refuted value does not come back on the evidence it already had.
    let again = claim("+0x10", ReStatus::Confirmed, Some("ev_a"));
    assert_eq!(note(&again), FactOutcome::Conflict);
    assert_eq!(only_fact(&store).value, "+0x14");
}

#[test]
fn a_changed_value_does_not_inherit_the_old_evidence() {
    let store = SqliteStore::in_memory().unwrap();
    store
        .re_note_fact(&claim("+0x10", ReStatus::Observed, Some("ev_a")))
        .unwrap();
    // The same value, now checked: what showed it still supports it.
    store
        .re_note_fact(&claim("+0x10", ReStatus::Confirmed, None))
        .unwrap();
    assert_eq!(only_fact(&store).evidence_id.as_deref(), Some("ev_a"));
    store
        .re_note_fact(&claim("+0x14", ReStatus::Confirmed, None))
        .unwrap();
    assert_eq!(only_fact(&store).evidence_id, None);
}

#[test]
fn reconfirming_a_stale_fact_clears_the_mark() {
    let store = SqliteStore::in_memory().unwrap();
    let confirmed = claim("+0x10", ReStatus::Confirmed, Some("ev_a"));
    let (id, _) = store.re_note_fact(&confirmed).unwrap();
    store
        .re_mark_target_facts_stale(GAME, "needs another look")
        .unwrap();
    // A weaker sighting is not a reconfirmation.
    store
        .re_note_fact(&claim("+0x10", ReStatus::Observed, None))
        .unwrap();
    assert!(only_fact(&store).stale);

    let (_, outcome) = store.re_note_fact(&confirmed).unwrap();
    assert_eq!(outcome, FactOutcome::Updated);
    let now = only_fact(&store);
    assert!(!now.stale);
    assert_eq!(now.stale_reason, None);
    // Saying it once more changes nothing and adds no revision.
    let before = store.re_fact_history(id).unwrap().len();
    let (_, outcome) = store.re_note_fact(&confirmed).unwrap();
    assert_eq!(outcome, FactOutcome::Kept);
    assert_eq!(store.re_fact_history(id).unwrap().len(), before);
}

#[test]
fn a_fact_stored_before_revisions_keeps_its_first_value() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.db");
    let store = SqliteStore::open(&path).unwrap();
    let (id, _) = store
        .re_note_fact(&claim("+0x10", ReStatus::Confirmed, Some("ev_a")))
        .unwrap();
    drop(store);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE re_fact_revisions")
        .unwrap();

    let store = SqliteStore::open(&path).unwrap();
    let history = store.re_fact_history(id).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].evidence_id.as_deref(), Some("ev_a"));
    store
        .re_note_fact(&claim("+0x14", ReStatus::Confirmed, Some("ev_b")))
        .unwrap();
    let history = store.re_fact_history(id).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].value, "+0x10");
    assert_eq!(history[1].conflicts_with, Some(history[0].id));
}

#[test]
fn a_diagnosis_for_one_build_leaves_the_same_crash_open_on_another() {
    let store = SqliteStore::in_memory().unwrap();
    let sig = CrashSignature {
        module: "game.dll".into(),
        rva: 0x1234,
        exception_code: 0xc000_0005,
    };
    let record = |hash: Option<&'static str>| {
        store
            .re_record_crash(&NewCrash {
                signature: &sig,
                exception_name: "ACCESS_VIOLATION",
                target_hash: hash,
                dump_path: None,
                run_id: None,
            })
            .unwrap()
    };
    record(Some(GAME));
    assert!(
        !store
            .re_set_crash_diagnosis(&sig.key(), Some(OTHER), Some("x"), FixStatus::Fixed)
            .unwrap(),
        "another build's crash is not this one's"
    );
    record(Some(OTHER));
    record(None);
    assert!(
        store
            .re_set_crash_diagnosis(
                &sig.key(),
                Some(GAME),
                Some("null player"),
                FixStatus::Fixed
            )
            .unwrap()
    );
    let of = |hash| store.re_crash_for_target(&sig.key(), hash).unwrap();
    assert_eq!(of(Some(GAME)).unwrap().fix_status, FixStatus::Fixed);
    for hash in [Some(OTHER), None] {
        let open = of(hash).unwrap();
        assert_eq!(open.target_hash.as_deref(), hash);
        assert_eq!((open.fix_status, open.root_cause), (FixStatus::Open, None));
    }
}
