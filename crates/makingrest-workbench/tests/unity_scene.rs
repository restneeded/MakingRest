//! A Unity IL2CPP dump from its import to a projected scene with the visibility of each entity.
//! The entities are in a managed array of a snapshot, and the flag is in the body of an entity.

use makingrest_access::classify::{SceneFailure, classify_scene};
use makingrest_access::evaluate::Visibility::{self, Occluded, Unknown, Visible};
use makingrest_access::{
    FrameStamp, MemoryAccess, ModuleInfo, Region, RootInfo, SceneFrame, evaluate_scene_at,
};
use makingrest_bindb::visual::VisualStatus;
use makingrest_bindb::{BinaryDb, FactWrite, Feature};
use makingrest_dump::{apply_to_db, import_file};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{
    AddressRef, Confidence, EngineFamily, FactStatus, PointerPath, Source, TypedFailure, WbResult,
};
use serde_json::{Value, json};

const DUMP: &str = "
// Image 0: Assembly-CSharp.dll - 0

// Namespace: Game
public class World // TypeDefIndex: 0
{
	// Fields
	public static Snapshot current; // 0x8
}

// Namespace: Game
public sealed class Snapshot // TypeDefIndex: 1
{
	// Fields
	public Entity[] entities; // 0x18
	public Entity local; // 0x20
	public Matrix4x4 view; // 0x28
}

// Namespace: Game
public class Entity // TypeDefIndex: 2
{
	// Fields
	public Body body; // 0x20
	public float health; // 0x28
	public Vector3 position; // 0x2C
}

// Namespace: Game
public class Body // TypeDefIndex: 3
{
	// Fields
	public bool visible; // 0x18
	public float seenAt; // 0x1C
	public NativeArray<Vector3> bones; // 0x20
	public ulong visibleBones; // 0x30
}
";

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
    {"Address": 256, "Name": "Game.World_TypeInfo", "Signature": "Game_World_c*"}
  ],
  "ScriptMetadataMethod": [],
  "Addresses": []
}"#;

const MODULE: &str = "GameAssembly.dll";
const BASE: u64 = 0x1_8000_0000;
const CLASS: u64 = BASE + 0x200;
const STATICS: u64 = BASE + 0x300;
const SNAPSHOT: u64 = BASE + 0x400;
const ARRAY: u64 = BASE + 0x500;
/// A managed array has its elements after its header.
const ELEMENTS: u64 = 0x20;

/// Divides by the depth. It is its own transpose.
const PERSPECTIVE: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0,
];
/// At (600, 100) of 800 by 400.
const NEAR: [f32; 3] = [1.0, 1.0, 2.0];
/// At (500, 150).
const FAR: [f32; 3] = [1.0, 1.0, 4.0];

fn entity(index: u64) -> u64 {
    BASE + 0x800 + index * 0x100
}

/// The memory of the game. It has the offsets of `DUMP` as numbers of its own, so one that the
/// import loses is read from the wrong place.
struct Game(Vec<u8>);

impl Game {
    /// Up to 4 entities with their positions and flags. One without a flag has no body.
    fn new(entities: &[([f32; 3], Option<u8>)]) -> Self {
        let mut game = Self(vec![0; 0x1000]);
        game.pointer(BASE + 0x100, CLASS);
        game.pointer(CLASS + 0xB8, STATICS);
        game.pointer(STATICS + 0x8, SNAPSHOT);
        game.pointer(SNAPSHOT + 0x18, ARRAY);
        game.pointer(SNAPSHOT + 0x20, entity(0));
        game.floats(SNAPSHOT + 0x28, &PERSPECTIVE);
        for (index, (position, flag)) in (0..).zip(entities) {
            let entity = entity(index);
            game.pointer(ARRAY + ELEMENTS + index * 8, entity);
            game.floats(entity + 0x2C, position);
            if let Some(flag) = flag {
                game.pointer(entity + 0x20, entity + 0x80);
                game.put(entity + 0x98, &[*flag]);
            }
        }
        game
    }

    fn put(&mut self, address: u64, bytes: &[u8]) {
        let at = (address - BASE) as usize;
        self.0[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn pointer(&mut self, address: u64, to: u64) {
        self.put(address, &to.to_le_bytes());
    }

    fn floats(&mut self, address: u64, values: &[f32]) {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.put(address, &bytes);
    }
}

impl MemoryAccess for Game {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: "fake".into(),
            pid: None,
            writable: false,
            detail: None,
        }
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        Ok(vec![])
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        Ok(vec![ModuleInfo {
            name: MODULE.into(),
            base: BASE,
            size: self.0.len() as u64,
            path: MODULE.into(),
        }])
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        let found = address
            .checked_sub(BASE)
            .and_then(|at| self.0.get(at as usize..))
            .ok_or_else(|| TypedFailure::read_failed(address, len, "out of range"))?;
        Ok(found[..len.min(found.len())].to_vec())
    }

    fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
        Err(TypedFailure::write_failed(address, "read only"))
    }
}

