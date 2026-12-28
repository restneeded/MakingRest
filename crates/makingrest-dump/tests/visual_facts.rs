//! What drawing over a game needs of its dump: the way from a static root through a snapshot
//! object that the game replaces, to its entities, and through their components to a transform,
//! and to the camera. Every fact on that way has to be stored as the dump has it.

use makingrest_bindb::{BinaryDb, FactRecord};
use makingrest_dump::{EngineModel, apply_to_db, import_file, import_json, import_text};
use makingrest_wbcore::{Confidence, FactStatus};
use serde_json::{Value, json};

const DUMP: &str = r#"
// Image 0: UnityEngine.CoreModule.dll - 0
// Image 1: Assembly-CSharp.dll - 4

// Namespace: UnityEngine
public class Object // TypeDefIndex: 0
{
	// Fields
	private IntPtr m_CachedPtr; // 0x10
}

// Namespace: UnityEngine
public class Component : Object // TypeDefIndex: 1
{}

// Namespace: UnityEngine
public class Transform : Component // TypeDefIndex: 2
{}

// Namespace: UnityEngine
public sealed class Camera : Component // TypeDefIndex: 3
{}

// Namespace: Game
public class World // TypeDefIndex: 4
{
	// Fields
	private static World instance; // 0x0
	public static Snapshot current; // 0x8
	[ThreadStatic]
	private static Snapshot building; // 0xFFFFFFFF
	private Snapshot previous; // 0x10
	public CameraRig rig; // 0x18
}

// Namespace: Game
public sealed class Snapshot // TypeDefIndex: 5
{
	// Fields
	public int tick; // 0x10
	public Entity[] entities; // 0x18
	public Entity local; // 0x20
	public Matrix4x4 view; // 0x28
}

// Namespace: Game
public abstract class Part : Component // TypeDefIndex: 6
{
	// Fields
	protected Entity owner; // 0x18
}

// Namespace: Game
public class Entity : Part // TypeDefIndex: 7
{
	// Fields
	public Body body; // 0x20
	public float health; // 0x28
	public Vector3 position; // 0x2C
}

// Namespace: Game
public class Body : Part // TypeDefIndex: 8
{
	// Fields
	public Transform root; // 0x20
	public Transform head; // 0x28
}

// Namespace: Game
public class CameraRig : Part // TypeDefIndex: 9
{
	// Fields
	private static CameraRig active; // 0x0
	public Camera camera; // 0x20
	public float fov; // 0x28
}
"#;

const HEADER: &str = "struct Il2CppClass_1
{
    void* image;
    void* gc_desc;
    const char* name;
    const char* namespaze;
    Il2CppType byval_arg;
    Il2CppType this_arg;
    Il2CppClass* element_class;
    Il2CppClass* castClass;
    Il2CppClass* declaringType;
    Il2CppClass* parent;
    void *generic_class;
    void* typeMetadataHandle;
    void* interopData;
    Il2CppClass* klass;
    void* fields;
    void* events;
    void* properties;
    void* methods;
    Il2CppClass** nestedTypes;
    Il2CppClass** implementedInterfaces;
    Il2CppRuntimeInterfaceOffsetPair* interfaceOffsets;
};
";

const SCRIPT: &str = r#"{
  "ScriptMethod": [],
  "ScriptString": [],
  "ScriptMetadata": [
    {"Address": 20480, "Name": "Game.World_TypeInfo", "Signature": "Game_World_c*"}
  ],
  "ScriptMetadataMethod": [],
  "Addresses": []
}"#;

fn il2cpp() -> EngineModel {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("dump.cs", DUMP),
        ("il2cpp.h", HEADER),
        ("script.json", SCRIPT),
    ] {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    import_file(&dir.path().join("dump.cs")).unwrap()
}

/// The same game in the normalized shape, which has the roots as addresses and paths.
fn normalized() -> EngineModel {
    import_json(
        &json!({
            "engine": "unity_mono",
            "source": "export@1",
            "classes": [
                {"name": "World", "fields": [
                    {"name": "instance", "offset": 0, "ty": "World", "size": 8, "static": true,
                     "static_address": 0x1_4000_5000_u64},
                    {"name": "current", "offset": 8, "ty": "Snapshot", "size": 8, "static": true,
                     "static_path": {"base_rva": "0x5000", "offsets": ["0xb8", "0x8"]}},
                    {"name": "rig", "offset": "0x18", "ty": "CameraRig", "size": 8},
                ]},
                {"name": "Snapshot", "size": 0x68, "fields": [
                    {"name": "entities", "offset": 0x18, "ty": "Entity[]", "size": 8},
                    {"name": "view", "offset": 0x28, "ty": "Matrix4x4", "size": 64},
                ]},
                {"name": "Part", "parent": "Component", "size": 0x20, "fields": [
                    {"name": "owner", "offset": 0x18, "ty": "Entity", "size": 8},
                ]},
                {"name": "Entity", "parent": "Part", "size": 0x38, "fields": [
                    {"name": "body", "offset": 0x20, "ty": "Body", "size": 8},
                    {"name": "position", "offset": 0x2C, "ty": "Vector3", "size": 12},
                ]},
                {"name": "Body", "parent": "Part", "size": 0x30, "fields": [
                    {"name": "head", "offset": 0x28, "ty": "Transform", "size": 8},
                ]},
                {"name": "CameraRig", "parent": "Part", "size": 0x30, "fields": [
                    {"name": "camera", "offset": 0x20, "ty": "Camera", "size": 8},
                ]},
            ],
            "enums": [{"name": "Team", "values": [["Red", 1], ["Blue", 2]]}],
        })
        .to_string(),
    )
    .unwrap()
}

