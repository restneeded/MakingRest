use makingrest_bindb::{BinaryDb, BinaryRow, FactWrite};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Confidence, FactStatus, Source};
use serde_json::json;

fn source(tool: &str) -> Source {
    Source::new(tool, "1.0", Provenance::RuntimeRead).with_command("test")
}

fn write(binary: &str, kind: &str, key: &str, value: serde_json::Value) -> FactWrite {
    FactWrite {
        binary_id: binary.into(),
        kind: kind.into(),
        key: key.into(),
        value,
        status: FactStatus::Observed,
        confidence: Confidence::Medium,
        source: source("read"),
        evidence: None,
        carried_from: None,
    }
}

#[test]
fn one_tool_repeating_the_same_fact_keeps_one_revision_and_source() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    let mut write = write(&binary, "field", "Player::health", json!({"offset": 16}));
    write.source.tool = "il2cppdumper".into();
    let first = db.record_fact(&write).unwrap();
    let second = db.record_fact(&write).unwrap();
    assert_eq!(second.revision, 1);
    assert_eq!(second.sources.len(), 1);
    assert_eq!(db.explain(first.id).unwrap().revisions.len(), 1);
}

#[test]
fn two_tools_writing_the_same_fact_keep_two_revisions_and_sources() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    let first = db
        .record_fact(&write(
            &binary,
            "field",
            "Player::health",
            json!({"offset": 16}),
        ))
        .unwrap();
    assert_eq!(first.revision, 1);
    let mut second = write(&binary, "field", "Player::health", json!({"offset": 24}));
    second.source = source("local");
    second.status = FactStatus::Confirmed;
    let second = db.record_fact(&second).unwrap();
    assert_eq!(second.revision, 2);
    assert_eq!(second.value, json!({"offset": 24}));
    assert_eq!(second.sources.len(), 1);
    assert_eq!(second.sources[0].tool, "local");

    let explained = db.explain(first.id).unwrap();
    assert_eq!(explained.revisions.len(), 2);
    assert_eq!(explained.revisions[0].value, json!({"offset": 16}));
    assert_eq!(explained.revisions[0].sources[0].tool, "read");
    assert_eq!(explained.revisions[1].sources[0].tool, "local");
    assert_eq!(explained.fact.value, json!({"offset": 24}));
}

#[test]
fn engine_and_anti_cheat_are_independent_metadata() {
    let db = BinaryDb::open_in_memory().unwrap();
    let binary = "b".repeat(64);
    db.upsert_binary(&BinaryRow {
        binary_id: binary.clone(),
        path: "game.exe".into(),
        size: 100,
        arch: Some("x64".into()),
        image_base: Some(0x140000000),
        pe_timestamp: Some(1),
        engine: Some("unreal".into()),
        anti_cheat: Some("kernel".into()),
        first_seen: 0,
        updated_at: 0,
    })
    .unwrap();
    let rows = db.binaries().unwrap();
    assert_eq!(rows[0].engine.as_deref(), Some("unreal"));
    assert_eq!(rows[0].anti_cheat.as_deref(), Some("kernel"));
    db.set_binary_facts(&binary, None, Some("none")).unwrap();
    let rows = db.binaries().unwrap();
    assert_eq!(rows[0].engine.as_deref(), Some("unreal"));
    assert_eq!(rows[0].anti_cheat.as_deref(), Some("none"));
}

