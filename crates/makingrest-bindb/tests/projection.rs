//! What the cached shared snapshot adds to the facts of a binary, and what it blocks.

use makingrest_bindb::reconcile::{self, Input};
use makingrest_bindb::restmemory::{
    ArtifactContext, ArtifactEnvelope, ArtifactRole, Readiness, signature_artifact, visual_artifact,
};
use makingrest_bindb::{
    BinaryDb, BinaryRow, FactRecord, FactWrite, Feature, VisualStatus, carry_missing_signatures,
};
use makingrest_wbcore::address::{AddressRef, PointerPath};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Confidence, FactStatus, Source};
use serde_json::{Value, json};

const SHARED: [ArtifactRole; 5] = [
    ArtifactRole::Camera,
    ArtifactRole::EntityList,
    ArtifactRole::LocalPlayer,
    ArtifactRole::BoneLink,
    ArtifactRole::Visibility,
];
/// The roles that the artifacts of `SHARED` say.
const ROLES: [&str; 6] = [
    "view_matrix",
    "entity_list",
    "list_stride",
    "local_player",
    "bone_links",
    "visibility",
];

fn id() -> String {
    "a".repeat(64)
}

fn row(binary: &str) -> BinaryRow {
    serde_json::from_value(json!({
        "binary_id": binary, "path": "C:\\Games\\Game.exe", "size": 4096, "arch": "x64",
        "first_seen": 1, "updated_at": 1,
    }))
    .unwrap()
}

fn source() -> Source {
    Source::new("private-tool", "1.0", Provenance::Derived)
}

fn record(db: &mut BinaryDb, binary: &str, kind: &str, key: &str, value: Value) {
    db.record_fact(&FactWrite {
        binary_id: binary.into(),
        kind: kind.into(),
        key: key.into(),
        value,
        status: FactStatus::Confirmed,
        confidence: Confidence::High,
        source: source(),
        evidence: None,
        carried_from: None,
    })
    .unwrap();
}

fn role(db: &mut BinaryDb, name: &str, mut value: Value) {
    value["role"] = json!(name);
    record(db, &id(), "binding", &format!("visual::{name}"), value);
}

fn sourced(db: &mut BinaryDb, name: &str, kind: &str, key: &str, ty: &str) {
    let value = json!({"source": {"kind": kind, "key": key}, "ty": ty});
    role(db, name, value);
}

/// A DB with only the roles that no artifact can say.
fn partial() -> BinaryDb {
    let mut db = BinaryDb::open_in_memory().unwrap();
    fill(&mut db);
    db
}

fn fill(db: &mut BinaryDb) {
    fill_overlay(db);
    let generation = json!({
        "source": {"kind": "field", "key": "Entity::visible_at"}, "ty": "f32", "max_age_ms": 250,
    });
    role(db, "visibility_generation", generation);
    role(db, "bone_visibility", json!({"absent": true}));
}

fn fill_overlay(db: &mut BinaryDb) {
    db.upsert_binary(&row(&id())).unwrap();
    for (key, offset, ty) in [
        ("Entity::position", 0x30, "f32"),
        ("Entity::health", 0x50, "f32"),
        ("Entity::bones", 0x70, "ptr"),
        ("Entity::visible_at", 0x84, "f32"),
    ] {
        let value = json!({"offset": offset, "ty": ty});
        record(db, &id(), "field", key, value);
    }
    sourced(db, "world_position", "field", "Entity::position", "f32[3]");
    sourced(db, "skeleton_root", "field", "Entity::bones", "ptr");
    let health = json!({
        "source": {"kind": "field", "key": "Entity::health"}, "ty": "f32", "min": 0.0, "max": 100.0,
    });
    role(db, "health", health);
    for name in ["head_position", "armor", "team", "name"] {
        role(db, name, json!({"absent": true}));
    }
}

