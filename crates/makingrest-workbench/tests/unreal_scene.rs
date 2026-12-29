//! An Unreal SDK header from its import to a projected scene: the offsets of the dump become
//! the stored recipe, and the recipe is read from made-up memory of a module that is not
//! `GameAssembly.dll`. A normalized dump also has the way from the module to the world.

use makingrest_access::classify::{SceneFailure, classify_scene};
use makingrest_access::evaluate::Visibility::{Occluded, Unknown, Visible};
use makingrest_access::scene::ProjectionStatus::{BehindCamera, OnScreen};
use makingrest_access::scene::ScreenPoint;
use makingrest_access::{
    FrameStamp, MemoryAccess, ModuleInfo, Region, RootInfo, SceneFrame, evaluate_scene_at,
};
use makingrest_bindb::visual::{Location, VisualStatus};
use makingrest_bindb::{BinaryDb, FactWrite, Feature};
use makingrest_dump::{apply_to_db, import_file};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{
    AddressRef, Confidence, EngineFamily, FactStatus, PointerPath, Source, TypedFailure, WbResult,
};
use serde_json::{Value, json};

const SDK: &str = "#pragma once

namespace SDK
{

// Class Engine.SceneComponent
// 0x01D8 (0x0200 - 0x0028)
class USceneComponent : public UObject
{
public:
	uint8                                         Pad_28[0xF4];                                      // 0x0028(0x00F4)(Fixing Size After Last Property [ Dumper-7 ])
	struct FVector                                RelativeLocation;                                  // 0x011C(0x000C)(Edit, BlueprintVisible, ZeroConstructor)
};

// Class Engine.CameraComponent
// 0x0080 (0x0280 - 0x0200)
class UCameraComponent final : public USceneComponent
{
public:
	float                                         FieldOfView;                                       // 0x0200(0x0004)(Edit, BlueprintVisible)
	struct FMatrix                                ViewProjection;                                    // 0x0240(0x0040)(Transient)
};

// Class Engine.MeshComponent
// 0x0028 (0x0228 - 0x0200)
class UMeshComponent : public USceneComponent
{
public:
	bool                                          bRecentlyRendered;                                 // 0x0200(0x0001)(Transient)
	float                                         LastRenderTime;                                    // 0x0204(0x0004)(Transient)
	TArray<struct FVector>                        BoneLocations;                                     // 0x0208(0x0010)(Transient)
	TArray<uint8>                                 BoneVisibilityStates;                              // 0x0218(0x0010)(Transient)
};

// Class Engine.Actor
// 0x0128 (0x0150 - 0x0028)
class AActor : public UObject
{
public:
	class USceneComponent*                        RootComponent;                                     // 0x0130(0x0008)(ExportObject, ZeroConstructor)
	class USceneComponent*                        HeadComponent;                                     // 0x0138(0x0008)(ExportObject, ZeroConstructor)
	float                                         Health;                                            // 0x0140(0x0004)(Edit, Net)
	class UMeshComponent*                         Mesh;                                              // 0x0148(0x0008)(ExportObject)
};

// Class Engine.Level
// 0x0080 (0x00A8 - 0x0028)
class ULevel final : public UObject
{
public:
	TArray<class AActor*>                         Actors;                                            // 0x0098(0x0010)(ZeroConstructor)
};

// Class Engine.World
// 0x0020 (0x0048 - 0x0028)
class UWorld final : public UObject
{
public:
	class ULevel*                                 PersistentLevel;                                   // 0x0030(0x0008)(ZeroConstructor)
	class UCameraComponent*                       ViewCamera;                                        // 0x0038(0x0008)(ExportObject)
	class AActor*                                 ViewTarget;                                        // 0x0040(0x0008)(ZeroConstructor)
};

}
";

const MODULE: &str = "Game-Win64-Shipping.exe";
const BASE: u64 = 0x1_4000_0000;
/// Where the module has its pointer to the world.
const GWORLD: u64 = 0x100;
const WORLD: u64 = BASE + 0x1000;
const LEVEL: u64 = BASE + 0x1100;
const CAMERA: u64 = BASE + 0x1300;
const ACTORS: u64 = BASE + 0x1600;