#[test]
fn brief_is_budgeted_prioritized_and_marks_stale() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "c".repeat(64);
    let mut confirmed = write(
        &binary,
        "field",
        "Player::health",
        json!({"offset": 16, "ty": "f32"}),
    );
    confirmed.status = FactStatus::Confirmed;
    confirmed.confidence = Confidence::High;
    db.record_fact(&confirmed).unwrap();
    let mut refuted = write(&binary, "field", "Player::mana", json!({"offset": 20}));
    refuted.status = FactStatus::Refuted;
    db.record_fact(&refuted).unwrap();
    let mut unrelated = write(&binary, "field", "Camera::pitch", json!({"offset": 4}));
    unrelated.status = FactStatus::Inferred;
    db.record_fact(&unrelated).unwrap();

    let brief = db.brief(Some(&binary), Some("health"), 600).unwrap();
    assert!(brief.len() <= 600);
    let health_pos = brief.find("Player::health").unwrap();
    let mana_pos = brief.find("Player::mana").unwrap();
    assert!(
        health_pos < mana_pos,
        "confirmed goal match first:\n{brief}"
    );
    assert!(brief.contains("[confirmed]"));
    assert!(brief.lines().any(|l| l.starts_with("## field")));

    let unknown = db
        .brief(Some(&"f".repeat(64)), Some("health"), 600)
        .unwrap();
    assert!(unknown.starts_with("Known: none"));

    let tight = db.brief(Some(&binary), None, 60).unwrap();
    assert!(tight.len() <= 60, "{tight:?}");

    // Mark the confirmed fact stale and confirm the flag renders.
    let fact = db
        .find_fact(&binary, "field", "Player::health")
        .unwrap()
        .unwrap();
    db.mark_stale(fact.id, "offset moved").unwrap();
    let brief = db.brief(Some(&binary), Some("health"), 600).unwrap();
    assert!(brief.contains("stale: offset moved"), "{brief}");
    assert_eq!(db.stale_facts().unwrap().len(), 1);
}

#[test]
fn search_and_stats_see_every_fact() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "d".repeat(64);
    db.record_fact(&write(
        &binary,
        "address",
        "Player::health",
        json!({"ref": "game.exe+0x10"}),
    ))
    .unwrap();
    db.record_fact(&write(
        &binary,
        "signature",
        "Writer",
        json!({"bytes": "aa"}),
    ))
    .unwrap();
    let found = db.find(Some("address"), "health").unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].key, "Player::health");
    let stats = db.stats().unwrap();
    assert_eq!(stats.binaries, 1);
    assert_eq!(stats.facts, 2);
    assert_eq!(stats.revisions, 2);
    assert_eq!(stats.sources, 2);
    assert_eq!(stats.by_kind.get("address"), Some(&1));
    assert_eq!(stats.by_status.get("observed"), Some(&2));
}

