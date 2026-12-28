//! What an IL2CPP dump says about generic, nested, inherited, and same-named types.
//! `fixtures/dumps/il2cpp` has the three files of one Il2CppDumper run.

use makingrest_bindb::BinaryDb;
use makingrest_dump::il2cpp::plan::ghidra_plan;
use makingrest_dump::il2cpp::{Kind, Layout, TypeDef, Types};
use makingrest_dump::{EngineModel, apply_to_db, import_file};
use makingrest_wbcore::{Confidence, FactStatus};
use serde_json::json;
use std::path::{Path, PathBuf};

fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/dumps/il2cpp")
}

fn model() -> EngineModel {
    import_file(&folder().join("dump.cs")).unwrap()
}

/// Imports only `dump.cs`, with some of it replaced.
fn changed(from: &str, to: &str) -> EngineModel {
    let text = std::fs::read_to_string(folder().join("dump.cs")).unwrap();
    assert!(text.contains(from), "{from}");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dump.cs");
    std::fs::write(&path, text.replace(from, to)).unwrap();
    import_file(&path).unwrap()
}

fn ty<'a>(model: &'a EngineModel, name: &str) -> &'a TypeDef {
    let types = &model.il2cpp.as_ref().unwrap().types;
    let found = types.iter().find(|t| t.name == name);
    found.unwrap_or_else(|| panic!("no {name}"))
}

fn layout(types: &Types, name: &str) -> Layout {
    let (at, args) = types.find(name).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    types.layout(at, &args)
}

/// Each field with its offset and whether that is inferred.
fn places(layout: &Layout) -> Vec<(&str, Option<u64>, bool)> {
    let fields = layout.fields.iter();
    fields
        .map(|s| (s.name.as_str(), s.offset, s.inferred))
        .collect()
}

#[test]
fn every_type_has_its_kind_namespace_and_assembly() {
    let model = model();
    let entity = ty(&model, "Entity");
    assert_eq!(entity.assembly.as_deref(), Some("Assembly-CSharp.dll"));
    assert_eq!(entity.namespace.as_deref(), Some("Game"));
    assert_eq!(entity.index, Some(3));
    // The dumper prints an empty namespace for nested types. It is that of the outer one,
    // also when that is generic and is written without its parameters.
    assert_eq!(
        ty(&model, "Player.State").namespace.as_deref(),
        Some("Game")
    );
    assert_eq!(ty(&model, "Player.State").kind, Kind::Enum);
    let entry = ty(&model, "Pool.Entry<TKey, TValue>");
    assert_eq!(entry.namespace.as_deref(), Some("Game"));
    assert_eq!(entry.params(), ["TKey", "TValue"]);
    assert_eq!(ty(&model, "IDisposable").kind, Kind::Interface);

    let state = model
        .enums
        .iter()
        .find(|e| e.name == "Player.State")
        .unwrap();
    assert_eq!(
        state.values,
        [("Idle".to_string(), 0), ("Dead".to_string(), 7)]
    );
    // An equals sign in a compiler type does not end the declaration.
    let data = model
        .find_field("<PrivateImplementationDetails>", "A1")
        .unwrap();
    assert_eq!((data.size, data.is_static), (24, true));
}

#[test]
fn types_with_one_name_stay_apart_by_namespace_and_then_assembly() {
    let model = model();
    let index = |class: &str, field: &str| model.find_field(class, field).unwrap().offset;
    assert_eq!(index("Game.Audio.Slot", "volume"), 0x10);
    assert_eq!(index("Assembly-CSharp!Game.UI.Slot", "index"), 0x10);
    assert_eq!(index("Plugin!Game.UI.Slot", "other"), 0x10);
    let types = Types::of_model(&model).unwrap();
    // Nothing says which one a bare name means.
    assert_eq!(types.find("Slot").unwrap_err().len(), 3);
    assert_eq!(types.find("Game.UI.Slot").unwrap_err().len(), 2);
    for name in ["Player", "Game.Player", "Game::Player"] {
        let (at, _) = types.find(name).unwrap();
        assert_eq!(types.get(at).name, "Player", "{name}");
    }
    assert!(types.find("Nothing").unwrap_err().is_empty());
}

