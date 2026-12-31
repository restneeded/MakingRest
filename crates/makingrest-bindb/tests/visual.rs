//! The visual-data recipe: what makes it READY, what is refused, and what an update keeps.

use makingrest_bindb::visual::Location;
use makingrest_bindb::{BinaryDb, FactKey, FactWrite, Feature, RoleBinding, VisualStatus};
use makingrest_wbcore::address::{AddressRef, PointerPath};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Confidence, FactStatus, Source};
use serde_json::{Value, json};

const REQUIRED: [&str; 6] = [
    "view_matrix",
    "entity_list",
    "list_stride",
    "local_player",
    "world_position",
    "health",
];

fn source() -> Source {
    Source::new("test", "1.0", Provenance::Derived)
}

fn record(db: &mut BinaryDb, binary: &str, kind: &str, key: &str, value: Value) -> i64 {
    db.record_fact(&FactWrite {
        binary_id: binary.into(),
        kind: kind.into(),
        key: key.into(),
        value,
        status: FactStatus::Observed,
        confidence: Confidence::Medium,
        source: source(),
        evidence: None,
        carried_from: None,
    })
    .unwrap()
    .id
}

fn at(rva: u64) -> Value {
    json!({"address": AddressRef::module_rva("game.exe", rva)})
}

fn role(value: Value) -> RoleBinding {
    serde_json::from_value(value).unwrap()
}

fn sourced(name: &str, kind: &str, key: &str, ty: &str) -> RoleBinding {
    role(
        json!({"role": name, "source": {"kind": kind, "key": key}, "ty": ty, "evidence": ["read"]}),
    )
}

/// The facts a complete recipe names.
fn discover(db: &mut BinaryDb, binary: &str) {
    record(db, binary, "binding", "Camera::matrix", at(0x5000));
    record(db, binary, "binding", "World::entities", at(0x5100));
    record(db, binary, "finding", "game.exe+0x5200", json!({}));
    for (key, offset, ty) in [
        ("Entity::position", 0x30, "f32"),
        ("Entity::head", 0x40, "f32"),
        ("Entity::health", 0x50, "float"),
        ("Entity::armor", 0x54, "i32"),
        ("Entity::team", 0x58, "i32"),
        ("Entity::name", 0x60, "cstr"),
        ("Entity::bones", 0x70, "ptr"),
    ] {
        record(
            db,
            binary,
            "field",
            key,
            json!({"offset": offset, "ty": ty}),
        );
    }
}

fn required() -> Vec<RoleBinding> {
    let mut health = sourced("health", "field", "Entity::health", "f32");
    health.min = Some(0.0);
    health.max = Some(100.0);
    vec![
        sourced("view_matrix", "binding", "Camera::matrix", "f32[16]"),
        sourced("entity_list", "binding", "World::entities", "ptr"),
        role(json!({"role": "list_stride", "stride": 8})),
        sourced("local_player", "finding", "game.exe+0x5200", "ptr"),
        sourced("feet", "field", "Entity::position", "f32[3]"),
        health,
    ]
}

fn optional() -> Vec<RoleBinding> {
    vec![
        sourced("head_position", "field", "Entity::head", "f32[3]"),
        sourced("armor", "field", "Entity::armor", "i32"),
        sourced("team", "field", "Entity::team", "i32"),
        sourced("name", "field", "Entity::name", "cstr"),
        sourced("skeleton_root", "field", "Entity::bones", "ptr"),
        role(json!({"role": "bone_links", "links": [[0, 1], [1, 2]]})),
    ]
}

fn bind(db: &mut BinaryDb, binary: &str, roles: Vec<RoleBinding>) -> Result<VisualStatus, String> {
    let roles = roles.into_iter().map(|r| (r, false)).collect();
    db.bind_visual_roles(binary, roles, &source())
        .map(|(_, status)| status)
        .map_err(|e| e.message)
}

fn names(status: &VisualStatus) -> Vec<&str> {
    status.roles.iter().map(|r| r.role).collect()
}

fn location<'a>(status: &'a VisualStatus, name: &str) -> &'a str {
    &status.roles.iter().find(|r| r.role == name).unwrap().at
}

#[test]
fn a_recipe_is_ready_only_with_every_role_bound_or_absent() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    let none = db.visual_status(&binary, Feature::Overlay).unwrap();
    assert_eq!((none.status, none.missing.len()), ("INCOMPLETE", 12));

    discover(&mut db, &binary);
    let part = bind(&mut db, &binary, required()).unwrap();
    assert_eq!(part.status, "INCOMPLETE");
    assert_eq!(names(&part), REQUIRED);
    assert_eq!(
        part.missing,
        [
            "head_position",
            "armor",
            "team",
            "name",
            "skeleton_root",
            "bone_links"
        ]
    );
    assert!(part.invalid.is_empty());
    let brief = db.brief(Some(&binary), None, 8000).unwrap();
    let line = brief.lines().nth(1).unwrap();
    assert!(
        line.starts_with(
            "Visual data: INCOMPLETE for overlay; missing head_position, armor, team,"
        ),
        "{brief}"
    );
    assert!(!line.contains("view_matrix"), "{line}");

    let full = bind(&mut db, &binary, optional()).unwrap();
    assert!(full.ready(), "{full:?}");
    assert_eq!(full, db.visual_status(&binary, Feature::Overlay).unwrap());
    assert_eq!(location(&full, "view_matrix"), "game.exe+0x5000");
    assert_eq!(location(&full, "local_player"), "game.exe+0x5200");
    assert_eq!(location(&full, "health"), "+0x50");
    assert_eq!(location(&full, "bone_links"), "0-1 1-2");

    let brief = db.brief(Some(&binary), None, 8000).unwrap();
    let state = "Visual data: READY for overlay only; chams VISIBILITY_MISSING, aim INCOMPLETE";
    assert!(brief.contains(&format!("{state}\n")), "{brief}");
    assert!(
        brief.contains("- view_matrix = game.exe+0x5000 f32[16] | binding `Camera::matrix`\n"),
        "{brief}"
    );
    assert!(brief.contains("- health = +0x50 f32 min 0 max 100 | field `Entity::health`\n"));
    assert!(!brief.contains("visual::"), "each role once:\n{brief}");
    // The state is there on a small budget too, and the budget holds on any.
    let small = db.brief(Some(&binary), None, 300).unwrap();
    assert!(small.contains(&format!("{state} (")), "{small}");
    for budget in 1..1500 {
        assert!(db.brief(Some(&binary), None, budget).unwrap().len() <= budget);
    }
}