/// Adds the roles that artifacts can say, with pointers on the way.
fn complete(db: &mut BinaryDb) {
    let base = |rva| AddressRef::module_rva("game.exe", rva);
    let path = |rva, offsets| json!({"pointer_path": PointerPath::new(base(rva), offsets)});
    record(
        db,
        &id(),
        "finding",
        "camera",
        path(0x5000, vec![0x10, 0x20]),
    );
    record(
        db,
        &id(),
        "binding",
        "World::list",
        json!({"address": base(0x5100)}),
    );
    record(db, &id(), "finding", "player", path(0x5200, vec![0x18]));
    let visible = json!({"offset": 0x80, "ty": "bool"});
    record(db, &id(), "field", "Entity::visible", visible);
    sourced(db, "view_matrix", "finding", "camera", "f32[16]");
    sourced(db, "entity_list", "binding", "World::list", "ptr");
    sourced(db, "local_player", "finding", "player", "ptr");
    role(db, "list_stride", json!({"stride": 16}));
    role(db, "bone_links", json!({"links": [[0, 1], [1, 2]]}));
    let visibility = json!({
        "source": {"kind": "field", "key": "Entity::visible"}, "ty": "bool", "path": [0x8, 0x80],
    });
    role(db, "visibility", visibility);
}

fn context<'a>(binary: &'a BinaryRow, digest: &'a str) -> ArtifactContext<'a> {
    ArtifactContext {
        game_slug: "example-game",
        binary,
        evidence_digest: digest,
        revision: 1,
        readiness: Readiness::Validated,
    }
}

/// What a machine that knows every role shares.
fn snapshot() -> Vec<ArtifactEnvelope> {
    let mut db = partial();
    complete(&mut db);
    let (binary, digest) = (row(&id()), "c".repeat(64));
    let facts = db.facts(&id()).unwrap();
    SHARED
        .iter()
        .map(|&role| visual_artifact(&context(&binary, &digest), &facts, role).unwrap())
        .collect()
}

fn changed(artifact: &ArtifactEnvelope, changes: Value) -> ArtifactEnvelope {
    let mut value = serde_json::to_value(artifact).unwrap();
    for (field, change) in changes.as_object().unwrap() {
        value[field] = change.clone();
    }
    if let Some(before) = value["revision"].as_u64().filter(|r| *r > 1) {
        value["supersedes"] = json!(before - 1);
    }
    ArtifactEnvelope::from_json(&value.to_string()).unwrap()
}

fn all_changed(changes: Value) -> Vec<ArtifactEnvelope> {
    let artifacts = snapshot();
    artifacts
        .iter()
        .map(|a| changed(a, changes.clone()))
        .collect()
}

fn status(db: &BinaryDb, feature: Feature) -> VisualStatus {
    db.visual_status(&id(), feature).unwrap()
}

/// Where the roles that artifacts say are.
fn places(db: &BinaryDb) -> Vec<(&'static str, String)> {
    let roles = status(db, Feature::Chams).roles;
    let ours = roles.into_iter().filter(|r| ROLES.contains(&r.role));
    ours.map(|r| (r.role, r.at)).collect()
}

fn projected(db: &BinaryDb) -> Vec<FactRecord> {
    let facts = db.facts(&id()).unwrap();
    facts.into_iter().filter(|f| f.id < 0).collect()
}

#[test]
fn shared_artifacts_make_the_recipe_ready_at_the_same_places() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    fill_overlay(&mut db);
    assert!(!status(&db, Feature::Overlay).ready());
    let shared = snapshot();
    // Without the one of visibility, only the overlay is ready.
    db.replace_shared_snapshot(1, &shared[..4]).unwrap();
    let overlay = status(&db, Feature::Overlay);
    assert!(overlay.ready(), "{overlay:?}");
    assert_eq!(status(&db, Feature::Chams).status, "VISIBILITY_MISSING");
    fill(&mut db);
    db.replace_shared_snapshot(2, &shared).unwrap();
    let chams = status(&db, Feature::Chams);
    assert!(chams.ready(), "{chams:?}");

    let mut local = partial();
    complete(&mut local);
    assert_eq!(places(&local).len(), ROLES.len());
    assert_eq!(places(&db), places(&local));
}

