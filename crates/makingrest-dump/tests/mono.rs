//! Unity Mono dumps: the managed assembly itself, and the C# dnSpyEx writes from one. The
//! offsets expected of the assembly are the ones Unity's own Mono runtime reports for it.

use makingrest_bindb::BinaryDb;
use makingrest_dump::adapters::mono;
use makingrest_dump::{EngineModel, Field, apply_to_db, import_file, import_json};
use makingrest_wbcore::{Confidence, EngineFamily, FactStatus};
use std::path::{Path, PathBuf};

fn managed() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/dumps/unity-mono")
}

fn game() -> EngineModel {
    import_file(&managed().join("Assembly-CSharp.dll")).unwrap()
}

fn field<'a>(model: &'a EngineModel, class: &str, name: &str) -> &'a Field {
    model
        .find_field(class, name)
        .unwrap_or_else(|| panic!("no {class}::{name}"))
}

fn names(model: &EngineModel) -> Vec<&str> {
    model.classes.iter().map(|c| c.name.as_str()).collect()
}

#[test]
fn a_managed_assembly_is_its_own_dump() {
    let model = game();
    assert_eq!(model.engine, EngineFamily::UnityMono);
    assert!(model.source.starts_with("mono-metadata@"));
    let names = names(&model);
    for name in [
        "Player",
        "Player.Stats",
        "Player.Slot<T>",
        "Inventory<T>.Entry<TKey>",
        "Player.<Respawn>d__15",
        // Two namespaces have a `Panel`, and each keeps its own fields.
        "UI.Panel",
        "Audio.Panel",
    ] {
        assert!(names.contains(&name), "no {name} in {names:?}");
    }
    let player = model.find_class("Player").unwrap();
    assert_eq!(player.parent.as_deref(), Some("Entity"));
    assert_eq!(player.size, Some(0x60));
    let hits = player.methods.iter().filter(|m| m.name == "Hit");
    assert_eq!(hits.count(), 2, "overloads are kept");
    assert_eq!(field(&model, "Player", "stats").offset, 0x28);
    assert_eq!(field(&model, "Player", "alive").offset, 0x48);
    assert_eq!(
        field(&model, "Player", "alive").confidence,
        Confidence::Medium
    );
    // It starts where the base class, in this assembly or another, ends.
    assert_eq!(field(&model, "Entity", "title").offset, 0x18);
    assert_eq!(field(&model, "Scores", "best").offset, 0x18);
    assert_eq!(field(&model, "Player.Stats", "rank").offset, 8);

    let team = model.enums.iter().find(|e| e.name == "Team").unwrap();
    assert_eq!(team.values[2], ("Blue".to_string(), 5));
    let kind = "Player.Slot<T>.Kind";
    assert!(model.enums.iter().any(|e| e.name == kind));
}

#[test]
fn interfaces_are_listed_apart_from_the_parent() {
    let model = game();
    let entity = model.find_class("Entity").unwrap();
    assert_eq!(entity.parent.as_deref(), Some("MonoBehaviour"));
    assert_eq!(model.interfaces["Entity"], ["IDamageable"]);
    assert_eq!(model.interfaces["Weapon"], ["IComparable<Weapon>"]);
    assert_eq!(model.interfaces["Inventory<T>"], ["IPool<T>"]);
    assert!(!model.interfaces.contains_key("Player"));
    assert_eq!(model.find_class("Player.Stats").unwrap().parent, None);
    let interface = model.find_class("IDamageable").unwrap();
    assert!(interface.fields.is_empty());
    assert_eq!(interface.methods.len(), 2);

    // Methods and interfaces survive a trip through the exported JSON.
    let again = import_json(&model.to_value().to_string()).unwrap();
    assert_eq!(again.classes, model.classes);
    assert_eq!(again.interfaces, model.interfaces);
}

