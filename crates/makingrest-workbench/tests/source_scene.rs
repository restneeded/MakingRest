//! A native game in the style of the Source engine, from its normalized dump to a projected
//! scene. Nothing here is of an engine provider: the roots are static paths into `client.dll`,
//! the entity list is an inline array of records, and the origin of an entity is in its scene
//! node.

use makingrest_access::classify::{SceneFailure, classify_scene};
use makingrest_access::evaluate::Visibility::{Occluded, Visible};
use makingrest_access::scene::ProjectionStatus::{BehindCamera, OnScreen};
use makingrest_access::scene::ScreenPoint;
use makingrest_access::{
    FrameStamp, MemoryAccess, ModuleInfo, Region, RootInfo, SceneFrame, evaluate_role,
    evaluate_scene, evaluate_scene_at,
};
use makingrest_bindb::visual::{Location, VisualStatus};
use makingrest_bindb::{BinaryDb, Feature};
use makingrest_dump::{apply_to_db, import_file};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{
    AddressRef, EngineFamily, FactStatus, PointerPath, Source, TypedFailure, WbResult,
};
use serde_json::{Value, json};

const DUMP: &str = r#"{
  "engine": "source",
  "source": "native-export@1",
  "classes": [
    {"name": "Globals", "fields": [
      {"name": "viewMatrix", "ty": "VMatrix", "size": 64, "static": true,
       "static_path": {"module": "client.dll", "base_rva": "0x100", "offsets": ["0x2d0"]}},
      {"name": "entityList", "ty": "CEntInfo[]", "static": true,
       "static_path": {"module": "client.dll", "base_rva": "0x108", "offsets": ["0x10"]}},
      {"name": "localPlayer", "ty": "CPlayer*", "size": 8, "static": true,
       "static_path": {"module": "client.dll", "base_rva": "0x110", "offsets": []}}
    ]},
    {"name": "CCamera", "size": "0x310", "fields": [
      {"name": "m_viewProjection", "offset": "0x2d0", "ty": "VMatrix", "size": 64}
    ]},
    {"name": "CSceneNode", "size": "0xe0", "fields": [
      {"name": "m_vecAbsOrigin", "offset": "0xc8", "ty": "Vector", "size": 12}
    ]},
    {"name": "CEntity", "size": "0x40", "fields": [
      {"name": "m_pSceneNode", "offset": "0x38", "ty": "CSceneNode*", "size": 8}
    ]},
    {"name": "CBaseEntity", "parent": "CEntity", "size": "0x90", "fields": [
      {"name": "m_iHealth", "offset": "0x80", "ty": "int32_t", "size": 4},
      {"name": "m_iTeamNum", "offset": "0x84", "ty": "uint8_t", "size": 1},
      {"name": "m_bSpotted", "offset": "0x88", "ty": "uint16_t", "size": 2},
      {"name": "m_flSpottedTime", "offset": "0x8c", "ty": "float", "size": 4}
    ]},
    {"name": "CPlayer", "parent": "CBaseEntity", "size": "0x148", "fields": [
      {"name": "m_vecHead", "offset": "0x104", "ty": "Vector", "size": 12},
      {"name": "m_vecBones", "offset": "0x110", "ty": "Vector[4]", "size": 48},
      {"name": "m_bBoneVisible", "offset": "0x140", "ty": "bool[4]", "size": 4}
    ]}
  ]
}"#;

const EXE: u64 = 0x1_4000_0000;
const CLIENT: u64 = 0x1_8000_0000;
const CAMERA: u64 = CLIENT + 0x400;
const LIST: u64 = CLIENT + 0x800;
/// A record of the list has more than the pointer to its entity.
const STRIDE: u64 = 0x20;

/// Divides by the depth. It is its own transpose.
const PERSPECTIVE: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0,
];
/// At (600, 100) of 800 by 400.
const NEAR: [f32; 3] = [1.0, 1.0, 2.0];
/// At (500, 150).
const FAR: [f32; 3] = [1.0, 1.0, 4.0];
const BEHIND: [f32; 3] = [0.0, 0.0, -2.0];

