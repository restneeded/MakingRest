#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::unity::{inspect_game_object, inspect_managed_object};
use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::ops::Range;
use unity_memory::*;

/// Two Rigidbodies of each version, the second of each of a class of the game.
const COUNT: usize = 4;
const INVALID: &str = "InvalidUnityRigidbody";
const UNSUPPORTED: &str = "UnsupportedUnityRigidbody";
const CONFIG: [&str; 8] = [
    "mass",
    "linear_damping",
    "angular_damping",
    "use_gravity",
    "is_kinematic",
    "constraints",
    "interpolation",
    "collision_detection_mode",
];
const MOTION: [&str; 2] = ["linear_velocity", "angular_velocity"];
/// Where the fields are after the mass, in the order of [`CONFIG`].
const FIELDS: [u64; 8] = [0, 4, 8, 0x1c, 0x1d, 0x10, 0x18, 0x14];

/// Memory that fails any read of `hole`.
struct Target<'a>(&'a UnityMemory, Range<u64>);

impl MemoryAccess for Target<'_> {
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
        Ok(vec![])
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        let hole = &self.1;
        let bytes = address
            .checked_sub(BASE)
            .filter(|_| address >= hole.end || hole.start >= address + len as u64)
            .and_then(|at| self.0.0.get(at as usize..)?.get(..len));
        let fail = || Err(TypedFailure::read_failed(address, len, "not readable"));
        bytes.map_or_else(fail, |bytes| Ok(bytes.to_vec()))
    }

    fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
        Err(TypedFailure::write_failed(address, "read only"))
    }
}

/// What a report has of one Rigidbody.
#[derive(Debug, PartialEq)]
struct Found {
    state: Value,
    config_error: Value,
    motion_error: Value,
}

struct Scene {
    memory: UnityMemory,
    natives: Vec<u64>,
}

impl Scene {
    fn new() -> Self {
        let mut memory = UnityMemory::new();
        memory.scene();
        let natives = memory.rigidbodies();
        Self { memory, natives }
    }

    fn managed(&self, index: usize) -> u64 {
        self.memory.managed_of(self.natives[index])
    }

    /// Where the value of [`CONFIG`] with this index is.
    fn field(&self, index: usize, field: usize) -> u64 {
        self.natives[index] + RIGIDBODY_CODE[index / 2].mass + FIELDS[field]
    }

    /// What the component and the managed object have.
    #[track_caller]
    fn read(&self, index: usize, hole: Range<u64>) -> [Found; 2] {
        let target = Target(&self.memory, hole);
        let object = inspect_game_object(&target, ENTRY_OBJECT);
        let managed = inspect_managed_object(&target, self.managed(index));
        for report in [&object, &managed] {
            assert_eq!(report["ok"], true, "{report}");
        }
        [&object["components"][index + 1], &managed].map(|report| {
            for other in ["enabled", "enabled_error", "renderer", "collider"] {
                assert!(report.get(other).is_none(), "{report}");
            }
            Found {
                state: report["rigidbody"].clone(),
                config_error: report["rigidbody_config_error"].clone(),
                motion_error: report["rigidbody_motion_error"].clone(),
            }
        })
    }

    /// What is the same in both reports.
    #[track_caller]
    fn found(&self, index: usize, hole: Range<u64>) -> Found {
        let [component, managed] = self.read(index, hole);
        assert_eq!(component, managed);
        managed
    }

    /// The state of one without an error.
    #[track_caller]
    fn good(&self, index: usize) -> Value {
        let found = self.found(index, 0..0);
        assert_eq!(found.config_error, Value::Null);
        assert_eq!(found.motion_error, Value::Null);
        found.state
    }

    /// The error of one that only has that, in both halves.
    #[track_caller]
    fn lost(&self, index: usize) -> [Value; 2] {
        self.read(index, 0..0).map(|found| {
            assert_eq!(found.state, Value::Null, "{found:?}");
            assert_eq!(found.config_error, found.motion_error);
            found.config_error
        })
    }
}

/// What `Rigidbody::Reset` sets, without a body in PhysX.
fn reset() -> Value {
    json!({
        "mass": 1.0,
        "linear_damping": 0.0,
        "angular_damping": 0.05f32,
        "use_gravity": true,
        "is_kinematic": false,
        "constraints": {"names": [], "value": 0},
        "interpolation": {"name": "None", "value": 0},
        "collision_detection_mode": {"name": "Discrete", "value": 0},
        "linear_velocity": [0.0, 0.0, 0.0],
        "angular_velocity": [0.0, 0.0, 0.0],
    })
}