#[test]
fn projected_facts_are_confirmed_and_say_nothing_of_their_origin() {
    let mut db = partial();
    db.replace_shared_snapshot(1, &snapshot()).unwrap();
    let facts = projected(&db);
    // Six roles, and the four facts that locate them.
    assert_eq!(facts.len(), 10);
    let mut ids: Vec<i64> = facts.iter().map(|f| f.id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), facts.len());
    for fact in &facts {
        assert_eq!(fact.status, FactStatus::Confirmed);
        assert!(!fact.stale && fact.sources.is_empty() && fact.carried_from.is_none());
        let text = serde_json::to_string(fact).unwrap();
        for private in ["example-game", &"c".repeat(64), "private-tool"] {
            assert!(!text.contains(private), "{text}");
        }
    }
    assert_eq!(projected(&db), facts, "the same on every read");
    let all = db.facts(&id()).unwrap();
    for kind in ["binding", "finding", "field", "signature"] {
        let of_kind: Vec<_> = all.iter().filter(|f| f.kind == kind).cloned().collect();
        assert_eq!(db.facts_of_kind(&id(), kind).unwrap(), of_kind, "{kind}");
    }
}

#[test]
fn a_shared_value_comes_before_the_local_one_of_the_role() {
    let mut db = partial();
    complete(&mut db);
    let local = places(&db);
    let camera = changed(
        &snapshot()[0],
        json!({"artifact_value": {"offset": 0x9000}}),
    );
    db.replace_shared_snapshot(1, &[camera]).unwrap();
    let shared = places(&db);
    for (was, is) in local.iter().zip(&shared) {
        match is.0 {
            "view_matrix" => assert_eq!(is.1, "game.exe+0x9000"),
            _ => assert_eq!(was, is),
        }
    }
    let facts = db.facts(&id()).unwrap();
    let bound = facts.iter().filter(|f| f.key == "visual::view_matrix");
    assert_eq!(bound.count(), 1);
}

#[test]
fn what_is_not_usable_blocks_the_local_role_too() {
    for changes in [
        json!({"revision": 2, "readiness": "retracted"}),
        json!({"revision": 2, "readiness": "stale"}),
        json!({"revision": 2, "valid_from": 1, "valid_until": 2}),
        json!({"revision": 2, "valid_from": 32_000_000_000_i64}),
        json!({"byte_size": 8192}),
    ] {
        for has_local in [false, true] {
            let mut db = partial();
            if has_local {
                complete(&mut db);
                assert!(status(&db, Feature::Chams).ready());
            }
            db.replace_shared_snapshot(1, &snapshot()).unwrap();
            assert!(status(&db, Feature::Chams).ready());
            db.replace_shared_snapshot(2, &all_changed(changes.clone()))
                .unwrap();
            assert_eq!(places(&db), [], "{changes} {has_local}");
            assert_eq!(projected(&db), []);
            for feature in [Feature::Overlay, Feature::Chams] {
                assert!(!status(&db, feature).ready(), "{changes} {has_local}");
            }
        }
    }
}

#[test]
fn an_artifact_of_another_binary_module_or_architecture_changes_nothing() {
    let other = "b".repeat(64);
    for changes in [
        json!({"binary_sha256": other}),
        json!({"module_name": "other.dll"}),
        json!({"arch": "x86"}),
    ] {
        for readiness in ["validated", "retracted"] {
            let mut changes = changes.clone();
            changes["readiness"] = json!(readiness);
            changes["revision"] = json!(2);
            let mut db = partial();
            complete(&mut db);
            let before = db.facts(&id()).unwrap();
            db.replace_shared_snapshot(1, &all_changed(changes))
                .unwrap();
            assert_eq!(db.facts(&id()).unwrap(), before);
        }
    }
    let mut db = partial();
    db.replace_shared_snapshot(1, &snapshot()).unwrap();
    assert_eq!(db.facts(&other).unwrap(), []);
    assert_eq!(db.facts("not-a-hash").unwrap(), []);
}