struct Stored {
    db: BinaryDb,
    binary: String,
}

impl Stored {
    fn new(model: &EngineModel) -> Self {
        let mut db = BinaryDb::open_in_memory().unwrap();
        let binary = "a".repeat(64);
        apply_to_db(&mut db, &binary, model, None).unwrap();
        Self { db, binary }
    }

    #[track_caller]
    fn fact(&self, kind: &str, key: &str) -> FactRecord {
        let found = self.db.find_fact(&self.binary, kind, key).unwrap();
        found.unwrap_or_else(|| panic!("no {kind} {key}"))
    }

    #[track_caller]
    fn field(&self, key: &str) -> Value {
        self.fact("field", key).value
    }

    #[track_caller]
    fn parent(&self, class: &str) -> Value {
        self.fact("class", class).value["parent"].clone()
    }
}

#[test]
fn an_il2cpp_dump_keeps_the_way_from_a_root_to_entities_transforms_and_the_camera() {
    let model = il2cpp();
    let mut stored = Stored::new(&model);
    // Importing the dump again says nothing else.
    for _ in 0..2 {
        // The root is read again for each frame, since the object it leads to is replaced.
        for (key, last) in [("World::instance", "0x0"), ("World::current", "0x8")] {
            let root = stored.field(key);
            assert_eq!(root["static"], true, "{key}");
            assert_eq!(root["reference"], true, "{key}");
            assert_eq!(
                root["static_path"],
                json!({"base_rva": "0x5000", "offsets": ["0xb8", last]}),
                "{key}"
            );
        }
        for (key, offset, ty, size) in [
            ("World::previous", 0x10, "Snapshot", 8),
            ("World::rig", 0x18, "CameraRig", 8),
            ("Snapshot::tick", 0x10, "int", 4),
            ("Snapshot::entities", 0x18, "Entity[]", 8),
            ("Snapshot::local", 0x20, "Entity", 8),
            ("Snapshot::view", 0x28, "Matrix4x4", 64),
            ("Part::owner", 0x18, "Entity", 8),
            ("Entity::body", 0x20, "Body", 8),
            ("Entity::health", 0x28, "float", 4),
            ("Entity::position", 0x2C, "Vector3", 12),
            ("Body::root", 0x20, "Transform", 8),
            ("Body::head", 0x28, "Transform", 8),
            ("CameraRig::camera", 0x20, "Camera", 8),
            ("CameraRig::fov", 0x28, "float", 4),
            ("Object::m_CachedPtr", 0x10, "IntPtr", 8),
        ] {
            let fact = stored.fact("field", key);
            assert_eq!(
                (
                    &fact.value["offset"],
                    &fact.value["ty"],
                    &fact.value["size"]
                ),
                (&json!(offset), &json!(ty), &json!(size)),
                "{key}"
            );
            assert_eq!(fact.status, FactStatus::Observed, "{key}");
            assert!(fact.value.get("static_path").is_none(), "{key}");
        }
        for (class, parent) in [
            ("Entity", "Part"),
            ("Body", "Part"),
            ("CameraRig", "Part"),
            ("Part", "Component"),
            ("Transform", "Component"),
            ("Camera", "Component"),
            ("Component", "Object"),
        ] {
            assert_eq!(stored.parent(class), parent, "{class}");
        }
        apply_to_db(&mut stored.db, &stored.binary, &model, None).unwrap();
    }
    // Without the variable that holds its class, a static is only known by its offset.
    let active = stored.field("CameraRig::active");
    assert_eq!(active["static"], true);
    assert_eq!(active["offset"], 0);
    assert!(active.get("static_path").is_none());
}

#[test]
fn a_normalized_dump_keeps_its_roots() {
    let stored = Stored::new(&normalized());
    assert_eq!(
        stored.field("World::instance")["static_address"],
        "0x140005000"
    );
    assert_eq!(
        stored.field("World::current")["static_path"],
        json!({"base_rva": "0x5000", "offsets": ["0xb8", "0x8"]})
    );
    assert!(stored.field("World::rig").get("static_path").is_none());
}