/// Imports the dump and stores a recipe that has every offset from its facts.
fn recipe(visibility: bool) -> VisualStatus {
    recipe_of(visibility, false)
}

/// The same, with the bones of the body if `bones`. With both, each bone has its visibility.
fn recipe_of(visibility: bool, bones: bool) -> VisualStatus {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("dump.cs", DUMP),
        ("il2cpp.h", HEADER),
        ("script.json", SCRIPT),
    ] {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    let model = import_file(&dir.path().join("dump.cs")).unwrap();
    assert_eq!(model.engine, EngineFamily::UnityIl2Cpp);

    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    apply_to_db(&mut db, &binary, &model, None).unwrap();
    let field = |key: &str| {
        let fact = db.find_fact(&binary, "field", key).unwrap();
        let fact = fact.unwrap_or_else(|| panic!("no field {key}"));
        assert_eq!(fact.status, FactStatus::Observed, "{key}");
        fact.value
    };
    let offset = |key: &str| field(key)["offset"].as_u64().unwrap();
    assert_eq!(
        field("World::current")["static_path"],
        json!({"base_rva": "0x100", "offsets": ["0xb8", "0x8"]})
    );
    let globals = [
        ("camera", vec![offset("Snapshot::view")]),
        ("entities", vec![offset("Snapshot::entities"), ELEMENTS]),
        ("player", vec![offset("Snapshot::local")]),
    ];

    let from = |kind: &str, key: &str| json!({"kind": kind, "key": key});
    let mut roles = vec![
        json!({"role": "view_matrix", "source": from("finding", "camera"), "ty": "f32[16]"}),
        json!({"role": "entity_list", "source": from("finding", "entities"), "ty": "inline"}),
        json!({"role": "list_stride", "stride": 8}),
        json!({"role": "local_player", "source": from("finding", "player"), "ty": "ptr"}),
        json!({"role": "world_position", "source": from("field", "Entity::position"),
               "ty": "f32[3]"}),
        json!({"role": "health", "source": from("field", "Entity::health")}),
    ];
    if visibility {
        let body = offset("Entity::body");
        roles.push(
            json!({"role": "visibility", "source": from("field", "Body::visible"),
                          "path": [body, offset("Body::visible")]}),
        );
        roles.push(
            json!({"role": "visibility_generation", "source": from("field", "Body::seenAt"),
                          "path": [body, offset("Body::seenAt")], "max_age_ms": 250}),
        );
    }
    for role in ["head_position", "armor", "team", "name"] {
        roles.push(json!({"role": role, "absent": true}));
    }
    if bones {
        // A native array starts with the pointer to its elements.
        roles.push(
            json!({"role": "skeleton_root", "source": from("field", "Body::bones"), "ty": "ptr",
                   "path": [offset("Entity::body"), offset("Body::bones")]}),
        );
        let mut links = json!([[0, 1]]);
        if visibility {
            links = json!([[0, 1], [31, 32], [63, 64]]);
            roles.push(
                json!({"role": "bone_visibility", "source": from("field", "Body::visibleBones"), "ty": "u64",
                       "path": [offset("Entity::body"), offset("Body::visibleBones")]}),
            );
        }
        roles.push(json!({"role": "bone_links", "links": links}));
    } else {
        roles.push(json!({"role": "skeleton_root", "absent": true}));
    }

    let source = Source::new("test", "1", Provenance::Derived);
    for (key, rest) in globals {
        // The snapshot is at the end of the static path.
        let offsets = [vec![0xB8, 0x8], rest].concat();
        let path = PointerPath::new(AddressRef::module_rva(MODULE, 0x100), offsets);
        db.record_fact(&FactWrite {
            binary_id: binary.clone(),
            kind: "finding".into(),
            key: key.into(),
            value: json!({ "pointer_path": path }),
            status: FactStatus::Observed,
            confidence: Confidence::Medium,
            source: source.clone(),
            evidence: None,
            carried_from: None,
        })
        .unwrap();
    }
    let roles = roles.into_iter().map(|mut role: Value| {
        role["evidence"] = json!(["test"]);
        (serde_json::from_value(role).unwrap(), false)
    });
    db.bind_visual_roles(&binary, roles.collect(), &source)
        .unwrap();
    db.visual_status(&binary, Feature::Overlay).unwrap()
}

fn frame(game: &Game, recipe: &VisualStatus, at: u64) -> SceneFrame {
    let stamp = FrameStamp {
        sequence: at,
        timestamp_ms: 1000 + at * 16,
    };
    evaluate_scene_at(game, recipe, 800, 400, 4, stamp).unwrap()
}

fn seen(frame: &SceneFrame) -> Vec<Visibility> {
    let entities = frame.entities.iter();
    entities.map(|entity| entity.visibility).collect()
}