#[test]
fn export_import_is_idempotent_and_merges_only_newer_revisions() {
    let mut source_db = BinaryDb::open_in_memory().unwrap();
    let binary = "e".repeat(64);
    source_db
        .record_fact(&write(
            &binary,
            "field",
            "Player::health",
            json!({"offset": 16}),
        ))
        .unwrap();
    let mut second = write(&binary, "field", "Player::health", json!({"offset": 24}));
    second.source = source("local");
    second.status = FactStatus::Confirmed;
    second.confidence = Confidence::High;
    second.evidence = Some("verified in local".into());
    second.carried_from = Some("previous-binary".into());
    let second = source_db.record_fact(&second).unwrap();
    source_db
        .mark_stale(second.id, "superseded offset")
        .unwrap();
    let text = source_db.export_jsonl().unwrap();
    assert_eq!(text.lines().count(), 1);

    let mut fresh = BinaryDb::open_in_memory().unwrap();
    let report = fresh.import_jsonl(&text).unwrap();
    assert_eq!(report.facts, 1);
    assert_eq!(report.revisions, 2);
    let fact = fresh
        .find_fact(&binary, "field", "Player::health")
        .unwrap()
        .unwrap();
    assert_eq!(fact.revision, 2);
    assert_eq!(fact.status, FactStatus::Confirmed);
    assert_eq!(fact.confidence, Confidence::High);
    assert_eq!(fact.carried_from.as_deref(), Some("previous-binary"));
    assert!(fact.stale);
    assert_eq!(fact.stale_reason.as_deref(), Some("superseded offset"));
    let explained = fresh.explain(fact.id).unwrap();
    assert_eq!(explained.revisions.len(), 2);
    assert_eq!(explained.revisions[0].sources[0].tool, "read");
    assert_eq!(explained.revisions[1].sources[0].tool, "local");
    assert_eq!(
        explained.revisions[1].sources[0].evidence.as_deref(),
        Some("verified in local")
    );
    assert!(explained.revisions[1].stale);
    assert_eq!(fresh.export_jsonl().unwrap(), text);

    let repeated = fresh.import_jsonl(&text).unwrap();
    assert_eq!(repeated.revisions, 0);
    assert_eq!(repeated.conflicts, 0);
    assert_eq!(fresh.export_jsonl().unwrap(), text);

    // An older export neither duplicates revisions nor rolls back a newer local value.
    let mut other = write(&binary, "field", "Player::health", json!({"offset": 32}));
    other.source = source("manual");
    fresh.record_fact(&other).unwrap();
    let older = fresh.import_jsonl(&text).unwrap();
    assert_eq!(older.revisions, 0);
    assert_eq!(older.conflicts, 0);
    assert_eq!(older.skipped, 0);
    let local = fresh
        .find_fact(&binary, "field", "Player::health")
        .unwrap()
        .unwrap();
    assert_eq!(local.revision, 3);
    assert_eq!(local.value, json!({"offset": 32}));
    assert!(!local.stale);

    // A later export still contributes revisions beyond the local maximum.
    source_db
        .record_fact(&write(
            &binary,
            "field",
            "Player::health",
            json!({"offset": 40}),
        ))
        .unwrap();
    source_db
        .record_fact(&write(
            &binary,
            "field",
            "Player::health",
            json!({"offset": 48}),
        ))
        .unwrap();
    let newer = fresh
        .import_jsonl(&source_db.export_jsonl().unwrap())
        .unwrap();
    assert_eq!(newer.revisions, 1);
    // Both sides wrote a different revision 3. The local one stays and the report says so.
    assert_eq!(newer.skipped, 1);
    let merged = fresh
        .find_fact(&binary, "field", "Player::health")
        .unwrap()
        .unwrap();
    assert_eq!(merged.revision, 4);
    assert_eq!(merged.value, json!({"offset": 48}));
}

#[test]
fn status_operations_and_stale_queries_follow_the_latest_revision() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "6".repeat(64);
    let fact = db
        .record_fact(&write(&binary, "field", "Player::health", json!(1)))
        .unwrap();

    db.update_fact_status(fact.id, "confirm").unwrap();
    let confirmed = db.fact_by_id(fact.id).unwrap().unwrap();
    assert_eq!(confirmed.revision, 2);
    assert_eq!(confirmed.status, FactStatus::Confirmed);

    db.update_fact_status(fact.id, "refute").unwrap();
    let refuted = db.fact_by_id(fact.id).unwrap().unwrap();
    assert_eq!(refuted.revision, 3);
    assert_eq!(refuted.status, FactStatus::Refuted);

    db.update_fact_status(fact.id, "stale").unwrap();
    assert!(db.fact_by_id(fact.id).unwrap().unwrap().stale);
    assert_eq!(db.stale_facts().unwrap().len(), 1);

    db.update_fact_status(fact.id, "confirm").unwrap();
    let confirmed = db.fact_by_id(fact.id).unwrap().unwrap();
    assert_eq!(confirmed.revision, 4);
    assert_eq!(confirmed.status, FactStatus::Confirmed);
    assert!(!confirmed.stale);
    assert!(db.stale_facts().unwrap().is_empty());

    let history = db.explain(fact.id).unwrap();
    assert_eq!(history.revisions.len(), 4);
    assert_eq!(history.revisions[2].status, FactStatus::Refuted);
    assert!(history.revisions[2].stale);
}