#[test]
fn a_normalized_dump_keeps_the_module_of_a_static_path() {
    let import = |module: Value| {
        let path = json!({"module": module, "base_rva": 0x5000, "offsets": [0x30]});
        let field = json!({"name": "world", "static": true, "static_path": path});
        let dump = json!({"engine": "unreal", "classes": [{"name": "Globals", "fields": [field]}]});
        import_json(&dump.to_string()).unwrap()
    };
    let mut stored = Stored::new(&import(json!("Game.exe")));
    let kept = json!({"module": "Game.exe", "base_rva": "0x5000", "offsets": ["0x30"]});
    assert_eq!(stored.field("Globals::world")["static_path"], kept);
    // An export has it too.
    let lines = stored.db.export_jsonl().unwrap();
    stored.db = BinaryDb::open_in_memory().unwrap();
    stored.db.import_jsonl(&lines).unwrap();
    assert_eq!(stored.field("Globals::world")["static_path"], kept);

    for module in [json!(null), json!(5), json!(""), json!("../Game.exe")] {
        let model = import(module.clone());
        assert_eq!(
            model.discarded.get("unreadable_static_paths"),
            Some(&1),
            "{module}"
        );
        let field = Stored::new(&model).field("Globals::world");
        assert!(field.get("static_path").is_none(), "{module}");
    }
}

#[test]
fn a_normalized_dump_keeps_what_components_derive_from() {
    let stored = Stored::new(&normalized());
    for (class, parent, size) in [
        ("Entity", "Part", 0x38),
        ("Body", "Part", 0x30),
        ("CameraRig", "Part", 0x30),
        ("Part", "Component", 0x20),
    ] {
        let value = stored.fact("class", class).value;
        assert_eq!(
            (&value["parent"], &value["size"]),
            (&json!(parent), &json!(size)),
            "{class}"
        );
    }
    let team = stored.fact("enum", "Team");
    assert_eq!(team.value["values"], json!([["Red", 1], ["Blue", 2]]));
}

#[test]
fn an_offset_the_dump_does_not_have_is_not_stored_as_observed() {
    let model = import_json(
        r#"{"engine": "unity_mono", "classes": [{"name": "Body", "fields": [
            {"name": "head", "ty": "Transform", "size": 8},
            {"name": "root", "offset": 0, "ty": "Transform", "size": 8}
        ]}]}"#,
    )
    .unwrap();
    let stored = Stored::new(&model);
    let head = stored.fact("field", "Body::head");
    assert_eq!(
        (head.status, head.confidence),
        (FactStatus::Inferred, Confidence::Low)
    );
    assert_eq!(
        stored.fact("field", "Body::root").status,
        FactStatus::Observed
    );
}

#[test]
fn an_import_says_what_it_kept_and_what_it_left_out() {
    let apply = |model: &EngineModel| {
        let mut db = BinaryDb::open_in_memory().unwrap();
        let binary = "a".repeat(64);
        let applied = apply_to_db(&mut db, &binary, model, None).unwrap();
        let replaced = applied.discarded.get("replaced_fields").unwrap_or(&0);
        for (kind, count) in [
            ("field", applied.fields - replaced),
            ("class", applied.classes),
            ("enum", applied.enums),
        ] {
            let stored = db.facts_of_kind(&binary, kind).unwrap();
            assert_eq!(stored.len(), count, "{kind}");
        }
        serde_json::to_value(applied).unwrap()
    };
    assert_eq!(
        apply(&il2cpp()),
        json!({"fields": 18, "classes": 10, "enums": 0,
               "discarded": {"thread_static_fields": 1},
               "inferred_offsets": 0, "unlocated_statics": 1})
    );
    assert_eq!(
        apply(&normalized()),
        json!({"fields": 10, "classes": 5, "enums": 1, "discarded": {},
               "inferred_offsets": 0, "unlocated_statics": 0})
    );
    let broken = import_json(
        r#"{"engine": "unity_mono", "interfaces": 1, "enums": [{}], "classes": [
            {"fields": []},
            {"name": "World", "fields": [
                {"offset": 8},
                {"name": "current", "static": true, "static_path": {"base_rva": "here"}},
                {"name": "rig", "offset": 16, "static_address": []},
                {"name": "rig", "offset": 24}
            ]}
        ]}"#,
    )
    .unwrap();
    assert_eq!(
        apply(&broken),
        json!({"fields": 3, "classes": 0, "enums": 0,
               "discarded": {
                   "classes_without_name": 1,
                   "enums_without_name": 1,
                   "fields_without_name": 1,
                   "replaced_fields": 1,
                   "unreadable_interfaces": 1,
                   "unreadable_static_addresses": 1,
                   "unreadable_static_paths": 1,
               },
               "inferred_offsets": 1, "unlocated_statics": 1})
    );
    let text = import_text("Player.health = 0x10 f32\nPlayer.armor = later f32\nnot a field\n");
    let applied = apply(&text.unwrap());
    assert_eq!(applied["discarded"], json!({"unreadable_lines": 1}));
    assert_eq!(applied["inferred_offsets"], 1);
}