#[test]
fn a_game_can_be_without_the_optional_roles() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "b".repeat(64);
    discover(&mut db, &binary);
    let absent = |name: &str| role(json!({"role": name, "absent": true}));
    let mut roles: Vec<_> = required()
        .into_iter()
        .filter(|role| role.role != "health")
        .collect();
    // Without a skeleton there are no links to bind.
    roles.extend(
        [
            "head_position",
            "health",
            "armor",
            "team",
            "name",
            "skeleton_root",
        ]
        .map(absent),
    );
    let status = bind(&mut db, &binary, roles).unwrap();
    assert!(status.ready(), "{status:?}");
    let error = bind(&mut db, &binary, vec![absent("world_position")]).unwrap_err();
    assert!(error.contains("cannot be absent"), "{error}");
}

#[test]
fn invalid_roles_are_refused_and_nothing_of_the_batch_is_stored() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "c".repeat(64);
    discover(&mut db, &binary);
    record(
        &mut db,
        &binary,
        "binding",
        "Heap::matrix",
        json!({"address": AddressRef::absolute(0x1000)}),
    );
    record(
        &mut db,
        &binary,
        "field",
        "Entity::far",
        json!({"offset": 0x7000_0000, "ty": "f32"}),
    );
    record(
        &mut db,
        &binary,
        "signature",
        "reader",
        json!({"bytes": "f30f108150000000", "mask": "ffffffffffffffff", "module_hint": "game.exe", "anchor_rva": 0x1000}),
    );
    let before = db.export_jsonl().unwrap();
    let with = |mut binding: RoleBinding, change: fn(&mut RoleBinding)| {
        change(&mut binding);
        binding
    };
    let health = || sourced("health", "field", "Entity::health", "f32");
    let reader = || sourced("health", "signature", "reader", "f32");
    for (bad, part) in [
        (
            sourced("mana", "field", "Entity::health", "f32"),
            "it is not one of view_matrix",
        ),
        (
            sourced("health", "field", "Entity::mana", "f32"),
            "has no field fact `Entity::mana`",
        ),
        (
            sourced("health", "field", "Entity::health", "cstr"),
            "is not one of",
        ),
        (
            sourced("health", "field", "Entity::health", "i32"),
            "does not agree with `f32`",
        ),
        (
            sourced("health", "binding", "Camera::matrix", "f32"),
            "has no offset",
        ),
        (
            sourced("health", "finding", "game.exe+0x5200", "f32"),
            "not an offset into every entity",
        ),
        (
            sourced("health", "field", "Entity::far", "f32"),
            "is not from 0 to",
        ),
        (
            sourced("view_matrix", "binding", "Heap::matrix", "f32[16]"),
            "is not in a module",
        ),
        (
            sourced("view_matrix", "binding", "Camera::matrix", "f32[12]"),
            "is not one of",
        ),
        (
            sourced("view_matrix", "field", "Entity::health", "f32[16]"),
            "does not locate it",
        ),
        (
            with(health(), |r| (r.min, r.max) = (Some(9.0), Some(9.0))),
            "is not below max",
        ),
        (
            with(health(), |r| r.max = Some(1e300)),
            "does not fit in f32",
        ),
        (with(health(), |r| r.stride = Some(8)), "it takes no stride"),
        (
            with(health(), |r| r.operand = Some(4)),
            "only for a signature",
        ),
        (
            with(health(), |r| r.source = None),
            "it needs the kind and key",
        ),
        (reader(), "needs the operand"),
        (
            with(reader(), |r| r.operand = Some(5)),
            "is not within the 8 bytes",
        ),
        (
            role(json!({"role": "list_stride", "stride": 8})),
            "needs a valid entity_list",
        ),
        (
            role(json!({"role": "bone_links", "links": [[0, 1]]})),
            "needs a valid skeleton_root",
        ),
        (
            sourced("armor", "field", "Entity::position", "f32"),
            "same place as world_position",
        ),
        (
            sourced("feet", "field", "Entity::head", "f32[3]"),
            "entry 0 binds it too",
        ),
    ] {
        let good = sourced("world_position", "field", "Entity::position", "f32[3]");
        let error = bind(&mut db, &binary, vec![good, bad]).unwrap_err();
        assert!(error.starts_with("batch entry 1: "), "{error}");
        assert!(error.contains(part), "{part}: {error}");
        assert_eq!(db.export_jsonl().unwrap(), before, "{part}");
    }

    // A stride is checked with a list, and links with a skeleton.
    let list = || sourced("entity_list", "binding", "World::entities", "ptr");
    let skeleton = || sourced("skeleton_root", "field", "Entity::bones", "ptr");
    let stride = |stride: u64| role(json!({"role": "list_stride", "stride": stride}));
    let links = |links: Value| role(json!({"role": "bone_links", "links": links}));
    for (parent, child, part) in [
        (list(), stride(0), "is not from 1 to"),
        (list(), stride(0x10_0001), "is not from 1 to"),
        (skeleton(), links(json!([])), "from 1 to"),
        (skeleton(), links(json!([[3, 3]])), "to itself"),
        (skeleton(), links(json!([[0, 1], [1, 0]])), "is there twice"),
        (skeleton(), links(json!([[0, 5000]])), "index over"),
    ] {
        let error = bind(&mut db, &binary, vec![parent, child]).unwrap_err();
        assert!(error.contains(part), "{part}: {error}");
        assert_eq!(db.export_jsonl().unwrap(), before, "{part}");
    }
}

