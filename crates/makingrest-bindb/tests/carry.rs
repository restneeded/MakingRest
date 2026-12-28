//! `carry_missing_signatures`, the carry that runs by itself when a binary was updated.

use makingrest_bindb::{BinaryDb, CarryReport, FactWrite, carry_missing_signatures};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Confidence, FactStatus, Source};
use serde_json::{Value, json};

const OLD: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const NEW: &str = "2222222222222222222222222222222222222222222222222222222222222222";

fn sign(db: &mut BinaryDb, binary: &str, key: &str, value: Value) {
    db.record_fact(&FactWrite {
        binary_id: binary.into(),
        kind: "signature".into(),
        key: key.into(),
        value,
        status: FactStatus::Observed,
        confidence: Confidence::Medium,
        source: Source::new("static", "1.0", Provenance::StaticTool),
        evidence: None,
        carried_from: None,
    })
    .unwrap();
}

fn signature(bytes: &str, anchor_rva: u64) -> Value {
    json!({"bytes": bytes, "mask": "ffff00", "module_hint": "game.exe", "anchor_rva": anchor_rva})
}

/// Carries from `OLD` to `NEW`, where every signature has the matches `found`.
fn carry(db: &mut BinaryDb, found: &[u64]) -> CarryReport {
    let source = Source::new("makingrest-wb", "1.0", Provenance::Derived);
    let scan = |_: &[u8], _: &[u8]| found.to_vec();
    carry_missing_signatures(db.conn_mut(), OLD, NEW, scan, &source).unwrap()
}

#[test]
fn a_unique_match_is_carried_once() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    sign(&mut db, OLD, "writer", signature("aabbcc", 0x100));

    let report = carry(&mut db, &[0x300]);
    assert_eq!((report.from.as_str(), report.to.as_str()), (OLD, NEW));
    assert_eq!(report.carried.len(), 1);
    assert_eq!(report.carried[0].key, "writer");
    assert_eq!(report.carried[0].old_rva, 0x100);
    assert_eq!(report.carried[0].new_rva, 0x300);
    assert!(report.ambiguous.is_empty() && report.missing.is_empty() && report.stale.is_empty());

    let fact = db.find_fact(NEW, "signature", "writer").unwrap().unwrap();
    assert_eq!(
        fact.value,
        json!({
            "bytes": "aabbcc",
            "mask": "ffff00",
            "module_hint": "game.exe",
            "anchor_rva": 0x300,
            "carried_old_rva": 0x100,
        })
    );
    assert_eq!(fact.status, FactStatus::Inferred);
    assert_eq!(fact.carried_from.as_deref(), Some(OLD));
    let old = db.find_fact(OLD, "signature", "writer").unwrap().unwrap();
    assert!(!old.stale);

    // A retry finds the key there already and adds no revision.
    let before = db.export_jsonl().unwrap();
    assert!(carry(&mut db, &[0x400]).carried.is_empty());
    assert_eq!(db.export_jsonl().unwrap(), before);
}

#[test]
fn an_ambiguous_match_is_reported_and_not_stored() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    sign(&mut db, OLD, "writer", signature("aabbcc", 0x100));

    let report = carry(&mut db, &[0x300, 0x400]);
    assert_eq!(report.ambiguous, ["writer (2 matches)"]);
    assert!(report.carried.is_empty() && report.missing.is_empty() && report.stale.is_empty());
    assert!(db.find_fact(NEW, "signature", "writer").unwrap().is_none());
    let old = db.find_fact(OLD, "signature", "writer").unwrap().unwrap();
    assert!(!old.stale);
}

#[test]
fn only_a_signature_that_was_searched_for_becomes_stale() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    sign(&mut db, OLD, "gone", signature("aabbcc", 0x100));
    // Its mask has another length, so it cannot be searched for.
    sign(&mut db, OLD, "unusable", signature("aabb", 0x200));

    let mut report = carry(&mut db, &[]);
    report.missing.sort();
    assert_eq!(report.missing, ["gone", "unusable"]);
    assert_eq!(report.stale, ["gone"]);
    assert!(report.carried.is_empty() && report.ambiguous.is_empty());
    assert!(db.facts_of_kind(NEW, "signature").unwrap().is_empty());

    let gone = db.find_fact(OLD, "signature", "gone").unwrap().unwrap();
    assert!(gone.stale);
    assert!(gone.stale_reason.unwrap().contains(NEW));
    let unusable = db.find_fact(OLD, "signature", "unusable").unwrap().unwrap();
    assert!(!unusable.stale);
}

#[test]
fn a_key_the_new_binary_has_is_left_alone_whatever_the_old_one_matches() {
    for found in [&[][..], &[0x300], &[0x300, 0x400]] {
        let mut db = BinaryDb::open_in_memory().unwrap();
        sign(&mut db, OLD, "writer", signature("aabbcc", 0x100));
        sign(&mut db, NEW, "writer", signature("ddeeff", 0x900));
        let before = db.export_jsonl().unwrap();

        let report = carry(&mut db, found);
        assert!(report.carried.is_empty() && report.ambiguous.is_empty());
        assert!(report.missing.is_empty() && report.stale.is_empty());
        assert_eq!(db.export_jsonl().unwrap(), before, "{found:?}");
    }
}