fn player(index: u64) -> u64 {
    CLIENT + 0x1000 + index * 0x400
}

fn scene_node(index: u64) -> u64 {
    player(index) + 0x200
}

fn record(index: u64) -> u64 {
    LIST + 0x10 + index * STRIDE
}

/// The memory of `client.dll`. It has the offsets of `DUMP` as numbers of its own, so one that
/// the import loses is read from the wrong place.
struct Game {
    memory: Vec<u8>,
    module: &'static str,
}

impl Game {
    /// Up to 4 players with their origin and head.
    fn new(players: &[[[f32; 3]; 2]]) -> Self {
        let mut game = Self {
            memory: vec![0; 0x3000],
            module: "client.dll",
        };
        game.pointer(CLIENT + 0x100, CAMERA);
        game.pointer(CLIENT + 0x108, LIST);
        game.pointer(CLIENT + 0x110, player(0));
        game.floats(CAMERA + 0x2D0, &PERSPECTIVE);
        for (index, [origin, head]) in (0..).zip(players) {
            game.pointer(record(index), player(index));
            // The serial number of the record is not an entity.
            game.pointer(record(index) + 8, 0x51);
            game.pointer(player(index) + 0x38, scene_node(index));
            game.floats(scene_node(index) + 0xC8, origin);
            game.floats(player(index) + 0x104, head);
        }
        game
    }

    fn put(&mut self, address: u64, bytes: &[u8]) {
        let at = (address - CLIENT) as usize;
        self.memory[at..at + bytes.len()].copy_from_slice(bytes);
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
        let module = |name: &str, base| ModuleInfo {
            name: name.into(),
            base,
            size: self.memory.len() as u64,
            path: name.into(),
        };
        Ok(vec![module("game.exe", EXE), module(self.module, CLIENT)])
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        let found = address
            .checked_sub(CLIENT)
            .and_then(|at| self.memory.get(at as usize..))
            .ok_or_else(|| TypedFailure::read_failed(address, len, "out of range"))?;
        Ok(found[..len.min(found.len())].to_vec())
    }

    fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
        Err(TypedFailure::write_failed(address, "read only"))
    }
}

fn recipe() -> VisualStatus {
    recipe_of(false, false, false)
}