#[test]
fn an_imported_static_path_locates_a_global_role() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "f".repeat(64);
    let mut import = |path: Value| {
        let value = json!({"offset": 8, "ty": "Player", "static": true, "static_path": path});
        record(&mut db, &binary, "field", "Player::local", value);
        let player = sourced("local_player", "field", "Player::local", "ptr");
        let bound = bind(&mut db, &binary, vec![player]);
        (bound, db.visual_status(&binary, Feature::Overlay).unwrap())
    };

    let (bound, status) = import(json!({"base_rva": "0x5000", "offsets": ["0xb8", "0x10"]}));
    assert_eq!(bound.unwrap(), status);
    assert!(status.invalid.is_empty(), "{status:?}");
    assert_eq!(names(&status), ["local_player"]);
    let base = AddressRef::module_rva("GameAssembly.dll", 0x5000);
    let path = PointerPath::new(base, vec![0xb8, 0x10]);
    assert_eq!(status.roles[0].location, Location::PointerPath { path });
    assert_eq!(
        location(&status, "local_player"),
        "[GameAssembly.dll+0x5000] -> +0xb8 -> +0x10"
    );

    // The game of another engine names its module.
    let (bound, status) =
        import(json!({"module": "Game.exe", "base_rva": "0x5000", "offsets": ["0x40"]}));
    assert_eq!(bound.unwrap(), status);
    let path = PointerPath::new(AddressRef::module_rva("Game.exe", 0x5000), vec![0x40]);
    assert_eq!(status.roles[0].location, Location::PointerPath { path });

    // The role is stored, so each of these also makes the stored one invalid.
    let module = |module: Value| json!({"module": module, "base_rva": "0x5000", "offsets": []});
    for (path, part) in [
        (module(json!(null)), "null is not the file name"),
        (module(json!(5)), "5 is not the file name"),
        (module(json!("")), "\"\" is not the file name"),
        (module(json!("../Game.exe")), "is not the file name"),
        (module(json!("C:\\Game.exe")), "is not the file name"),
        (module(json!("Game.exe+0x10")), "is not the file name"),
        (json!(null), "it has no base_rva"),
        (json!({"offsets": ["0xb8"]}), "it has no base_rva"),
        (
            json!({"base_rva": "here", "offsets": ["0xb8"]}),
            "\"here\" is not a hexadecimal number",
        ),
        (
            json!({"base_rva": "0x", "offsets": ["0xb8"]}),
            "is not a hexadecimal number",
        ),
        (
            json!({"base_rva": "0x0", "offsets": ["0xb8"]}),
            "is not in a module",
        ),
        (
            json!({"base_rva": "0x100000000", "offsets": ["0xb8"]}),
            "is not in a module",
        ),
        (json!({"base_rva": "0x5000"}), "it has no list of offsets"),
        (
            json!({"base_rva": "0x5000", "offsets": "0xb8"}),
            "it has no list of offsets",
        ),
        (
            json!({"base_rva": "0x5000", "offsets": ["0xb8", "0xzz"]}),
            "\"0xzz\" is not a hexadecimal number",
        ),
        (
            json!({"base_rva": "0x5000", "offsets": ["0xb8", 8]}),
            "8 is not a hexadecimal number",
        ),
    ] {
        let (bound, status) = import(path);
        let error = bound.unwrap_err();
        assert!(error.contains(part), "{part}: {error}");
        assert_eq!(invalid(&status), ["local_player"], "{part}");
        assert!(status.invalid[0].reason.contains(part), "{status:?}");
    }
}

#[test]
fn a_static_path_does_not_change_an_entity_role() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "f".repeat(64);
    let path = json!({"base_rva": "0x5000", "offsets": ["0xb8", "0x50"]});
    let value = json!({"offset": 0x50, "ty": "f32", "static_path": path});
    record(&mut db, &binary, "field", "Entity::health", value);
    let health = sourced("health", "field", "Entity::health", "f32");
    let status = bind(&mut db, &binary, vec![health]).unwrap();
    assert_eq!(location(&status, "health"), "+0x50");
}

fn with_path(binding: RoleBinding, path: &[u64]) -> RoleBinding {
    RoleBinding {
        path: path.to_vec(),
        ..binding
    }
}

#[test]
fn a_component_path_locates_an_entity_role() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "f".repeat(64);
    for (key, offset) in [("Health::value", 0x18), ("Shield::value", 0x18)] {
        let value = json!({"offset": offset, "ty": "f32"});
        record(&mut db, &binary, "field", key, value);
    }
    let health = |path: &[u64]| with_path(sourced("health", "field", "Health::value", "f32"), path);
    let armor = |path: &[u64]| with_path(sourced("armor", "field", "Shield::value", "f32"), path);

    let status = bind(&mut db, &binary, vec![health(&[0x30, 0x18])]).unwrap();
    assert_eq!(status, db.visual_status(&binary, Feature::Overlay).unwrap());
    let offsets = vec![0x30, 0x18];
    assert_eq!(
        status.roles[0].location,
        Location::ComponentPath { offsets }
    );
    assert_eq!(location(&status, "health"), "+0x30 -> +0x18");
    assert_eq!(
        json!(status.roles[0].location),
        json!({"form": "component_path", "offsets": [0x30, 0x18]})
    );

    // The same path is one place whatever the class; another component is another place.
    let error = bind(&mut db, &binary, vec![armor(&[0x30, 0x18])]).unwrap_err();
    assert!(error.contains("same place as health"), "{error}");
    let status = bind(&mut db, &binary, vec![armor(&[0x38, 0x18])]).unwrap();
    assert_eq!(location(&status, "armor"), "+0x38 -> +0x18");

    // A path of one offset is the same place as the plain field.
    let plain = sourced("armor", "field", "Health::value", "f32");
    let error = bind(&mut db, &binary, vec![health(&[0x18]), plain]).unwrap_err();
    assert!(error.contains("same place as health"), "{error}");

    // Without a path it is a field of the entity, as before.
    let status = bind(&mut db, &binary, vec![health(&[])]).unwrap();
    assert_eq!(status.roles[0].location, Location::Offset { offset: 0x18 });

    // The longest path with the largest offset.
    let mut longest = vec![0x10_0000; 15];
    longest.push(0x18);
    let status = bind(&mut db, &binary, vec![health(&longest)]).unwrap();
    assert!(status.invalid.is_empty(), "{status:?}");

    // The path does not follow a field that moves.
    let value = json!({"offset": 0x20, "ty": "f32"});
    record(&mut db, &binary, "field", "Health::value", value);
    let status = db.visual_status(&binary, Feature::Overlay).unwrap();
    assert_eq!(invalid(&status), ["health"]);
}