fn skeleton_recipe() -> ArtifactEnvelope {
    let mut joint_names = vec![Value::Null; 22];
    joint_names[4] = json!("corrected_head");
    let value = json!({
        "root": "spine_1",
        "joints": ["spine_1", "spine_2", "neck", "head_1", "right_foot_1"],
        "links": [["neck", "head_1"], ["right_foot_1", "spine_1"], ["spine_1", "spine_2"]],
        "joint_names": joint_names,
    });
    changed(&snapshot()[3], json!({"artifact_value": value}))
}

/// A DB with numeric links and a skeleton of this type, or none.
fn skeleton(ty: Option<&str>) -> BinaryDb {
    let mut db = BinaryDb::open_in_memory().unwrap();
    db.upsert_binary(&row(&id())).unwrap();
    let bones = json!({"offset": 0x70, "ty": "ptr"});
    record(&mut db, &id(), "field", "Entity::bones", bones);
    if let Some(ty) = ty {
        sourced(&mut db, "skeleton_root", "field", "Entity::bones", ty);
    }
    role(&mut db, "bone_links", json!({"links": [[5, 6]]}));
    db
}

fn fact_id(db: &BinaryDb, kind: &str, key: &str) -> i64 {
    db.find_fact(&id(), kind, key).unwrap().unwrap().id
}

#[track_caller]
fn assert_kinds_agree(db: &BinaryDb) {
    let all = db.facts(&id()).unwrap();
    for kind in ["binding", "field", "signature"] {
        let of_kind: Vec<_> = all.iter().filter(|f| f.kind == kind).cloned().collect();
        assert_eq!(db.facts_of_kind(&id(), kind).unwrap(), of_kind, "{kind}");
    }
}

#[test]
fn a_skeleton_recipe_is_replayed_as_the_bone_indexes_of_a_rig() {
    let mut db = skeleton(Some("robrun_rig"));
    db.replace_shared_snapshot(1, &[skeleton_recipe()]).unwrap();
    let facts = projected(&db);
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].key, "visual::bone_links");
    assert_eq!(facts[0].value["links"], json!([[0, 1], [0, 21], [3, 4]]));
    assert_eq!(facts[0].value["joint_names"][4], json!("corrected_head"));
    let all = db.facts(&id()).unwrap();
    let bound = all.iter().filter(|f| f.key == "visual::bone_links");
    assert_eq!(bound.count(), 1);
    // The root is a binding that a field locates, so no kind alone has all of it.
    assert_kinds_agree(&db);

    for changes in [
        json!({"revision": 2, "readiness": "retracted"}),
        json!({"revision": 2, "valid_from": 1, "valid_until": 2}),
    ] {
        let mut db = skeleton(Some("robrun_rig"));
        db.replace_shared_snapshot(1, &[changed(&skeleton_recipe(), changes)])
            .unwrap();
        assert_eq!(projected(&db), []);
        let all = db.facts(&id()).unwrap();
        let local = all.iter().find(|f| f.key == "visual::bone_links").unwrap();
        assert!(local.stale);
        assert_eq!(local.value["links"], json!([[5, 6]]));
    }
}

#[test]
fn a_skeleton_recipe_without_a_usable_rig_changes_nothing() {
    let rig = || skeleton(Some("robrun_rig"));
    let mut cases = vec![("missing", skeleton(None))];
    for ty in ["ptr", "inline", "source2_bones"] {
        cases.push((ty, skeleton(Some(ty))));
    }
    let mut absent = skeleton(None);
    role(&mut absent, "skeleton_root", json!({"absent": true}));
    cases.push(("absent", absent));
    for (name, kind, key) in [
        ("root", "binding", "visual::skeleton_root"),
        ("source", "field", "Entity::bones"),
    ] {
        let stale = rig();
        stale.mark_stale(fact_id(&stale, kind, key), "old").unwrap();
        cases.push((name, stale));
        let mut refuted = rig();
        let fact = fact_id(&refuted, kind, key);
        refuted.update_fact_status(fact, "refute").unwrap();
        cases.push((name, refuted));
    }
    let mut observed = skeleton(None);
    let root = json!({
        "role": "skeleton_root", "source": {"kind": "field", "key": "Entity::bones"},
        "ty": "robrun_rig",
    });
    let root = FactWrite {
        binary_id: id(),
        kind: "binding".into(),
        key: "visual::skeleton_root".into(),
        value: root,
        status: FactStatus::Observed,
        confidence: Confidence::Medium,
        source: source(),
        evidence: None,
        carried_from: None,
    };
    observed.record_fact(&root).unwrap();
    cases.push(("observed", observed));

    for (name, mut db) in cases {
        let before = db.facts(&id()).unwrap();
        db.replace_shared_snapshot(1, &[skeleton_recipe()]).unwrap();
        assert_eq!(db.facts(&id()).unwrap(), before, "{name}");
        assert_kinds_agree(&db);
    }
}

