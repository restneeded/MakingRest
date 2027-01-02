//! `reconcile`: what follows from one build to the next, what does not, and that it is all or
//! nothing.

use makingrest_bindb::reconcile::{ArtifactGraph, DiffRows, Input, Item, Plan, apply, plan};
use makingrest_bindb::registry::{Edge, Node};
use makingrest_bindb::{BinaryDb, FactWrite, Feature, RoleBinding};
use makingrest_wbcore::address::AddressRef;
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Confidence, FactStatus, Source, TypedFailure};
use serde_json::{Value, json};

const OLD: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const NEW: &str = "2222222222222222222222222222222222222222222222222222222222222222";

/// At one time, so that two plans can be compared.
fn source() -> Source {
    Source {
        at: 1_700_000_000_000,
        ..Source::new("test", "1.0", Provenance::Derived)
    }
}

fn record(db: &mut BinaryDb, binary: &str, kind: &str, key: &str, value: Value) {
    db.record_fact(&FactWrite {
        binary_id: binary.into(),
        kind: kind.into(),
        key: key.into(),
        value,
        status: FactStatus::Observed,
        confidence: Confidence::High,
        source: source(),
        evidence: None,
        carried_from: None,
    })
    .unwrap();
}

fn at(rva: u64) -> Value {
    json!({"address": AddressRef::module_rva("game.exe", rva)})
}

fn node(key: &str, class: &str, name: &str, properties: Value) -> Node {
    serde_json::from_value(
        json!({"key": key, "class": class, "name": name, "properties": properties}),
    )
    .unwrap()
}

fn edge(from: &str, kind: &str, to: &str, ordinal: u32) -> Edge {
    Edge {
        from: from.into(),
        kind: kind.into(),
        to: to.into(),
        ordinal,
    }
}

/// A Source 2 schema where `Entity` derives from `Base`.
fn schema(name: &str, fields: &[(&str, &str, u64, &str)]) -> ArtifactGraph {
    let class = |name: &str| format!("module:game.exe/class:{name}");
    let mut nodes = vec![
        node(&class("Base"), "class", "Base", json!({})),
        node(&class("Entity"), "class", "Entity", json!({})),
    ];
    for (owner, field, offset, ty) in fields {
        nodes.push(node(
            &format!("{}/field:{field}", class(owner)),
            "field",
            field,
            json!({"offset": offset, "type": ty}),
        ));
    }
    ArtifactGraph {
        name: name.into(),
        kind: "source2_schema".into(),
        nodes,
        edges: vec![edge(&class("Entity"), "inherits", &class("Base"), 0)],
    }
}

/// Named addresses of the module.
fn offsets(name: &str, globals: &[(&str, u64)]) -> ArtifactGraph {
    ArtifactGraph {
        name: name.into(),
        kind: "named_offsets".into(),
        nodes: globals
            .iter()
            .map(|(name, rva)| {
                let key = format!("client/global:{name}");
                node(&key, "global", name, json!({"rva": rva}))
            })
            .collect(),
        edges: Vec::new(),
    }
}

/// A renderer whose bones are children of each other in the order given by `chain`, and have
/// their index from `order`.
fn rig(name: &str, chain: &[&str], order: &[&str]) -> ArtifactGraph {
    let key = |bone: &str| format!("file:{name}/object:{bone}");
    let mut nodes = vec![node(
        &key("body"),
        "SkinnedMeshRenderer",
        "body",
        json!({"bones": order.len()}),
    )];
    nodes.extend(
        chain
            .iter()
            .map(|b| node(&key(b), "Transform", b, json!({}))),
    );
    let mut edges: Vec<Edge> = chain
        .windows(2)
        .map(|pair| edge(&key(pair[0]), "child", &key(pair[1]), 0))
        .collect();
    for (n, bone) in order.iter().enumerate() {
        edges.push(edge(&key("body"), "bone", &key(bone), n as u32));
    }
    ArtifactGraph {
        name: name.into(),
        kind: "unity_bundle".into(),
        nodes,
        edges,
    }
}

fn row(old: u64, new: u64, basis: &str, confidence: u64) -> Value {
    json!({"basis": basis, "confidence": confidence,
           "old": {"rva": format!("{old:#x}")}, "new": {"rva": format!("{new:#x}")}})
}

const FIELDS: [(&str, &str, u64, &str); 4] = [
    ("Entity", "position", 0x30, "Vector"),
    ("Entity", "health", 0x50, "int32"),
    ("Entity", "team", 0x58, "uint8"),
    ("Entity", "bones", 0x70, "CSkeleton*"),
];

const MOVED: [(&str, &str, u64, &str); 4] = [
    ("Entity", "position", 0x38, "Vector"),
    ("Entity", "health", 0x50, "int32"),
    ("Entity", "team", 0x60, "uint8"),
    ("Entity", "bones", 0x78, "CSkeleton*"),
];

const GLOBALS: [(&str, u64); 3] = [
    ("dwViewMatrix", 0x5000),
    ("dwEntityList", 0x5100),
    ("dwLocalPlayer", 0x5200),
];

