//! Reverse engineering evidence and crash records, keyed by target hash.

use makingrest_memory::{
    CrashSignature, FactOutcome, FixStatus, NewCrash, NewFact, ReEvidence, ReFactKind, ReStatus,
    ReTarget, SqliteStore, normalize_key,
};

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
    assert_eq!(
        now.evidence_id.as_deref(),
        Some("ev_aa"),
        "earlier evidence kept"
    );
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
            .re_set_crash_diagnosis("nope.dll+0x1:00000000", None, FixStatus::Fixed)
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
    assert!(store.re_digest_lines("run-1", 10).unwrap().is_empty());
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
    let lines = store.re_digest_lines("run-1", 8).unwrap();
    assert_eq!(lines.len(), 8);
    assert!(lines[0].starts_with("target game.exe sha256:a3f1c0de0000: 30 facts"));
    assert!(store.re_digest_lines("run-2", 8).unwrap().is_empty());
}