#[test]
fn assembly_statics_constants_and_unknown_offsets_do_not_pass_for_instance_fields() {
    let model = game();
    assert!(field(&model, "Entity", "Alive").is_static);
    assert!(field(&model, "Player", "Local").is_static);
    assert!(field(&model, "Player.Stats", "Empty").is_static);
    assert!(!field(&model, "Entity", "health").is_static);
    for (class, name) in [("Entity", "MaxHealth"), ("Player", "Greeting")] {
        assert!(model.find_field(class, name).is_none(), "{class}::{name}");
    }
    // These depend on what T is.
    for name in ["first", "total"] {
        let unknown = field(&model, "Counter<T>", name);
        assert_eq!(unknown.confidence, Confidence::Low, "{name}");
    }
    // A reference to a generic class has the same size for every T.
    let items = field(&model, "Inventory<T>", "items");
    assert_eq!((items.offset, items.confidence), (0x10, Confidence::Medium));

    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    let written = apply_to_db(&mut db, &binary, &model, None).unwrap();
    let facts = db.facts_of_kind(&binary, "field").unwrap();
    assert_eq!(facts.len(), written.fields, "no two fields share a key");
    let fact = |key: &str| facts.iter().find(|f| f.key == key).unwrap();
    assert_eq!(fact("Player::alive").status, FactStatus::Observed);
    assert_eq!(fact("Entity::Alive").value["static"], true);
    assert_eq!(fact("Counter<T>::total").status, FactStatus::Inferred);
}

#[test]
fn an_assembly_without_unity_beside_it_gets_no_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("Assembly-CSharp.dll");
    std::fs::copy(managed().join("Assembly-CSharp.dll"), &copy).unwrap();
    let model = import_file(&copy).unwrap();
    assert_eq!(model.engine, EngineFamily::DotNet);
    assert!(names(&model).contains(&"Player.Slot<T>"));
    let fields = || model.classes.iter().flat_map(|c| &c.fields);
    assert!(fields().count() > 20);
    assert!(fields().all(|f| f.confidence == Confidence::Low));

    // A native library is not a dump of anything.
    let native = dir.path().join("native.dll");
    std::fs::write(&native, b"MZ and then nothing").unwrap();
    assert_eq!(import_file(&native).unwrap_err().code, "DumpImportInvalid");
}

#[test]
fn csharp_text_keeps_namespaces_and_interfaces_apart() {
    let model = mono::parse(
        r#"
namespace UI
{
    public class Slot : Panel, IPointerHandler, IComparable<Slot> { public int index; }
}
namespace Audio
{
    public class Slot : IDisposable { public float volume; }
    public struct Clip : IEquatable<Clip> { public int id; }
    public class Bank : Dictionary<string, List<int>>, IPool<Clip>.IEntry { public int used; }
    public class Item : Object
    {
        public static event Action<int> Changed;
        public new int name;
    }
}
"#,
    )
    .unwrap();
    assert_eq!(
        names(&model),
        ["UI.Slot", "Audio.Slot", "Clip", "Bank", "Item"]
    );
    let parent = |name: &str| model.find_class(name).unwrap().parent.as_deref();
    assert_eq!(parent("UI.Slot"), Some("Panel"));
    assert_eq!(
        model.interfaces["UI.Slot"],
        ["IPointerHandler", "IComparable<Slot>"]
    );
    assert_eq!(parent("Audio.Slot"), None);
    assert_eq!(model.interfaces["Audio.Slot"], ["IDisposable"]);
    assert_eq!(parent("Clip"), None);
    assert_eq!(parent("Bank"), Some("Dictionary<string, List<int>>"));
    assert_eq!(model.interfaces["Bank"], ["IPool<Clip>.IEntry"]);
    let changed = field(&model, "Item", "Changed");
    assert!(changed.is_static);
    assert_eq!(changed.ty, "Action<int>");
    assert_eq!(field(&model, "Item", "name").ty, "int");
}

#[test]
fn a_file_scoped_namespace_holds_the_rest_of_its_file() {
    let model = mono::parse(
        "namespace UI;\npublic class Slot { public int a; }\n\
         namespace Audio;\npublic class Slot { public int b; }\n",
    )
    .unwrap();
    assert_eq!(names(&model), ["UI.Slot", "Audio.Slot"]);
}