const BONES: [&str; 3] = ["hips", "spine", "head"];

/// What a run compares. The signature matches at every address of `found`.
struct Case {
    diff: Option<DiffRows>,
    old: Vec<ArtifactGraph>,
    new: Vec<ArtifactGraph>,
    found: Vec<u64>,
}

impl Case {
    /// An update that only moves things.
    fn new() -> Self {
        Self {
            diff: Some(DiffRows {
                identical: vec![row(0x1000, 0x1100, "exact_hash", 1000)],
                changed: vec![row(0x2000, 0x2200, "call_graph", 930)],
                added: vec![json!({"rva": "0x9000", "id": "n", "name": "fresh"})],
                removed: vec![json!({"rva": "0x3000", "id": "o", "name": "dropped"})],
                unmatched: Vec::new(),
            }),
            old: vec![
                schema("old.json", &FIELDS),
                offsets("old.txt", &GLOBALS),
                rig("old.bundle", &BONES, &BONES),
            ],
            new: vec![
                schema("new.json", &MOVED),
                offsets("new.txt", &GLOBALS.map(|(name, rva)| (name, rva + 0x40))),
                rig("new.bundle", &BONES, &BONES),
            ],
            found: vec![0x1510],
        }
    }

    fn run<T>(&self, call: impl FnOnce(&Input<'_>) -> T) -> T {
        call(&Input {
            from: OLD,
            to: NEW,
            module: "game.exe",
            to_path: "C:\\games\\game.exe",
            to_size: 4096,
            diff: self.diff.as_ref(),
            old: &self.old,
            new: &self.new,
            scan: &|_, _| self.found.clone(),
            source: &source(),
        })
    }

    fn plan(&self, db: &BinaryDb) -> Result<Plan, TypedFailure> {
        self.run(|input| plan(db.conn(), input))
    }

    fn apply(&self, db: &mut BinaryDb) -> Result<Plan, TypedFailure> {
        self.run(|input| apply(db.conn_mut(), input))
    }
}

fn role(value: Value) -> RoleBinding {
    serde_json::from_value(value).unwrap()
}

/// The old build with facts of every kind and the roles made from them.
fn old_build() -> BinaryDb {
    let mut db = BinaryDb::open_in_memory().unwrap();
    for (name, rva) in GLOBALS {
        record(&mut db, OLD, "binding", name, at(rva));
    }
    for (class, name, offset, ty) in FIELDS {
        let key = format!("{class}::{name}");
        let value = json!({"class": class, "field": name, "offset": offset, "type": ty});
        record(&mut db, OLD, "field", &key, value);
    }
    record(
        &mut db,
        OLD,
        "function",
        "tick",
        json!({"rva": 0x1000, "size": 32}),
    );
    record(
        &mut db,
        OLD,
        "function",
        "draw",
        json!({"rva": 0x2000, "size": 64}),
    );
    record(
        &mut db,
        OLD,
        "function",
        "dropped",
        json!({"rva": 0x3000, "size": 16}),
    );
    record(
        &mut db,
        OLD,
        "signature",
        "writer",
        json!({"bytes": "aabbcc", "mask": "ffff00", "module_hint": "game.exe", "anchor_rva": 0x1410}),
    );
    record(&mut db, OLD, "note", "free text", json!({"text": "hello"}));
    let sourced = |name: &str, kind: &str, key: &str, ty: &str| {
        role(
            json!({"role": name, "source": {"kind": kind, "key": key}, "ty": ty,
                    "evidence": ["read"]}),
        )
    };
    let roles = vec![
        sourced("view_matrix", "binding", "dwViewMatrix", "f32[16]"),
        sourced("entity_list", "binding", "dwEntityList", "ptr"),
        role(json!({"role": "list_stride", "stride": 8})),
        sourced("local_player", "binding", "dwLocalPlayer", "ptr"),
        sourced("world_position", "field", "Entity::position", "f32[3]"),
        role(
            json!({"role": "health", "source": {"kind": "field", "key": "Entity::health"},
                    "ty": "i32", "min": 0, "max": 100, "evidence": ["read"]}),
        ),
        sourced("team", "field", "Entity::team", "u8"),
        sourced("skeleton_root", "field", "Entity::bones", "ptr"),
        role(json!({"role": "bone_links", "links": [[0, 1], [1, 2]]})),
    ];
    let roles = roles.into_iter().map(|r| (r, false)).collect();
    db.bind_visual_roles(OLD, roles, &source()).unwrap();
    db
}

fn code<'a>(items: &'a [Item], key: &str) -> Option<&'a str> {
    items.iter().find(|i| i.key == key).map(|i| i.code.as_str())
}

fn work<'a>(plan: &'a Plan, role: &str) -> Option<&'a str> {
    let found = plan.worklist.iter().find(|w| w.role == role);
    found.map(|w| w.code.as_str())
}