#[test]
fn games_that_disagree_on_a_binary_give_no_value() {
    let shared = snapshot();
    let same = changed(&shared[0], json!({"game_slug": "other-game"}));
    let differs = changed(&same, json!({"artifact_value": {"offset": 0x9000}}));
    for (second, count) in [(same, 1), (differs, 0)] {
        let mut db = partial();
        db.replace_shared_snapshot(1, &[shared[0].clone(), second])
            .unwrap();
        assert_eq!(places(&db).len(), count);
    }
}

#[test]
fn reading_projected_facts_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin.db");
    let mut db = BinaryDb::open(&path).unwrap();
    fill(&mut db);
    let stored = db.export_jsonl().unwrap();
    db.replace_shared_snapshot(1, &snapshot()).unwrap();
    drop(db);
    let before = std::fs::read(&path).unwrap();
    let db = BinaryDb::open_read_only(&path).unwrap().unwrap();
    assert!(status(&db, Feature::Chams).ready());
    assert!(!projected(&db).is_empty());
    assert!(db.brief(Some(&id()), None, 8000).unwrap().contains("READY"));
    drop(db);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let db = BinaryDb::open(&path).unwrap();
    assert!(status(&db, Feature::Chams).ready());
    assert_eq!(db.export_jsonl().unwrap(), stored);
}

/// The end of a run makes artifacts of the facts, and leaves out what is not of the run.
#[test]
fn a_run_does_not_discover_what_was_shared() {
    let mut db = partial();
    let signature = json!({
        "bytes": "488b0500", "mask": "ffffff00", "module_hint": "game.exe", "anchor_rva": 0x100,
    });
    let mut other = BinaryDb::open_in_memory().unwrap();
    record(&mut other, &id(), "signature", "reader", signature);
    let (binary, digest) = (row(&id()), "c".repeat(64));
    let context = context(&binary, &digest);
    let mut shared = snapshot();
    let found = other.facts(&id()).unwrap();
    shared.push(signature_artifact(&context, &found[0]).unwrap());
    db.replace_shared_snapshot(1, &shared).unwrap();
    let source = source().with_run("run-1");
    let fact = FactWrite {
        binary_id: id(),
        kind: "field".into(),
        key: "Entity::ammo".into(),
        value: json!({"offset": 0x90, "ty": "i32"}),
        status: FactStatus::Confirmed,
        confidence: Confidence::High,
        source,
        evidence: None,
        carried_from: None,
    };
    db.record_fact(&fact).unwrap();

    let written = db.facts_for_run("run-1").unwrap();
    assert_eq!(written.len(), 1);
    assert_eq!(written[0].key, "Entity::ammo");
    let facts = db.facts(&id()).unwrap();
    for role in SHARED {
        assert!(visual_artifact(&context, &facts, role).is_err(), "{role}");
    }
    let signatures = db.facts_of_kind(&id(), "signature").unwrap();
    assert_eq!(signatures.len(), 1);
    assert!(signature_artifact(&context, &signatures[0]).is_err());
}