#[test]
fn a_retired_confirmation_does_not_uncover_an_older_one() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "9".repeat(64);
    let confirmed = |value| {
        let mut fact = write(&binary, "field", "Player::health", json!(value));
        fact.status = FactStatus::Confirmed;
        fact
    };
    let id = db.record_fact(&confirmed(1)).unwrap().id;
    db.record_fact(&confirmed(2)).unwrap();

    // A weaker claim does not replace a confirmed one.
    db.record_fact(&write(&binary, "field", "Player::health", json!(3)))
        .unwrap();
    assert_eq!(db.fact_by_id(id).unwrap().unwrap().value, json!(2));

    // Once it is stale, the later claim takes over, not the older confirmation.
    db.mark_stale(id, "offset moved").unwrap();
    let current = db.fact_by_id(id).unwrap().unwrap();
    assert_eq!(current.value, json!(3));
    assert_eq!(current.status, FactStatus::Observed);

    // With nothing newer to fall back on, the fact itself reads as stale.
    db.record_fact(&confirmed(4)).unwrap();
    db.record_fact(&confirmed(5)).unwrap();
    db.mark_stale(id, "offset moved").unwrap();
    let current = db.fact_by_id(id).unwrap().unwrap();
    assert_eq!(current.value, json!(5));
    assert!(current.stale);
    assert_eq!(db.stale_facts().unwrap().len(), 1);
}

#[test]
fn import_rejects_revision_zero_and_keeps_newer_binary_times() {
    let mut source_db = BinaryDb::open_in_memory().unwrap();
    let binary = "0".repeat(64);
    source_db
        .record_fact(&write(&binary, "field", "Player::health", json!(1)))
        .unwrap();
    let text = source_db.export_jsonl().unwrap();

    let mut db = BinaryDb::open_in_memory().unwrap();
    let mut exported: serde_json::Value = serde_json::from_str(&text).unwrap();
    exported["revisions"][0]["revision"] = json!(0);
    let error = db.import_jsonl(&exported.to_string()).unwrap_err();
    assert_eq!(error.code, "DbImportInvalid");
    assert_eq!(db.stats().unwrap().facts, 0);

    let later = u64::from(u32::MAX) * 1_000;
    db.upsert_binary(&BinaryRow {
        binary_id: binary.clone(),
        path: "game.exe".into(),
        size: 100,
        arch: None,
        image_base: None,
        pe_timestamp: None,
        engine: None,
        anti_cheat: None,
        first_seen: 1,
        updated_at: later,
    })
    .unwrap();
    db.import_jsonl(&text).unwrap();
    let row = db.binaries().unwrap().remove(0);
    assert_eq!(row.path, "game.exe");
    assert_eq!(row.updated_at, later);
}

#[test]
fn invalid_later_import_line_rolls_back_every_fact_and_revision() {
    let mut source_db = BinaryDb::open_in_memory().unwrap();
    let binary = "7".repeat(64);
    source_db
        .record_fact(&write(&binary, "field", "Player::health", json!(1)))
        .unwrap();
    let mut text = source_db.export_jsonl().unwrap();
    text.push_str("{not valid json}\n");

    let mut fresh = BinaryDb::open_in_memory().unwrap();
    let error = fresh.import_jsonl(&text).unwrap_err();
    assert_eq!(error.code, "DbImportInvalid");
    assert_eq!(fresh.stats().unwrap().facts, 0);
    assert_eq!(fresh.stats().unwrap().revisions, 0);
    assert!(
        fresh
            .find_fact(&binary, "field", "Player::health")
            .unwrap()
            .is_none()
    );
}

#[test]
fn facts_for_run_return_the_revision_written_by_that_run() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "8".repeat(64);
    let mut first = write(&binary, "field", "Player::health", json!(1));
    first.source = source("first").with_run("run-a");
    db.record_fact(&first).unwrap();
    let mut second = write(&binary, "field", "Player::health", json!(2));
    second.source = source("second").with_run("run-b");
    db.record_fact(&second).unwrap();
    let mut third = write(&binary, "field", "Player::health", json!(3));
    third.source = source("third").with_run("run-a");
    db.record_fact(&third).unwrap();

    let run_a = db.facts_for_run("run-a").unwrap();
    assert_eq!(run_a.len(), 1);
    assert_eq!(run_a[0].revision, 3);
    assert_eq!(run_a[0].value, json!(3));
    let run_b = db.facts_for_run("run-b").unwrap();
    assert_eq!(run_b.len(), 1);
    assert_eq!(run_b[0].revision, 2);
    assert_eq!(run_b[0].value, json!(2));
    assert_eq!(run_b[0].sources[0].run_id.as_deref(), Some("run-b"));
}

