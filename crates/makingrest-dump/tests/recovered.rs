//! Joining Cpp2IL's recovered assemblies to an Il2CppDumper model.

#[path = "../../makingrest-static/tests/cpp2il_dll/mod.rs"]
mod cpp2il_dll;

use cpp2il_dll::*;
use makingrest_dump::adapters;
use makingrest_dump::il2cpp::recovered::{
    AddressCheck, BodyState, Link, MappedMethod, RecoveredMap, Unmatched, map_recovered,
};
use makingrest_dump::model::EngineModel;
use makingrest_wbcore::WbResult;

fn model() -> EngineModel {
    adapters::il2cpp::parse(include_str!("../../../fixtures/dumps/il2cpp/dump.cs")).unwrap()
}

fn map(files: &[(&str, Vec<u8>)]) -> WbResult<RecoveredMap> {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in files {
        std::fs::write(dir.path().join(name), bytes).unwrap();
    }
    map_recovered(dir.path(), &model())
}

const PLAYER: usize = 1;
const STATS: usize = 2;

/// The game's own assembly, with `Hit(float)` of `Player` at `hit`.
fn game(hit: u64) -> Vec<u8> {
    let out_player = [vec![0x10], class(PLAYER)].concat();
    let entity = vec![
        method("Hit", &[&[VOID], &[FLOAT]])
            .token(0x0600_0A01)
            .at(0x1000, 0x40)
            .body(recovered()),
        method("Dispose", &[&[VOID]])
            .token(0x0600_0A02)
            .at(0x1100, 3)
            .body(stub()),
    ];
    let player = vec![
        method("Hit", &[&[VOID], &[FLOAT]])
            .token(0x0600_0B01)
            .at(hit, 0x50)
            .body(recovered()),
        method("Hit", &[&[VOID], &[FLOAT], &class(STATS)])
            .token(0x0600_0B02)
            .at(0x1300, 0x60)
            .body(failed()),
        method("OnDisable", &[&[VOID]])
            .token(0x0600_0B03)
            .at(0x1100, 3)
            .body(recovered()),
        method("TryFind", &[&[BOOL], &out_player, &[STRING]])
            .fixed()
            .token(0x0600_0B04)
            .at(0x1400, 0x70)
            .body(getter()),
        method("Hit", &[&[VOID], &[INT]]).at(0x1900, 1).body(stub()),
        method("Added", &[&[VOID]]).at(0x1A00, 1).body(stub()),
    ];
    let mut stats = ty("", "Stats", Vec::new());
    stats.outer = Some(PLAYER);
    let mut pool = ty(
        "Game",
        "Pool`2",
        // TValue Rent(TKey)
        vec![
            method("Rent", &[&[0x13, 1], &[0x13, 0]])
                .token(0x0600_0C01)
                .at(0x1700, 0x20)
                .body(recovered()),
        ],
    );
    pool.generics = &["TKey", "TValue"];
    let types = vec![
        ty("Game", "Entity", entity),
        ty("Game", "Player", player),
        stats,
        pool,
        ty("Elsewhere", "Entity", vec![method("Hit", &[&[VOID]])]),
    ];
    assembly("Assembly-CSharp", true, types)
}

fn corlib() -> Vec<u8> {
    let dispose = vec![method("Dispose", &[&[VOID]]).token(0x0600_0001)];
    let types = vec![ty("System", "IDisposable", dispose)];
    assembly("mscorlib", true, types)
}

fn both(hit: u64) -> RecoveredMap {
    map(&[
        ("Assembly-CSharp.dll", game(hit)),
        ("mscorlib.dll", corlib()),
    ])
    .unwrap()
}

fn find<'a>(map: &'a RecoveredMap, class: &str, name: &str, signature: &str) -> &'a MappedMethod {
    let found = map
        .methods
        .iter()
        .find(|m| m.class.starts_with(class) && m.name == name && m.signature.contains(signature));
    found.unwrap_or_else(|| panic!("no {class}.{name} {signature}"))
}