#[test]
fn a_path_is_stored_only_when_there_is_one() {
    let old = json!({"role": "health", "source": {"kind": "field", "key": "Entity::health"}, "ty": "f32", "evidence": ["read"]});
    let binding = role(old.clone());
    assert!(binding.path.is_empty());
    assert_eq!(json!(binding), old);

    let binding = with_path(binding, &[0x30, 0x50]);
    let stored = json!(binding);
    assert_eq!(stored["path"], json!([0x30, 0x50]));
    assert_eq!(role(stored), binding);
}

#[test]
fn a_path_that_does_not_lead_to_the_field_is_refused() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "f".repeat(64);
    discover(&mut db, &binary);
    let before = db.export_jsonl().unwrap();
    let health =
        |path: &[u64]| with_path(sourced("health", "field", "Entity::health", "f32"), path);
    let matrix = sourced("view_matrix", "binding", "Camera::matrix", "f32[16]");
    let absent = role(json!({"role": "armor", "absent": true}));
    let stride = role(json!({"role": "list_stride", "stride": 8}));
    let list = || sourced("entity_list", "binding", "World::entities", "ptr");
    for (bad, part) in [
        (
            health(&[0x30, 0x18]),
            "its path ends at +0x18, but the field is at +0x50",
        ),
        (health(&[0x50; 17]), "it needs a path of 1 to 16 offsets"),
        (
            health(&[0x10_0001, 0x50]),
            "path offset 1048577 is not from 0 to",
        ),
        (health(&[u64::MAX, 0x50]), "is not from 0 to"),
        (with_path(matrix, &[0x30, 0x18]), "it takes no path"),
        (
            with_path(absent, &[0x30, 0x18]),
            "it is absent, so it takes no path",
        ),
        (with_path(stride, &[0x8]), "it takes no path"),
    ] {
        let error = bind(&mut db, &binary, vec![list(), bad]).unwrap_err();
        assert!(error.starts_with("batch entry 1: "), "{error}");
        assert!(error.contains(part), "{part}: {error}");
        assert_eq!(db.export_jsonl().unwrap(), before, "{part}");
    }
}

#[test]
fn an_update_keeps_a_path_only_when_the_signature_has_its_last_offset() {
    for (mask, kept) in [("ffffffffffffff", true), ("ffffff00000000", false)] {
        let mut db = BinaryDb::open_in_memory().unwrap();
        let (old, new) = ("5".repeat(64), "6".repeat(64));
        sign(&mut db, &old, "health", "48", mask);
        let health = with_path(signed("health", "health", "f32"), &[0x30, 0x100]);
        let status = bind(&mut db, &old, vec![health]).unwrap();
        assert_eq!(location(&status, "health"), "+0x30 -> +0x100");
        let scan = |_: &[u8], _: &[u8]| vec![0x3000];
        makingrest_bindb::carry_missing_signatures(db.conn_mut(), &old, &new, scan, &source())
            .unwrap();
        let status = db.visual_status(&new, Feature::Overlay).unwrap();
        assert_eq!(names(&status).contains(&"health"), kept, "{mask}");
        assert!(status.invalid.is_empty(), "{status:?}");
    }
}

#[test]
fn a_role_follows_its_fact_and_is_invalid_when_the_fact_is() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "d".repeat(64);
    discover(&mut db, &binary);
    bind(&mut db, &binary, required()).unwrap();
    bind(&mut db, &binary, optional()).unwrap();

    record(&mut db, &binary, "binding", "Camera::matrix", at(0x6000));
    let moved = db.visual_status(&binary, Feature::Overlay).unwrap();
    assert_eq!(location(&moved, "view_matrix"), "game.exe+0x6000");

    let list = db
        .find_fact(&binary, "binding", "World::entities")
        .unwrap()
        .unwrap();
    db.mark_stale(list.id, "moved").unwrap();
    record(
        &mut db,
        &binary,
        "field",
        "Entity::health",
        json!({"offset": 0x50, "ty": "i32"}),
    );
    let status = db.visual_status(&binary, Feature::Overlay).unwrap();
    let invalid: Vec<&str> = status.invalid.iter().map(|r| r.role).collect();
    assert_eq!(invalid, ["entity_list", "list_stride", "health"]);
    assert!(status.missing.is_empty());
    let brief = db.brief(Some(&binary), None, 8000).unwrap();
    assert!(
        brief.contains(
            "INCOMPLETE for overlay; invalid entity_list (binding `World::entities` is stale: moved)"
        ),
        "{brief}"
    );
}

#[test]
fn a_confirmed_role_changes_only_with_a_confirmation() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "e".repeat(64);
    discover(&mut db, &binary);
    let team = || sourced("team", "field", "Entity::team", "i32");
    let other = || sourced("team", "field", "Entity::armor", "i32");
    let mut confirm = |binding, confirmed| {
        db.bind_visual_roles(&binary, vec![(binding, confirmed)], &source())
            .map(|(_, status)| location(&status, "team").to_string())
            .map_err(|e| e.message)
    };
    assert_eq!(confirm(team(), true).unwrap(), "+0x58");
    assert!(
        confirm(other(), false)
            .unwrap_err()
            .contains("it is confirmed")
    );
    assert_eq!(confirm(team(), false).unwrap(), "+0x58");
    assert_eq!(confirm(other(), true).unwrap(), "+0x54");
}

#[test]
fn binaries_do_not_share_roles() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let (one, two) = ("1".repeat(64), "2".repeat(64));
    discover(&mut db, &one);
    bind(&mut db, &one, required()).unwrap();
    assert_eq!(
        db.visual_status(&two, Feature::Overlay)
            .unwrap()
            .missing
            .len(),
        12
    );
    // The facts of one binary do not locate a role of another.
    let error = bind(&mut db, &two, required()).unwrap_err();
    assert!(error.contains("this binary has no binding fact"), "{error}");
    record(
        &mut db,
        &two,
        "field",
        "Entity::health",
        json!({"offset": 0x90, "ty": "f32"}),
    );
    bind(
        &mut db,
        &two,
        vec![sourced("health", "field", "Entity::health", "f32")],
    )
    .unwrap();
    let status = |id: &str| db.visual_status(id, Feature::Overlay).unwrap();
    assert_eq!(location(&status(&one), "health"), "+0x50");
    assert_eq!(location(&status(&two), "health"), "+0x90");
    assert_eq!(names(&status(&two)), ["health"]);
}