/// Imports the dump and binds the roles to its facts. With `spotted` and `bones`, each bone has its
/// visibility.
fn recipe_of(sparse: bool, spotted: bool, bones: bool) -> VisualStatus {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("client.json");
    std::fs::write(&path, DUMP).unwrap();
    let model = import_file(&path).unwrap();
    assert_eq!(model.engine, EngineFamily::Source);
    assert!(model.discarded.is_empty(), "{:?}", model.discarded);

    let mut db = BinaryDb::open_in_memory().unwrap();
    let binary = "a".repeat(64);
    apply_to_db(&mut db, &binary, &model, None).unwrap();
    for (class, parent) in [("CPlayer", "CBaseEntity"), ("CBaseEntity", "CEntity")] {
        let fact = db.find_fact(&binary, "class", class).unwrap().unwrap();
        assert_eq!(fact.value["parent"], parent);
    }
    let offset = |key: &str| {
        let fact = db.find_fact(&binary, "field", key).unwrap();
        let fact = fact.unwrap_or_else(|| panic!("no field {key}"));
        assert_eq!(fact.status, FactStatus::Observed, "{key}");
        fact.value["offset"].as_u64().unwrap()
    };
    let origin = [
        offset("CEntity::m_pSceneNode"),
        offset("CSceneNode::m_vecAbsOrigin"),
    ];

    let from = |key: &str| json!({"kind": "field", "key": key});
    let mut roles = vec![
        json!({"role": "view_matrix", "source": from("Globals::viewMatrix"), "ty": "f32[16]"}),
        json!({"role": "entity_list", "source": from("Globals::entityList"), "ty": "inline",
               "sparse": sparse}),
        json!({"role": "list_stride", "stride": STRIDE}),
        json!({"role": "local_player", "source": from("Globals::localPlayer"), "ty": "ptr"}),
        json!({"role": "world_position", "source": from("CSceneNode::m_vecAbsOrigin"),
               "ty": "f32[3]", "path": origin}),
        json!({"role": "head_position", "source": from("CPlayer::m_vecHead"), "ty": "f32[3]"}),
        json!({"role": "health", "source": from("CBaseEntity::m_iHealth")}),
        json!({"role": "team", "source": from("CBaseEntity::m_iTeamNum")}),
    ];
    if spotted {
        roles.push(json!({"role": "visibility", "source": from("CBaseEntity::m_bSpotted")}));
        roles.push(json!({"role": "visibility_generation", "max_age_ms": 250,
                          "source": from("CBaseEntity::m_flSpottedTime")}));
    }
    for role in ["armor", "name"] {
        roles.push(json!({"role": role, "absent": true}));
    }
    if bones {
        roles.push(
            json!({"role": "skeleton_root", "source": from("CPlayer::m_vecBones"),
                          "ty": "inline"}),
        );
        roles.push(json!({"role": "bone_links", "links": [[0, 3], [3, 1]]}));
        if spotted {
            roles.push(json!({"role": "bone_visibility", "ty": "inline",
                              "source": from("CPlayer::m_bBoneVisible")}));
        }
    } else {
        roles.push(json!({"role": "skeleton_root", "absent": true}));
    }
    let roles = roles.into_iter().map(|mut role: Value| {
        role["evidence"] = json!(["test"]);
        (serde_json::from_value(role).unwrap(), false)
    });
    let source = Source::new("test", "1", Provenance::Derived);
    db.bind_visual_roles(&binary, roles.collect(), &source)
        .unwrap();
    db.visual_status(&binary, Feature::Overlay).unwrap()
}

fn scene(game: &Game, recipe: &VisualStatus, maximum: usize) -> WbResult<SceneFrame> {
    evaluate_scene(game, recipe, 800, 400, maximum)
}

fn pixels(point: Option<ScreenPoint>) -> Option<(f32, f32)> {
    point.map(|point| (point.x, point.y))
}

fn listed(frame: &SceneFrame) -> Vec<u64> {
    frame.entities.iter().map(|entity| entity.entity).collect()
}

#[test]
fn a_native_dump_leads_to_the_scene_of_its_client() {
    let recipe = recipe();
    assert_eq!(recipe.status, "READY", "{recipe:?}");
    let role = |name: &str| recipe.roles.iter().find(|r| r.role == name).unwrap();
    for (name, rva, offsets) in [
        ("view_matrix", 0x100, vec![0x2D0]),
        ("entity_list", 0x108, vec![0x10]),
        ("local_player", 0x110, vec![]),
    ] {
        let path = PointerPath::new(AddressRef::module_rva("client.dll", rva), offsets);
        assert_eq!(role(name).location, Location::PointerPath { path });
    }
    let offsets = vec![0x38, 0xC8];
    assert_eq!(
        role("world_position").location,
        Location::ComponentPath { offsets }
    );
    assert_eq!(
        role("head_position").location,
        Location::Offset { offset: 0x104 }
    );
    assert_eq!(role("health").ty.as_deref(), Some("i32"));
    assert_eq!(role("team").ty.as_deref(), Some("u8"));

    let mut game = Game::new(&[[NEAR, FAR], [FAR, NEAR], [NEAR, BEHIND]]);
    let local = evaluate_role(&game, role("local_player")).unwrap();
    assert_eq!(local.bytes, player(0).to_le_bytes());

    let found = scene(&game, &recipe, 3).unwrap();
    assert_eq!(found.camera.address, CAMERA + 0x2D0);
    assert_eq!(found.camera.bytes, bytes(&PERSPECTIVE));
    assert_eq!(found.errors, []);
    assert_eq!(listed(&found), [player(0), player(1), player(2)]);
    let (near, far) = (Some((600.0, 100.0)), Some((500.0, 150.0)));
    for (index, world, head) in [(0, near, far), (1, far, near), (2, near, None)] {
        let entity = &found.entities[index as usize];
        assert_eq!(entity.world.address, scene_node(index) + 0xC8);
        assert_eq!(entity.head.as_ref().unwrap().address, player(index) + 0x104);
        assert_eq!(pixels(entity.world_screen), world, "{index}");
        assert_eq!(pixels(entity.head_screen), head, "{index}");
        assert_eq!(entity.world_status, OnScreen);
    }
    assert_eq!(found.entities[2].head_status, Some(BehindCamera));

    // A player without a scene node is one error, and the others are kept.
    game.pointer(player(1) + 0x38, 0);
    let found = scene(&game, &recipe, 3).unwrap();
    assert_eq!(listed(&found), [player(0), player(2)]);
    assert_eq!(found.errors.len(), 1);
    assert_eq!(found.errors[0].entity, player(1));
    assert_eq!(found.errors[0].error.code, "PointerUnreadable");

    // The same memory in another module is not the root.
    game.module = "engine.dll";
    assert!(scene(&game, &recipe, 3).is_err());
}

