#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::unity::{inspect_game_object, inspect_managed_object};
use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::ops::Range;
use unity_memory::*;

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

struct Scene {
    memory: UnityMemory,
    cameras: Vec<u64>,
}

impl Scene {
    fn new() -> Self {
        let mut memory = UnityMemory::new();
        memory.scene();
        let cameras = memory.cameras();
        Self { memory, cameras }
    }

    fn put(&mut self, index: usize, offset: u64, bytes: &[u8]) {
        self.memory.put(self.cameras[index] + offset, bytes);
    }

    /// The code that the virtual table of a Camera has at `slot`.
    fn method(&self, index: usize, slot: u64) -> u64 {
        self.memory
            .word(self.memory.word(self.cameras[index]) + slot)
    }

    /// The `camera` and the `camera_error` of one Camera, which its component and its managed object
    /// both have.
    #[track_caller]
    fn read(&self, index: usize, hole: Range<u64>) -> [Value; 2] {
        let target = Target(&self.memory, hole);
        let object = inspect_game_object(&target, ENTRY_OBJECT);
        let managed = self.memory.managed_of(self.cameras[index]);
        let managed = inspect_managed_object(&target, managed);
        for report in [&object, &managed] {
            assert_eq!(report["ok"], true, "{report}");
        }
        let component = &object["components"][index + 1];
        assert_eq!(component["enabled"], true, "{component}");
        ["camera", "camera_error"].map(|name| {
            assert_eq!(component.get(name), managed.get(name), "{managed}");
            managed[name].clone()
        })
    }

    #[track_caller]
    fn state(&self, index: usize) -> Value {
        let [camera, error] = self.read(index, 0..0);
        assert_eq!(error, Value::Null);
        camera
    }

    /// The error of a Camera of which nothing is known.
    #[track_caller]
    fn error(&self, index: usize, hole: Range<u64>) -> Value {
        let [camera, error] = self.read(index, hole);
        assert_eq!(camera, Value::Null);
        assert!(error.get("property").is_none(), "{error}");
        error
    }
}

#[track_caller]
fn check(error: &Value, stage: &str, address: u64, code: &str) {
    assert_eq!(error["stage"], stage, "{error}");
    assert_eq!(error["address"], format!("0x{address:x}"), "{error}");
    assert_eq!(error["error"]["code"], code, "{error}");
}

/// What a Camera has that Unity has just reset.
fn reset() -> Value {
    json!({
        "near": 0.3f32,
        "far": 1000.0,
        "field_of_view": 60.0,
        "field_of_view_effective": true,
        "aspect": 1.0,
        "implicit_aspect": true,
        "culling_mask": -1,
        "orthographic": false,
        "orthographic_size": 5.0,
        "viewport": {"x": 0.0, "y": 0.0, "width": 1.0, "height": 1.0},
        "projection_mode": {"name": "implicit", "value": 1},
    })
}

/// Where each value is, and as what it is reported.
const NUMBERS: [(&str, u64); 5] = [
    ("field_of_view", 0x170),
    ("orthographic_size", 0x450),
    ("near", 0x454),
    ("far", 0x458),
    ("aspect", 0x4e0),
];
const FLAGS: [(&str, u64); 2] = [("implicit_aspect", 0x512), ("orthographic", 0x513)];
const VIEWPORT: [(&str, u64); 4] = [
    ("x", 0x41c),
    ("y", 0x420),
    ("width", 0x424),
    ("height", 0x428),
];