/// `mov rax, [rip + 0x100]`, with or without the displacement in the mask. The first byte
/// tells the signatures apart and places each in the module.
fn sign(db: &mut BinaryDb, binary: &str, key: &str, first: &str, mask: &str) {
    let anchor = 0x1000 + u64::from_str_radix(first, 16).unwrap() * 0x10;
    record(
        db,
        binary,
        "signature",
        key,
        json!({"bytes": format!("{first}8b0500010000"), "mask": mask, "module_hint": "game.exe", "anchor_rva": anchor}),
    );
}

fn signed(name: &str, key: &str, ty: &str) -> RoleBinding {
    let mut binding = sourced(name, "signature", key, ty);
    binding.operand = Some(3);
    if ty != "f32" {
        binding.next = Some(7);
    }
    binding
}

#[test]
fn an_update_keeps_the_roles_whose_signature_has_one_match() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let (old, new) = ("3".repeat(64), "4".repeat(64));
    discover(&mut db, &old);
    let exact = "ff".repeat(7);
    sign(&mut db, &old, "matrix", "48", "ffffff00000000");
    sign(&mut db, &old, "list", "49", "ffffff00000000");
    sign(&mut db, &old, "player", "4a", &exact);
    sign(&mut db, &old, "armor", "4b", &exact);
    sign(&mut db, &old, "health", "4c", &exact);
    let status = bind(
        &mut db,
        &old,
        vec![
            signed("view_matrix", "matrix", "f32[16]"),
            RoleBinding {
                sparse: true,
                ..signed("entity_list", "list", "ptr")
            },
            role(json!({"role": "list_stride", "stride": 8})),
            signed("local_player", "player", "ptr"),
            sourced("feet", "field", "Entity::position", "f32[3]"),
            signed("health", "health", "f32"),
            signed("armor", "armor", "f32"),
            role(json!({"role": "name", "absent": true})),
        ],
    )
    .unwrap();
    // The instruction ends at 0x1487 and reads 0x100 further.
    assert_eq!(location(&status, "view_matrix"), "game.exe+0x1587");
    assert_eq!(location(&status, "health"), "+0x100");

    let scan = |bytes: &[u8], _: &[u8]| match bytes[0] {
        0x4a => vec![],
        0x4b => vec![0x2000, 0x2100],
        first => vec![0x3000 + first as u64 * 0x10],
    };
    let carry = |db: &mut BinaryDb| {
        makingrest_bindb::carry_missing_signatures(db.conn_mut(), &old, &new, scan, &source())
            .unwrap()
    };
    let kept = [
        "view_matrix",
        "entity_list",
        "list_stride",
        "health",
        "name",
    ];
    let report = carry(&mut db);
    assert_eq!(report.visual_roles, kept);
    assert_eq!(report.stale, ["player"]);
    assert_eq!(report.ambiguous.len(), 1);

    let status = db.visual_status(&new, Feature::Overlay).unwrap();
    assert_eq!(names(&status), kept);
    assert_eq!(
        status.missing,
        [
            "local_player",
            "world_position",
            "head_position",
            "armor",
            "team",
            "skeleton_root",
            "bone_links"
        ]
    );
    assert!(status.invalid.is_empty(), "{status:?}");
    for role in &status.roles {
        assert_eq!(role.status, FactStatus::Inferred);
        assert_eq!(role.carried_from.as_deref(), Some(old.as_str()));
        assert_eq!(role.sparse, role.role == "entity_list");
    }
    // The mask leaves the new displacement open, so the old one is not used.
    assert_eq!(
        status.roles[0].location,
        Location::AddressOperand {
            operand: AddressRef::module_rva("game.exe", 0x3483),
            next: AddressRef::module_rva("game.exe", 0x3487),
        }
    );
    assert_eq!(location(&status, "health"), "+0x100");

    // Carrying again adds nothing.
    let before = db.export_jsonl().unwrap();
    assert!(carry(&mut db).visual_roles.is_empty());
    assert_eq!(db.export_jsonl().unwrap(), before);
}

#[test]
fn only_an_entity_list_is_sparse_and_an_old_one_is_not() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    discover(&mut db, &binary);
    // A recipe from before the setting has no `sparse`, and is still stored without it.
    let old = sourced("entity_list", "binding", "World::entities", "ptr");
    assert!(!old.sparse);
    assert_eq!(serde_json::to_value(&old).unwrap().get("sparse"), None);
    let status = bind(&mut db, &binary, required()).unwrap();
    assert!(status.roles.iter().all(|role| !role.sparse));
    bind(&mut db, &binary, optional()).unwrap();

    for binding in required().into_iter().chain(optional()) {
        if binding.role == "entity_list" {
            continue;
        }
        let name = binding.role.clone();
        let sparse = RoleBinding {
            sparse: true,
            ..binding
        };
        let err = bind(&mut db, &binary, vec![sparse]).unwrap_err();
        assert!(err.contains("it takes no sparse"), "{name}: {err}");
    }

    let sparse = RoleBinding {
        sparse: true,
        ..old.clone()
    };
    let text = serde_json::to_string(&sparse).unwrap();
    assert_eq!(serde_json::from_str::<RoleBinding>(&text).unwrap(), sparse);
    let confirmed = db
        .bind_visual_roles(&binary, vec![(sparse, true)], &source())
        .unwrap()
        .1;
    let list = &confirmed.roles[1];
    assert!(list.sparse);
    assert_eq!(
        list.to_string(),
        "entity_list = game.exe+0x5100 ptr sparse | binding `World::entities`"
    );
    // It is part of what was confirmed.
    let err = bind(&mut db, &binary, vec![old]).unwrap_err();
    assert!(err.contains("it is confirmed"), "{err}");
}