#[test]
fn carry_relocates_unique_signatures_and_reports_ambiguity_and_staleness() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let old = "1".repeat(64);
    let new = "2".repeat(64);
    let mut sig = write(
        &old,
        "signature",
        "writer",
        json!({"bytes": "aabbcc", "mask": "ffffff", "module_hint": "game.exe", "anchor_rva": 256}),
    );
    sig.source = Source::new("static", "1.0", Provenance::StaticTool);
    db.record_fact(&sig).unwrap();
    let mut sig2 = write(
        &old,
        "signature",
        "ambiguous",
        json!({"bytes": "ddeeff", "mask": "ffffff", "anchor_rva": 260}),
    );
    sig2.source = Source::new("static", "1.0", Provenance::StaticTool);
    db.record_fact(&sig2).unwrap();
    let mut sig3 = write(
        &old,
        "signature",
        "gone",
        json!({"bytes": "010203", "mask": "ffffff", "anchor_rva": 264}),
    );
    sig3.source = Source::new("static", "1.0", Provenance::StaticTool);
    db.record_fact(&sig3).unwrap();

    let source = Source::new("makingrest-wb", "1.6.0", Provenance::Derived);
    let report = makingrest_bindb::carry_from_signatures(
        db.conn_mut(),
        &old,
        &new,
        |bytes, _mask| match bytes {
            [0xaa, 0xbb, 0xcc] => vec![0x300],
            [0xdd, 0xee, 0xff] => vec![0x400, 0x500],
            _ => vec![],
        },
        &source,
    )
    .unwrap();
    assert_eq!(report.carried.len(), 1);
    assert_eq!(report.carried[0].old_rva, 256);
    assert_eq!(report.carried[0].new_rva, 0x300);
    assert_eq!(report.ambiguous.len(), 1);
    assert_eq!(report.stale, vec!["gone"]);

    let carried = db.find_fact(&new, "signature", "writer").unwrap().unwrap();
    assert_eq!(carried.value["anchor_rva"], 0x300);
    assert_eq!(carried.carried_from.as_deref(), Some(old.as_str()));
    assert_eq!(carried.status, FactStatus::Inferred);

    let stale = db.find_fact(&old, "signature", "gone").unwrap().unwrap();
    assert!(stale.stale);

    let same =
        makingrest_bindb::carry_from_signatures(db.conn_mut(), &old, &old, |_, _| vec![], &source)
            .unwrap_err();
    assert_eq!(same.code, "TargetHashSame");
}

#[test]
fn a_fact_without_a_source_is_rejected() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let mut w = write("a".repeat(64).as_str(), "field", "x", json!(1));
    w.source.tool = String::new();
    let err = db.record_fact(&w).unwrap_err();
    assert_eq!(err.code, "FactSourceRequired");
}

/// Writes that add facts, add revisions to one fact, and fill every optional column.
fn mixed_writes() -> Vec<FactWrite> {
    let (one, two) = ("a".repeat(64), "b".repeat(64));
    let mut confirmed = write(&one, "binding", "Player::health", json!({"rva": 16}));
    confirmed.status = FactStatus::Confirmed;
    confirmed.confidence = Confidence::High;
    confirmed.evidence = Some("before, after".into());
    confirmed.carried_from = Some(two.clone());
    confirmed.source = Source::new("local", "11", Provenance::Derived)
        .with_command("goal bind")
        .with_run("run-1")
        .with_session("session-1");
    vec![
        write(&one, "field", "Player::health", json!({"offset": 16})),
        confirmed,
        // A weaker later write: the confirmed revision stays the current one.
        write(&one, "binding", "Player::health", json!({"rva": 32})),
        write(&two, "binding", "Player::health", json!({"rva": 48})),
        write(&one, "field", "Player::health", json!({"offset": 24})),
    ]
}