fn value(db: &BinaryDb, kind: &str, key: &str) -> Value {
    db.find_fact(NEW, kind, key).unwrap().unwrap().value
}

#[test]
fn a_dry_run_says_what_apply_stores_and_a_second_apply_changes_nothing() {
    let mut db = old_build();
    let case = Case::new();
    let before = db.export_jsonl().unwrap();
    let dry = case.plan(&db).unwrap();
    assert_eq!(db.export_jsonl().unwrap(), before);

    for (key, how) in [
        ("tick", "identical"),
        ("draw", "code_changed"),
        ("writer", "signature"),
        ("dwViewMatrix", "named_address"),
        ("Entity::position", "exact_schema_field"),
        ("view_matrix", "role"),
        ("bone_links", "role"),
    ] {
        assert_eq!(code(&dry.carried, key), Some(how), "{key}: {dry:#?}");
    }
    assert!(dry.worklist.is_empty(), "{:#?}", dry.worklist);
    assert!(dry.quarantined.is_empty(), "{:#?}", dry.quarantined);
    assert!(dry.conflicts.is_empty(), "{:#?}", dry.conflicts);
    assert_eq!(code(&dry.added, "fresh"), Some("function_added"));
    assert_eq!(code(&dry.removed, "dropped"), Some("function_removed"));
    assert!(code(&dry.changed, "draw").is_some());
    assert!(code(&dry.changed, "Entity::health").is_none());
    assert_eq!(dry.joints.status, "unchanged");
    assert_eq!(dry.not_reconciled["note"], 1);

    assert_eq!(case.apply(&mut db).unwrap(), dry);
    assert_eq!(
        value(&db, "function", "tick"),
        json!({"rva": 0x1100, "size": 32})
    );
    // The size was of the old code.
    assert_eq!(value(&db, "function", "draw"), json!({"rva": 0x2200}));
    assert_eq!(value(&db, "field", "Entity::position")["offset"], 0x38);
    assert_eq!(value(&db, "signature", "writer")["anchor_rva"], 0x1510);
    assert!(db.find_fact(NEW, "function", "dropped").unwrap().is_none());
    let fact = db.find_fact(NEW, "function", "tick").unwrap().unwrap();
    assert_eq!(fact.status, FactStatus::Inferred);
    assert_eq!(fact.confidence, Confidence::Medium);
    assert_eq!(fact.carried_from.as_deref(), Some(OLD));
    let status = db.visual_status(NEW, Feature::Overlay).unwrap();
    let place = |name: &str| &*status.roles.iter().find(|r| r.role == name).unwrap().at;
    assert_eq!(place("view_matrix"), "game.exe+0x5040");
    assert_eq!(place("team"), "+0x60");
    assert!(status.invalid.is_empty(), "{status:?}");
    // The old build is as it was.
    let old = db.find_fact(OLD, "function", "tick").unwrap().unwrap();
    assert!(!old.stale && old.revision == 1);

    let stored = db.export_jsonl().unwrap();
    let again = case.apply(&mut db).unwrap();
    assert!(again.writes.is_empty());
    assert_eq!(again.carried.len(), dry.carried.len());
    assert!(again.carried.iter().all(|i| i.present));
    assert_eq!(db.export_jsonl().unwrap(), stored);
}

#[test]
fn a_failed_write_leaves_nothing() {
    let mut db = old_build();
    // The roles are the last writes, so facts were stored before it.
    db.conn()
        .execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON facts WHEN NEW.key = 'visual::bone_links'
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
    let before = db.export_jsonl().unwrap();
    let error = Case::new().apply(&mut db).unwrap_err();
    assert!(error.message.contains("refused"), "{error:?}");
    assert_eq!(db.export_jsonl().unwrap(), before);
    assert!(db.find_fact(NEW, "function", "tick").unwrap().is_none());

    db.conn().execute_batch("DROP TRIGGER refuse").unwrap();
    assert!(!Case::new().apply(&mut db).unwrap().writes.is_empty());
}