#[test]
fn a_base_is_certain_only_when_the_dump_says_which_one() {
    let model = model();
    let parent = |name: &str| {
        let ty = ty(&model, name);
        (ty.parent.as_deref(), ty.parent_inferred)
    };
    // The first name after the colon is an interface when there is no base.
    assert_eq!(parent("Entity"), (None, false));
    assert_eq!(parent("Player"), (Some("Entity"), false));
    assert_eq!(parent("ScorePool"), (Some("Pool<byte, long>"), false));
    // `il2cpp.h` names the base in full, against what its namespace suggests.
    assert_eq!(parent("KeySlot"), (Some("Game.Audio.Slot"), false));
    // Three classes could be meant here, and the nearest one is only likely.
    assert_eq!(
        parent("WideSlot"),
        (Some("Assembly-CSharp!Game.UI.Slot"), true)
    );
    assert_eq!(parent("Drone"), (Some("MissingBase"), true));

    // A likely base makes its fields likely, but not those of the class itself.
    let types = Types::of_model(&model).unwrap();
    assert_eq!(
        places(&layout(&types, "WideSlot")),
        [("index", Some(0x10), true), ("width", Some(0x18), false)]
    );
    let drone = layout(&types, "Drone");
    assert_eq!(drone.missing_base.as_deref(), Some("MissingBase"));
    assert_eq!(places(&drone), [("fuel", Some(0x40), false)]);
}

#[test]
fn a_class_has_the_fields_of_its_bases_but_not_their_statics() {
    let model = model();
    let types = Types::of_model(&model).unwrap();
    let player = layout(&types, "Player");
    let fields: Vec<_> = player
        .fields
        .iter()
        .map(|s| (s.class.as_str(), s.name.as_str(), s.offset.unwrap(), s.size))
        .collect();
    assert_eq!(
        fields,
        [
            ("Entity", "id", 0x10, 4),
            // Private fields of a base and the class can have one name.
            ("Entity", "dirty", 0x14, 1),
            ("Player", "dirty", 0x18, 1),
            // The size of the enum is that of its numbers.
            ("Player", "state", 0x1C, 1),
            ("Player", "slot", 0x20, 8),
            ("Player", "stats", 0x28, 8),
        ]
    );
    assert!(player.fields.iter().all(|s| !s.inferred));
    let (at, _) = types.find("Player").unwrap();
    let statics: Vec<&str> = types.statics(at).collect();
    assert_eq!(
        statics,
        ["instance", "alive"],
        "no thread static or constant"
    );
    assert_eq!(types.read_as("Player.State"), "byte");
    assert_eq!(types.read_as("Slot"), "object");
}

