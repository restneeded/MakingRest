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

    /// The error of a Collider that only has that.
    #[track_caller]
    fn lost(&self, index: usize) -> [Value; 2] {
        self.read(index, 0..0).map(|found| {
            assert_eq!(found.state, Value::Null, "{found:?}");
            assert_eq!(found.bounds_error, Value::Null, "{found:?}");
            found.error
        })
    }
}

/// The state of a Collider without a shape.
fn wanted(index: usize) -> Value {
    let (.., kind) = COLLIDER_KINDS[index % KINDS];
    let mut state = json!({
        "kind": kind,
        "enabled": index & 1 != 0,
        "is_trigger": index & 2 != 0,
        "contact_offset": 0.01f32,
    });
    if index % KINDS != CHARACTER {
        state["bounds"] = json!({"center": COLLIDER_POSITION, "extents": [0.0, 0.0, 0.0]});
    }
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
        if index % KINDS == CHARACTER {
            let at = scene.natives[index] + 0x30;
            let code = "UncachedUnityColliderBounds";
            is(&found.bounds_error, "collider_bounds", at, code);
        } else {
            assert_eq!(found.bounds_error, Value::Null);
        }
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
fn bounds_are_only_known_without_a_shape() {
    for index in [2, KINDS + 4] {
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
        for index in [0, KINDS] {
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
            assert_eq!(found.bounds_error, Value::Null, "{name}");
        }
    }
}