fn with(name: &str, value: Value) -> Value {
    let mut state = reset();
    state[name] = value;
    state
}

fn without(mut state: Value, names: &[&str]) -> Value {
    for name in names {
        state.as_object_mut().unwrap().remove(*name).unwrap();
    }
    state
}

#[track_caller]
fn is(error: &Value, stage: &str, address: u64, code: &str) {
    assert_eq!(error["stage"], stage, "{error}");
    assert_eq!(error["address"], format!("0x{address:x}"), "{error}");
    assert_eq!(error["error"]["code"], code, "{error}");
}

#[test]
fn a_new_one_has_what_reset_sets_in_each_version() {
    let scene = Scene::new();
    for index in 0..COUNT {
        assert_eq!(scene.good(index), reset(), "{index}");
    }
}

#[test]
fn every_value_is_its_own_field() {
    for index in 0..COUNT {
        for (field, bytes, value) in [
            (0, 12.5f32.to_le_bytes().to_vec(), json!(12.5)),
            (1, 0.75f32.to_le_bytes().to_vec(), json!(0.75)),
            (2, 2.5f32.to_le_bytes().to_vec(), json!(2.5)),
            (3, vec![0], json!(false)),
            (4, vec![1], json!(true)),
        ] {
            let mut scene = Scene::new();
            scene.memory.put(scene.field(index, field), &bytes);
            assert_eq!(scene.good(index), with(CONFIG[field], value));
        }
    }
}

#[test]
fn every_mode_has_its_name() {
    let interpolations = ["None", "Interpolate", "Extrapolate"];
    let detections = [
        "Discrete",
        "Continuous",
        "ContinuousDynamic",
        "ContinuousSpeculative",
    ];
    for index in 0..COUNT {
        let mut scene = Scene::new();
        for (value, name) in interpolations.iter().enumerate() {
            scene.memory.put(scene.field(index, 6), &[value as u8]);
            let wanted = json!({"name": name, "value": value});
            assert_eq!(scene.good(index), with("interpolation", wanted));
        }
        let mut scene = Scene::new();
        for (value, name) in detections.iter().enumerate() {
            let bytes = (value as i32).to_le_bytes();
            scene.memory.put(scene.field(index, 7), &bytes);
            let wanted = json!({"name": name, "value": value});
            assert_eq!(scene.good(index), with("collision_detection_mode", wanted));
        }
    }
}

#[test]
fn every_combination_of_constraints_has_its_flags() {
    let flags = [
        (2, "FreezePositionX"),
        (4, "FreezePositionY"),
        (8, "FreezePositionZ"),
        (16, "FreezeRotationX"),
        (32, "FreezeRotationY"),
        (64, "FreezeRotationZ"),
    ];
    for index in [0, 3] {
        let mut scene = Scene::new();
        for value in (0..=126i32).step_by(2) {
            let at = scene.field(index, 5);
            scene.memory.put(at, &value.to_le_bytes());
            let set = flags.iter().filter(|(flag, _)| value & flag != 0);
            let names: Vec<_> = set.map(|(_, name)| name).collect();
            let wanted = json!({"names": names, "value": value});
            assert_eq!(scene.good(index), with("constraints", wanted));
        }
    }
}

#[test]
fn velocities_are_those_of_the_body() {
    for index in 0..COUNT {
        for velocities in [
            [[0.0; 3], [0.0; 3]],
            [[1.5, -2.0, 0.25], [0.0; 3]],
            [[0.0; 3], [-0.5, 3.0, 7.0]],
            [[f32::MAX, f32::MIN, 1e-40], [4.0, 5.0, 6.0]],
        ] {
            let mut scene = Scene::new();
            scene.memory.rigid_dynamic(scene.natives[index], velocities);
            let mut wanted = with("linear_velocity", json!(velocities[0]));
            wanted["angular_velocity"] = json!(velocities[1]);
            assert_eq!(scene.good(index), wanted);
        }
    }
}

