use makingrest_bindb::{BinaryDb, FactWrite};
use makingrest_dump::adapters::{il2cpp, mono, zircon};
use makingrest_dump::{apply_to_db, import_file, import_json};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Confidence, EngineFamily, FactStatus, Source};
use serde_json::json;
use std::path::Path;

#[test]
fn zircon_mini_imports_into_the_normalized_model() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("fixtures")
        .join("dumps")
        .join("zircon-mini.json");
    let model = import_file(&path).unwrap();
    assert_eq!(model.engine, EngineFamily::Unreal);
    assert_eq!(model.source, "zircon@0.10.0");
    assert_eq!(model.class_count(), 2);
    assert_eq!(model.field_count(), 8);
    let player = model.find_class("Player").unwrap();
    assert_eq!(player.parent.as_deref(), Some("Entity"));
    assert_eq!(player.size, Some(96));
    let health = model.find_field("Player", "health").unwrap();
    assert_eq!(health.offset, 0x10);
    assert_eq!(health.ty, "f32");
    assert_eq!(health.size, 4);
    assert_eq!(model.enums[0].name, "ETeam");
    assert_eq!(model.enums[0].values.len(), 2);

    // Re-importing the raw JSON directly works too.
    let text = std::fs::read_to_string(&path).unwrap();
    let again = zircon::parse(&text).unwrap();
    assert_eq!(again, model);
    assert_eq!(import_json(&text).unwrap(), model);
}

#[test]
fn dump_import_stores_fields_with_source_and_a_confirmed_layout_wins() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "d".repeat(64);
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("fixtures")
            .join("dumps")
            .join("zircon-mini.json"),
    )
    .unwrap();
    let model = import_json(&text).unwrap();
    let count = apply_to_db(&mut db, &binary, &model, Some("run-1")).unwrap();
    assert_eq!(count, 8);
    let fact = db
        .find_fact(&binary, "field", "Player::health")
        .unwrap()
        .unwrap();
    assert_eq!(fact.value["offset"], 0x10);
    assert_eq!(fact.sources[0].tool, "zircon");
    assert_eq!(fact.sources[0].version, "0.10.0");
    assert_eq!(fact.sources[0].run_id.as_deref(), Some("run-1"));
    assert_eq!(fact.sources[0].provenance, Provenance::Reflection);

    // Confirm the layout from a runtime read (second source), then import a conflicting
    // inferred layout: the confirmed view stays current and both revisions are visible.
    let confirmed = FactWrite {
        binary_id: binary.clone(),
        kind: "field".into(),
        key: "Player::health".into(),
        value: json!({"offset": 16, "ty": "f32", "size": 4}),
        status: FactStatus::Confirmed,
        confidence: Confidence::High,
        source: Source::new("makingrest-wb", "1.3.5", Provenance::RuntimeRead),
        evidence: Some("mem struct read".into()),
        carried_from: None,
    };
    db.record_fact(&confirmed).unwrap();
    let conflicting = r#"{
      "engine": "unreal",
      "source": "zircon@0.10.0",
      "classes": [{"name": "Player", "fields": [
        {"name": "health", "offset": "0x20", "ty": "f32", "size": 4, "confidence": "low"}
      ]}]
    }"#;
    let inferred = import_json(conflicting).unwrap();
    assert_eq!(
        inferred.find_field("Player", "health").unwrap().confidence,
        Confidence::Low
    );
    apply_to_db(&mut db, &binary, &inferred, None).unwrap();
    let current = db
        .find_fact(&binary, "field", "Player::health")
        .unwrap()
        .unwrap();
    assert_eq!(
        current.status,
        FactStatus::Confirmed,
        "confirmed layout must remain current"
    );
    assert_eq!(current.value["offset"], 0x10);
    let explained = db.explain(current.id).unwrap();
    assert_eq!(
        explained.revisions.len(),
        3,
        "observed, confirmed, and inferred revisions are kept"
    );
    assert!(
        explained
            .revisions
            .iter()
            .any(|r| r.value["offset"] == 0x20 && r.status == FactStatus::Inferred)
    );
    assert!(
        explained
            .revisions
            .iter()
            .any(|r| r.value["offset"] == 0x10)
    );
}

#[test]
fn il2cpp_and_mono_text_adapters_produce_classes() {
    let il2cpp_text = r#"
// Namespace:
public class Player : Entity // TypeDefIndex: 1
{
    // Fields
    public float health; // 0x10
    public int team; // 0x14
    public void TakeDamage() { }
}
"#;
    let model = il2cpp::parse(il2cpp_text).unwrap();
    assert_eq!(model.engine, EngineFamily::UnityIl2Cpp);
    assert_eq!(model.find_field("Player", "health").unwrap().offset, 0x10);
    assert_eq!(model.find_field("Player", "team").unwrap().offset, 0x14);
    assert_eq!(
        model.find_class("Player").unwrap().parent.as_deref(),
        Some("Entity")
    );

    let mono_text = r#"
public class Inventory {
    public int count;
    public bool open;
}
"#;
    let mono_model = mono::parse(mono_text).unwrap();
    assert_eq!(mono_model.engine, EngineFamily::UnityMono);
    let inv = mono_model.find_class("Inventory").unwrap();
    assert_eq!(inv.fields.len(), 2);
    assert_eq!(inv.fields[0].confidence, Confidence::Low);
    assert_eq!(inv.fields[1].offset, 4);
}
