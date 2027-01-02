#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::unity::{inspect_game_object, inspect_managed_object};
use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::ops::Range;
use unity_memory::*;

const KINDS: usize = COLLIDER_KINDS.len();
const CHARACTER: usize = KINDS - 1;
/// The kinds that only have dimensions, in the order of [`COLLIDER_SHAPE_CODE`].
const PRIMITIVES: [usize; 4] = [0, 1, 2, CHARACTER];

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

/// What both reports have of one Collider.
#[derive(Debug, PartialEq)]
struct Found {
    state: Value,
    error: Value,
    shape_error: Value,
    bounds_error: Value,
}

/// The Colliders of [`UnityMemory::colliders`].
struct Scene {
    memory: UnityMemory,
    natives: Vec<u64>,
}

impl Scene {
    fn new() -> Self {
        let mut memory = UnityMemory::new();
        memory.scene();
        let natives = memory.colliders();
        Self { memory, natives }
    }

    fn managed(&self, index: usize) -> u64 {
        self.memory.managed_of(self.natives[index])
    }

    #[track_caller]
    fn read(&self, index: usize, hole: Range<u64>) -> [Found; 2] {
        let target = Target(&self.memory, hole);
        let object = inspect_game_object(&target, ENTRY_OBJECT);
        let managed = inspect_managed_object(&target, self.managed(index));
        for report in [&object, &managed] {
            assert_eq!(report["ok"], true, "{report}");
        }
        [&object["components"][index + 1], &managed].map(|report| {
            for other in ["enabled", "enabled_error", "renderer", "renderer_error"] {
                assert!(report.get(other).is_none(), "{report}");
            }
            Found {
                state: report["collider"].clone(),
                error: report["collider_state_error"].clone(),
                shape_error: report["collider_shape_error"].clone(),
                bounds_error: report["collider_bounds_error"].clone(),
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

    /// Says that the Collider has a shape in PhysX.
    fn give_shape(&mut self, index: usize) {
        let handle = [0x1000u64, 0x2000].map(u64::to_le_bytes).concat();
        self.memory.put(self.natives[index] + 0x30, &handle);
    }

    /// Where the position, the rotation and the scale of a new root, its child and the GameObject,
    /// which is a child of that, are.
    fn place(&mut self, chain: [Place; 3]) -> u64 {
        let transform = self.memory.transform_of(ENTRY_OBJECT);
        let [root, root_object, child, child_object] = [0; 4].map(|_| self.memory.allocate(0x80));
        self.memory.transforms(&[
            (root, root_object, -1),
            (child, child_object, 0),
            (transform, ENTRY_OBJECT, 1),
        ]);
        // A name is read with what is after it.
        self.memory.allocate(0x200);
        let places = self.memory.word(self.memory.word(transform + 0x28) + 0x18);
        for (index, (position, rotation, scale)) in chain.into_iter().enumerate() {
            let at = places + index as u64 * 0x30;
            self.memory.put(at, &floats(&position));
            self.memory.put(at + 0x10, &floats(&rotation));
            self.memory.put(at + 0x20, &floats(&scale));
        }
        places
    }

    /// The error of a Collider that only has that.
    #[track_caller]
    fn lost(&self, index: usize) -> [Value; 2] {
        self.read(index, 0..0).map(|found| {
            assert_eq!(found.state, Value::Null, "{found:?}");
            assert_eq!(found.shape_error, Value::Null, "{found:?}");
            assert_eq!(found.bounds_error, Value::Null, "{found:?}");
            found.error
        })
    }
}

type Place = ([f32; 3], [f32; 4], [f32; 3]);
const NOWHERE: Place = ([0.0; 3], [0.0, 0.0, 0.0, 1.0], [1.0; 3]);

fn floats(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

/// The center and the extents as the bits of each, as the sign of a zero does not matter.
#[track_caller]
fn bits(bounds: &Value) -> [u32; 6] {
    let value = |at: usize| bounds[["center", "extents"][at / 3]][at % 3].as_f64();
    std::array::from_fn(|at| (value(at).expect("bounds") as f32 + 0.0).to_bits())
}

/// The state of a Collider without a shape in PhysX.
fn wanted(index: usize) -> Value {
    let (.., kind) = COLLIDER_KINDS[index % KINDS];
    let mut state = json!({
        "kind": kind,
        "enabled": index & 1 != 0,
        "is_trigger": index & 2 != 0,
        "contact_offset": 0.01f32,
    });
    state["bounds"] = json!({"center": COLLIDER_POSITION, "extents": [0.0, 0.0, 0.0]});
    let center = [0.5, -1.0, 2.0];
    state["shape"] = match index % KINDS {
        0 => json!({"center": center, "size": [1.0, 3.0, 5.0]}),
        1 => json!({"center": center, "radius": 0.75}),
        2 => json!({"center": center, "radius": 0.5, "height": 4.0, "direction": "y"}),
        CHARACTER => json!({"center": center, "radius": 0.5, "height": 3.0}),
        _ => return state,
    };
    state
}

fn without(mut state: Value, names: &[&str]) -> Value {
    for name in names {
        state.as_object_mut().unwrap().remove(*name).unwrap();
    }
    state
}

fn hex(address: u64) -> Value {
    json!(format!("0x{address:x}"))
}

#[track_caller]
fn is(error: &Value, stage: &str, address: u64, code: &str) {
    assert_eq!(error["stage"], stage, "{error}");
    assert_eq!(error["address"], hex(address), "{error}");
    assert_eq!(error["error"]["code"], code, "{error}");
}

#[test]
fn every_kind_has_its_state_in_each_version() {
    let scene = Scene::new();
    for index in 0..2 * KINDS {
        let found = scene.found(index, 0..0);
        assert_eq!(found.state, wanted(index), "{index}");
        assert_eq!(found.error, Value::Null);
        assert_eq!(found.shape_error, Value::Null);
        assert_eq!(found.bounds_error, Value::Null);
    }
}

#[test]
fn enabled_and_trigger_are_told_apart_for_every_kind() {
    let mut scene = Scene::new();
    for index in 0..2 * KINDS {
        for [trigger, enabled] in [[0, 0], [0, 1], [1, 0], [1, 1]] {
            let at = scene.natives[index] + 0x4c;
            scene.memory.put(at, &[trigger, enabled]);
            let found = scene.found(index, 0..0);
            assert_eq!(found.state["is_trigger"], trigger == 1);
            assert_eq!(found.state["enabled"], enabled == 1);
            assert_eq!(found.error, Value::Null);
        }
    }
}

#[test]
fn a_value_that_is_not_certain_leaves_the_others() {
    for index in [0, KINDS + 3] {
        for (offset, name, bytes, value) in [
            (0x4d, "enabled", &[2][..], json!(2)),
            (0x4c, "is_trigger", &[0xff], json!(0xff)),
            (
                0x48,
                "contact_offset",
                &f32::NAN.to_le_bytes(),
                json!("NaN"),
            ),
            (
                0x48,
                "contact_offset",
                &f32::NEG_INFINITY.to_le_bytes(),
                json!("-inf"),
            ),
        ] {
            let mut scene = Scene::new();
            let at = scene.natives[index] + offset;
            let end = at + bytes.len() as u64;
            let unread = scene.found(index, at..end);
            scene.memory.put(at, bytes);
            let invalid = scene.found(index, 0..0);
            assert_eq!(invalid.error["value"], value);
            assert_eq!(invalid.shape_error, Value::Null);
            for (found, code) in [(unread, "ReadFailed"), (invalid, "InvalidUnityCollider")] {
                is(&found.error, "collider_state", at, code);
                assert_eq!(found.error["property"], name);
                assert_eq!(found.state, without(wanted(index), &[name]));
                assert_eq!(found.bounds_error, Value::Null);
            }
        }
    }
    // The error is that of the first.
    let mut scene = Scene::new();
    scene.memory.put(scene.natives[0] + 0x48, &[0xff; 6]);
    let found = scene.found(0, 0..0);
    assert_eq!(found.error["property"], "enabled");
    let names = ["enabled", "is_trigger", "contact_offset"];
    assert_eq!(found.state, without(wanted(0), &names));
}

#[test]
fn bounds_of_what_is_no_primitive_are_only_known_without_a_shape() {
    for index in [3, 4, 5, KINDS + 3, KINDS + 4, KINDS + 5] {
        for (handle, known) in [
            ([0, 0], true),
            ([0x1000, 0], true),
            ([0, 0x1000], true),
            ([0x1000, 0x2000], false),
        ] {
            let mut scene = Scene::new();
            let at = scene.natives[index] + 0x30;
            for (offset, value) in [0, 8].into_iter().zip(handle) {
                scene.memory.pointer(at + offset, value);
            }
            let found = scene.found(index, 0..0);
            assert_eq!(found.error, Value::Null);
            if known {
                assert_eq!(found.state, wanted(index));
                assert_eq!(found.bounds_error, Value::Null);
            } else {
                assert_eq!(found.state, without(wanted(index), &["bounds"]));
                let code = "UncachedUnityColliderBounds";
                is(&found.bounds_error, "collider_bounds", at, code);
            }
        }
        let scene = Scene::new();
        let at = scene.natives[index] + 0x30;
        let found = scene.found(index, at..at + 8);
        is(&found.bounds_error, "collider_bounds", at, "ReadFailed");
        assert_eq!(found.state, without(wanted(index), &["bounds"]));
    }
}

#[test]
fn bounds_that_are_not_finite_are_an_error() {
    for (value, text) in [
        (f32::NAN, "NaN"),
        (f32::INFINITY, "inf"),
        (f32::NEG_INFINITY, "-inf"),
    ] {
        let mut scene = Scene::new();
        let transform = scene.memory.transform_of(ENTRY_OBJECT);
        let places = scene
            .memory
            .word(scene.memory.word(transform + 0x28) + 0x18);
        scene.memory.put(places, &value.to_le_bytes());
        for index in [0, CHARACTER, KINDS] {
            let found = scene.found(index, 0..0);
            let error = &found.bounds_error;
            is(error, "collider_bounds", transform, "InvalidUnityCollider");
            assert_eq!(error["value"], json!([text, "24", "-36"]));
            assert_eq!(found.state, without(wanted(index), &["bounds"]));
            assert_eq!(found.error, Value::Null);
        }
    }
}

#[test]
fn a_native_object_that_is_not_its_own_is_an_error() {
    let good = Scene::new();
    for (pointer, code) in [
        (0, "NullUnityCollider"),
        (UNREADABLE, "InvalidUnityCollider"),
        (good.natives[3] + 1, "InvalidUnityCollider"),
        // A Collider, but that of another object.
        (good.natives[2], "InvalidUnityCollider"),
    ] {
        let mut scene = Scene::new();
        scene.memory.pointer(scene.managed(3) + 0x10, pointer);
        for error in scene.lost(3) {
            assert_eq!(error["stage"], "collider_native", "{error}");
            assert_eq!(error["error"]["code"], code, "{error}");
        }
        assert_eq!(scene.found(2, 0..0), good.found(2, 0..0));
    }
}

#[test]
fn the_native_type_has_to_be_that_of_the_managed_class() {
    // The abstract Collider, a Rigidbody, a Camera and another Collider.
    for index in [0, 1, KINDS] {
        for kind in [56, 54, 20, 136] {
            let mut scene = Scene::new();
            let table = scene.memory.word(scene.natives[index]);
            scene.memory.native_type(table, kind);
            for error in scene.lost(index) {
                let native = scene.natives[index];
                is(&error, "collider_type", native, "InvalidUnityCollider");
                assert_eq!(error["type_id"], kind);
            }
        }
    }
}

#[test]
fn another_version_of_unity_is_not_guessed() {
    const STATE: [&str; 2] = ["is_trigger", "contact_offset"];
    for version in [0, 1] {
        let index = version * KINDS;
        let good = Scene::new();
        let table = good.memory.word(good.natives[index]);
        let [messages, getter, bounds] = [0xa8, 0xc8, 0xe8].map(|at| good.memory.word(table + at));
        let code = &COLLIDER_CODE[version];
        let create = messages - code.create_shape;
        let trigger = messages + code.set_trigger;
        // The byte that changes, the function that is not known, what is missing without it, and
        // whether the bounds are too.
        let cases: [(u64, u64, &[&str], bool); 8] = [
            (messages, messages, &STATE, true),
            (messages + 0x51, messages, &STATE, true),
            (messages + 0x71, messages, &STATE, true),
            (getter + 3, getter, &["enabled"], false),
            (trigger + 0x22, trigger, &["is_trigger"], false),
            (
                create + CONTACT_OFFSET_CODE + 12,
                create,
                &["contact_offset"],
                false,
            ),
            (bounds + 0x28, bounds, &[], true),
            (bounds + 0xca, bounds, &[], true),
        ];
        for (at, function, missing, no_bounds) in cases {
            let mut scene = Scene::new();
            let byte = scene.memory.word(at) as u8;
            scene.memory.put(at, &[byte ^ 1]);
            let found = scene.found(index, 0..0);
            let mut state = without(wanted(index), missing);
            let unsupported = "UnsupportedUnityCollider";
            if let Some(name) = missing.first() {
                is(&found.error, "collider_layout", function, unsupported);
                assert_eq!(found.error["property"], *name);
            } else {
                assert_eq!(found.error, Value::Null);
            }
            // The player is known by `SupportedMessagesDidChange`, and so is the code of the shape.
            if function == messages {
                state = without(state, &["shape"]);
                is(&found.shape_error, "collider_layout", function, unsupported);
            } else {
                assert_eq!(found.shape_error, Value::Null);
            }
            if no_bounds {
                state = without(state, &["bounds"]);
                let error = &found.bounds_error;
                assert_eq!(error["address"], hex(function), "{error}");
                assert_eq!(error["error"]["code"], unsupported, "{error}");
            } else {
                assert_eq!(found.bounds_error, Value::Null);
            }
            assert_eq!(found.state, state, "{at:x}");
        }
    }
}

#[test]
fn what_is_no_collider_has_no_collider_state() {
    for (namespace, name) in [
        ("UnityEngine", "Rigidbody"),
        ("UnityEngine", "Collider2D"),
        ("Game", "Collider"),
    ] {
        let mut scene = Scene::new();
        let managed = scene.managed(0);
        let collider = scene.memory.word(scene.memory.word(managed) + 0x58);
        let component = scene.memory.word(collider + 0x58);
        // All that a Collider has is there, so only the class says that it is none.
        let class = scene.memory.class(namespace, name, component);
        scene.memory.pointer(managed, class);
        scene.memory.allocate(0x200);
        for found in scene.read(0, 0..0) {
            assert_eq!(found.state, Value::Null, "{name}");
            assert_eq!(found.error, Value::Null, "{name}");
            assert_eq!(found.shape_error, Value::Null, "{name}");
            assert_eq!(found.bounds_error, Value::Null, "{name}");
        }
    }
}

/// The places of a root, its child and the GameObject, and the bits of the bounds that the code of both
/// players returned for these and the dimensions of [`UnityMemory::colliders`]: those of the box, the
/// sphere, the capsule along x, y and z, and the CharacterController. In order the scale is uniform, is
/// not, mirrors two of the places, mirrors all, and is none.
#[rustfmt::skip]
const PLACED: [([Place; 3], [[u32; 6]; 6]); 5] = [
    (
        [
            ([3.0, -7.0, 11.0], [0.5, 0.5, 0.5, 0.5], [2.0, 2.0, 2.0]),
            ([1.5, 2.0, -4.0], [0.1, 0.7, -0.1, 0.7], [1.0, 1.0, 1.0]),
            ([0.25, -3.0, 6.0], [0.5, -0.1, 0.7, 0.5], [1.5, 1.5, 1.5]),
        ],
        [
            [0xc137fffe, 0x4104cccc, 0x40666668, 0x4101999a, 0x408eecc0, 0x410abd3c],
            [0xc137ffff, 0x4104cccc, 0x40666668, 0x40100000, 0x40100000, 0x40100000],
            [0xc137ffff, 0x4104cccc, 0x40666668, 0x3fc00000, 0x40b6c8b4, 0x40456042],
            [0xc137ffff, 0x4104cccc, 0x40666668, 0x40a33332, 0x401cd359, 0x4080ded4],
            [0xc137ffff, 0x4104cccc, 0x40666668, 0x40866666, 0x403119cf, 0x409bd3c2],
            [0xc137ffff, 0x4104cccc, 0x40666668, 0x3fc00000, 0x40900000, 0x3fc00000],
        ],
    ),
    (
        [
            ([100.5, -20.0, 7.0], [0.1, 0.7, -0.1, 0.7], [1.0, 2.0, 0.5]),
            ([-3.0, 4.0, 5.0], [0.5, -0.1, 0.7, 0.5], [3.0, 0.25, 1.5]),
            ([2.0, -1.0, 0.5], [0.5, 0.5, -0.5, 0.5], [0.75, 1.25, 2.0]),
        ],
        [
            [0x42d5b646, 0xc11b53f8, 0x410e3333, 0x40bfa090, 0x405b0cb8, 0x3fcd1d70],
            [0x42d5b646, 0xc11b53f8, 0x410e3333, 0x403b3340, 0x403b3331, 0x403b3333],
            [0x42d5b646, 0xc11b53f8, 0x410e3333, 0x400e2500, 0x402aebd9, 0x4021c194],
            [0x42d5b646, 0xc11b53f8, 0x410e3333, 0x40eb1de0, 0x404dea04, 0x3f3a64d0],
            [0x42d5b646, 0xc11b53f8, 0x410e3333, 0x3ff999c0, 0x3ff999b0, 0x3ff999b8],
            [0x42d5b646, 0xc11b53f8, 0x410e3333, 0x3f3a64c3, 0x40bb3332, 0x3f3a64c3],
        ],
    ),
    (
        [
            ([-8.0, 6.0, 1.0], [0.5, -0.1, 0.7, 0.5], [-1.0, 2.0, 1.0]),
            ([5.0, 1.0, -2.0], [0.1, 0.7, -0.1, 0.7], [1.0, 0.5, 1.0]),
            ([1.0, 2.0, 3.0], [0.1, -0.5, 0.5, 0.7], [1.0, 1.0, 3.0]),
        ],
        [
            [0xc0a63498, 0x3f9d45a8, 0xc1149386, 0x4104420f, 0x403f9a6e, 0x404e2e8f],
            [0xc0a63498, 0x3f9d45a8, 0xc1149386, 0x40222014, 0x40222013, 0x40222014],
            [0xc0a63498, 0x3f9d45a8, 0xc1149386, 0x3fd82ad0, 0x3fd82ae4, 0x3fd82ae0],
            [0xc0a63498, 0x3f9d45a8, 0xc1149386, 0x3fd9f290, 0x3ffe1ef4, 0x4001f779],
            [0xc0a63498, 0x3f9d45a8, 0xc1149386, 0x40d003bc, 0x3fde9cce, 0x3fe935ee],
            [0xc0a63498, 0x3f9d45a8, 0xc1149386, 0x3fd82ac4, 0x3fd82aee, 0x3fd82ac4],
        ],
    ),
    (
        [
            ([4.0, 5.0, -6.0], [0.1, -0.5, 0.5, 0.7], [-2.0, -1.0, 1.5]),
            ([1.0, -9.0, 2.0], [0.5, -0.1, 0.7, 0.5], [1.0, -3.0, 0.5]),
            ([-2.0, 0.5, 7.0], [0.1, 0.7, -0.1, 0.7], [-1.0, -0.5, -2.0]),
        ],
        [
            [0xc02d8adc, 0x4067bdd7, 0xc1cd8698, 0x40730f36, 0x41024534, 0x4106e1d4],
            [0xc02d8adc, 0x4067bdd6, 0xc1cd8698, 0x402a244a, 0x402a244a, 0x402a2448],
            [0xc02d8adc, 0x4067bdd6, 0xc1cd8698, 0x3fe2db30, 0x3fe2db1c, 0x3fe2db20],
            [0xc02d8adc, 0x4067bdd6, 0xc1cd8698, 0x405bf4ea, 0x4070142e, 0x4043fcd8],
            [0xc02d8adc, 0x4067bdd7, 0xc1cd8698, 0x400a4912, 0x409d66bc, 0x40b473a0],
            [0xc02d8adc, 0x4067bdd6, 0xc1cd8698, 0x3fe2db0d, 0x405fc7c4, 0x3fe2db0d],
        ],
    ),
    (
        [
            ([0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0]),
            ([0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0]),
            ([0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0]),
        ],
        [
            [0x00000000, 0x00000000, 0x00000000, 0x34000000, 0x34000000, 0x34000000],
            [0x00000000, 0x00000000, 0x00000000, 0x3727c5ac, 0x3727c5ac, 0x3727c5ac],
            [0x00000000, 0x00000000, 0x00000000, 0x377ba882, 0x3727c5ac, 0x3727c5ac],
            [0x00000000, 0x00000000, 0x00000000, 0x3727c5ad, 0x377ba882, 0x3727c5ac],
            [0x00000000, 0x00000000, 0x00000000, 0x3727c5ad, 0x3727c5ac, 0x377ba882],
            [0x00000000, 0x00000000, 0x00000000, 0x3727c5ac, 0x377ba882, 0x3727c5ac],
        ],
    ),
];

#[test]
fn bounds_of_a_primitive_are_those_that_unity_computes() {
    for (at, (chain, bounds)) in PLACED.into_iter().enumerate() {
        let mut scene = Scene::new();
        scene.place(chain);
        for version in [0, KINDS] {
            let shapes = [(0, 0), (1, 0), (2, 0), (2, 1), (2, 2), (CHARACTER, 0)];
            for ((kind, direction), wanted) in shapes.into_iter().zip(bounds) {
                let index = version + kind;
                scene.give_shape(index);
                if kind == 2 {
                    let native = scene.natives[index];
                    scene
                        .memory
                        .put(native + 0x68, &i32::to_le_bytes(direction));
                }
                let found = scene.found(index, 0..0);
                assert_eq!(found.bounds_error, Value::Null);
                assert_eq!(found.shape_error, Value::Null);
                assert_eq!(found.error, Value::Null);
                let bounds = &found.state["bounds"];
                assert_eq!(bits(bounds), wanted, "{at} {index} {direction} {bounds}");
                if kind == 2 {
                    let name = ["x", "y", "z"][direction as usize];
                    assert_eq!(found.state["shape"]["direction"], name);
                }
            }
        }
    }
}

#[test]
fn a_primitive_without_a_shape_in_physx_has_no_size() {
    for index in PRIMITIVES.into_iter().flat_map(|kind| [kind, KINDS + kind]) {
        for handle in [[0u64, 0], [0x1000, 0], [0, 0x1000], [0x1000, 0x2000]] {
            let mut scene = Scene::new();
            let bytes = handle.map(u64::to_le_bytes).concat();
            scene.memory.put(scene.natives[index] + 0x30, &bytes);
            let found = scene.found(index, 0..0);
            assert_eq!(found.bounds_error, Value::Null);
            if handle.contains(&0) {
                assert_eq!(found.state, wanted(index));
            } else {
                let bounds = &found.state["bounds"];
                assert_eq!(bounds["center"], json!([13.0, 22.0, -32.0]));
                assert_ne!(bounds["extents"], json!([0.0, 0.0, 0.0]));
                let state = without(found.state.clone(), &["bounds"]);
                assert_eq!(state, without(wanted(index), &["bounds"]));
            }
        }
    }
}

#[test]
fn dimensions_are_read_again_each_time() {
    let mut scene = Scene::new();
    for version in [0, KINDS] {
        let [cube, sphere, capsule, character] = PRIMITIVES.map(|kind| version + kind);
        for (index, offset, values, shape, extents) in [
            (
                cube,
                0x60,
                &[1.0f32, 2.0, 3.0, -4.0, 0.0, 8.0][..],
                json!({"center": [1.0, 2.0, 3.0], "size": [-4.0, 0.0, 8.0]}),
                [4.0, 0.0, 8.0],
            ),
            (
                sphere,
                0x60,
                &[-1.5, 1.0, 2.0, 3.0],
                json!({"center": [1.0, 2.0, 3.0], "radius": -1.5}),
                [3.0; 3],
            ),
            (
                capsule,
                0x6c,
                &[1.0, 2.0, 3.0],
                json!({"center": [1.0, 2.0, 3.0], "radius": 0.5, "height": 4.0, "direction": "y"}),
                [1.0, 4.0, 1.0],
            ),
            (
                character,
                0x78,
                &[4.0, 1.0, 1.0, 2.0, 3.0],
                json!({"center": [1.0, 2.0, 3.0], "radius": 1.0, "height": 4.0}),
                [2.0, 4.0, 2.0],
            ),
        ] {
            scene.give_shape(index);
            scene
                .memory
                .put(scene.natives[index] + offset, &floats(values));
            let found = scene.found(index, 0..0);
            assert_eq!(found.state["shape"], shape);
            let bounds = &found.state["bounds"];
            assert_eq!(bounds["center"], json!([14.0, 28.0, -30.0]));
            for (axis, wanted) in extents.into_iter().enumerate() {
                // What has no size still has the least that PhysX takes.
                let extent = bounds["extents"][axis].as_f64().unwrap();
                assert!((extent - wanted).abs() < 1e-5, "{index} {bounds}");
            }
        }
    }
}

#[test]
fn dimensions_that_are_not_certain_leave_the_rest() {
    let nan = f32::NAN.to_le_bytes();
    let inf = f32::NEG_INFINITY.to_le_bytes();
    for (kind, offset, name, bytes, value) in [
        (0, 0x64, "center", nan, json!("NaN")),
        (0, 0x6c, "size", nan, json!("NaN")),
        (0, 0x74, "size", inf, json!("-inf")),
        (1, 0x60, "radius", nan, json!("NaN")),
        (1, 0x6c, "center", inf, json!("-inf")),
        (2, 0x60, "radius", inf, json!("-inf")),
        (2, 0x64, "height", nan, json!("NaN")),
        (2, 0x68, "direction", 3i32.to_le_bytes(), json!(3)),
        (2, 0x68, "direction", (-1i32).to_le_bytes(), json!(-1)),
        (2, 0x74, "center", nan, json!("NaN")),
        (CHARACTER, 0x78, "height", inf, json!("-inf")),
        (CHARACTER, 0x7c, "radius", nan, json!("NaN")),
        (CHARACTER, 0x80, "center", nan, json!("NaN")),
    ] {
        for index in [kind, KINDS + kind] {
            let mut scene = Scene::new();
            let at = scene.natives[index] + offset;
            scene.memory.put(at, &bytes);
            // Without a shape in PhysX, the bounds do not need them.
            let found = scene.found(index, 0..0);
            is(
                &found.shape_error,
                "collider_shape",
                at,
                "InvalidUnityCollider",
            );
            assert_eq!(found.shape_error["property"], name);
            assert_eq!(found.shape_error["value"], value);
            assert_eq!(found.state, without(wanted(index), &["shape"]));
            assert_eq!(found.error, Value::Null);
            assert_eq!(found.bounds_error, Value::Null);
            scene.give_shape(index);
            let shaped = scene.found(index, 0..0);
            assert_eq!(shaped.shape_error, found.shape_error);
            assert_eq!(shaped.bounds_error, found.shape_error);
            assert_eq!(shaped.state, without(wanted(index), &["shape", "bounds"]));
            assert_eq!(shaped.error, Value::Null);
        }
    }
    // Or they can not be read.
    for (kind, start) in PRIMITIVES.into_iter().zip([0x60, 0x60, 0x60, 0x78]) {
        let scene = Scene::new();
        let at = scene.natives[kind] + start;
        let found = scene.found(kind, at..at + 4);
        is(&found.shape_error, "collider_shape", at, "ReadFailed");
        assert_eq!(found.state, without(wanted(kind), &["shape"]));
        assert_eq!(found.bounds_error, Value::Null);
    }
}

#[test]
fn a_transform_that_gives_no_finite_bounds_is_an_error() {
    let turned = |rotation| (NOWHERE.0, rotation, NOWHERE.2);
    let scaled = |scale| (NOWHERE.0, NOWHERE.1, scale);
    let moved = |x| ([x, 0.0, 0.0], NOWHERE.1, NOWHERE.2);
    for (place, kinds) in [
        (moved(f32::NAN), &PRIMITIVES[..]),
        (moved(f32::INFINITY), &PRIMITIVES),
        (turned([f32::NAN, 0.0, 0.0, 1.0]), &PRIMITIVES),
        // PhysX has no rotation for this, and a CharacterController does not ask it.
        (turned([0.0; 4]), &PRIMITIVES[..3]),
        // The largest of the scales would hide the one that is none.
        (scaled([f32::NAN, 1.0, 1.0]), &PRIMITIVES),
        (scaled([1.0, 1.0, f32::INFINITY]), &PRIMITIVES),
        (scaled([3e38; 3]), &PRIMITIVES),
    ] {
        for index in kinds.iter().flat_map(|kind| [*kind, KINDS + kind]) {
            let mut scene = Scene::new();
            scene.place([NOWHERE, place, NOWHERE]);
            scene.give_shape(index);
            let found = scene.found(index, 0..0);
            let transform = scene.memory.transform_of(ENTRY_OBJECT);
            let error = &found.bounds_error;
            is(error, "collider_bounds", transform, "InvalidUnityCollider");
            for name in ["position", "rotation", "lossy_scale"] {
                assert!(error["value"][name].is_array(), "{error}");
            }
            assert_eq!(found.state, without(wanted(index), &["bounds"]));
            assert_eq!(found.shape_error, Value::Null);
            assert_eq!(found.error, Value::Null);
        }
    }
}

#[test]
fn code_of_a_shape_that_is_not_known_is_not_guessed() {
    for version in [0, 1] {
        for (primitive, kind) in PRIMITIVES.into_iter().enumerate() {
            let index = version * KINDS + kind;
            let good = Scene::new();
            let table = good.memory.word(good.natives[index]);
            let [evaluate, scale] = [0xf0, 0x130].map(|slot| good.memory.word(table + slot));
            let (box_call, character_calls) = COLLIDER_EXTENTS_CALLS;
            let call = match kind {
                0 => Some(scale + box_call),
                CHARACTER => Some(evaluate + character_calls[version]),
                _ => None,
            };
            let extents = call.map_or(0, |call| {
                let distance = good.memory.word(call + 1) as i32;
                (call + 5).wrapping_add_signed(distance.into())
            });
            let code = &COLLIDER_SHAPE_CODE[version][primitive];
            let parts = [
                (evaluate, code.evaluate),
                (scale, code.scale),
                (extents, code.extents),
            ];
            let mut changes: Vec<u64> = call.into_iter().collect();
            for (function, parts) in parts {
                for (at, text) in parts {
                    let last = text.len() as u64 / 2 - 1;
                    changes.extend([0, last / 2, last].map(|byte| function + at + byte));
                }
            }
            for at in changes {
                let mut scene = Scene::new();
                let byte = scene.memory.word(at) as u8;
                scene.memory.put(at, &[byte ^ 1]);
                for shaped in [false, true] {
                    if shaped {
                        scene.give_shape(index);
                    }
                    let found = scene.found(index, 0..0);
                    let error = &found.shape_error;
                    assert_eq!(error["stage"], "collider_shape_layout", "{error}");
                    assert_eq!(error["error"]["code"], "UnsupportedUnityCollider");
                    assert_eq!(found.error, Value::Null);
                    let mut state = without(wanted(index), &["shape"]);
                    // That of a CharacterController also has its bounds without a shape.
                    if shaped || kind == CHARACTER {
                        state = without(state, &["bounds"]);
                        assert_eq!(found.bounds_error, *error);
                    } else {
                        assert_eq!(found.bounds_error, Value::Null);
                    }
                    assert_eq!(found.state, state, "{at:x}");
                }
            }
        }
        // `GetBounds` of a CharacterController does not change its dimensions.
        let index = version * KINDS + CHARACTER;
        for byte in [0, 0x24, 0x44, 0x5e] {
            let mut scene = Scene::new();
            let bounds = scene
                .memory
                .word(scene.memory.word(scene.natives[index]) + 0xe8);
            let old = scene.memory.word(bounds + byte) as u8;
            scene.memory.put(bounds + byte, &[old ^ 1]);
            let found = scene.found(index, 0..0);
            let unsupported = "UnsupportedUnityCollider";
            is(
                &found.bounds_error,
                "collider_bounds_layout",
                bounds,
                unsupported,
            );
            assert_eq!(found.shape_error, Value::Null);
            assert_eq!(found.state, without(wanted(index), &["bounds"]));
        }
    }
}