#[test]
fn velocities_are_zero_unless_the_whole_handle_is_set() {
    for index in [0, 3] {
        for half in [0x50, 0x58] {
            let mut scene = Scene::new();
            let native = scene.natives[index];
            scene.memory.rigid_dynamic(native, [[1.0; 3], [2.0; 3]]);
            scene.memory.pointer(native + half, 0);
            assert_eq!(scene.good(index), reset());
        }
    }
}

#[test]
fn a_value_that_is_not_certain_leaves_the_others() {
    let float = |value: f32| value.to_le_bytes().to_vec();
    let int = |value: i32| value.to_le_bytes().to_vec();
    for index in [1, 2] {
        for (field, bytes, value) in [
            (0, float(f32::NAN), json!("NaN")),
            (0, float(f32::INFINITY), json!("inf")),
            (1, float(f32::NEG_INFINITY), json!("-inf")),
            (2, float(f32::NAN), json!("NaN")),
            (3, vec![2], json!(2)),
            (4, vec![0xff], json!(0xff)),
            (5, int(1), json!(1)),
            (5, int(0x80), json!(0x80)),
            (5, int(-1), json!(-1)),
            (6, vec![3], json!(3)),
            (7, int(4), json!(4)),
            (7, int(-1), json!(-1)),
        ] {
            let mut scene = Scene::new();
            let at = scene.field(index, field);
            let unread = scene.found(index, at..at + bytes.len() as u64);
            scene.memory.put(at, &bytes);
            let invalid = scene.found(index, 0..0);
            assert_eq!(invalid.config_error["value"], value);
            for (found, code) in [(unread, "ReadFailed"), (invalid, INVALID)] {
                is(&found.config_error, "rigidbody_config", at, code);
                assert_eq!(found.config_error["property"], CONFIG[field]);
                assert_eq!(found.state, without(reset(), &[CONFIG[field]]));
                assert_eq!(found.motion_error, Value::Null);
            }
        }
    }
    // The error is that of the first.
    let mut scene = Scene::new();
    scene.memory.put(scene.field(0, 0), &[0xff; 0x1e]);
    let found = scene.found(0, 0..0);
    assert_eq!(found.config_error["property"], "mass");
    assert_eq!(found.state, without(reset(), &CONFIG));
}

#[test]
fn a_velocity_that_is_not_certain_leaves_the_others() {
    for index in [0, 3] {
        for which in 0..2 {
            for (bad, text) in [
                (f32::NAN, "NaN"),
                (f32::INFINITY, "inf"),
                (f32::NEG_INFINITY, "-inf"),
            ] {
                for axis in 0..3 {
                    let mut scene = Scene::new();
                    let velocities = [[0.0; 3]; 2];
                    let native = scene.natives[index];
                    let body = scene.memory.rigid_dynamic(native, velocities);
                    let at = body + VELOCITY_CODE[which].1;
                    let unread = scene.found(index, at..at + 12);
                    let axis_at = at + axis as u64 * 4;
                    scene.memory.put(axis_at, &bad.to_le_bytes());
                    let invalid = scene.found(index, 0..0);
                    let mut value = ["0"; 3];
                    value[axis] = text;
                    assert_eq!(invalid.motion_error["value"], json!(value));
                    for (found, code) in [(unread, "ReadFailed"), (invalid, INVALID)] {
                        is(&found.motion_error, "rigidbody_motion", at, code);
                        assert_eq!(found.motion_error["property"], MOTION[which]);
                        assert_eq!(found.state, without(reset(), &[MOTION[which]]));
                        assert_eq!(found.config_error, Value::Null);
                    }
                }
            }
        }
    }
}

#[test]
fn a_body_that_is_not_certain_leaves_the_configuration() {
    for index in [0, 3] {
        let mut scene = Scene::new();
        let native = scene.natives[index];
        let body = scene.memory.rigid_dynamic(native, [[1.0; 3]; 2]);
        let handle = native + 0x50;
        let unread = scene.found(index, handle..handle + 16);
        scene.memory.pointer(handle, body + 1);
        let invalid = scene.found(index, 0..0);
        for (found, code) in [(unread, "ReadFailed"), (invalid, INVALID)] {
            is(&found.motion_error, "rigidbody_motion", handle, code);
            assert_eq!(found.motion_error["property"], MOTION[0]);
            assert_eq!(found.state, without(reset(), &MOTION));
            assert_eq!(found.config_error, Value::Null);
        }
    }
}