#[test]
fn generic_classes_are_laid_out_for_each_instance_and_stay_inferred() {
    let model = model();
    let types = Types::of_model(&model).unwrap();
    // The dumper prints 0 for all of them. The base ends at 0x14 and is padded to 0x18.
    assert_eq!(
        places(&layout(&types, "Pool<TKey, TValue>")),
        [
            ("version", Some(0x10), false),
            ("last", Some(0x18), true),
            ("value", Some(0x20), true),
            ("count", Some(0x28), true),
        ]
    );
    let stats = layout(&types, "Pool<int, Player.Stats>");
    assert_eq!(
        places(&stats)[1..],
        [
            ("last", Some(0x18), true),
            ("value", Some(0x20), true),
            // The struct is 9 bytes, and takes up 16.
            ("count", Some(0x30), true),
        ]
    );
    assert_eq!(stats.fields[2].ty, "Player.Stats");
    // With a type nobody knows, everything behind it is open.
    assert_eq!(
        places(&layout(&types, "Pool<Missing, int>"))[1..],
        [
            ("last", None, true),
            ("value", None, true),
            ("count", None, true)
        ]
    );
    // A struct starts without a header.
    assert_eq!(
        places(&layout(&types, "Pool.Entry<int, long>")),
        [
            ("next", Some(0), true),
            ("key", Some(4), true),
            ("value", Some(8), true)
        ]
    );
    // The fields of a generic base, with what the class has for its parameters.
    assert_eq!(
        places(&layout(&types, "ScorePool")),
        [
            ("version", Some(0x10), false),
            ("last", Some(0x18), true),
            ("value", Some(0x20), true),
            ("count", Some(0x28), true),
            ("extra", Some(0x30), false),
        ]
    );
    // The dump says this class starts at 0x20, so what was worked out there is wrong.
    assert_eq!(
        places(&layout(&types, "OddPool")),
        [
            ("version", Some(0x10), false),
            ("last", Some(0x18), true),
            ("value", None, true),
            ("count", None, true),
            ("extra", Some(0x20), false),
        ]
    );
}

#[test]
fn stored_facts_keep_guesses_inferred_and_lay_out_the_same() {
    let model = model();
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    let written = apply_to_db(&mut db, &binary, &model, None).unwrap();
    let fields = db.facts_of_kind(&binary, "field").unwrap();
    assert_eq!(fields.len(), written.fields, "no two fields share a key");
    let fact = |key: &str| fields.iter().find(|f| f.key == key).unwrap();

    let known = fact("Player::state");
    assert_eq!(known.status, FactStatus::Observed);
    let guess = fact("Pool<TKey, TValue>::count");
    assert_eq!(
        (guess.status, guess.confidence),
        (FactStatus::Inferred, Confidence::Low)
    );
    assert_eq!(guess.value["offset"], 0x28);
    // Each instance has statics of its own, and 0 is not where they are.
    let made = fact("Pool<TKey, TValue>::made");
    assert_eq!(made.status, FactStatus::Inferred);
    assert_eq!(made.value["offset"], json!(null));
    // The class object is behind a variable, and leads to the statics.
    assert_eq!(
        fact("Player::alive").value["static_path"],
        json!({"base_rva": "0x3008", "offsets": ["0xb8", "0x8"]})
    );
    assert!(fact("Entity::first").value.get("static_path").is_none());

    let classes = db.facts_of_kind(&binary, "class").unwrap();
    let status = |key: &str| classes.iter().find(|f| f.key == key).unwrap().status;
    assert_eq!(status("Player"), FactStatus::Observed);
    assert_eq!(status("WideSlot"), FactStatus::Inferred);
    let stored = Types::of_facts(
        classes.iter().map(|f| (f.key.as_str(), &f.value)),
        fields
            .iter()
            .map(|f| (&f.value, f.status == FactStatus::Inferred)),
    )
    .unwrap();
    let types = Types::of_model(&model).unwrap();
    for name in [
        "Player",
        "Pool<int, Player.Stats>",
        "ScorePool",
        "OddPool",
        "WideSlot",
    ] {
        assert_eq!(layout(&stored, name), layout(&types, name), "{name}");
    }
}