#[test]
fn only_an_entity_list_is_source2_paged_and_it_still_needs_a_stride() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    discover(&mut db, &binary);
    // The place holds a pointer, which is often stored as an integer.
    for (key, ty) in [("system", "u64"), ("pointer", "ptr"), ("scale", "f32")] {
        let mut value = at(0x5600);
        value["ty"] = json!(ty);
        record(&mut db, &binary, "binding", &format!("World::{key}"), value);
    }
    let paged = sourced("entity_list", "binding", "World::system", "source2_paged");
    let pointer = sourced("entity_list", "binding", "World::pointer", "source2_paged");
    bind(&mut db, &binary, vec![pointer]).unwrap();
    let scale = sourced("entity_list", "binding", "World::scale", "source2_paged");
    let error = bind(&mut db, &binary, vec![scale]).unwrap_err();
    assert!(error.contains("does not agree"), "{error}");

    let status = bind(&mut db, &binary, vec![paged.clone()]).unwrap();
    assert!(status.missing.contains(&"list_stride"), "{status:?}");
    let mut roles = required();
    roles[1] = paged;
    roles.extend(optional());
    let status = bind(&mut db, &binary, roles).unwrap();
    assert!(status.ready(), "{status:?}");
    assert_eq!(
        status.roles[1].to_string(),
        "entity_list = game.exe+0x5600 source2_paged | binding `World::system`"
    );

    for bad in [
        sourced("skeleton_root", "field", "Entity::bones", "source2_paged"),
        sourced("local_player", "binding", "World::system", "source2_paged"),
        sourced("entity_list", "binding", "World::system", "source2"),
    ] {
        let name = bad.role.clone();
        let error = bind(&mut db, &binary, vec![bad]).unwrap_err();
        assert!(error.contains("is not one of"), "{name}: {error}");
    }
}

#[test]
fn only_a_skeleton_root_is_source2_bones() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    discover(&mut db, &binary);
    let bones = sourced("skeleton_root", "field", "Entity::bones", "source2_bones");
    let status = bind(&mut db, &binary, vec![bones]).unwrap();
    let role = status
        .roles
        .iter()
        .find(|r| r.role == "skeleton_root")
        .unwrap();
    assert_eq!(role.ty.as_deref(), Some("source2_bones"));
    for bad in [
        sourced("entity_list", "binding", "World::entities", "source2_bones"),
        sourced(
            "local_player",
            "finding",
            "game.exe+0x5200",
            "source2_bones",
        ),
    ] {
        let error = bind(&mut db, &binary, vec![bad]).unwrap_err();
        assert!(error.contains("is not one of"), "{error}");
    }
}

#[test]
fn unity_cameras_and_il2cpp_dictionaries_have_their_own_global_types() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    discover(&mut db, &binary);
    for (key, offset) in [("camera", 0x5600), ("entities", 0x5700)] {
        let mut value = at(offset);
        value["ty"] = json!("ptr");
        record(&mut db, &binary, "binding", &format!("World::{key}"), value);
    }
    let roles = vec![
        sourced("view_matrix", "binding", "World::camera", "unity_camera"),
        sourced(
            "entity_list",
            "binding",
            "World::entities",
            "il2cpp_dictionary_i32",
        ),
    ];
    let status = bind(&mut db, &binary, roles).unwrap();
    assert_eq!(status.roles[0].ty.as_deref(), Some("unity_camera"));
    assert_eq!(status.roles[1].ty.as_deref(), Some("il2cpp_dictionary_i32"));
    for binding in [
        sourced("local_player", "finding", "game.exe+0x5200", "unity_camera"),
        sourced(
            "world_position",
            "field",
            "Entity::health",
            "il2cpp_dictionary_i32",
        ),
    ] {
        let error = bind(&mut db, &binary, vec![binding]).unwrap_err();
        assert!(error.contains("is not one of"), "{error}");
    }
}

#[test]
fn an_update_leaves_roles_and_signatures_of_the_new_binary_alone() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let (old, new) = ("5".repeat(64), "6".repeat(64));
    let exact = "ff".repeat(7);
    sign(&mut db, &old, "matrix", "48", &exact);
    sign(&mut db, &old, "health", "49", &exact);
    sign(&mut db, &old, "armor", "4a", &exact);
    let roles = vec![
        signed("view_matrix", "matrix", "f32[16]"),
        signed("health", "health", "f32"),
        signed("armor", "armor", "f32"),
    ];
    bind(&mut db, &old, roles).unwrap();
    // The new binary has its own health, and another instruction under the name `matrix`.
    record(
        &mut db,
        &new,
        "field",
        "Entity::health",
        json!({"offset": 0x90, "ty": "f32"}),
    );
    bind(
        &mut db,
        &new,
        vec![RoleBinding {
            source: Some(FactKey {
                kind: "field".into(),
                key: "Entity::health".into(),
            }),
            ..role(json!({"role": "health"}))
        }],
    )
    .unwrap();
    sign(&mut db, &new, "matrix", "4f", &exact);
    let scan = |_: &[u8], _: &[u8]| vec![0x3000];
    let report =
        makingrest_bindb::carry_missing_signatures(db.conn_mut(), &old, &new, scan, &source())
            .unwrap();
    assert_eq!(report.visual_roles, ["armor"]);
    let status = db.visual_status(&new, Feature::Overlay).unwrap();
    assert_eq!(location(&status, "health"), "+0x90");
    assert!(status.missing.contains(&"view_matrix"));
}

/// The facts for what can be seen of each entity, and for aiming.
fn discover_visibility(db: &mut BinaryDb, binary: &str) {
    for (key, offset, ty) in [
        ("Entity::visible", 0x80, "bool"),
        ("Entity::visible_bones", 0x84, "u32"),
        ("Entity::visible_at", 0x88, "f32"),
    ] {
        let value = json!({"offset": offset, "ty": ty});
        record(db, binary, "field", key, value);
    }
    record(db, binary, "binding", "View::angles", at(0x5300));
    record(db, binary, "binding", "View::target", at(0x5400));
}

fn visibility() -> RoleBinding {
    sourced("visibility", "field", "Entity::visible", "bool")
}

fn bone_visibility() -> RoleBinding {
    sourced("bone_visibility", "field", "Entity::visible_bones", "u32")
}

fn generation(max_age_ms: Option<u64>) -> RoleBinding {
    RoleBinding {
        max_age_ms,
        ..sourced("visibility_timestamp", "field", "Entity::visible_at", "f32")
    }
}

fn hitbox(bone: u32) -> RoleBinding {
    role(json!({"role": "hitbox_bone", "bone": bone}))
}