/// `value` with every time in it set to 0. The times are when the test ran.
fn without_times(mut value: serde_json::Value) -> serde_json::Value {
    fn clear(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(fields) => {
                for (key, value) in fields {
                    if ["at", "created_at", "updated_at"].contains(&key.as_str()) {
                        assert!(value.as_u64().is_some_and(|at| at > 0), "{key}: {value}");
                        *value = json!(0);
                    } else {
                        clear(value);
                    }
                }
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(clear),
            _ => {}
        }
    }
    clear(&mut value);
    value
}

/// Every fact with all its revisions and sources.
fn history(db: &BinaryDb) -> Vec<serde_json::Value> {
    db.export_jsonl()
        .unwrap()
        .lines()
        .map(|line| without_times(serde_json::from_str(line).unwrap()))
        .collect()
}

#[test]
fn recording_facts_together_stores_what_recording_them_in_turn_stores() {
    let mut in_turn = BinaryDb::open_in_memory().unwrap();
    let mut together = BinaryDb::open_in_memory().unwrap();
    let earlier = write(&"a".repeat(64), "field", "Player::health", json!({}));
    for db in [&mut in_turn, &mut together] {
        db.record_fact(&earlier).unwrap();
    }
    let writes = mixed_writes();
    let expected: Vec<_> = writes
        .iter()
        .map(|write| in_turn.record_fact(write).unwrap())
        .collect();
    let got = together.record_facts(&writes).unwrap();
    assert_eq!(without_times(json!(got)), without_times(json!(expected)));
    assert_eq!(history(&together), history(&in_turn));

    let revisions = |id| together.explain(id).unwrap().revisions.len();
    assert_eq!((revisions(got[0].id), revisions(got[1].id)), (3, 2));
    assert_eq!(got[2].value, json!({"rva": 16}));
    assert_eq!(together.binaries().unwrap().len(), 2);
}

#[test]
fn facts_recorded_together_are_stored_whole_or_not_at_all() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("binary.db");
    let mut db = BinaryDb::open(&path).unwrap();
    db.record_fact(&write(
        &"a".repeat(64),
        "field",
        "Player::health",
        json!({"offset": 8}),
    ))
    .unwrap();
    let before = db.export_jsonl().unwrap();
    let binaries = db.binaries().unwrap();
    let unchanged = |db: &BinaryDb| {
        for db in [db, &BinaryDb::open(&path).unwrap()] {
            assert_eq!(db.export_jsonl().unwrap(), before);
            assert_eq!(db.binaries().unwrap(), binaries);
        }
    };

    // Refused before anything is written.
    let mut writes = mixed_writes();
    writes.last_mut().unwrap().source.tool = " ".into();
    let failure = db.record_facts(&writes).unwrap_err();
    assert_eq!(failure.code, "FactSourceRequired");
    unchanged(&db);

    // Refused by SQLite at the last row of the last fact, after the others were written.
    db.conn()
        .execute_batch(
            "CREATE TRIGGER refuse_last BEFORE INSERT ON fact_sources WHEN NEW.tool = 'refused'
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
        )
        .unwrap();
    writes.last_mut().unwrap().source.tool = "refused".into();
    let failure = db.record_facts(&writes).unwrap_err();
    assert_eq!(failure.code, "DbError");
    assert!(
        failure.message.contains("refused by the test"),
        "{failure:?}"
    );
    unchanged(&db);

    // The connection is not left inside the failed transaction.
    assert_eq!(db.record_facts(&mixed_writes()).unwrap().len(), 5);
    assert_eq!(db.record_facts(&[]).unwrap(), []);
}