#[test]
fn a_camera_has_its_values_in_each_version() {
    for index in 0..4 {
        let mut scene = Scene::new();
        assert_eq!(scene.state(index), reset());
        let mut wanted = reset();
        for (at, (name, offset)) in NUMBERS.iter().enumerate() {
            let value = at as f32 + 1.25;
            scene.put(index, *offset, &value.to_le_bytes());
            wanted[name] = json!(value);
            assert_eq!(scene.state(index), wanted, "{name}");
        }
        for (at, (name, offset)) in VIEWPORT.iter().enumerate() {
            let value = at as f32 * 0.25 - 0.125;
            scene.put(index, *offset, &value.to_le_bytes());
            wanted["viewport"][name] = json!(value);
            assert_eq!(scene.state(index), wanted, "{name}");
        }
        for (name, offset) in FLAGS {
            let value = name == "orthographic";
            scene.put(index, offset, &[value.into()]);
            wanted[name] = json!(value);
            assert_eq!(scene.state(index), wanted, "{name}");
        }
        for mask in [0, 0x8000_0021u32 as i32, i32::MAX] {
            scene.put(index, 0x42c, &mask.to_le_bytes());
            wanted["culling_mask"] = json!(mask);
            assert_eq!(scene.state(index), wanted);
        }
        for (value, name) in ["custom", "implicit", "physical"].iter().enumerate() {
            scene.put(index, 0x504, &(value as u32).to_le_bytes());
            wanted["projection_mode"] = json!({"name": name, "value": value});
            assert_eq!(scene.state(index), wanted);
        }
        // The others are as they were.
        for other in (0..4).filter(|other| *other != index) {
            assert_eq!(scene.state(other), reset());
        }
    }
}

#[test]
fn a_stereo_state_of_1_or_8_makes_the_field_of_view_not_effective() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        for stereo in [0, 1, 2, 3, 4, 7, 8, 9, 0x101, u32::MAX] {
            scene.put(index, 0x528, &stereo.to_le_bytes());
            let mut wanted = reset();
            wanted["field_of_view_effective"] = json!(![1, 8].contains(&stereo));
            assert_eq!(scene.state(index), wanted, "{stereo}");
        }
    }
}

#[test]
fn a_value_that_cannot_be_is_left_out_and_named() {
    let mut cases = Vec::new();
    for number in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let bytes = number.to_le_bytes().to_vec();
        let text = json!(number.to_string());
        for (name, offset) in NUMBERS {
            cases.push((name, offset, bytes.clone(), text.clone()));
        }
        for (_, offset) in VIEWPORT {
            cases.push(("viewport", offset, bytes.clone(), text.clone()));
        }
    }
    for (name, offset) in FLAGS {
        for byte in [2, 0xff] {
            cases.push((name, offset, vec![byte], json!(byte)));
        }
    }
    for mode in [3, -1i32] {
        let bytes = mode.to_le_bytes().to_vec();
        cases.push(("projection_mode", 0x504, bytes, json!(mode)));
    }
    for index in [0, 2] {
        for (name, offset, bytes, value) in &cases {
            let mut scene = Scene::new();
            scene.put(index, *offset, bytes);
            let [camera, error] = scene.read(index, 0..0);
            let address = scene.cameras[index] + offset;
            check(&error, "camera_state", address, "InvalidUnityCamera");
            assert_eq!(error["property"], *name);
            assert_eq!(error["value"], *value);
            let mut wanted = reset();
            let state = wanted.as_object_mut().unwrap();
            state.remove(*name).unwrap();
            if *name == "field_of_view" {
                state.remove("field_of_view_effective").unwrap();
            }
            assert_eq!(camera, wanted, "{name}");
        }
    }
}

#[test]
fn only_the_first_of_several_invalid_values_is_the_error() {
    let mut scene = Scene::new();
    scene.put(0, 0x513, &[2]);
    scene.put(0, 0x458, &f32::NAN.to_le_bytes());
    let [camera, error] = scene.read(0, 0..0);
    assert_eq!(error["property"], "far");
    assert!(camera.get("far").is_none(), "{camera}");
    assert!(camera.get("orthographic").is_none(), "{camera}");
    assert_eq!(camera["near"], json!(0.3f32));
}

#[test]
fn a_native_object_of_another_type_is_no_camera() {
    for index in 0..4 {
        for kind in [0, 21, 95, u32::MAX] {
            let mut scene = Scene::new();
            let table = scene.memory.word(scene.cameras[index]);
            scene.memory.native_type(table, kind);
            let error = scene.error(index, 0..0);
            let native = scene.cameras[index];
            check(&error, "camera_type", native, "InvalidUnityCamera");
            assert_eq!(error["type_id"], kind);
        }
    }
}