fn chams() -> Vec<RoleBinding> {
    vec![visibility(), bone_visibility(), generation(Some(250))]
}

fn aim() -> Vec<RoleBinding> {
    vec![
        hitbox(2),
        sourced("view_angles", "binding", "View::angles", "f32[2]"),
        sourced("crosshair", "binding", "View::target", "i32"),
    ]
}

fn invalid(status: &VisualStatus) -> Vec<&str> {
    status.invalid.iter().map(|r| r.role).collect()
}

#[test]
fn chams_and_aim_are_ready_only_with_fresh_visibility() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "7".repeat(64);
    discover(&mut db, &binary);
    discover_visibility(&mut db, &binary);
    bind(&mut db, &binary, required()).unwrap();
    // Two kinds of roles are missing, so it is not only the visibility.
    let status = db.visual_status(&binary, Feature::Chams).unwrap();
    assert_eq!(
        (status.status, status.visibility),
        ("INCOMPLETE", "VISIBILITY_MISSING")
    );

    let status = bind(&mut db, &binary, optional()).unwrap();
    assert_eq!((status.status, status.feature), ("READY", Feature::Overlay));
    let states: Vec<_> = status.features.iter().map(|f| f.status).collect();
    assert_eq!(states, ["READY", "VISIBILITY_MISSING", "INCOMPLETE"]);
    let status = db.visual_status(&binary, Feature::Chams).unwrap();
    assert!(!status.ready());
    assert_eq!(status.status, "VISIBILITY_MISSING");
    let all = ["visibility", "bone_visibility", "visibility_generation"];
    assert_eq!(status.missing, all);

    // One visibility role makes it a recipe for chams, also when nobody asks for them.
    let status = bind(&mut db, &binary, vec![visibility()]).unwrap();
    assert_eq!(
        (status.status, status.feature),
        ("VISIBILITY_MISSING", Feature::Chams)
    );
    assert_eq!(status.missing, all[1..]);
    let brief = db.brief(Some(&binary), None, 8000).unwrap();
    let state = "Visual data: VISIBILITY_MISSING for chams; missing bone_visibility, visibility_generation (";
    assert!(brief.contains(state), "{brief}");

    let status = bind(&mut db, &binary, chams()).unwrap();
    assert!(status.ready(), "{status:?}");
    assert_eq!((status.status, status.visibility), ("READY", "READY"));
    let brief = db.brief(Some(&binary), None, 8000).unwrap();
    for part in [
        "Visual data: READY for chams only; aim INCOMPLETE\n",
        "- visibility = +0x80 bool | field `Entity::visible`\n",
        "- visibility_generation = +0x88 f32 unknown after 250 ms without a change | field",
    ] {
        assert!(brief.contains(part), "{part}\n{brief}");
    }

    let status = db.visual_status(&binary, Feature::Aim).unwrap();
    assert_eq!(status.status, "INCOMPLETE");
    assert_eq!(status.missing, ["hitbox_bone", "view_angles", "crosshair"]);
    let status = bind(&mut db, &binary, aim()).unwrap();
    assert_eq!((status.status, status.feature), ("READY", Feature::Aim));
    assert_eq!(location(&status, "hitbox_bone"), "bone 2");
    assert_eq!(location(&status, "view_angles"), "game.exe+0x5300");
}

#[test]
fn aim_without_visibility_is_not_ready() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "8".repeat(64);
    discover(&mut db, &binary);
    discover_visibility(&mut db, &binary);
    let mut roles = required();
    roles.extend(optional());
    roles.extend(aim());
    let status = bind(&mut db, &binary, roles).unwrap();
    assert_eq!(
        (status.status, status.feature),
        ("VISIBILITY_MISSING", Feature::Aim)
    );
    // Bones are not needed one by one when the game does not tell them apart.
    let absent = role(json!({"role": "bone_visibility", "absent": true}));
    let roles = vec![visibility(), generation(Some(100)), absent];
    assert!(bind(&mut db, &binary, roles).unwrap().ready());
}

#[test]
fn visibility_that_is_not_fresh_for_each_entity_is_refused_whole() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "9".repeat(64);
    discover(&mut db, &binary);
    discover_visibility(&mut db, &binary);
    record(&mut db, &binary, "binding", "World::visible", at(0x5500));
    let flags = json!({"offset": 0x80, "ty": "u32"});
    record(&mut db, &binary, "field", "Entity::flags", flags);
    let before = db.export_jsonl().unwrap();
    let skeleton = || sourced("skeleton_root", "field", "Entity::bones", "ptr");
    let same = || RoleBinding {
        max_age_ms: Some(100),
        ..sourced("visibility_generation", "field", "Entity::flags", "u32")
    };
    for (roles, part) in [
        (
            vec![sourced("visibility", "binding", "World::visible", "bool")],
            "has no offset",
        ),
        (
            vec![sourced("visibility", "finding", "game.exe+0x5200", "bool")],
            "not an offset into every entity",
        ),
        (
            vec![sourced("visibility", "field", "Entity::visible_at", "f32")],
            "is not one of bool",
        ),
        (
            vec![role(json!({"role": "visibility", "absent": true}))],
            "it cannot be absent",
        ),
        (
            vec![RoleBinding {
                max_age_ms: Some(100),
                ..visibility()
            }],
            "it takes no max_age_ms",
        ),
        (vec![generation(Some(100))], "it needs a valid visibility"),
        (
            vec![visibility(), generation(None)],
            "it needs max_age_ms from 1 to 1000",
        ),
        (
            vec![visibility(), generation(Some(0))],
            "it needs max_age_ms from 1 to 1000",
        ),
        (
            vec![visibility(), generation(Some(1001))],
            "it needs max_age_ms from 1 to 1000",
        ),
        (vec![visibility(), same()], "same place as visibility"),
        (
            vec![visibility(), bone_visibility()],
            "it needs a valid skeleton_root",
        ),
        (
            vec![
                skeleton(),
                sourced("bone_visibility", "field", "Entity::visible", "bool"),
            ],
            "is not one of u32",
        ),
        (vec![hitbox(2)], "it needs a valid skeleton_root"),
        (
            vec![skeleton(), hitbox(4096)],
            "it needs a bone from 0 to 4095",
        ),
        (
            vec![skeleton(), bone_visibility(), hitbox(32)],
            "is not one of the 32 bits",
        ),
        (
            vec![sourced("view_angles", "field", "Entity::head", "f32[3]")],
            "does not locate it",
        ),
    ] {
        let mut batch = vec![sourced("health", "field", "Entity::health", "f32")];
        batch.extend(roles);
        let last = batch.len() - 1;
        let error = bind(&mut db, &binary, batch).unwrap_err();
        assert!(
            error.starts_with(&format!("batch entry {last}: ")),
            "{error}"
        );
        assert!(error.contains(part), "{part}: {error}");
        assert_eq!(db.export_jsonl().unwrap(), before, "{part}");
    }
}