#[test]
fn a_shared_signature_relocates_until_it_is_withdrawn() {
    let (old, new) = (id(), "b".repeat(64));
    let artifact = changed(
        &snapshot()[0],
        json!({
            "artifact_role": "signature", "artifact_key": "signature/reader",
            "artifact_value": {"bytes": [0x48, 0x8b, null, 0x05]},
        }),
    );
    let scan = |bytes: &[u8], mask: &[u8]| {
        assert_eq!(bytes, [0x48, 0x8b, 0, 0x05]);
        assert_eq!(mask, [0xff, 0xff, 0, 0xff]);
        vec![0x1230]
    };
    let mut db = BinaryDb::open_in_memory().unwrap();
    db.upsert_binary(&row(&old)).unwrap();
    let none = db.carry_mark(&old).unwrap();
    db.replace_shared_snapshot(1, std::slice::from_ref(&artifact))
        .unwrap();
    let mark = db.carry_mark(&old).unwrap();
    assert_ne!(mark, none, "a carry that found nothing runs again");

    // No match is no reason to write to the old binary.
    let missing =
        carry_missing_signatures(db.conn_mut(), &old, &new, |_, _| vec![], &source()).unwrap();
    assert_eq!((missing.missing.len(), missing.stale.len()), (1, 0));
    assert_eq!(db.carry_mark(&old).unwrap(), mark);

    let report = carry_missing_signatures(db.conn_mut(), &old, &new, scan, &source()).unwrap();
    assert_eq!(report.carried.len(), 1);
    let carried = db.facts_of_kind(&new, "signature").unwrap();
    assert_eq!(carried.len(), 1);
    assert!(carried[0].id > 0);
    assert_eq!(carried[0].value["anchor_rva"], json!(0x1230));
    assert_eq!(carried[0].value["module_hint"], json!("game.exe"));

    let retracted = changed(&artifact, json!({"revision": 2, "readiness": "retracted"}));
    db.replace_shared_snapshot(2, &[retracted]).unwrap();
    assert_eq!(db.facts_of_kind(&old, "signature").unwrap(), []);
    let local = json!({
        "bytes": "488b0005", "mask": "ffff00ff", "module_hint": "game.exe", "anchor_rva": 0x100,
    });
    record(&mut db, &old, "signature", "reader", local);
    let third = "d".repeat(64);
    let report = carry_missing_signatures(db.conn_mut(), &old, &third, scan, &source()).unwrap();
    assert!(report.carried.is_empty(), "the local one is withdrawn too");
}

#[test]
fn a_reconcile_follows_a_shared_signature_until_it_is_withdrawn() {
    let (old, new) = (id(), "b".repeat(64));
    let artifact = changed(
        &snapshot()[0],
        json!({
            "artifact_role": "signature", "artifact_key": "signature/reader",
            "artifact_value": {"bytes": [0x48, 0x8b, null, 0x05]},
        }),
    );
    let source = source();
    let input = Input {
        from: &old,
        to: &new,
        module: "game.exe",
        to_path: "C:\\Games\\New.exe",
        to_size: 4096,
        diff: None,
        old: &[],
        new: &[],
        scan: &|_, _| vec![0x1230],
        source: &source,
    };
    let mut db = BinaryDb::open_in_memory().unwrap();
    db.upsert_binary(&row(&old)).unwrap();
    db.replace_shared_snapshot(1, std::slice::from_ref(&artifact))
        .unwrap();
    let plan = reconcile::plan(db.conn(), &input).unwrap();
    assert_eq!(plan.carried.len(), 1, "{plan:#?}");
    assert_eq!(plan.writes[0].value["anchor_rva"], 0x1230);

    // The local one of the same name is withdrawn too.
    let local = json!({
        "bytes": "488b0005", "mask": "ffff00ff", "module_hint": "game.exe", "anchor_rva": 0x100,
    });
    record(&mut db, &old, "signature", "reader", local);
    let retracted = changed(&artifact, json!({"revision": 2, "readiness": "retracted"}));
    db.replace_shared_snapshot(2, &[retracted]).unwrap();
    let plan = reconcile::apply(db.conn_mut(), &input).unwrap();
    assert!(plan.writes.is_empty() && plan.carried.is_empty());
    assert_eq!(plan.quarantined[0].code, "withdrawn", "{plan:#?}");
    assert_eq!(db.facts(&new).unwrap(), []);
}