#[test]
fn a_unity_scene_has_the_visibility_of_each_body() {
    let game = Game::new(&[(NEAR, Some(1)), (FAR, Some(0)), (NEAR, None)]);
    let with = recipe(true);
    assert_eq!(with.status, "READY", "{with:?}");
    let role = with.roles.iter().find(|role| role.role == "visibility");
    assert_eq!(role.unwrap().ty.as_deref(), Some("bool"));
    let found = frame(&game, &with, 0);
    assert_eq!(seen(&found), [Visible, Occluded, Unknown]);
    assert!(found.entities.iter().all(|e| e.visibility_bound));
    assert!(found.entities.iter().all(|e| !e.bone_visibility_bound));
    let points: Vec<_> = found
        .entities
        .iter()
        .map(|found| found.world_screen.map(|point| (point.x, point.y)))
        .collect();
    let (near, far) = (Some((600.0, 100.0)), Some((500.0, 150.0)));
    assert_eq!(points, [near, far, near]);
    assert_eq!(found.errors.len(), 1);
    assert_eq!(found.errors[0].entity, entity(2));
    assert_eq!(found.errors[0].role, "visibility");

    // An overlay has no need of the role.
    let without = recipe(false);
    assert_eq!(without.status, "READY", "{without:?}");
    let found = frame(&game, &without, 0);
    assert_eq!(seen(&found), [Visible; 3]);
    assert!(found.entities.iter().all(|e| !e.visibility_bound));
    assert_eq!(found.errors, []);
}

#[test]
fn a_unity_scene_advances_whether_or_not_its_entities_are_seen() {
    let recipe = recipe(true);
    for (steps, wanted) in [
        ([Some(1), Some(1)], SceneFailure::NoFailure),
        ([Some(0), Some(0)], SceneFailure::NoFailure),
        ([None, None], SceneFailure::PooledEntity),
        ([None, Some(1)], SceneFailure::Tearing),
    ] {
        let frames: Vec<_> = (0..)
            .zip(steps)
            .zip([NEAR, FAR])
            .map(|((at, flag), position)| frame(&Game::new(&[(position, flag)]), &recipe, at))
            .collect();
        assert_eq!(classify_scene(&frames), wanted, "{steps:?}");
    }
}

#[test]
fn a_unity_scene_has_the_bones_of_each_body() {
    let recipe = recipe_of(false, true);
    assert_eq!(recipe.status, "READY", "{recipe:?}");
    let game = |second| {
        let mut game = Game::new(&[(NEAR, Some(1)), (FAR, Some(0))]);
        for (index, bones) in [(0, [NEAR, second]), (1, [second, NEAR])] {
            let array = BASE + 0xC00 + index * 0x40;
            game.pointer(entity(index) + 0xA0, array);
            game.floats(array, &bones.concat());
        }
        game
    };
    let first = frame(&game(FAR), &recipe, 0);
    assert_eq!(first.errors, []);
    let points = |index: usize| -> Vec<_> {
        let bones = first.entities[index].bones.iter();
        bones
            .map(|bone| bone.screen.map(|point| (point.x, point.y)))
            .collect()
    };
    let (near, far) = (Some((600.0, 100.0)), Some((500.0, 150.0)));
    assert_eq!(points(0), [near, far]);
    assert_eq!(points(1), [far, near]);

    // Only the bones move.
    let next = frame(&game(NEAR), &recipe, 1);
    assert_eq!(classify_scene(&[first, next]), SceneFailure::NoFailure);
}

#[test]
fn a_unity_scene_has_the_visibility_of_each_bone_in_a_mask() {
    let recipe = recipe_of(true, true);
    assert_eq!(recipe.status, "READY", "{recipe:?}");
    let role = recipe.roles.iter().find(|r| r.role == "bone_visibility");
    assert_eq!(role.unwrap().ty.as_deref(), Some("u64"));
    let game = |position| {
        let mut game = Game::new(&[(position, Some(1)), (FAR, Some(0))]);
        for (index, mask) in [(0, 1 | 1 << 31 | 1 << 63), (1, 1 << 1 | 1 << 32)] {
            game.pointer(entity(index) + 0xA0, BASE + 0xC00);
            game.put(entity(index) + 0xB0, &u64::to_le_bytes(mask));
        }
        game
    };
    let first = frame(&game(NEAR), &recipe, 0);
    let bones = |index: usize| -> Vec<_> {
        let bones = first.entities[index].bones.iter();
        bones.map(|bone| (bone.index, bone.visibility)).collect()
    };
    let indexes = [0, 1, 31, 32, 63, 64];
    // The mask has no bit for the last bone.
    let wanted = [Visible, Occluded, Visible, Occluded, Visible, Unknown];
    assert!(bones(0).into_iter().eq(indexes.into_iter().zip(wanted)));
    // That of the entity does not change that of its bones.
    let wanted = [Occluded, Visible, Occluded, Visible, Occluded, Unknown];
    assert!(bones(1).into_iter().eq(indexes.into_iter().zip(wanted)));
    assert_eq!(seen(&first), [Visible, Occluded]);
    assert!(first.entities.iter().all(|e| e.bone_visibility_bound));
    assert_eq!(first.errors, []);

    let next = frame(&game(FAR), &recipe, 1);
    assert_eq!(classify_scene(&[first, next]), SceneFailure::NoFailure);
}