#[test]
fn a_function_without_one_sure_match_is_quarantined() {
    let two = json!({"basis": "hash", "confidence": 1000, "old": {"rva": "0x1000"},
                     "new": [{"rva": "0x1100"}, {"rva": "0x1200"}]});
    let unmatched = json!({"old": [{"rva": "0x1000"}], "new": [{"rva": "0x1100"}]});
    let identical = |rows: Vec<Value>| DiffRows {
        identical: rows,
        ..DiffRows::default()
    };
    for (diff, why) in [
        (identical(vec![two]), "ambiguous_match"),
        (
            identical(vec![
                row(0x1000, 0x1100, "hash", 1000),
                row(0x1000, 0x1200, "hash", 1000),
            ]),
            "ambiguous_match",
        ),
        // Another function leads to the same place.
        (
            identical(vec![
                row(0x1000, 0x1100, "hash", 1000),
                row(0x1800, 0x1100, "hash", 1000),
            ]),
            "ambiguous_match",
        ),
        (
            DiffRows {
                unmatched: vec![unmatched],
                ..DiffRows::default()
            },
            "ambiguous_match",
        ),
        (
            identical(vec![row(0x1000, 0x1100, "hash", 899)]),
            "low_confidence",
        ),
        (DiffRows::default(), "no_evidence"),
    ] {
        let mut db = old_build();
        let case = Case {
            diff: Some(diff),
            ..Case::new()
        };
        let plan = case.apply(&mut db).unwrap();
        assert_eq!(code(&plan.quarantined, "tick"), Some(why));
        assert!(db.find_fact(NEW, "function", "tick").unwrap().is_none());
    }
    let case = Case {
        diff: None,
        ..Case::new()
    };
    let plan = case.plan(&old_build()).unwrap();
    assert_eq!(code(&plan.quarantined, "tick"), Some("not_compared"));
    assert_eq!(plan.functions, None);

    let bad = Case {
        diff: Some(identical(vec![json!({"old": {}, "new": {}})])),
        ..Case::new()
    };
    let error = bad.plan(&old_build()).unwrap_err();
    assert_eq!(error.code, "BinaryDiffInvalid");
}