#[test]
fn stale_or_refuted_visibility_is_not_ready() {
    let binary = "0".repeat(64);
    let after = |kind: &str, key: &str, op: &str| {
        let mut db = BinaryDb::open_in_memory().unwrap();
        discover(&mut db, &binary);
        discover_visibility(&mut db, &binary);
        for roles in [required(), optional(), chams()] {
            bind(&mut db, &binary, roles).unwrap();
        }
        let fact = db.find_fact(&binary, kind, key).unwrap().unwrap();
        db.update_fact_status(fact.id, op).unwrap();
        let status = db.visual_status(&binary, Feature::Overlay).unwrap();
        // It stays a recipe for chams and does not fall back to an overlay that is READY.
        assert_eq!(status.feature, Feature::Chams, "{key} {op}");
        assert_eq!(status.features[0].status, "READY", "{key} {op}");
        assert_eq!(status.visibility, status.status, "{key} {op}");
        assert!(status.missing.is_empty(), "{key} {op}");
        (status, db.brief(Some(&binary), None, 8000).unwrap())
    };
    for op in ["stale", "refute"] {
        for (kind, key, roles) in [
            (
                "field",
                "Entity::visible",
                &["visibility", "visibility_generation"][..],
            ),
            ("field", "Entity::visible_bones", &["bone_visibility"]),
            ("field", "Entity::visible_at", &["visibility_generation"]),
            (
                "binding",
                "visual::visibility_generation",
                &["visibility_generation"],
            ),
        ] {
            let (status, brief) = after(kind, key, op);
            assert_eq!(status.status, "VISIBILITY_MISSING", "{key} {op}");
            assert_eq!(invalid(&status), roles, "{key} {op}");
            let state = "Visual data: VISIBILITY_MISSING for chams; invalid ";
            assert!(brief.contains(state), "{brief}");
        }
    }
}

#[test]
fn binaries_do_not_share_visibility() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let (one, two) = ("a1".repeat(32), "b2".repeat(32));
    for binary in [&one, &two] {
        discover(&mut db, binary);
        bind(&mut db, binary, required()).unwrap();
        bind(&mut db, binary, optional()).unwrap();
    }
    discover_visibility(&mut db, &one);
    bind(&mut db, &one, chams()).unwrap();
    let error = bind(&mut db, &two, chams()).unwrap_err();
    assert!(error.contains("this binary has no field fact"), "{error}");
    let status = |id: &str| db.visual_status(id, Feature::Chams).unwrap();
    assert_eq!(status(&one).status, "READY");
    assert_eq!(status(&two).status, "VISIBILITY_MISSING");
    assert_eq!(status(&two).missing.len(), 3);
}

#[test]
fn an_update_keeps_visibility_only_with_what_it_depends_on() {
    let all = ["visibility", "bone_visibility", "visibility_generation"];
    // The first byte of the signature that is lost, and the visibility roles that are kept.
    for (lost, kept) in [
        (0x00, &all[..]),
        (0x50, &["bone_visibility"]),
        (0x51, &["visibility", "visibility_generation"]),
        (0x52, &["visibility", "visibility_generation"]),
        (0x53, &["visibility", "bone_visibility"]),
    ] {
        for matches in [vec![], vec![0x2000, 0x2100]] {
            let mut db = BinaryDb::open_in_memory().unwrap();
            let (old, new) = ("c3".repeat(32), "d4".repeat(32));
            let exact = "ff".repeat(7);
            for (key, first) in [("seen", "50"), ("bones", "51"), ("bits", "52")] {
                sign(&mut db, &old, key, first, &exact);
            }
            sign(&mut db, &old, "time", "53", "ffffff00000000");
            let field = |name: &str, key: &str, ty: &str| RoleBinding {
                next: None,
                ..signed(name, key, ty)
            };
            let roles = vec![
                field("visibility", "seen", "u8"),
                field("skeleton_root", "bones", "ptr"),
                field("bone_visibility", "bits", "u64"),
                RoleBinding {
                    max_age_ms: Some(200),
                    ..field("visibility_generation", "time", "u32")
                },
                hitbox(40),
            ];
            bind(&mut db, &old, roles).unwrap();
            let scan = |bytes: &[u8], _: &[u8]| match bytes[0] {
                first if first == lost => matches.clone(),
                first => vec![0x3000 + first as u64 * 0x10],
            };
            makingrest_bindb::carry_missing_signatures(db.conn_mut(), &old, &new, scan, &source())
                .unwrap();
            let status = db.visual_status(&new, Feature::Chams).unwrap();
            let found: Vec<&str> = names(&status)
                .into_iter()
                .filter(|name| all.contains(name))
                .collect();
            assert_eq!(found, kept, "{lost:x}");
            assert!(status.invalid.is_empty(), "{lost:x}: {status:?}");
            let state = if lost == 0 {
                "READY"
            } else {
                "VISIBILITY_MISSING"
            };
            assert_eq!(status.visibility, state, "{lost:x} {}", matches.len());
            // A hitbox is an index into the bones, so it goes with them.
            let has_hitbox = names(&status).contains(&"hitbox_bone");
            assert_eq!(has_hitbox, lost != 0x51, "{lost:x}");
            for role in &status.roles {
                assert_eq!(role.status, FactStatus::Inferred);
                if role.role == "visibility_generation" {
                    assert_eq!(role.max_age_ms, Some(200));
                    // Its offset is read from the new code.
                    assert!(matches!(role.location, Location::OffsetOperand { .. }));
                }
            }
        }
    }
}
