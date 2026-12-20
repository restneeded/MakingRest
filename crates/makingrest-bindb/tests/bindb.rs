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
    second.source = source("ghidra");
    second.status = FactStatus::Confirmed;
    let second = db.record_fact(&second).unwrap();
    assert_eq!(second.revision, 2);
    assert_eq!(second.value, json!({"offset": 24}));
    assert_eq!(second.sources.len(), 1);
    assert_eq!(second.sources[0].tool, "ghidra");

    let explained = db.explain(first.id).unwrap();
    assert_eq!(explained.revisions.len(), 2);
    assert_eq!(explained.revisions[0].value, json!({"offset": 16}));
    assert_eq!(explained.revisions[0].sources[0].tool, "read");
    assert_eq!(explained.revisions[1].sources[0].tool, "ghidra");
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
fn export_import_round_trips_and_conflicts_append_revisions() {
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
    second.source = source("ghidra");
    source_db.record_fact(&second).unwrap();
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
    let explained = fresh.explain(fact.id).unwrap();
    assert_eq!(explained.revisions.len(), 2);
    assert_eq!(explained.revisions[0].sources[0].tool, "read");
    assert_eq!(explained.revisions[1].sources[0].tool, "ghidra");

    // Importing into an existing DB appends the differing value and counts a conflict.
    let mut other = write(&binary, "field", "Player::health", json!({"offset": 32}));
    other.source = source("manual");
    fresh.record_fact(&other).unwrap();
    let report = fresh.import_jsonl(&text).unwrap();
    assert!(report.conflicts >= 1, "{report:?}");
    assert_eq!(
        fresh
            .find_fact(&binary, "field", "Player::health")
            .unwrap()
            .unwrap()
            .revision,
        4
    );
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

    let source = Source::new("makingrest-wb", "0.0.8", Provenance::Derived);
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
