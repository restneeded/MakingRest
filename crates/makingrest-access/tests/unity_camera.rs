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

/// What a `camera` has of its matrices.
const MATRICES: [&str; 4] = [
    "matrix_order",
    "world_to_camera",
    "projection",
    "non_jittered_projection",
];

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

    /// The `camera`, the `camera_error` and the `camera_matrix_error` of one Camera, which its component
    /// and its managed object both have.
    #[track_caller]
    fn report(&self, index: usize, hole: Range<u64>) -> [Value; 3] {
        let target = Target(&self.memory, hole);
        let object = inspect_game_object(&target, ENTRY_OBJECT);
        let managed = self.memory.managed_of(self.cameras[index]);
        let managed = inspect_managed_object(&target, managed);
        for report in [&object, &managed] {
            assert_eq!(report["ok"], true, "{report}");
        }
        let component = &object["components"][index + 1];
        assert_eq!(component["enabled"], true, "{component}");
        ["camera", "camera_error", "camera_matrix_error"].map(|name| {
            assert_eq!(component.get(name), managed.get(name), "{managed}");
            managed[name].clone()
        })
    }

    /// The `camera` without its matrices, and the `camera_error`.
    #[track_caller]
    fn read(&self, index: usize, hole: Range<u64>) -> [Value; 2] {
        let [mut camera, error, _] = self.report(index, hole);
        if let Some(camera) = camera.as_object_mut() {
            camera.retain(|name, _| !MATRICES.contains(&name.as_str()));
        }
        [camera, error]
    }

    /// Only the matrices, and the `camera_matrix_error`.
    #[track_caller]
    fn matrices(&self, index: usize, hole: Range<u64>) -> [Value; 2] {
        let [camera, _, error] = self.report(index, hole);
        let mut matrices = json!({});
        for name in MATRICES {
            if let Some(value) = camera.get(name) {
                matrices[name] = value.clone();
            }
        }
        [matrices, error]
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

/// The error of the matrices alone: the other values are as they were.
#[track_caller]
fn check_matrix(error: &Value, property: &str, stage: &str, address: u64, code: &str) {
    check(error, stage, address, code);
    assert_eq!(error["property"], property, "{error}");
}

/// A matrix as it is reported.
fn numbers(matrix: &Value) -> Vec<f32> {
    let numbers = matrix.as_array().unwrap().iter();
    numbers
        .map(|number| number.as_f64().unwrap() as f32)
        .collect()
}

/// What the fixture has stored for a matrix, which starts with this value.
fn stale(first: f32) -> Vec<f32> {
    (0..16).map(|at| first + at as f32).collect()
}

const VIEW: &str = "world_to_camera";
const PROJECTION: &str = "projection";
const NON_JITTERED: &str = "non_jittered_projection";
const STORED: [(&str, u64, f32); 3] = [
    (VIEW, 0x70, 70.0),
    (PROJECTION, 0xb0, 80.0),
    (NON_JITTERED, 0x748, 90.0),
];
/// Where each version says that the matrix without jitter was set.
const HAS_NON_JITTERED: [u64; 2] = [0x545, 0x546];

type Places = &'static [[f32; 12]];

/// What `Camera::GetWorldToCameraMatrix` of both players returns for the places (a position, a
/// rotation and a scale, each with its padding) of a Transform and its ancestors. Their code was run
/// for this outside of a game.
#[rustfmt::skip]
const VIEWS: [(Places, [f32; 16]); 5] = [
    (&[
        [1.0, 2.0, 3.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0],
    ], [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, -1.0, -2.0, 3.0, 1.0]),
    (&[
        [1.5, -2.0, 4.0, 0.0, 0.5, 0.5, -0.5, 0.5, 3.0, 1.0, 1.0, 0.0],
    ], [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 0.0, 4.0, -1.5, 2.0, 1.0]),
    (&[
        [1.0, 2.0, 3.0, 0.0, 0.6, 0.0, 0.0, 0.8, 9.0, 9.0, 9.0, 0.0],
        [-4.0, 5.0, 6.0, 0.0, 0.0, 0.6, 0.0, 0.8, 2.0, 0.5, 3.0, 0.0],
        [10.0, 0.0, -7.0, 0.0, 0.0, 0.0, -0.6, 0.8, 1.0, 2.0, 1.0, 0.0],
    ], [0.07839984, 0.5268481, 0.8463361, 0.0, -0.26880002, -0.8063363, 0.5268481, 0.0, -0.96000016, 0.26880002, -0.07839984, 0.0, -2.6239974, -13.313284, -18.616964, 1.0]),
    (&[
        [1.0, 2.0, 3.0, 0.0, 0.48, 0.36, 0.0, 0.8, 1.0, 1.0, 1.0, 0.0],
        [-4.0, 5.0, 6.0, 0.0, 0.0, 0.6, 0.0, 0.8, -2.0, 0.5, 3.0, 0.0],
        [10.0, 0.0, -7.0, 0.0, 0.0, 0.36, -0.48, 0.8, 1.0, -1.0, -3.0, 0.0],
    ], [0.79506373, 0.54972845, 0.25626624, 0.0, -0.58766884, 0.5936702, 0.5497284, 0.0, -0.15006357, 0.5876688, -0.7950638, 0.0, 7.192641, 21.59117, -23.732983, 1.0]),
    (&[
        [1.0, 2.0, 3.0, 0.0, 0.48, 0.36, 0.0, 0.8, 1.0, 1.0, 1.0, 0.0],
        [-4.0, 5.0, 6.0, 0.0, 0.6, 0.0, 0.0, 0.8, -0.0, 1.0, 0.0, 0.0],
    ], [0.74079996, -0.3456, 0.5760001, 0.0, -0.64972806, -0.58630407, 0.48384002, 0.0, -0.17049602, 0.73267204, 0.6588801, 0.0, 7.926016, -3.925312, -5.6044803, 1.0]),
];

/// What `Camera::GetProjectionMatrix` of both players returns, run in the same way, for an outdated
/// matrix with this mode, orthographic flag and gate fit, and the values of [`LENS`].
type Settings = ((u32, bool, u32), [f32; 10], [f32; 16]);
const LENS: [u64; 10] = [
    0x170, 0x454, 0x458, 0x4e0, 0x450, 0x40, 0x58, 0x5c, 0x60, 0x64,
];
#[rustfmt::skip]
const PROJECTIONS: [Settings; 20] = [
    ((1, false, 2), [60.0, 0.3, 1000.0, 1.0, 5.0, 50.0, 36.0, 24.0, 0.0, 0.0], [1.7320508, 0.0, 0.0, 0.0, 0.0, 1.7320508, 0.0, 0.0, 0.0, 0.0, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((1, false, 2), [35.0, 0.05, 250.0, 1.7777778, 5.0, 50.0, 36.0, 24.0, 0.0, 0.0], [1.784022, 0.0, 0.0, 0.0, 0.0, 3.1715946, 0.0, 0.0, 0.0, 0.0, -1.0004001, -1.0, 0.0, 0.0, -0.10002001, 0.0]),
    ((1, true, 2), [60.0, 0.3, 1000.0, 1.0, 5.0, 50.0, 36.0, 24.0, 0.0, 0.0], [0.2, 0.0, 0.0, 0.0, 0.0, 0.2, 0.0, 0.0, 0.0, 0.0, -0.0020006, 0.0, -0.0, -0.0, -1.0006001, 1.0]),
    ((1, true, 2), [60.0, -2.0, 40.0, 0.6, -3.5, 50.0, 36.0, 24.0, 0.0, 0.0], [-0.47619045, 0.0, 0.0, 0.0, 0.0, -0.2857143, 0.0, 0.0, 0.0, 0.0, -0.04761905, 0.0, 0.0, 0.0, -0.9047619, 1.0]),
    ((2, false, 0), [60.0, 0.3, 1000.0, 1.5, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [1.9444443, 0.0, 0.0, 0.0, 0.0, 2.9166665, 0.0, 0.0, 0.2, -0.5, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, true, 1), [60.0, 0.3, 1000.0, 1.5, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [1.9444443, 0.0, 0.0, 0.0, 0.0, 2.9166665, 0.0, 0.0, 0.2, -0.5, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, false, 2), [60.0, 0.3, 1000.0, 1.5, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [1.9444443, 0.0, 0.0, 0.0, 0.0, 2.9166665, 0.0, 0.0, 0.2, -0.5, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, true, 3), [60.0, 0.3, 1000.0, 1.5, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [1.9444443, 0.0, 0.0, 0.0, 0.0, 2.9166665, 0.0, 0.0, 0.2, -0.5, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, false, 4), [60.0, 0.3, 1000.0, 1.5, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [1.9444443, 0.0, 0.0, 0.0, 0.0, 2.9166665, 0.0, 0.0, 0.2, -0.5, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, false, 0), [60.0, 0.3, 1000.0, 1.0, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [1.9444443, 0.0, 0.0, 0.0, 0.0, 2.9166665, 0.0, 0.0, 0.2, -0.5, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, true, 1), [60.0, 0.3, 1000.0, 1.0, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [2.9166665, 0.0, 0.0, 0.0, 0.0, 2.9166665, 0.0, 0.0, 0.3, -0.5, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, false, 2), [60.0, 0.3, 1000.0, 1.0, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [1.9444442, 0.0, 0.0, 0.0, 0.0, 1.9444442, 0.0, 0.0, 0.2, -0.33333334, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, true, 3), [60.0, 0.3, 1000.0, 1.0, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [2.9166665, 0.0, 0.0, 0.0, 0.0, 2.9166665, 0.0, 0.0, 0.3, -0.5, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, false, 4), [60.0, 0.3, 1000.0, 1.0, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [1.9444442, 0.0, 0.0, 0.0, 0.0, 1.9444442, 0.0, 0.0, 0.2, -0.33333334, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, false, 0), [60.0, 0.3, 1000.0, 2.25, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [1.9444443, 0.0, 0.0, 0.0, 0.0, 2.9166665, 0.0, 0.0, 0.2, -0.5, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, true, 1), [60.0, 0.3, 1000.0, 2.25, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [1.2962962, 0.0, 0.0, 0.0, 0.0, 2.9166665, 0.0, 0.0, 0.13333334, -0.5, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, false, 2), [60.0, 0.3, 1000.0, 2.25, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [1.9444444, 0.0, 0.0, 0.0, 0.0, 4.375, 0.0, 0.0, 0.2, -0.75, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, true, 3), [60.0, 0.3, 1000.0, 2.25, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [1.9444444, 0.0, 0.0, 0.0, 0.0, 4.375, 0.0, 0.0, 0.2, -0.75, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, false, 4), [60.0, 0.3, 1000.0, 2.25, 5.0, 35.0, 36.0, 24.0, 0.1, -0.25], [1.2962962, 0.0, 0.0, 0.0, 0.0, 2.9166665, 0.0, 0.0, 0.13333334, -0.5, -1.0006001, -1.0, 0.0, 0.0, -0.60018003, 0.0]),
    ((2, false, 7), [60.0, 1.0, 9.0, 1.0, 5.0, 20.0, 21.95, 9.35, 0.0, 0.0], [1.8223232, 0.0, 0.0, 0.0, 0.0, 4.2780743, 0.0, 0.0, 0.0, 0.0, -1.25, -1.0, 0.0, 0.0, -2.25, 0.0]),
];

impl Scene {
    fn settings(&mut self, index: usize, (kind, values, _): &Settings) {
        self.put(index, 0x504, &kind.0.to_le_bytes());
        self.put(index, 0x513, &[kind.1.into()]);
        self.put(index, 0x68, &kind.2.to_le_bytes());
        for (offset, value) in LENS.iter().zip(values) {
            self.put(index, *offset, &value.to_le_bytes());
        }
    }

    /// Gives the Cameras ancestors, and returns where the places of all are.
    fn places(&mut self, places: Places) -> u64 {
        let camera = self.memory.transform_of(ENTRY_OBJECT);
        let mut nodes = vec![(camera, ENTRY_OBJECT, 1)];
        for index in 1..places.len() {
            let native = self.memory.allocate(0xb0);
            nodes.push((native, ENTRY_OBJECT, index as i32 + 1));
        }
        nodes.last_mut().unwrap().2 = -1;
        self.memory.transforms(&nodes);
        let at = self.memory.word(self.memory.word(camera + 0x28) + 0x18);
        for (place, index) in places.iter().zip(0..) {
            for (value, offset) in place.iter().zip((0..).step_by(4)) {
                let value = value.to_le_bytes();
                self.memory.put(at + index * 0x30 + offset, &value);
            }
        }
        self.memory.allocate(0x200);
        at
    }

    /// All three matrices, which have no error.
    #[track_caller]
    fn all(&self, index: usize) -> [Vec<f32>; 3] {
        let [matrices, error] = self.matrices(index, 0..0);
        assert_eq!(error, Value::Null);
        assert_eq!(matrices["matrix_order"], "column_major");
        [VIEW, PROJECTION, NON_JITTERED].map(|name| numbers(&matrices[name]))
    }
}

#[test]
fn the_view_matrix_is_made_from_the_transform_as_unity_does() {
    for (places, wanted) in VIEWS {
        for index in 0..4 {
            let mut scene = Scene::new();
            scene.places(places);
            let [view, ..] = scene.all(index);
            for (found, wanted) in view.iter().zip(wanted) {
                let close = (found - wanted).abs() <= 2e-6 * wanted.abs().max(10.0);
                assert!(close, "{view:?} {wanted}");
            }
            assert_eq!(scene.state(index), reset());
        }
    }
}

#[test]
fn a_view_matrix_follows_its_transform_until_it_is_set() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let place = scene.places(VIEWS[0].0);
        assert_eq!(scene.all(index)[0], VIEWS[0].1);
        scene.memory.put(place, &(-8.5f32).to_le_bytes());
        assert_eq!(scene.all(index)[0][12..], [8.5, -2.0, 3.0, 1.0]);
        scene.put(index, 0x502, &[0]);
        assert_eq!(scene.all(index)[0], stale(70.0));
        // What the Transform has does not matter then.
        scene.memory.put(place, &f32::NAN.to_le_bytes());
        scene.put(index, 0x70 + 20, &0.125f32.to_le_bytes());
        assert_eq!(scene.all(index)[0][5], 0.125);
        scene.put(index, 0x502, &[1]);
        let error = scene.matrices(index, 0..0)[1].clone();
        // The first number that the x of the position is in.
        let address = scene.cameras[index] + 0x70 + 48;
        let code = "InvalidUnityCamera";
        check_matrix(&error, VIEW, "camera_matrix_state", address, code);
        assert_eq!(error["value"], "NaN");
    }
}

#[test]
fn an_outdated_projection_matrix_is_made_as_unity_does() {
    for settings in &PROJECTIONS {
        for index in 0..4 {
            let mut scene = Scene::new();
            scene.settings(index, settings);
            let [_, projection, non_jittered] = scene.all(index);
            assert_eq!(projection, settings.2, "{settings:?}");
            assert_eq!(non_jittered, settings.2);
        }
    }
}

#[test]
fn a_projection_matrix_is_as_stored_if_it_was_set_or_is_not_outdated() {
    for index in [0, 2] {
        for stereo in 0..10u32 {
            for mode in 0..3u32 {
                for orthographic in [0, 1] {
                    for outdated in [0, 1] {
                        let mut scene = Scene::new();
                        scene.put(index, 0x528, &stereo.to_le_bytes());
                        scene.put(index, 0x504, &mode.to_le_bytes());
                        scene.put(index, 0x513, &[orthographic]);
                        scene.put(index, 0x500, &[outdated]);
                        let case = (stereo, mode, orthographic, outdated);
                        let [matrices, error] = scene.matrices(index, 0..0);
                        // The Transform is where the world starts, whatever the projection is.
                        assert_eq!(numbers(&matrices[VIEW])[10], -1.0, "{case:?}");
                        if (mode, orthographic, outdated) == (1, 0, 1) && [1, 8].contains(&stereo) {
                            let address = scene.cameras[index] + 0x528;
                            let code = "UnsupportedUnityCamera";
                            let stage = "camera_matrix_state";
                            check_matrix(&error, PROJECTION, stage, address, code);
                            assert_eq!(error["value"], stereo);
                            assert_eq!(matrices.get(PROJECTION), None);
                            assert_eq!(matrices.get(NON_JITTERED), None);
                            continue;
                        }
                        assert_eq!(error, Value::Null, "{case:?}");
                        let found = numbers(&matrices[PROJECTION]);
                        if outdated == 0 || mode == 0 {
                            assert_eq!(found, stale(80.0), "{case:?}");
                        } else {
                            assert!(found[0] < 3.0, "{case:?}");
                        }
                        assert_eq!(matrices[NON_JITTERED], matrices[PROJECTION]);
                    }
                }
            }
        }
    }
}

#[test]
fn a_projection_matrix_follows_what_it_is_made_of() {
    let mut scene = Scene::new();
    let [_, first, _] = scene.all(0);
    scene.put(0, 0x4e0, &2.0f32.to_le_bytes());
    let [_, second, _] = scene.all(0);
    assert_eq!(second[0], first[0] / 2.0);
    assert_eq!(second[1..], first[1..]);
    // Unity has made it since.
    scene.put(0, 0x500, &[0]);
    assert_eq!(scene.all(0)[1], stale(80.0));
    assert_eq!(scene.all(1)[1], first);
}

#[test]
fn a_matrix_without_jitter_is_as_stored_if_it_was_set() {
    for index in 0..4 {
        let [own, other] = [index / 2, 1 - index / 2].map(|version| HAS_NON_JITTERED[version]);
        let mut scene = Scene::new();
        scene.put(index, other, &[1]);
        let [_, projection, non_jittered] = scene.all(index);
        assert_eq!(non_jittered, projection);
        scene.put(index, own, &[1]);
        assert_eq!(scene.all(index)[1..], [projection, stale(90.0)]);
        // It does not need the projection matrix.
        scene.put(index, 0x528, &8u32.to_le_bytes());
        let [matrices, error] = scene.matrices(index, 0..0);
        assert_eq!(error["property"], PROJECTION);
        assert_eq!(numbers(&matrices[NON_JITTERED]), stale(90.0));
    }
}

#[test]
fn a_stored_matrix_that_is_not_finite_is_left_out_and_named() {
    for index in [0, 2] {
        for (name, offset, _) in STORED {
            for number in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                for at in 0..16 {
                    let mut scene = Scene::new();
                    scene.put(index, 0x500, &[0, 1, 0]);
                    scene.put(index, HAS_NON_JITTERED[index / 2], &[1]);
                    scene.put(index, offset + at * 4, &number.to_le_bytes());
                    let [matrices, error] = scene.matrices(index, 0..0);
                    let address = scene.cameras[index] + offset + at * 4;
                    let code = "InvalidUnityCamera";
                    check_matrix(&error, name, "camera_matrix_state", address, code);
                    assert_eq!(error["value"], number.to_string());
                    for (other, _, first) in STORED {
                        if other == name {
                            assert_eq!(matrices.get(other), None);
                        } else {
                            assert_eq!(numbers(&matrices[other]), stale(first));
                        }
                    }
                    assert_eq!(scene.state(index), reset());
                }
            }
        }
    }
}

#[test]
fn a_matrix_that_would_not_be_finite_is_left_out() {
    // Where it is, what makes it so, and the first number that is not finite.
    let cases: [(u32, u8, u64, f32, u64); 7] = [
        (1, 0, 0x4e0, 0.0, 0),
        (1, 0, 0x170, f32::NAN, 0),
        (1, 0, 0x458, 0.3, 10),
        (1, 0, 0x458, f32::INFINITY, 10),
        (1, 1, 0x450, 0.0, 0),
        (2, 0, 0x40, f32::NAN, 0),
        (2, 0, 0x60, f32::INFINITY, 8),
    ];
    for index in [0, 2] {
        for (mode, orthographic, offset, value, at) in cases {
            let mut scene = Scene::new();
            scene.put(index, 0x504, &mode.to_le_bytes());
            scene.put(index, 0x513, &[orthographic]);
            scene.put(index, offset, &value.to_le_bytes());
            let [matrices, error] = scene.matrices(index, 0..0);
            let address = scene.cameras[index] + 0xb0 + at * 4;
            let code = "InvalidUnityCamera";
            check_matrix(&error, PROJECTION, "camera_matrix_state", address, code);
            assert!(matrices.get(VIEW).is_some());
            assert_eq!(matrices.get(NON_JITTERED), None);
            // What is stored does not need it.
            scene.put(index, 0x500, &[0]);
            assert_eq!(scene.all(index)[1], stale(80.0));
        }
    }
}

#[test]
fn a_state_that_cannot_be_leaves_out_the_matrix_that_needs_it() {
    for index in [0, 2] {
        for (name, offset, bytes, value) in [
            (VIEW, 0x502, vec![2], json!(2)),
            (PROJECTION, 0x500, vec![0xff], json!(0xff)),
            (PROJECTION, 0x504, 3i32.to_le_bytes().to_vec(), json!(3)),
            (PROJECTION, 0x513, vec![2], json!(2)),
            (NON_JITTERED, HAS_NON_JITTERED[index / 2], vec![7], json!(7)),
        ] {
            let mut scene = Scene::new();
            scene.put(index, offset, &bytes);
            let [matrices, error] = scene.matrices(index, 0..0);
            let address = scene.cameras[index] + offset;
            let code = "InvalidUnityCamera";
            check_matrix(&error, name, "camera_matrix_state", address, code);
            assert_eq!(error["value"], value);
            assert_eq!(matrices.get(name), None);
            assert_eq!(matrices.get(VIEW).is_some(), name != VIEW);
            assert_eq!(matrices.get(PROJECTION).is_some(), name != PROJECTION);
        }
    }
}

#[test]
fn a_transform_that_does_not_hold_leaves_out_the_view_matrix_only() {
    let scene = || {
        let mut scene = Scene::new();
        let place = scene.places(VIEWS[2].0);
        let camera = scene.memory.transform_of(ENTRY_OBJECT);
        let hierarchy = scene.memory.word(camera + 0x28);
        (scene, hierarchy, place)
    };
    let check_view = |scene: &Scene, hole: Range<u64>, stage: &str, code: &str| {
        let [matrices, error] = scene.matrices(0, hole);
        assert_eq!(error["property"], VIEW, "{error}");
        assert_eq!(error["stage"], stage, "{error}");
        assert_eq!(error["error"]["code"], code, "{error}");
        assert_eq!(matrices.get(VIEW), None);
        assert_eq!(numbers(&matrices[PROJECTION]), PROJECTIONS[0].2);
        assert!(matrices.get(NON_JITTERED).is_some());
    };
    let (stage, invalid) = ("camera_transform", "InvalidUnityCamera");
    // A parent that is not there, and ancestors that go around in a circle.
    for (at, parent) in [(0, 3), (4, -2), (8, 0), (0, 0)] {
        let (mut scene, hierarchy, _) = scene();
        let parents = scene.memory.word(hierarchy + 0x20);
        scene.memory.put(parents + at, &i32::to_le_bytes(parent));
        check_view(&scene, 0..0, stage, invalid);
        scene.put(0, 0x502, &[0]);
        assert_eq!(scene.all(0)[0], stale(70.0));
    }
    let (scene_, _, place) = scene();
    for index in 0..3 {
        let hole = place + index * 0x30;
        check_view(&scene_, hole..hole + 1, stage, "ReadFailed");
    }
    // The pointer of the hierarchy leads to another Transform.
    let (mut scene_, hierarchy, _) = scene();
    let pointers = scene_.memory.word(hierarchy + 0x30);
    let other = scene_.memory.word(pointers + 8);
    scene_.memory.pointer(pointers, other);
    let code = "UnityTransformMismatch";
    check_view(&scene_, 0..0, "hierarchy_root_identity", code);
}

#[test]
fn the_matrices_need_code_that_the_other_values_do_not() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let follow = |scene: &Scene, at: u64| {
            (at + 5).wrapping_add_signed(i64::from(scene.memory.word(at + 1) as i32))
        };
        let reset_code = follow(&scene, scene.method(index, 0x28) + 4);
        let add = scene.method(index, 0xf0);
        let initialize = follow(&scene, add + 0xa1);
        let projection = follow(&scene, initialize + 0x34);
        let view = follow(&scene, initialize + 0x8c);
        for (function, parts) in [
            (reset_code, camera_code::RESET_LENS),
            (add, camera_code::ADD_TO_MANAGER),
            (initialize, camera_code::INITIALIZE),
            (projection, camera_code::GET_PROJECTION),
            (view, camera_code::IMPLICIT_VIEW),
        ] {
            for (start, text) in parts {
                for at in *start..start + text.len() as u64 / 2 {
                    let byte = scene.memory.word(function + at) as u8;
                    scene.memory.put(function + at, &[!byte]);
                    let [matrices, error] = scene.matrices(index, 0..0);
                    assert_eq!(matrices, json!({}), "{at:#x}");
                    let code = &error["error"]["code"];
                    assert_eq!(code, "UnsupportedUnityCamera", "{error}");
                    assert_eq!(error["stage"], "camera_matrix_layout");
                    assert_eq!(error.get("property"), None);
                    assert_eq!(scene.state(index), reset());
                    scene.memory.put(function + at, &[byte]);
                }
            }
        }
        let native = scene.cameras[index];
        for (hole, stage) in [
            (scene.memory.word(native) + 0xf0, "camera_matrix_layout"),
            (add + 0x9c, "camera_matrix_layout"),
            (projection, "camera_matrix_layout"),
            (native + 0x40, "camera_matrix_state"),
            (native + 0x70, "camera_matrix_state"),
            (native + 0x545, "camera_matrix_state"),
            (native + 0x787, "camera_matrix_state"),
        ] {
            let [matrices, error] = scene.matrices(index, hole..hole + 1);
            assert_eq!(matrices, json!({}));
            assert_eq!(error["stage"], stage, "{error}");
            assert_eq!(error["error"]["code"], "ReadFailed", "{error}");
            let [camera, error] = scene.read(index, hole..hole + 1);
            assert_eq!([camera, error], [reset(), Value::Null]);
        }
        scene.all(index);
    }
}

#[test]
fn an_unknown_camera_has_no_matrix_and_no_error_of_one() {
    let mut scene = Scene::new();
    let code = scene.method(0, 0x20);
    scene.memory.put(code, &[0xcc]);
    scene.error(0, 0..0);
    assert_eq!(scene.matrices(0, 0..0), [json!({}), Value::Null]);
}