#[test]
fn a_native_entity_list_is_bounded_and_ends_at_its_first_gap() {
    let recipe = recipe();
    let mut game = Game::new(&[[NEAR, FAR], [FAR, NEAR], [NEAR, FAR]]);
    assert_eq!(scene(&game, &recipe, 3).unwrap().entities.len(), 3);
    // A list that is longer than the limit is refused, not cut short.
    let error = scene(&game, &recipe, 2).unwrap_err();
    assert_eq!(error.code, "EntityListTooLong");

    // A free slot ends the list, unless the recipe says that it is sparse.
    game.pointer(record(1), 0);
    let found = scene(&game, &recipe, 3).unwrap();
    assert_eq!(listed(&found), [player(0)]);
    assert_eq!(found.errors, []);
}

#[test]
fn a_sparse_native_entity_list_is_read_past_its_gaps() {
    let recipe = recipe_of(true, false, false);
    assert_eq!(recipe.status, "READY", "{recipe:?}");
    let mut game = Game::new(&[[NEAR, FAR], [FAR, NEAR], [NEAR, FAR], [FAR, NEAR]]);
    // The first and third slots are free, and so are all after the fourth.
    for index in [0, 2] {
        game.pointer(record(index), 0);
    }
    let found = scene(&game, &recipe, 8).unwrap();
    assert_eq!(listed(&found), [player(1), player(3)]);
    assert_eq!(found.errors, []);
    // The maximum is where the list is no longer read, not an error.
    let found = scene(&game, &recipe, 3).unwrap();
    assert_eq!(listed(&found), [player(1)]);
}

#[test]
fn a_native_scene_has_the_visibility_of_each_player() {
    let recipe = recipe_of(false, true, false);
    assert_eq!(recipe.status, "READY", "{recipe:?}");
    let mut game = Game::new(&[[NEAR, FAR]; 4]);
    for (index, flag) in [(0, 1u16), (1, 0), (2, 0x100)] {
        game.put(player(index) + 0x88, &flag.to_le_bytes());
    }
    // The last player was never seen.
    let found = scene(&game, &recipe, 4).unwrap();
    let seen: Vec<_> = found.entities.iter().map(|e| e.visibility).collect();
    assert_eq!(seen, [Visible, Occluded, Visible, Occluded]);
    assert!(found.entities.iter().all(|e| e.visibility_bound));
    assert!(found.entities.iter().all(|e| !e.bone_visibility_bound));
    assert_eq!(found.errors, []);
}