#[test]
fn a_field_that_is_not_the_same_goes_to_the_worklist_and_only_its_role() {
    let change = |f: fn(&mut Vec<(&'static str, &'static str, u64, &'static str)>)| {
        let mut fields = MOVED.to_vec();
        f(&mut fields);
        schema("new.json", &fields)
    };
    for (new, why, removed) in [
        (change(|f| f[1].3 = "float32"), "type_changed", false),
        (
            change(|f| {
                f.remove(1);
            }),
            "field_removed",
            true,
        ),
        (change(|f| f[1].0 = "Base"), "moved_to_parent", false),
        (
            change(|f| f.push(("Entity", "health", 0x90, "int32"))),
            "ambiguous_field",
            false,
        ),
    ] {
        let mut db = old_build();
        let mut case = Case::new();
        case.new[0] = new;
        let plan = case.apply(&mut db).unwrap();
        let list = if removed {
            &plan.removed
        } else {
            &plan.quarantined
        };
        assert_eq!(code(list, "Entity::health"), Some(why), "{plan:#?}");
        let roles: Vec<_> = plan.worklist.iter().map(|w| w.role).collect();
        assert_eq!(roles, ["health"]);
        assert_eq!(work(&plan, "health"), Some(why));
        assert!(plan.worklist[0].command.contains("--query health"));
        let gone = db.find_fact(NEW, "field", "Entity::health").unwrap();
        assert!(gone.is_none());
        let status = db.visual_status(NEW, Feature::Overlay).unwrap();
        assert!(status.missing.contains(&"health"), "{status:?}");
        assert!(status.roles.iter().any(|r| r.role == "team"));
    }
}

#[test]
fn a_signature_follows_only_one_match() {
    for (found, why, removed) in [
        (vec![], "signature_missing", true),
        (vec![0x1510, 0x1610], "signature_ambiguous", false),
    ] {
        let case = Case {
            found,
            ..Case::new()
        };
        let plan = case.plan(&old_build()).unwrap();
        let list = if removed {
            &plan.removed
        } else {
            &plan.quarantined
        };
        assert_eq!(code(list, "writer"), Some(why));
    }
}

#[test]
fn sources_that_disagree_are_conflicts_and_nothing_is_replaced() {
    let mut db = old_build();
    // The new build already has another offset, and the code and a dump disagree on a function.
    record(
        &mut db,
        NEW,
        "field",
        "Entity::team",
        json!({"offset": 0x99}),
    );
    record(&mut db, NEW, "function", "draw", json!({"rva": 0x2200}));
    let mut case = Case::new();
    case.old.push(offsets("old2.txt", &[("dwTick", 0x1000)]));
    case.new.push(offsets("new2.txt", &[("dwTick", 0x1180)]));
    let plan = case.apply(&mut db).unwrap();
    assert_eq!(
        code(&plan.conflicts, "Entity::team"),
        Some("new_fact_differs")
    );
    assert_eq!(
        code(&plan.conflicts, "tick"),
        Some("artifact_and_diff_disagree")
    );
    assert_eq!(work(&plan, "team"), Some("new_fact_differs"));
    assert_eq!(value(&db, "field", "Entity::team"), json!({"offset": 0x99}));
    let draw = plan.carried.iter().find(|i| i.key == "draw").unwrap();
    assert!(draw.present);

    // A signature on a function that the code leads elsewhere.
    let mut db = old_build();
    record(
        &mut db,
        OLD,
        "signature",
        "start",
        json!({"bytes": "aabbcc", "mask": "ffff00", "module_hint": "game.exe", "anchor_rva": 0x1000}),
    );
    let plan = Case::new().plan(&db).unwrap();
    assert_eq!(
        code(&plan.conflicts, "start"),
        Some("signature_and_diff_disagree")
    );
}

#[test]
fn inputs_that_cannot_be_compared_are_typed_failures() {
    let db = old_build();
    let mut case = Case::new();
    case.new.push(schema("other.json", &FIELDS));
    let error = case.plan(&db).unwrap_err();
    assert_eq!(error.code, "ArtifactSourceConflict");
    assert!(error.message.contains("new.json") && error.message.contains("other.json"));

    let empty = BinaryDb::open_in_memory().unwrap();
    let case = Case {
        old: Vec::new(),
        ..Case::new()
    };
    assert_eq!(case.plan(&empty).unwrap_err().code, "NoOldFacts");
    let same = Case::new().run(|input| {
        let input = Input {
            to: input.from,
            old: input.old,
            new: input.new,
            ..*input
        };
        plan(db.conn(), &input)
    });
    assert_eq!(same.unwrap_err().code, "TargetHashSame");
}

#[test]
fn a_stale_or_refuted_fact_does_not_follow() {
    let mut db = old_build();
    let mut write = FactWrite {
        binary_id: OLD.into(),
        kind: "function".into(),
        key: "tick".into(),
        value: json!({"rva": 0x1000, "size": 32}),
        status: FactStatus::Refuted,
        confidence: Confidence::High,
        source: source(),
        evidence: None,
        carried_from: None,
    };
    db.record_fact(&write).unwrap();
    write.key = "draw".into();
    let plan = Case::new().plan(&db).unwrap();
    assert_eq!(code(&plan.quarantined, "tick"), Some("refuted"));
    assert!(code(&plan.carried, "draw").is_some());
}

#[test]
fn joints_without_poses_follow_only_where_they_were() {
    let swapped = ["hips", "head", "spine"];
    for (new, status) in [
        // The same bones with another index, then with another parent, then one fewer.
        (Some(rig("new.bundle", &BONES, &swapped)), "unproven"),
        (Some(rig("new.bundle", &swapped, &BONES)), "changed"),
        (Some(rig("new.bundle", &BONES[..2], &BONES[..2])), "changed"),
        (None, "not_checked"),
    ] {
        let mut db = old_build();
        let mut case = Case::new();
        case.new.truncate(2);
        case.new.extend(new);
        let plan = case.apply(&mut db).unwrap();
        assert_eq!(plan.joints.status, status, "{:?}", plan.joints);
        assert!(!plan.joints.differences.is_empty());
        let roles: Vec<_> = plan.worklist.iter().map(|w| w.role).collect();
        assert_eq!(roles, ["bone_links"]);
        assert_eq!(
            work(&plan, "bone_links"),
            Some(&*format!("joints_{status}"))
        );
        // The pointer to the bones is a field like any other.
        assert!(code(&plan.carried, "skeleton_root").is_some());
    }

    let mut partial = Case::new();
    partial.new[2].nodes[0] = node(
        "file:new.bundle/object:body",
        "SkinnedMeshRenderer",
        "body",
        json!({"bones": 3, "unresolved_bone_count": 1}),
    );
    let plan = partial.plan(&old_build()).unwrap();
    assert_eq!(plan.joints.status, "incomplete");
}

/// A bone with its parent, and how far it is from it.
type Joint<'a> = (&'a str, &'a str, f64);

const BODY: [Joint; 6] = [
    ("hips", "", 1.0),
    ("spine", "hips", 0.5),
    ("twist", "spine", 0.1),
    ("head", "twist", 0.4),
    ("hand_l", "spine", 0.7),
    ("hand_r", "spine", -0.7),
];
/// `twist` only connects, and a place is empty.
const ORDER: [&str; 6] = ["hips", "spine", "", "head", "hand_l", "hand_r"];
const REORDERED: [&str; 6] = ["head", "hand_r", "", "hips", "hand_l", "spine"];

/// A renderer with the rest pose of each bone and a mesh with their bind poses. An empty name in
/// `order` is an empty place.
fn skinned(file: &str, class: &str, body: &str, joints: &[Joint], order: &[&str]) -> ArtifactGraph {
    let key = |name: &str| format!("file:{file}/object:{name}");
    let empty: Vec<Value> = (order.iter().enumerate())
        .filter(|(_, bone)| bone.is_empty())
        .map(|(n, _)| json!({"ordinal": n, "resolution": "null"}))
        .collect();
    let mut nodes = vec![
        node(
            &key(body),
            class,
            body,
            json!({"bones": order.len(), "unresolved_bone_count": empty.len(),
                   "unresolved_bones": empty}),
        ),
        node(
            &key("mesh"),
            "Mesh",
            "",
            json!({"bind_pose_hashes": order.iter().map(|b| format!("of {b}")).collect::<Vec<_>>()}),
        ),
    ];
    let mut edges = vec![edge(&key(body), "mesh", &key("mesh"), 0)];
    for (name, parent, length) in joints {
        nodes.push(
            serde_json::from_value(json!({
                "key": key(name), "class": "Transform", "name": name,
                "transforms": [{"name": "local", "space": "parent", "matrix":
                    [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, length, 0.0, 0.0, 1.0, 0.0]}],
            }))
            .unwrap(),
        );
        if !parent.is_empty() {
            edges.push(edge(&key(parent), "child", &key(name), 0));
        }
    }
    for (n, bone) in order.iter().enumerate().filter(|(_, b)| !b.is_empty()) {
        edges.push(edge(&key(body), "bone", &key(bone), n as u32));
    }
    ArtifactGraph {
        name: file.into(),
        kind: "unity_bundle".into(),
        nodes,
        edges,
    }
}

fn body(file: &str, joints: &[Joint], order: &[&str]) -> ArtifactGraph {
    skinned(file, "SkinnedMeshRenderer", "body", joints, order)
}

/// `hitbox_bone` is the head, `bone_links` are of the spine and the hands.
fn models(old: Vec<ArtifactGraph>, new: Vec<ArtifactGraph>) -> (BinaryDb, Case) {
    let mut db = old_build();
    for (name, offset) in [("visible", 0x80), ("bone_flags", 0x88)] {
        let value = json!({"class": "Entity", "field": name, "offset": offset, "type": "uint32"});
        record(&mut db, OLD, "field", &format!("Entity::{name}"), value);
    }
    let flags = json!({"role": "bone_visibility", "ty": "u32", "evidence": ["read"],
                       "source": {"kind": "field", "key": "Entity::bone_flags"}});
    let roles = vec![
        role(json!({"role": "bone_links", "links": [[0, 1], [1, 4], [1, 5]]})),
        role(flags),
        role(json!({"role": "hitbox_bone", "bone": 3})),
    ];
    let roles = roles.into_iter().map(|r| (r, true)).collect();
    db.bind_visual_roles(OLD, roles, &source()).unwrap();
    let mut case = Case::new();
    let fields = |fields: &[(&'static str, &'static str, u64, &'static str)], offset| {
        let mut fields = fields.to_vec();
        fields.push(("Entity", "bone_flags", offset, "uint32"));
        fields
    };
    case.old[0] = schema("old.json", &fields(&FIELDS, 0x88));
    case.new[0] = schema("new.json", &fields(&MOVED, 0x98));
    case.old.truncate(2);
    case.new.truncate(2);
    case.old.extend(old);
    case.new.extend(new);
    (db, case)
}

/// The joint roles that stopped, with why.
fn stopped(plan: &Plan) -> Vec<(&str, &str)> {
    let rows = plan.worklist.iter();
    rows.map(|w| (w.role, w.code.as_str())).collect()
}

const ALL: [&str; 3] = ["bone_links", "bone_visibility", "hitbox_bone"];

#[test]
fn reordered_joints_move_in_every_role_at_once() {
    let (mut db, case) = models(
        vec![body("old.bundle", &BODY, &ORDER)],
        vec![body("new.bundle", &BODY, &REORDERED)],
    );
    let before = db.export_jsonl().unwrap();
    let dry = case.plan(&db).unwrap();
    assert_eq!(db.export_jsonl().unwrap(), before);
    assert_eq!(stopped(&dry), [], "{dry:#?}");
    assert_eq!(dry.joints.status, "mapped");
    let mut moved = dry.joints.moved.clone();
    moved.sort_unstable();
    assert_eq!(moved, [(0, 3), (1, 5), (3, 0), (5, 1)]);
    for name in ALL {
        assert_eq!(code(&dry.carried, name), Some("role"));
    }

    // The last joint role fails, and then nothing of the others is there.
    db.conn()
        .execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON facts WHEN NEW.key = 'visual::hitbox_bone'
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
    assert!(case.apply(&mut db).is_err());
    assert_eq!(db.export_jsonl().unwrap(), before);
    db.conn().execute_batch("DROP TRIGGER refuse").unwrap();

    assert_eq!(case.apply(&mut db).unwrap(), dry);
    let links = value(&db, "binding", "visual::bone_links");
    assert_eq!(links["links"], json!([[3, 5], [5, 4], [5, 1]]));
    assert_eq!(value(&db, "binding", "visual::hitbox_bone")["bone"], 0);
    let old = db.find_fact(OLD, "binding", "visual::hitbox_bone").unwrap();
    assert_eq!(old.unwrap().value["bone"], 3);

    // A second run starts from the old places again, and does not move the new ones twice.
    let stored = db.export_jsonl().unwrap();
    let again = case.apply(&mut db).unwrap();
    assert!(again.writes.is_empty());
    assert!(
        again
            .carried
            .iter()
            .all(|i| i.present && i.code != "own_binding")
    );
    assert_eq!(db.export_jsonl().unwrap(), stored);
}

#[test]
fn joints_that_the_new_build_already_has_are_its_own() {
    let (mut db, case) = models(
        vec![body("old.bundle", &BODY, &ORDER)],
        vec![body("new.bundle", &BODY, &REORDERED)],
    );
    let own = role(json!({"role": "bone_links", "links": [[0, 1]]}));
    case.apply(&mut db).unwrap();
    db.bind_visual_roles(NEW, vec![(own, true)], &source())
        .unwrap();
    let plan = case.apply(&mut db).unwrap();
    assert_eq!(code(&plan.carried, "bone_links"), Some("own_binding"));
    let links = value(&db, "binding", "visual::bone_links");
    assert_eq!(links["links"], json!([[0, 1]]));
}

#[test]
fn a_joint_that_is_not_the_same_stops_only_its_roles() {
    let with = |f: &dyn Fn(&mut Vec<Joint<'static>>)| {
        let mut joints = BODY.to_vec();
        f(&mut joints);
        body("new.bundle", &joints, &REORDERED)
    };
    let mut bind = body("new.bundle", &BODY, &REORDERED);
    bind.nodes[1]
        .properties
        .get_mut("bind_pose_hashes")
        .unwrap()[0] = json!("of another");
    let mut no_bind = body("new.bundle", &BODY, &REORDERED);
    no_bind.nodes[1].properties.remove("bind_pose_hashes");
    let no_head: Vec<_> = REORDERED.map(|b| if b == "head" { "" } else { b }).into();
    let links = ("bone_links", "joints_changed");
    let head = [
        ("bone_visibility", "joints_changed"),
        ("hitbox_bone", "joints_changed"),
    ];
    for (what, new, stops) in [
        ("length", with(&|j| j[3].2 = 0.6), head.to_vec()),
        // The bone between two that are used is part of the segment.
        ("connecting", with(&|j| j[2].2 = 0.3), head.to_vec()),
        ("parent", with(&|j| j[3].1 = "hand_l"), head.to_vec()),
        ("bind pose", bind, head.to_vec()),
        ("gone", body("new.bundle", &BODY, &no_head), head.to_vec()),
        (
            "hand",
            with(&|j| j[4].2 = 0.9),
            vec![links, ("bone_visibility", "joints_changed")],
        ),
        (
            "no bind poses",
            no_bind,
            ALL.map(|name| (name, "joints_unproven")).to_vec(),
        ),
    ] {
        let (mut db, case) = models(vec![body("old.bundle", &BODY, &ORDER)], vec![new]);
        let plan = case.apply(&mut db).unwrap();
        assert_eq!(stopped(&plan), stops, "{what}: {:#?}", plan.joints);
        assert!(!plan.joints.differences.is_empty());
        for name in ALL {
            let fact = db.find_fact(NEW, "binding", &format!("visual::{name}"));
            let stops = stops.iter().any(|(role, _)| *role == name);
            assert_eq!(fact.unwrap().is_none(), stops, "{what}: {name}");
        }
        assert!(code(&plan.carried, "skeleton_root").is_some());
    }
}

#[test]
fn a_joint_with_another_root_follows_only_by_a_unique_name() {
    // The whole skeleton is in another object now.
    let mut joints = vec![("rig", "", 0.0)];
    joints.extend(BODY);
    joints[1].1 = "rig";
    let old = || vec![body("old.bundle", &BODY, &ORDER)];
    let (db, case) = models(old(), vec![body("new.bundle", &joints, &REORDERED)]);
    let plan = case.plan(&db).unwrap();
    assert_eq!(stopped(&plan), []);
    assert_eq!(plan.joints.status, "mapped");

    // Another bone with the name of the head.
    let mut new = body("new.bundle", &joints, &REORDERED);
    let hand = new.nodes.iter_mut().find(|n| n.name == "hand_l").unwrap();
    hand.name = "head".into();
    let (db, case) = models(old(), vec![new]);
    let plan = case.plan(&db).unwrap();
    assert_eq!(work(&plan, "hitbox_bone"), Some("joints_ambiguous"));
    assert_eq!(work(&plan, "bone_links"), Some("joints_changed"));
}

#[test]
fn several_renderers_must_agree_where_each_can_be_the_one() {
    let hat =
        |file: &str, order: &[&str]| skinned(file, "SkinnedMeshRenderer", "hat", &BODY, order);
    let old = || body("old.bundle", &BODY, &ORDER);
    let new = || body("new.bundle", &BODY, &REORDERED);

    // An accessory without the joints of the roles says nothing of them, also if it is new.
    let (db, case) = models(
        vec![old(), hat("old_hat.bundle", &["head"])],
        vec![new(), hat("new_hat.bundle", &["twist", "head"])],
    );
    let plan = case.plan(&db).unwrap();
    assert_eq!(work(&plan, "bone_links"), None, "{:#?}", plan.joints);
    assert_eq!(work(&plan, "hitbox_bone"), None, "{:#?}", plan.joints);

    // Another part with all of the places, first in the same new order, then in its own.
    let (db, case) = models(
        vec![old(), hat("old_hat.bundle", &ORDER)],
        vec![new(), hat("new_hat.bundle", &REORDERED)],
    );
    assert_eq!(stopped(&case.plan(&db).unwrap()), []);
    let (db, case) = models(
        vec![old(), hat("old_hat.bundle", &ORDER)],
        vec![new(), hat("new_hat.bundle", &ORDER)],
    );
    let plan = case.plan(&db).unwrap();
    assert_eq!(stopped(&plan), ALL.map(|name| (name, "joints_ambiguous")));

    // Two new files that disagree on one renderer. Only the head is elsewhere in the other.
    let other = ["", "hand_r", "head", "hips", "hand_l", "spine"];
    let other = body("other.bundle", &BODY, &other);
    let (db, case) = models(vec![old()], vec![new(), other]);
    let plan = case.plan(&db).unwrap();
    assert_eq!(
        stopped(&plan),
        [
            ("bone_visibility", "joints_ambiguous"),
            ("hitbox_bone", "joints_ambiguous")
        ],
        "{:#?}",
        plan.joints
    );
}

#[test]
fn a_replaced_model_stops_every_joint_role() {
    let joints = BODY.map(|(name, parent, length)| (name, parent, length * 1.2));
    let scaled = body("new.bundle", &joints, &ORDER);
    let renamed = skinned("new.bundle", "SkinnedMeshRenderer", "robot", &BODY, &ORDER);
    for new in [scaled, renamed] {
        let (mut db, case) = models(vec![body("old.bundle", &BODY, &ORDER)], vec![new]);
        let plan = case.apply(&mut db).unwrap();
        assert_eq!(stopped(&plan), ALL.map(|name| (name, "joints_changed")));
        assert_eq!(plan.joints.status, "changed");
        assert!(plan.joints.moved.is_empty());
    }
}

#[test]
fn a_bone_past_the_bits_of_its_flags_stops_the_flags() {
    let mut order = vec![""; 40];
    order[..6].copy_from_slice(&REORDERED);
    order[0] = "";
    order[39] = "head";
    let (db, case) = models(
        vec![body("old.bundle", &BODY, &ORDER)],
        vec![body("new.bundle", &BODY, &order)],
    );
    let plan = case.plan(&db).unwrap();
    assert_eq!(
        stopped(&plan),
        [("bone_visibility", "joints_out_of_range")],
        "{:#?}",
        plan.joints
    );
}

#[test]
fn another_engine_has_the_same_rules_or_is_not_checked() {
    let skeleton = |file: &str, order: &[&str]| {
        let mut graph = skinned(file, "skeleton", "body", &BODY, order);
        graph.kind = "other_engine".into();
        graph
    };
    let (db, case) = models(
        vec![skeleton("old.model", &ORDER)],
        vec![skeleton("new.model", &REORDERED)],
    );
    let plan = case.plan(&db).unwrap();
    assert_eq!(stopped(&plan), []);
    assert_eq!(plan.joints.status, "mapped");

    // Bones without their places are no topology.
    let bare = |file: &str| {
        let mut graph = skeleton(file, &ORDER);
        graph.edges.retain(|e| e.kind != "bone");
        graph
    };
    let (db, case) = models(vec![bare("old.model")], vec![bare("new.model")]);
    let plan = case.plan(&db).unwrap();
    assert_eq!(stopped(&plan), ALL.map(|name| (name, "joints_not_checked")));
    assert_eq!(plan.joints.status, "not_checked");
}

/// The numbers of a `robrun_rig` are places in `joint_names`, which a new order leaves alone.
#[test]
fn joints_bound_by_name_keep_their_numbers_and_need_a_unique_name() {
    let mut renamed = body("new.bundle", &BODY, &REORDERED);
    let hand = renamed.nodes.iter_mut().find(|n| n.name == "hand_r");
    hand.unwrap().name = "head".into();
    for (new, stops) in [
        (body("new.bundle", &BODY, &REORDERED), None),
        (renamed, Some("joints_ambiguous")),
    ] {
        let (mut db, case) = models(vec![body("old.bundle", &BODY, &ORDER)], vec![new]);
        let mut names = vec![Value::Null; 22];
        names[0] = json!("hips");
        names[4] = json!("head");
        let roles = vec![
            role(
                json!({"role": "skeleton_root", "ty": "robrun_rig", "evidence": ["read"],
                        "source": {"kind": "field", "key": "Entity::bones"}}),
            ),
            role(json!({"role": "bone_links", "links": [[0, 4]], "joint_names": names})),
            role(json!({"role": "hitbox_bone", "bone": 4})),
        ];
        let roles = roles.into_iter().map(|r| (r, true)).collect();
        db.bind_visual_roles(OLD, roles, &source()).unwrap();
        let plan = case.apply(&mut db).unwrap();
        assert_eq!(work(&plan, "bone_links"), stops, "{:#?}", plan.joints);
        assert_eq!(work(&plan, "hitbox_bone"), stops, "{:#?}", plan.joints);
        if stops.is_none() {
            let links = value(&db, "binding", "visual::bone_links");
            assert_eq!(links["links"], json!([[0, 4]]));
            assert_eq!(links["joint_names"][4], "head");
            assert_eq!(value(&db, "binding", "visual::hitbox_bone")["bone"], 4);
        }
    }
}