#[test]
fn the_plan_for_ghidra_names_only_what_is_certain() {
    let plan = ghidra_plan(&model()).unwrap();
    let line = |start: &str| {
        let found = plan.lines().find(|l| l.starts_with(start));
        found.unwrap_or_else(|| panic!("{start} in\n{plan}"))
    };
    let id = |name: &str| {
        let found = plan.lines().find_map(|l| {
            let mut parts = l.split('\t');
            (matches!(parts.next(), Some("S" | "E")) && l.split('\t').nth(2) == Some(name))
                .then(|| parts.next().unwrap())
        });
        found.unwrap_or_else(|| panic!("{name} in\n{plan}"))
    };
    let (player, stats) = (id("Player"), id("Player.Stats"));
    assert_eq!(
        line("M\t1300\t"),
        format!(
            "M\t1300\tGame\u{1f}Player\tHit\tv\t&={player}\tthis\tf4\tamount\t={stats}\tby\tp\tmethod"
        )
    );
    // A parameter passed by address, and no object for a static method.
    assert_eq!(
        line("M\t1400\t"),
        format!(
            "M\t1400\tGame\u{1f}Player\tTryFind\tb1\t&&={player}\tfound\t&={}\tname\tp\tmethod",
            id("String")
        )
    );
    // The type of the parameter is unknown, so only the name is certain.
    assert_eq!(line("N\t1500\t"), "N\t1500\tGame\u{1f}Player\tUnclear");
    // One function for two methods has the name of neither.
    assert_eq!(line("X\t1100\t"), "X\t1100\t2");
    assert!(!plan.contains("M\t1100\t") && !plan.contains("N\t1100\t"));
    assert!(plan.contains("D\t1100\tGame.Player.OnDisable()"));
    // The instances of a generic class have functions of their own.
    assert!(line("M\t1700\t").contains(&format!("&={}\tthis", id("Pool<int,Player.Stats>"))));
    let instance = format!("S\t{}\t", id("Pool<int,Player.Stats>"));
    let (_, body) = plan.split_once(&instance).unwrap();
    assert!(body.contains("F\t30\ti4\tcount__inferred\n"), "{body}");
    assert!(body.contains("F\t10\ti4\tversion\n"), "{body}");
    // Both private fields are there.
    let (_, body) = plan.split_once(&format!("S\t{player}\tPlayer\t")).unwrap();
    assert!(body.contains("F\t14\tb1\tdirty\n") && body.contains("F\t18\tb1\tdirty_18\n"));
    assert_eq!(
        line("G\t3008\t"),
        format!("G\t3008\t&={}\tGame.Player_TypeInfo\t", id("Player_c"))
    );
    assert!(line("G\t3000\t").ends_with("\tstr_Game_over_\tGame over\\n"));

    assert_eq!(ghidra_plan(&model()).unwrap(), plan, "the same each time");
    assert!(
        plan.lines().next()
            != ghidra_plan(&changed("0x1C", "0x1D"))
                .unwrap()
                .lines()
                .next()
    );
}

#[test]
fn a_dump_of_a_32_bit_game_has_small_headers_and_pointers() {
    let model = changed(
        "protected int id; // 0x10\n\tprivate bool dirty; // 0x14",
        "protected int id; // 0x8\n\tprivate bool dirty; // 0xC",
    );
    assert_eq!(model.il2cpp.as_ref().unwrap().pointer_size, 4);
    let types = Types::of_model(&model).unwrap();
    assert_eq!(types.shape("Entity").unwrap().size, 4);
    assert_eq!(
        places(&layout(&types, "Pool.Entry<Entity, Entity>"))[2],
        ("value", Some(8), true)
    );
}

#[test]
fn files_of_another_dump_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let copy = |name: &str| std::fs::read_to_string(folder().join(name)).unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    write("dump.cs", &copy("dump.cs"));
    write("script.json", &copy("script.json").replace(": 4", ": 9"));
    let error = import_file(&dir.path().join("dump.cs")).unwrap_err();
    assert_eq!(error.code, "DumpImportInvalid");
    assert!(error.message.contains("different dumps"), "{error:?}");

    // `script.json` stands for the dump next to it.
    write("script.json", &copy("script.json"));
    let model = import_file(&dir.path().join("script.json")).unwrap();
    assert_eq!(model.il2cpp.unwrap().globals.len(), 4);
    std::fs::remove_file(dir.path().join("dump.cs")).unwrap();
    let error = import_file(&dir.path().join("script.json")).unwrap_err();
    assert!(error.fix.contains("dump.cs"), "{error:?}");
}