#[test]
fn frames_of_a_native_scene_are_static_or_advance() {
    let recipe = recipe();
    let mut turned = PERSPECTIVE;
    turned[0] = 0.5;
    for (steps, wanted, last) in [
        (
            [(NEAR, PERSPECTIVE); 3],
            SceneFailure::StaleTransform,
            (600.0, 100.0),
        ),
        (
            [(NEAR, PERSPECTIVE), (NEAR, PERSPECTIVE), (FAR, PERSPECTIVE)],
            SceneFailure::NoFailure,
            (500.0, 150.0),
        ),
        // Only the camera changes.
        (
            [(NEAR, PERSPECTIVE), (NEAR, PERSPECTIVE), (NEAR, turned)],
            SceneFailure::NoFailure,
            (500.0, 100.0),
        ),
    ] {
        let frames: Vec<_> = (0..)
            .zip(steps)
            .map(|(sequence, (origin, camera))| {
                let mut game = Game::new(&[[origin, NEAR]]);
                game.floats(CAMERA + 0x2D0, &camera);
                let stamp = FrameStamp {
                    sequence,
                    timestamp_ms: 1000 + sequence * 16,
                };
                evaluate_scene_at(&game, &recipe, 800, 400, 10, stamp).unwrap()
            })
            .collect();
        assert_eq!(classify_scene(&frames), wanted);
        let still = wanted == SceneFailure::StaleTransform;
        assert_eq!(frames[0].same_scene(&frames[2]), still);
        assert_eq!(pixels(frames[2].entities[0].world_screen), Some(last));
    }
}

#[test]
fn a_native_scene_has_the_bones_in_each_player() {
    let recipe = recipe_of(false, false, true);
    assert_eq!(recipe.status, "READY", "{recipe:?}");
    let mut game = Game::new(&[[NEAR, FAR]; 2]);
    let array = |index: u64| player(index) + 0x110;
    game.floats(array(0), &[NEAR, FAR, NEAR, BEHIND].concat());
    game.floats(array(1), &[FAR, NEAR, FAR, NEAR].concat());
    let found = scene(&game, &recipe, 2).unwrap();
    assert_eq!(found.errors, []);
    let (near, far) = (Some((600.0, 100.0)), Some((500.0, 150.0)));
    for (index, wanted) in [(0, [near, None, far]), (1, [far, near, near])] {
        let entity = &found.entities[index as usize];
        assert_eq!(entity.bone_links, [(0, 3), (3, 1)]);
        assert_eq!(entity.bones.len(), 3);
        for ((bone, slot), point) in entity.bones.iter().zip([0, 3, 1]).zip(wanted) {
            assert_eq!(bone.index, slot);
            let raw = bone.raw.as_ref().unwrap();
            assert_eq!(raw.address, array(index) + u64::from(slot) * 12);
            assert_eq!(pixels(bone.screen), point, "{index} {slot}");
        }
    }
}

#[test]
fn a_native_scene_has_the_visibility_of_each_bone_in_a_player() {
    let recipe = recipe_of(false, true, true);
    assert_eq!(recipe.status, "READY", "{recipe:?}");
    let mut game = Game::new(&[[NEAR, FAR]; 2]);
    // The third bone is in no link.
    game.put(player(0) + 0x140, &[1, 0, 1, 0xFF]);
    game.put(player(1) + 0x140, &[0, 1, 1, 0]);
    let found = scene(&game, &recipe, 2).unwrap();
    assert_eq!(found.errors, []);
    let wanted = [[Visible, Visible, Occluded], [Occluded, Occluded, Visible]];
    for (entity, wanted) in found.entities.iter().zip(wanted) {
        let seen: Vec<_> = entity.bones.iter().map(|b| b.visibility).collect();
        assert_eq!(seen, wanted);
        assert!(entity.bone_visibility_bound);
    }

    // Without the role every bone is visible.
    let found = scene(&game, &recipe_of(false, false, true), 2).unwrap();
    assert!(found.entities.iter().all(|e| !e.visibility_bound));
    assert!(found.entities.iter().all(|e| !e.bone_visibility_bound));
    let mut bones = found.entities.iter().flat_map(|entity| &entity.bones);
    assert!(bones.all(|bone| bone.visibility == Visible));
}