fn joined(method: &MappedMethod) -> (&str, usize, AddressCheck) {
    match &method.link {
        Link::Joined {
            class,
            method,
            address,
        } => (class, *method, *address),
        other => panic!("{other:?}"),
    }
}

fn reason(method: &MappedMethod) -> Unmatched {
    match method.link {
        Link::Unmatched { reason } => reason,
        ref other => panic!("{other:?}"),
    }
}

#[test]
fn renumbered_methods_join_by_signature_and_keep_both_tokens() {
    let map = both(0x1200);
    let entity = find(&map, "Game.Entity", "Hit", "float");
    assert_eq!(entity.output_token, 0x0600_0004);
    assert_eq!(entity.original_token, Some(0x0600_0A01));
    assert_eq!(entity.native_length, Some(0x40));
    assert_eq!(joined(entity), ("Entity", 0, AddressCheck::Confirmed));
    assert!(entity.is_usable());

    // Overloads, and a parameter passed by address.
    let hit = find(&map, "Game.Player", "Hit", "(float)");
    assert_eq!(joined(hit), ("Player", 0, AddressCheck::Confirmed));
    let by = find(&map, "Game.Player", "Hit", "Stats");
    assert_eq!(joined(by), ("Player", 1, AddressCheck::Confirmed));
    let find_player = find(&map, "Game.Player", "TryFind", "static bool");
    assert_eq!(joined(find_player), ("Player", 3, AddressCheck::Confirmed));
    assert_eq!(map.of_method("Player", 3), Some(find_player));
}

#[test]
fn methods_can_share_an_address() {
    let map = both(0x1200);
    let names: Vec<&str> = map.at_rva(0x1100).map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["Dispose", "OnDisable"]);
    assert_eq!(map.summary.shared_rvas, 1);
    // An instance of a generic class has an address of its own.
    let rent = find(&map, "Game.Pool", "Rent", "");
    assert_eq!(
        joined(rent),
        ("Pool<TKey, TValue>", 0, AddressCheck::Confirmed)
    );
}

#[test]
fn an_address_the_dump_contradicts_is_not_usable() {
    let map = both(0x1250);
    let hit = find(&map, "Game.Player", "Hit", "(float)");
    assert_eq!(joined(hit), ("Player", 0, AddressCheck::Mismatch));
    assert_eq!(hit.body_state, Some(BodyState::Recovered));
    assert!(!hit.is_usable());
    assert_eq!(map.at_rva(0x1250).count(), 0);
    assert_eq!(map.summary.addresses[&AddressCheck::Mismatch], 1);
}

#[test]
fn an_address_inside_code_finds_every_method_that_has_it() {
    let mut map = both(0x1250);
    let names = |map: &RecoveredMap, rva| -> Vec<String> {
        let index = map.code_index();
        let found = index.containing(rva).map(|at| &map.methods[at]);
        found.map(|m| format!("{}.{}", m.class, m.name)).collect()
    };
    let none: [&str; 0] = [];
    assert_eq!(names(&map, 0xfff), none);
    assert_eq!(names(&map, 0x1000), ["Game.Entity.Hit"]);
    assert_eq!(names(&map, 0x103f), ["Game.Entity.Hit"]);
    assert_eq!(names(&map, 0x1040), none);
    let shared = ["Game.Entity.Dispose", "Game.Player.OnDisable"];
    assert_eq!(names(&map, 0x1102), shared);
    assert_eq!(names(&map, 0x1103), none);
    // The dump contradicts the address, or does not have the method.
    assert_eq!(names(&map, 0x1260), none);
    assert_eq!(names(&map, 0x1a00), none);

    // A length that reaches over later code gives both, also past the end of the later one.
    let entity = |m: &&mut MappedMethod| m.class == "Game.Entity" && m.name == "Hit";
    map.methods.iter_mut().find(entity).unwrap().native_length = Some(0x104);
    let over = [&shared[..], &["Game.Entity.Hit"]].concat();
    assert_eq!(names(&map, 0x1101), over);
    assert_eq!(names(&map, 0x1103), ["Game.Entity.Hit"]);
    // Without a length only the start is known.
    map.methods.iter_mut().find(entity).unwrap().native_length = None;
    assert_eq!(names(&map, 0x1000), none);
    assert_eq!(map.at_rva(0x1000).count(), 1);
    // One of two that share their code still counts without its own length.
    let dispose = |m: &&mut MappedMethod| m.class == "Game.Entity" && m.name == "Dispose";
    map.methods.iter_mut().find(dispose).unwrap().native_length = None;
    assert_eq!(names(&map, 0x1102), shared);
}