/// Divides by the depth. It is its own transpose.
const PERSPECTIVE: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0,
];
/// At (600, 100) of 800 by 400.
const NEAR: [f32; 3] = [1.0, 1.0, 2.0];
/// At (500, 150).
const FAR: [f32; 3] = [1.0, 1.0, 4.0];
const BEHIND: [f32; 3] = [0.0, 0.0, -2.0];

fn actor(index: u64) -> u64 {
    BASE + 0x2000 + index * 0x400
}

/// The root component of an actor, and the one of its head.
fn component(index: u64) -> [u64; 2] {
    [actor(index) + 0x180, actor(index) + 0x2B0]
}

/// The mesh of an actor, which says whether it was drawn.
fn mesh(index: u64) -> u64 {
    BASE + 0x1700 + index * 0x20
}

/// The memory of the game. It has the offsets of `SDK` as numbers of its own, so one that the
/// import loses is read from the wrong place.
struct Game(Vec<u8>, &'static str);

impl Game {
    /// Up to 4 actors with the locations of their root and head components.
    fn new(actors: &[[[f32; 3]; 2]]) -> Self {
        let mut game = Self(vec![0; 0x3000], MODULE);
        game.pointer(BASE + GWORLD, WORLD);
        game.pointer(WORLD + 0x30, LEVEL);
        game.pointer(WORLD + 0x38, CAMERA);
        game.pointer(WORLD + 0x40, actor(0));
        game.floats(CAMERA + 0x240, &PERSPECTIVE);
        // The array has its data, its length, and its capacity.
        game.pointer(LEVEL + 0x98, ACTORS);
        game.pointer(LEVEL + 0xA0, actors.len() as u64 | 8 << 32);
        for (index, locations) in (0..).zip(actors) {
            game.pointer(ACTORS + index * 8, actor(index));
            game.floats(actor(index) + 0x140, &[100.0]);
            for (slot, location) in locations.iter().enumerate() {
                let component = component(index)[slot];
                game.pointer(actor(index) + 0x130 + slot as u64 * 8, component);
                game.floats(component + 0x11C, location);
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
        self.put(address, &bytes(values));
    }
}

fn bytes(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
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
            name: self.1.into(),
            base: BASE,
            size: self.0.len() as u64,
            path: self.1.into(),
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

/// Imports the header and stores a recipe that has every offset from the facts of the import.
fn recipe() -> VisualStatus {
    recipe_of(false, false)
}

/// The same, with the visibility of the mesh if `rendered`, and its bones if `bones`. With both,
/// each bone has its visibility.
fn recipe_of(rendered: bool, bones: bool) -> VisualStatus {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Engine_classes.hpp");
    std::fs::write(&path, SDK).unwrap();
    let model = import_file(&path).unwrap();
    assert_eq!(model.engine, EngineFamily::Unreal);

    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    apply_to_db(&mut db, &binary, &model, None).unwrap();
    let parent = db.find_fact(&binary, "class", "UCameraComponent").unwrap();
    assert_eq!(parent.unwrap().value["parent"], "USceneComponent");
    let offset = |key: &str| {
        let fact = db.find_fact(&binary, "field", key).unwrap();
        let fact = fact.unwrap_or_else(|| panic!("no field {key}"));
        assert_eq!(fact.status, FactStatus::Observed, "{key}");
        fact.value["offset"].as_u64().unwrap()
    };

    // An SDK header has no address of the world, so its pointer is a finding.
    let level = offset("UWorld::PersistentLevel");
    let camera = offset("UWorld::ViewCamera");
    let globals = [
        (
            "camera",
            vec![camera, offset("UCameraComponent::ViewProjection")],
        ),
        ("actors", vec![level, offset("ULevel::Actors")]),
        ("player", vec![offset("UWorld::ViewTarget")]),
    ];
    let location = offset("USceneComponent::RelativeLocation");
    let root = [offset("AActor::RootComponent"), location];
    let head = [offset("AActor::HeadComponent"), location];
    let mut more = Vec::new();
    if rendered {
        let mesh = offset("AActor::Mesh");
        for (role, field) in [
            ("visibility", "UMeshComponent::bRecentlyRendered"),
            ("visibility_generation", "UMeshComponent::LastRenderTime"),
        ] {
            let source = json!({"kind": "field", "key": field});
            more.push(json!({"role": role, "source": source, "path": [mesh, offset(field)]}));
        }
        more[1]["max_age_ms"] = json!(250);
    }
    if bones {
        let field = "UMeshComponent::BoneLocations";
        let source = json!({"kind": "field", "key": field});
        let path = [offset("AActor::Mesh"), offset(field)];
        more.push(json!({"role": "skeleton_root", "source": source, "ty": "ptr", "path": path}));
        more.push(json!({"role": "bone_links", "links": [[0, 1], [1, 2]]}));
    }
    if rendered && bones {
        let field = "UMeshComponent::BoneVisibilityStates";
        let source = json!({"kind": "field", "key": field});
        let path = [offset("AActor::Mesh"), offset(field)];
        more.push(json!({"role": "bone_visibility", "source": source, "ty": "ptr", "path": path}));
    }

    let source = Source::new("test", "1", Provenance::Derived);
    for (key, offsets) in globals {
        let path = PointerPath::new(AddressRef::module_rva(MODULE, GWORLD), offsets);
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
    let globals = ["camera", "actors", "player"].map(|key| json!({"kind": "finding", "key": key}));
    bind(&mut db, &binary, globals, [root, head], more)
}

/// Binds the camera, the actors, and the player of `globals`, the fields of an actor, and the
/// roles of `more`.
fn bind(
    db: &mut BinaryDb,
    binary: &str,
    [camera, actors, player]: [Value; 3],
    [root, head]: [[u64; 2]; 2],
    more: Vec<Value>,
) -> VisualStatus {
    let source = Source::new("test", "1", Provenance::Derived);
    let from = |kind: &str, key: &str| json!({"kind": kind, "key": key});
    let place = from("field", "USceneComponent::RelativeLocation");
    let mut roles = vec![
        json!({"role": "view_matrix", "source": camera, "ty": "f32[16]"}),
        json!({"role": "entity_list", "source": actors, "ty": "ptr"}),
        json!({"role": "list_stride", "stride": 8}),
        json!({"role": "local_player", "source": player, "ty": "ptr"}),
        json!({"role": "world_position", "source": place, "ty": "f32[3]", "path": root}),
        json!({"role": "head_position", "source": place, "ty": "f32[3]", "path": head}),
        json!({"role": "health", "source": from("field", "AActor::Health")}),
    ];
    for role in ["armor", "team", "name", "skeleton_root"] {
        if more.iter().all(|stored| stored["role"] != role) {
            roles.push(json!({"role": role, "absent": true}));
        }
    }
    let roles = roles.into_iter().chain(more).map(|mut role: Value| {
        role["evidence"] = json!(["test"]);
        (serde_json::from_value(role).unwrap(), false)
    });
    db.bind_visual_roles(binary, roles.collect(), &source)
        .unwrap();
    db.visual_status(binary, Feature::Overlay).unwrap()
}

/// The same game as a normalized dump, which has its roots in `Game.exe`.
fn dumped_recipe() -> VisualStatus {
    let root = |name: &str, ty: &str, offsets: [u64; 2]| {
        let offsets = offsets.map(|offset| format!("0x{offset:x}"));
        json!({"name": name, "ty": ty, "static": true, "static_path":
            {"module": "Game.exe", "base_rva": format!("0x{GWORLD:x}"), "offsets": offsets}})
    };
    let mut player = root("player", "AActor*", [0x40, 0]);
    player["static_path"]["offsets"] = json!(["0x40"]);
    let dump = json!({"engine": "unreal", "classes": [
        {"name": "Globals", "fields": [
            root("camera", "FMatrix", [0x38, 0x240]),
            root("actors", "AActor**", [0x30, 0x98]),
            player,
        ]},
        {"name": "AActor", "size": 0x148, "fields": [
            {"name": "Health", "offset": 0x140, "ty": "float", "size": 4},
        ]},
        {"name": "USceneComponent", "size": 0x200, "fields": [
            {"name": "RelativeLocation", "offset": 0x11C, "ty": "FVector", "size": 12},
        ]},
    ]});
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.json");
    std::fs::write(&path, dump.to_string()).unwrap();
    let model = import_file(&path).unwrap();
    assert_eq!(model.engine, EngineFamily::Unreal);
    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    apply_to_db(&mut db, &binary, &model, None).unwrap();
    let globals = ["camera", "actors", "player"]
        .map(|name| json!({"kind": "field", "key": format!("Globals::{name}")}));
    let positions = [[0x130, 0x11C], [0x138, 0x11C]];
    bind(&mut db, &binary, globals, positions, vec![])
}

fn scene(game: &Game, recipe: &VisualStatus, maximum: usize) -> WbResult<SceneFrame> {
    frame(game, recipe, maximum, 0)
}

fn frame(game: &Game, recipe: &VisualStatus, maximum: usize, at: u64) -> WbResult<SceneFrame> {
    let stamp = FrameStamp {
        sequence: at,
        timestamp_ms: 1000 + at * 16,
    };
    evaluate_scene_at(game, recipe, 800, 400, maximum, stamp)
}

fn pixels(point: Option<ScreenPoint>) -> Option<(f32, f32)> {
    point.map(|point| (point.x, point.y))
}

#[test]
fn an_unreal_sdk_leads_to_the_scene_of_its_world() {
    let recipe = recipe();
    assert_eq!(recipe.status, "READY", "{recipe:?}");
    let role = |name: &str| recipe.roles.iter().find(|r| r.role == name).unwrap();
    for (name, offsets) in [
        ("world_position", vec![0x130, 0x11C]),
        ("head_position", vec![0x138, 0x11C]),
    ] {
        assert_eq!(role(name).location, Location::ComponentPath { offsets });
    }
    assert_eq!(role("health").ty.as_deref(), Some("f32"));

    let mut game = Game::new(&[[NEAR, FAR], [FAR, NEAR], [NEAR, BEHIND]]);
    // What is after the null is not part of the list.
    game.pointer(ACTORS + 4 * 8, actor(0));
    let found = scene(&game, &recipe, 3).unwrap();
    assert_eq!(found.camera.address, CAMERA + 0x240);
    assert_eq!(found.camera.bytes, bytes(&PERSPECTIVE));
    assert!(found.entities.iter().all(|e| !e.visibility_bound));
    assert_eq!(found.errors, []);
    assert_eq!(found.entities.len(), 3);
    let (near, far) = (Some((600.0, 100.0)), Some((500.0, 150.0)));
    for (index, world, head) in [(0, near, far), (1, far, near), (2, near, None)] {
        let entity = &found.entities[index];
        let [root_component, head_component] = component(index as u64);
        assert_eq!(entity.entity, actor(index as u64));
        assert_eq!(entity.world.address, root_component + 0x11C);
        assert_eq!(
            entity.head.as_ref().unwrap().address,
            head_component + 0x11C
        );
        assert_eq!(pixels(entity.world_screen), world, "{index}");
        assert_eq!(pixels(entity.head_screen), head, "{index}");
        assert_eq!(entity.world_status, OnScreen);
    }
    assert_eq!(found.entities[2].head_status, Some(BehindCamera));

    // A list that is longer than the limit is refused, not cut short.
    let error = scene(&game, &recipe, 2).unwrap_err();
    assert_eq!(error.code, "EntityListTooLong");

    // An actor without a root component is one error, and the others are kept.
    game.pointer(actor(1) + 0x130, 0);
    let found = scene(&game, &recipe, 3).unwrap();
    let kept: Vec<_> = found.entities.iter().map(|entity| entity.entity).collect();
    assert_eq!(kept, [actor(0), actor(2)]);
    assert_eq!(found.errors.len(), 1);
    assert_eq!(found.errors[0].entity, actor(1));
    assert_eq!(found.errors[0].error.code, "PointerUnreadable");
}

#[test]
fn a_static_path_leads_from_the_module_it_names_to_the_scene() {
    let recipe = dumped_recipe();
    assert_eq!(recipe.status, "READY", "{recipe:?}");
    let list = recipe.roles.iter().find(|role| role.role == "entity_list");
    let base = AddressRef::module_rva("Game.exe", GWORLD);
    let path = PointerPath::new(base, vec![0x30, 0x98]);
    assert_eq!(list.unwrap().location, Location::PointerPath { path });

    let mut game = Game::new(&[[NEAR, FAR], [FAR, NEAR]]);
    game.1 = "Game.exe";
    let found = scene(&game, &recipe, 10).unwrap();
    assert_eq!(found.camera.address, CAMERA + 0x240);
    assert_eq!(found.errors, []);
    let seen: Vec<_> = found
        .entities
        .iter()
        .map(|entity| (entity.entity, pixels(entity.world_screen)))
        .collect();
    assert_eq!(
        seen,
        [
            (actor(0), Some((600.0, 100.0))),
            (actor(1), Some((500.0, 150.0)))
        ]
    );

    // The same memory in another module is not the root.
    game.1 = "GameAssembly.dll";
    assert!(scene(&game, &recipe, 10).is_err());
}

#[test]
fn an_unreal_scene_has_the_visibility_of_each_mesh() {
    let recipe = recipe_of(true, false);
    assert_eq!(recipe.status, "READY", "{recipe:?}");
    let game = |first| {
        let mut game = Game::new(&[[first, FAR], [NEAR, FAR], [FAR, NEAR]]);
        // The last actor has no mesh.
        for (index, flag) in [(0, 1), (1, 0)] {
            game.pointer(actor(index) + 0x148, mesh(index));
            game.put(mesh(index) + 0x200, &[flag]);
        }
        game
    };
    let found = scene(&game(NEAR), &recipe, 3).unwrap();
    let seen: Vec<_> = found.entities.iter().map(|e| e.visibility).collect();
    assert_eq!(seen, [Visible, Occluded, Unknown]);
    assert!(found.entities.iter().all(|e| e.visibility_bound));
    assert!(found.entities.iter().all(|e| !e.bone_visibility_bound));
    assert_eq!(pixels(found.entities[2].world_screen), Some((500.0, 150.0)));
    assert_eq!(found.errors.len(), 1);
    assert_eq!(found.errors[0].entity, actor(2));
    assert_eq!(found.errors[0].role, "visibility");
    assert_eq!(found.errors[0].error.code, "PointerUnreadable");

    // An actor that never gets a mesh is one the game only keeps.
    let next = frame(&game(FAR), &recipe, 3, 1).unwrap();
    assert_eq!(classify_scene(&[found, next]), SceneFailure::PooledEntity);
}

#[test]
fn frames_of_an_unreal_scene_are_static_or_advance() {
    let recipe = recipe();
    for (locations, wanted) in [
        ([NEAR, NEAR, NEAR], SceneFailure::StaleTransform),
        ([NEAR, FAR, NEAR], SceneFailure::NoFailure),
    ] {
        let frames: Vec<_> = (0..)
            .zip(locations)
            .map(|(at, location)| {
                let game = Game::new(&[[location, NEAR]]);
                frame(&game, &recipe, 10, at).unwrap()
            })
            .collect();
        assert_eq!(classify_scene(&frames), wanted);
        let still = wanted == SceneFailure::StaleTransform;
        assert_eq!(frames[0].same_scene(&frames[1]), still);
        let moved = pixels(frames[1].entities[0].world_screen);
        let place = if still {
            (600.0, 100.0)
        } else {
            (500.0, 150.0)
        };
        assert_eq!(moved, Some(place));
    }
}

#[test]
fn an_unreal_scene_has_the_bones_of_each_mesh() {
    let recipe = recipe_of(false, true);
    assert_eq!(recipe.status, "READY", "{recipe:?}");
    let mut game = Game::new(&[[NEAR, FAR]; 3]);
    let array = |index: u64| BASE + 0x1A00 + index * 0x40;
    // The mesh of the second actor has no bones yet, and the last actor has no mesh.
    for index in [0, 1] {
        game.pointer(actor(index) + 0x148, mesh(index) + index * 0x40);
    }
    game.pointer(mesh(0) + 0x208, array(0));
    game.floats(array(0), &[NEAR, FAR, BEHIND].concat());
    let found = scene(&game, &recipe, 3).unwrap();
    let bones = &found.entities[0].bones;
    let points: Vec<_> = bones.iter().map(|b| (b.index, pixels(b.screen))).collect();
    let (near, far) = (Some((600.0, 100.0)), Some((500.0, 150.0)));
    assert_eq!(points, [(0, near), (1, far), (2, None)]);
    assert_eq!(bones[2].status, BehindCamera);
    assert_eq!(bones[2].raw.as_ref().unwrap().address, array(0) + 24);
    assert_eq!(found.entities[0].bone_links, [(0, 1), (1, 2)]);
    assert_eq!(found.entities[1].bones, []);
    assert_eq!(found.entities[2].bones, []);
    assert_eq!(found.errors.len(), 1);
    assert_eq!(found.errors[0].entity, actor(2));
    assert_eq!(found.errors[0].role, "skeleton_root");
}

#[test]
fn an_unreal_scene_has_the_visibility_of_each_bone_in_an_array() {
    let recipe = recipe_of(true, true);
    assert_eq!(recipe.status, "READY", "{recipe:?}");
    // The array of the last actor is cut short by the end of memory, after its first byte.
    let game = |location, second: bool| {
        let mut game = Game::new(&[[location, FAR]; 3]);
        let end = BASE + game.0.len() as u64;
        let states = [BASE + 0x1B00, BASE + 0x1B10, end - 1];
        for (index, states) in (0..).zip(states) {
            game.pointer(actor(index) + 0x148, mesh(index));
            game.pointer(mesh(index) + 0x208, BASE + 0x1A00);
            if index != 1 || second {
                game.pointer(mesh(index) + 0x218, states);
            }
        }
        game.floats(BASE + 0x1A00, &[NEAR, FAR, NEAR].concat());
        game.put(states[0], &[1, 0, 0x80]);
        game.put(states[2], &[1]);
        game
    };
    let found = scene(&game(NEAR, false), &recipe, 3).unwrap();
    for (entity, wanted) in found.entities.iter().zip([
        [Visible, Occluded, Visible],
        [Unknown; 3],
        [Visible, Unknown, Unknown],
    ]) {
        let seen: Vec<_> = entity.bones.iter().map(|b| b.visibility).collect();
        assert_eq!(seen, wanted);
        assert!(entity.bone_visibility_bound);
        // Every bone still has its place.
        assert!(entity.bones.iter().all(|bone| bone.status == OnScreen));
    }
    let errors: Vec<_> = found
        .errors
        .iter()
        .map(|error| (error.entity, error.role, error.bone))
        .collect();
    let role = "bone_visibility";
    assert_eq!(
        errors,
        [
            (actor(1), role, None),
            (actor(2), role, Some(1)),
            (actor(2), role, Some(2)),
        ]
    );
    assert_eq!(found.errors[0].error.code, "PointerUnreadable");

    // The last actor is never whole.
    let next = frame(&game(FAR, true), &recipe, 3, 1).unwrap();
    assert_eq!(classify_scene(&[found, next]), SceneFailure::PooledEntity);

    // An array that is there in only one of the frames.
    let one = |location, second, at| {
        let mut game = game(location, second);
        game.pointer(ACTORS, actor(1));
        game.pointer(ACTORS + 8, 0);
        frame(&game, &recipe, 3, at).unwrap()
    };
    let frames = [one(NEAR, false, 0), one(FAR, true, 1)];
    assert_eq!(classify_scene(&frames), SceneFailure::Tearing);
}