#[test]
fn a_native_object_that_is_not_its_own_is_an_error() {
    let good = Scene::new();
    for (pointer, code) in [
        (0, "NullUnityRigidbody"),
        (UNREADABLE, INVALID),
        (good.natives[1] + 1, INVALID),
        // A Rigidbody, but that of another object.
        (good.natives[0], INVALID),
    ] {
        let mut scene = Scene::new();
        scene.memory.pointer(scene.managed(1) + 0x10, pointer);
        for error in scene.lost(1) {
            assert_eq!(error["stage"], "rigidbody_native", "{error}");
            assert_eq!(error["error"]["code"], code, "{error}");
        }
        assert_eq!(scene.good(0), reset());
    }
}

#[test]
fn the_native_type_has_to_be_rigidbody() {
    // A Camera, a Rigidbody2D, a Collider and a BoxCollider.
    for index in 0..COUNT {
        for kind in [20, 50, 56, 65] {
            let mut scene = Scene::new();
            let table = scene.memory.word(scene.natives[index]);
            scene.memory.native_type(table, kind);
            for error in scene.lost(index) {
                is(&error, "rigidbody_type", scene.natives[index], INVALID);
                assert_eq!(error["type_id"], kind);
            }
        }
    }
}

#[test]
fn another_version_of_unity_is_not_guessed() {
    for index in [0, 2] {
        let scene = || {
            let mut scene = Scene::new();
            let native = scene.natives[index];
            let body = scene.memory.rigid_dynamic(native, [[0.0; 3]; 2]);
            (scene, body)
        };
        let (good, body) = scene();
        let table = good.memory.word(good.natives[index]);
        let reset_code = good.memory.word(table + 0x28);
        let messages = good.memory.word(table + 0xa8);
        let physx = good.memory.word(body);
        let getters = VELOCITY_CODE.map(|(slot, ..)| good.memory.word(physx + slot));
        // Where the last store has the offset of the interpolation.
        let interpolation = [0x85, 0x97][index / 2];
        // The byte that changes, the function that is not known, and what is missing without it.
        let cases: [(u64, u64, &[&str]); 8] = [
            (reset_code, reset_code, &CONFIG),
            (reset_code + 0x1e, reset_code, &CONFIG),
            (reset_code + interpolation, reset_code, &CONFIG),
            (messages + 9, messages, &MOTION),
            (messages + 0x2a, messages, &MOTION),
            (messages + 0x68, messages, &MOTION),
            (getters[0] + 2, getters[0], &MOTION[..1]),
            (getters[1] + 2, getters[1], &MOTION[1..]),
        ];
        for (at, function, missing) in cases {
            let (mut scene, _) = scene();
            let byte = scene.memory.word(at) as u8;
            scene.memory.put(at, &[byte ^ 1]);
            let found = scene.found(index, 0..0);
            assert_eq!(found.state, without(reset(), missing));
            let (error, other, stage) = if function == reset_code {
                let stage = "rigidbody_config_layout";
                (found.config_error, found.motion_error, stage)
            } else {
                let stage = "rigidbody_motion_layout";
                (found.motion_error, found.config_error, stage)
            };
            is(&error, stage, function, UNSUPPORTED);
            assert_eq!(error["property"], missing[0]);
            assert_eq!(other, Value::Null);
        }
    }
}

#[test]
fn only_a_rigidbody_has_the_state() {
    for (namespace, name) in [
        ("UnityEngine", "Rigidbody2D"),
        ("UnityEngine", "Collider"),
        ("Game", "Rigidbody"),
    ] {
        let mut scene = Scene::new();
        let parent = scene
            .memory
            .word(scene.memory.word(scene.managed(0)) + 0x58);
        let class = scene.memory.class(namespace, name, parent);
        // A name is read with what is after it.
        scene.memory.allocate(0x200);
        scene.memory.pointer(scene.managed(0), class);
        let target = Target(&scene.memory, 0..0);
        let object = inspect_game_object(&target, ENTRY_OBJECT);
        let managed = inspect_managed_object(&target, scene.managed(0));
        for report in [&object["components"][1], &managed] {
            for key in [
                "rigidbody",
                "rigidbody_config_error",
                "rigidbody_motion_error",
            ] {
                assert!(report.get(key).is_none(), "{report}");
            }
        }
    }
}