#[test]
fn only_recovered_bodies_count_as_recovered() {
    let map = both(0x1200);
    let states = |name, signature| find(&map, "Game.", name, signature).body_state;
    assert_eq!(states("Dispose", ""), Some(BodyState::Stub));
    assert_eq!(states("Hit", "Stats"), Some(BodyState::Failed));
    assert_eq!(states("TryFind", ""), None);
    for (name, signature) in [("Dispose", ""), ("Hit", "Stats"), ("TryFind", "")] {
        assert!(!find(&map, "Game.", name, signature).is_usable(), "{name}");
    }
    let summary = &map.summary;
    assert_eq!(summary.methods, 11);
    assert_eq!(summary.joined, 7);
    assert_eq!(summary.recovered, 4);
    assert_eq!(summary.stubs, 3);
    assert_eq!(summary.failed, 1);
    assert_eq!(summary.no_body, 2);
    assert_eq!(summary.undetermined, 1);
    // `Player.Unclear`.
    assert_eq!(summary.dump_only, 1);
}

#[test]
fn methods_the_dump_does_not_have_stay_apart() {
    let map = both(0x1200);
    for (class, name, signature, why) in [
        ("Game.Player", "Hit", "(int)", Unmatched::SignatureMismatch),
        ("Game.Player", "Added", "", Unmatched::MethodMissing),
        ("Elsewhere.Entity", "Hit", "", Unmatched::TypeMissing),
        (
            "System.IDisposable",
            "Dispose",
            "",
            Unmatched::TypeWithoutMethods,
        ),
    ] {
        assert_eq!(reason(find(&map, class, name, signature)), why);
    }
    // The same types in another assembly are others.
    let moved = map_of_other_assembly();
    assert!(
        moved
            .methods
            .iter()
            .all(|m| reason(m) == Unmatched::TypeMissing)
    );
}

fn map_of_other_assembly() -> RecoveredMap {
    map(&[("Plugin.dll", game(0x1200))]).unwrap()
}

#[test]
fn assemblies_of_another_build_are_refused() {
    let methods = vec![
        method("Hit", &[&[VOID], &[FLOAT]])
            .token(0x0600_0A01)
            .at(0x5000, 0x40)
            .body(recovered()),
    ];
    let dll = assembly("Game", true, vec![ty("Game", "Entity", methods)]);
    let error = map(&[("Assembly-CSharp.dll", dll)]).unwrap_err();
    assert!(error.to_string().contains("different builds"), "{error}");
}

#[test]
fn other_files_are_listed_and_a_folder_without_any_is_refused() {
    let other = assembly("Other", false, Vec::new());
    let junk = ("Broken.dll", b"MZ".to_vec());
    let map_all = map(&[
        ("Assembly-CSharp.dll", game(0x1200)),
        ("Other.dll", other.clone()),
        junk.clone(),
    ])
    .unwrap();
    assert_eq!(map_all.assemblies, ["Assembly-CSharp.dll"]);
    let ignored: Vec<&String> = map_all.ignored.keys().collect();
    assert_eq!(ignored, ["Broken.dll", "Other.dll"]);
    assert!(map(&[("Other.dll", other), junk]).is_err());
}

#[test]
fn the_map_survives_json_and_leaves_the_model_alone() {
    let map = both(0x1250);
    let text = serde_json::to_string(&map).unwrap();
    assert_eq!(serde_json::from_str::<RecoveredMap>(&text).unwrap(), map);

    let before = model();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Assembly-CSharp.dll"), game(0x1250)).unwrap();
    let after = before.clone();
    map_recovered(dir.path(), &after).unwrap();
    assert_eq!(before, after);
}