#[test]
fn another_class_has_no_camera() {
    // The native object is that of a Camera, but the managed class is only a Behaviour.
    let mut scene = Scene::new();
    let [behaviour, ..] = scene.memory.engine_classes();
    let class = scene.memory.class("Game", "Camera", behaviour);
    scene.memory.allocate(0x200);
    let managed = scene.memory.managed_of(scene.cameras[0]);
    scene.memory.pointer(managed, class);
    assert_eq!(scene.read(0, 0..0), [Value::Null, Value::Null]);
    assert_eq!(scene.state(1), reset());
}

#[test]
fn a_destroyed_or_foreign_camera_has_no_state() {
    let mut scene = Scene::new();
    let managed = scene.memory.managed_of(scene.cameras[0]);
    scene.memory.pointer(managed + 0x10, 0);
    let error = scene.error(0, 0..0);
    check(&error, "camera_native", managed + 0x10, "NullUnityCamera");

    let other = scene.cameras[1];
    scene.memory.pointer(managed + 0x10, other);
    let error = scene.error(0, 0..0);
    check(&error, "camera_native", other, "InvalidUnityCamera");

    scene.memory.pointer(managed + 0x10, 0x11);
    let error = scene.error(0, 0..0);
    check(
        &error,
        "camera_native",
        managed + 0x10,
        "InvalidUnityCamera",
    );
}

#[test]
fn every_known_part_of_the_code_has_to_match() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let code = scene.method(index, 0x20);
        let smart = scene.method(index, 0x28);
        let distance = scene.memory.word(smart + 5) as i32;
        let reset_code = (smart + 9).wrapping_add_signed(distance.into());
        let functions = [
            (code, camera_code::CHECK[index / 2], 0x280),
            (reset_code, camera_code::RESET, 0x1b0),
        ];
        for (function, parts, size) in functions {
            let known = |at: u64| {
                let mut parts = parts.iter();
                parts.any(|(start, text)| (*start..start + text.len() as u64 / 2).contains(&at))
            };
            for at in 0..size {
                let byte = scene.memory.word(function + at) as u8;
                scene.memory.put(function + at, &[!byte]);
                if known(at) {
                    let error = scene.error(index, 0..0);
                    check(&error, "camera_layout", function, "UnsupportedUnityCamera");
                } else {
                    // A distance or what has nothing to do with the values.
                    assert_eq!(scene.state(index), reset(), "{at:#x}");
                }
                scene.memory.put(function + at, &[byte]);
            }
        }
        for at in 0..5 {
            let byte = scene.memory.word(smart + at) as u8;
            scene.memory.put(smart + at, &[!byte]);
            let error = scene.error(index, 0..0);
            check(&error, "camera_layout", smart, "UnsupportedUnityCamera");
            scene.memory.put(smart + at, &[byte]);
        }
        assert_eq!(scene.state(index), reset());
    }
}

#[test]
fn the_code_of_both_versions_does_not_mix() {
    let mut scene = Scene::new();
    let check_code = scene.method(0, 0x20);
    // The second part is that of the other version.
    let (at, text) = camera_code::CHECK[1][1];
    let bytes: Vec<_> = (0..text.len())
        .step_by(2)
        .map(|digit| u8::from_str_radix(&text[digit..digit + 2], 16).unwrap())
        .collect();
    scene.memory.put(check_code + at, &bytes);
    let error = scene.error(0, 0..0);
    check(
        &error,
        "camera_layout",
        check_code,
        "UnsupportedUnityCamera",
    );
}

#[test]
fn what_cannot_be_read_is_an_error() {
    let scene = Scene::new();
    for index in [0, 2] {
        let native = scene.cameras[index];
        let table = scene.memory.word(native);
        for (at, stage) in [
            (table + 0x40, "camera_type"),
            (table + 0x20, "camera_layout"),
            (table + 0x28, "camera_layout"),
            (scene.method(index, 0x20), "camera_layout"),
            (scene.method(index, 0x28), "camera_layout"),
            (native + 0x170, "camera_state"),
            (native + 0x454, "camera_state"),
            (native + 0x528, "camera_state"),
        ] {
            let error = scene.error(index, at..at + 1);
            assert_eq!(error["stage"], stage, "{error}");
            assert_eq!(error["error"]["code"], "ReadFailed", "{error}");
        }
    }
}
