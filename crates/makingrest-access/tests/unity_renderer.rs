#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::unity::{inspect_game_object, inspect_managed_object};
use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::ops::Range;
use unity_memory::*;

const FLAGS: [[bool; 2]; 4] = [[false, false], [false, true], [true, false], [true, true]];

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

/// The eight Renderers of [`UnityMemory::renderers`]: each of `FLAGS` in each layout.
struct Scene {
    memory: UnityMemory,
    natives: Vec<u64>,
}

impl Scene {
    fn new() -> Self {
        let mut memory = UnityMemory::new();
        memory.scene();
        let natives = memory.renderers();
        Self { memory, natives }
    }

    fn component(&self, index: usize, hole: Range<u64>) -> Value {
        let report = inspect_game_object(&Target(&self.memory, hole), ENTRY_OBJECT);
        assert_eq!(report["ok"], true, "{report}");
        report["components"][index + 1].clone()
    }

    fn managed(&self, index: usize, hole: Range<u64>) -> Value {
        let object = self.memory.managed_of(self.natives[index]);
        let report = inspect_managed_object(&Target(&self.memory, hole), object);
        assert_eq!(report["ok"], true, "{report}");
        report
    }

    /// Only the flags of [`Self::state`].
    #[track_caller]
    fn flags(&self, index: usize) -> Value {
        let state = self.state(index);
        json!({"enabled": state["enabled"], "visible": state["visible"]})
    }

    /// The state in both reports of one Renderer.
    #[track_caller]
    fn state(&self, index: usize) -> Value {
        let [component, managed] = [self.component(index, 0..0), self.managed(index, 0..0)];
        assert_eq!(component["renderer"], managed["renderer"], "{managed}");
        for report in [&component, &managed] {
            assert!(report.get("renderer_error").is_none(), "{report}");
            assert!(report.get("enabled").is_none(), "{report}");
            assert!(report.get("enabled_error").is_none(), "{report}");
        }
        component["renderer"].clone()
    }

    /// What is an error of its own in both reports of one Renderer, which has all else that it has
    /// without `hole`.
    #[track_caller]
    fn part_errors(&self, index: usize, part: &str, hole: Range<u64>) -> [Value; 2] {
        let reports = self.without(&Scene::new().state(index), index, &[part], hole);
        reports.map(|mut errors| errors.remove(0))
    }

    /// The errors of these parts in both reports of one Renderer, which has all else of `good`.
    #[track_caller]
    fn without(
        &self,
        good: &Value,
        index: usize,
        parts: &[&str],
        hole: Range<u64>,
    ) -> [Vec<Value>; 2] {
        let mut wanted = good.clone();
        let fields = wanted.as_object_mut().unwrap();
        for part in parts {
            fields.remove(*part).unwrap();
            if *part == "materials" {
                fields.remove("materials_truncated").unwrap();
            }
        }
        let reports = [
            self.component(index, hole.clone()),
            self.managed(index, hole),
        ];
        reports.map(|report| {
            assert_eq!(report["renderer"], wanted, "{report}");
            let mut found = Vec::new();
            for (name, key) in [
                ("bounds", "renderer_bounds_error"),
                ("materials", "renderer_materials_error"),
                ("skin", "renderer_skin_error"),
                ("update_when_offscreen", "renderer_offscreen_error"),
                ("mesh", "renderer_mesh_error"),
            ] {
                let missing = parts.contains(&name);
                assert_eq!(report.get(key).is_some(), missing, "{report}");
                if missing {
                    found.push(report[key].clone());
                }
            }
            assert!(report.get("renderer_error").is_none(), "{report}");
            found
        })
    }

    /// Checks the stage, address and code of [`Self::part_errors`].
    #[track_caller]
    fn part_fails(&self, index: usize, part: &str, hole: Range<u64>, wanted: (&str, u64, &str)) {
        let (stage, address, code) = wanted;
        for error in self.part_errors(index, part, hole) {
            assert_eq!(error["stage"], stage, "{error}");
            assert_eq!(error["address"], hex(address), "{error}");
            assert_eq!(error["error"]["code"], code, "{error}");
        }
    }

    /// The error in both reports of one Renderer.
    #[track_caller]
    fn errors(&self, index: usize, hole: Range<u64>) -> [Value; 2] {
        let reports = [
            self.component(index, hole.clone()),
            self.managed(index, hole),
        ];
        reports.map(|report| {
            assert!(report.get("renderer").is_none(), "{report}");
            assert!(report["renderer_error"].is_object(), "{report}");
            assert!(report.get("renderer_bounds_error").is_none(), "{report}");
            assert!(report.get("renderer_materials_error").is_none(), "{report}");
            assert!(report.get("renderer_skin_error").is_none(), "{report}");
            assert!(report.get("renderer_offscreen_error").is_none(), "{report}");
            assert!(report.get("renderer_mesh_error").is_none(), "{report}");
            report["renderer_error"].clone()
        })
    }
}

fn hex(address: u64) -> Value {
    json!(format!("0x{address:x}"))
}

#[test]
fn a_renderer_has_its_own_flags_in_each_version() {
    for active in [0, 1] {
        let mut scene = Scene::new();
        // That of the GameObject is another.
        scene.memory.put(ENTRY_OBJECT + 0x46, &[active]);
        for index in 0..8 {
            // So is the byte where a Behaviour has its state.
            for behaviour in [0, 1, 7] {
                scene.memory.put(scene.natives[index] + 0x28, &[behaviour]);
                let [enabled, visible] = FLAGS[index % 4];
                let wanted = json!({"enabled": enabled, "visible": visible});
                assert_eq!(scene.flags(index), wanted, "{index}");
            }
        }
        let skinned = scene.component(0, 0..0);
        assert_eq!(skinned["managed_type"]["name"], "SkinnedMeshRenderer");
        let custom = json!({"name": "Custom", "namespace": "Game"});
        assert_eq!(scene.component(1, 0..0)["managed_type"], custom);
    }
}

#[test]
fn visible_is_what_the_getter_of_each_version_says() {
    for (version, layout) in RENDERER_LAYOUTS.into_iter().enumerate() {
        // Neither of these is visible by its state bits alone.
        let index = version * 4 + 2;
        let mut scene = Scene::new();
        let native = scene.natives[index];
        for bit in (0..8).map(|bit| 1u8 << bit) {
            scene.memory.put(native + 0x11c, &[bit]);
            let visible = layout.always_visible & bit != 0;
            assert_eq!(scene.flags(index)["visible"], visible, "{bit}");
        }
        // What is not in the renderer scene is not visible whatever the bits are.
        scene.memory.put(native + 0x118, &[0xff; 5]);
        assert_eq!(scene.flags(index)["visible"], true);
        scene
            .memory
            .put(native + layout.node, &(-1i32).to_le_bytes());
        let wanted = json!({"enabled": true, "visible": false});
        assert_eq!(scene.flags(index), wanted);
        scene.memory.put(native + layout.node, &0i32.to_le_bytes());
        assert_eq!(scene.flags(index)["visible"], true);
    }
}

#[test]
fn a_renderer_without_its_native_object_is_an_error() {
    let good = Scene::new();
    let object = good.memory.managed_of(good.natives[3]);
    for (pointer, code) in [
        (0, "NullUnityRenderer"),
        (UNREADABLE, "InvalidUnityRenderer"),
        (good.natives[3] + 1, "InvalidUnityRenderer"),
        (u64::MAX, "InvalidUnityRenderer"),
        // A Renderer, but that of another object.
        (good.natives[2], "InvalidUnityRenderer"),
    ] {
        let mut scene = Scene::new();
        scene.memory.pointer(object + 0x10, pointer);
        for error in scene.errors(3, 0..0) {
            assert_eq!(error["stage"], "renderer_native", "{error}");
            assert_eq!(error["error"]["code"], code, "{error}");
        }
        // The others are as they were.
        for index in [2, 4] {
            assert_eq!(scene.component(index, 0..0), good.component(index, 0..0));
        }
    }

    // An aligned address that has nothing.
    let mut scene = Scene::new();
    scene.memory.pointer(object + 0x10, BASE + 0x100_0000);
    let [_, error] = scene.errors(3, 0..0);
    assert_eq!(error["error"]["code"], "ReadFailed", "{error}");

    // The pointer itself cannot be read.
    for error in Scene::new().errors(3, object + 0x10..object + 0x18) {
        assert_eq!(error["stage"], "renderer_native", "{error}");
        assert_eq!(error["error"]["code"], "ReadFailed", "{error}");
    }
}

#[test]
fn a_flag_that_is_not_certain_is_an_error() {
    for (version, layout) in RENDERER_LAYOUTS.into_iter().enumerate() {
        let index = version * 4 + 3;
        let enabled = u64::from(layout.enabled);
        for (offset, len, stage) in [
            (enabled, 1, "renderer_enabled"),
            (0x118, 4, "renderer_visible"),
            (0x11c, 1, "renderer_visible"),
            (layout.node, 4, "renderer_visible"),
        ] {
            let scene = Scene::new();
            let at = scene.natives[index] + offset;
            for error in scene.errors(index, at..at + len) {
                assert_eq!(error["stage"], stage, "{error}");
                assert_eq!(error["address"], hex(at), "{error}");
                assert_eq!(error["error"]["code"], "ReadFailed", "{error}");
            }
        }
        for (offset, bytes, stage, value) in [
            (enabled, &[2][..], "renderer_enabled", 2),
            (enabled, &[0xff], "renderer_enabled", 0xff),
            (
                layout.node,
                &[0xfe, 0xff, 0xff, 0xff],
                "renderer_visible",
                -2,
            ),
        ] {
            let mut scene = Scene::new();
            let at = scene.natives[index] + offset;
            scene.memory.put(at, bytes);
            for error in scene.errors(index, 0..0) {
                assert_eq!(error["stage"], stage, "{error}");
                assert_eq!(error["address"], hex(at), "{error}");
                assert_eq!(error["value"], value, "{error}");
                assert_eq!(error["error"]["code"], "InvalidUnityRenderer");
            }
        }
    }
}

#[test]
fn another_version_of_unity_is_not_guessed() {
    let good = Scene::new();
    let table = good.memory.word(good.natives[3]);
    let getter = good.memory.word(table + 0xc8);
    // Another offset, and other code.
    for (at, byte) in [(getter + 3, 0xa9), (getter, 0x8b), (getter + 7, 0x90)] {
        let mut scene = Scene::new();
        scene.memory.put(at, &[byte]);
        for error in scene.errors(3, 0..0) {
            assert_eq!(error["stage"], "renderer_layout", "{error}");
            assert_eq!(error["address"], hex(getter), "{error}");
            assert_eq!(error["error"]["code"], "UnsupportedUnityRenderer");
        }
    }
    for at in [good.natives[3], table + 0xc8] {
        let mut scene = Scene::new();
        scene.memory.pointer(at, 0);
        for error in scene.errors(3, 0..0) {
            assert_eq!(error["stage"], "renderer_layout", "{error}");
            assert_eq!(error["error"]["code"], "InvalidUnityRenderer", "{error}");
        }
    }
}

#[test]
fn what_is_no_renderer_has_no_flags() {
    type Pick = fn(&mut UnityMemory, [u64; 3]) -> u64;
    let picks: [(Pick, bool); 6] = [
        (|_, [behaviour, ..]| behaviour, true),
        (|memory, [_, mono, _]| memory.class("Game", "S", mono), true),
        // Only the exact name and namespace count.
        (
            |memory, [_, mono, _]| memory.class("Game", "Renderer", mono),
            true,
        ),
        (
            |memory, [.., renderer]| {
                let component = memory.word(renderer + 0x58);
                memory.class("UnityEngine", "Collider", component)
            },
            false,
        ),
        (
            |memory, [.., renderer]| {
                let component = memory.word(renderer + 0x58);
                memory.class("UnityEngine", "CanvasRenderer", component)
            },
            false,
        ),
        (
            |memory, [.., renderer]| {
                let component = memory.word(renderer + 0x58);
                memory.class("", "Renderer", component)
            },
            false,
        ),
    ];
    for (pick, behaviour) in picks {
        let mut memory = UnityMemory::new();
        memory.scene();
        let classes = memory.engine_classes();
        let class = pick(&mut memory, classes);
        // All that a Renderer has is there, so only the class says that it is none.
        let native = memory.renderer(ENTRY_OBJECT, class, RENDERER_LAYOUTS[0], [true; 2]);
        // But a Behaviour has its state where a Renderer has the virtual table of its BaseRenderer.
        memory.put(native + 0x28, &[1]);
        memory.pointer(memory.word(ENTRY_OBJECT + 0x20) + 8, native);
        memory.allocate(0x200);
        let component = &inspect_game_object(&Target(&memory, 0..0), ENTRY_OBJECT)["components"][0];
        let managed = inspect_managed_object(&Target(&memory, 0..0), memory.managed_of(native));
        assert_eq!(managed["ok"], true, "{managed}");
        for report in [component, &managed] {
            assert!(report.get("renderer").is_none(), "{report}");
            assert!(report.get("renderer_error").is_none(), "{report}");
        }
        let enabled = component.get("enabled");
        assert_eq!(enabled, behaviour.then_some(&json!(true)), "{component}");
    }

    // Nothing is known of a native one without a managed object.
    let mut scene = Scene::new();
    scene.memory.pointer(scene.natives[3] + 0x18, 0);
    let component = scene.component(3, 0..0);
    assert!(component.get("renderer").is_none(), "{component}");
    assert!(component.get("renderer_error").is_none(), "{component}");
}

#[test]
fn a_renderer_has_its_world_bounds_and_only_a_skinned_one_has_bones() {
    let scene = Scene::new();
    for index in 0..8 {
        let state = scene.state(index);
        let wanted = json!({"center": [1.5, -2.25, 1000.125], "extents": [0.5, 0.0, 3.75]});
        assert_eq!(state["bounds"], wanted, "{state}");
        for report in [scene.component(index, 0..0), scene.managed(index, 0..0)] {
            assert!(report.get("renderer_bounds_error").is_none(), "{report}");
            assert!(report.get("renderer_skin_error").is_none(), "{report}");
        }
        let Some(skin) = state.get("skin") else {
            assert!(index % 4 != 0, "{state}");
            continue;
        };
        assert!(index % 4 == 0, "{state}");
        // The native Transforms, in the order of the slots.
        let id = |bone: &Value| {
            let text = bone.as_str()?.strip_prefix("0x").unwrap();
            let native = u64::from_str_radix(text, 16).unwrap();
            Some(scene.memory.word(native + 8) as i32)
        };
        let [a, b, c] = RENDERER_BONES;
        assert_eq!(id(&skin["root_bone"]), Some(b), "{skin}");
        let bones: Vec<_> = skin["bones"].as_array().unwrap().iter().map(id).collect();
        assert_eq!(bones, [Some(c), None, Some(a), Some(c), Some(b)], "{skin}");
        assert_eq!(skin["bones_truncated"], false, "{skin}");
        assert_eq!(skin.as_object().unwrap().len(), 3, "{skin}");
    }
    let class = json!({"name": "CustomSkin", "namespace": "Game"});
    assert_eq!(scene.component(4, 0..0)["managed_type"], class);
}

#[test]
fn bounds_that_are_invalid_or_unreadable_are_an_error() {
    for index in [0, 7] {
        for (slot, value) in [
            (0, f32::NAN),
            (1, f32::INFINITY),
            (2, f32::NEG_INFINITY),
            (3, f32::NAN),
            (4, f32::INFINITY),
            (5, -0.5),
        ] {
            let mut scene = Scene::new();
            let at = scene.natives[index] + 0xb0;
            let mut bounds = RENDERER_BOUNDS;
            bounds[slot] = value;
            scene.memory.set_bounds(scene.natives[index], bounds);
            scene.part_fails(
                index,
                "bounds",
                0..0,
                ("renderer_bounds", at, "InvalidUnityRenderer"),
            );
            let [error, _] = scene.part_errors(index, "bounds", 0..0);
            assert_eq!(error["value"][slot], value.to_string(), "{error}");
        }
        let scene = Scene::new();
        let at = scene.natives[index] + 0xb0;
        let wanted = ("renderer_bounds", at, "ReadFailed");
        scene.part_fails(index, "bounds", at + 20..at + 24, wanted);
    }
}

#[test]
fn bounds_that_unity_has_yet_to_compute_are_an_error() {
    const PENDING: &str = "PendingUnityRendererBounds";
    const STAGE: &str = "renderer_bounds_update";
    for (version, layout) in RENDERER_LAYOUTS.into_iter().enumerate() {
        let index = version * 4 + 3;
        let good = Scene::new();
        let native = good.natives[index];
        let entry = good.memory.renderer_entry(native, layout);
        let hierarchy = good
            .memory
            .word(good.memory.transform_of(ENTRY_OBJECT) + 0x28);
        let [changed, listening] = [0x48, 0x50].map(|offset| good.memory.word(hierarchy + offset));

        for (at, value, address) in [
            // Either of what the entry looks for.
            (changed, 0x200, changed),
            (changed, 0x400, changed),
            (listening, !0x200, listening),
            (hierarchy, entry, hierarchy),
            (entry, 0, native + 0xb0),
        ] {
            let mut scene = Scene::new();
            scene.memory.pointer(at, value);
            scene.part_fails(index, "bounds", 0..0, (STAGE, address, PENDING));
            // Unity has nothing to compute them with.
            scene.memory.pointer(entry + 0x28, 0);
            assert_eq!(scene.state(index), good.state(index));
        }

        // What has changed for another system does not matter.
        let mut scene = Scene::new();
        scene.memory.pointer(changed, !0x600);
        assert_eq!(scene.state(index), good.state(index));

        // One of these that is not readable is not taken for one that is up to date.
        for at in [changed, listening, hierarchy, entry] {
            good.part_fails(index, "bounds", at..at + 1, (STAGE, at, "ReadFailed"));
        }
        let mut scene = Scene::new();
        scene.memory.put(native + 0x118, &0x103fu32.to_le_bytes());
        let wanted = (STAGE, native + 0x118, "InvalidUnityRenderer");
        scene.part_fails(index, "bounds", 0..0, wanted);
    }
}

#[test]
fn the_slots_of_a_skin_keep_their_order() {
    for (version, layout) in RENDERER_LAYOUTS.into_iter().enumerate() {
        let index = version * 4;
        let mut scene = Scene::new();
        let native = scene.natives[index];
        let ids: Vec<i32> = (1..=600).map(|id| id * -2).collect();
        let objects = scene.memory.bones(&ids);
        let of = |id: i32| hex(objects[(id / -2 - 1) as usize].1);
        scene.memory.skin(native, layout, &objects, 0, &[]);
        let wanted = json!({"root_bone": null, "bones": [], "bones_truncated": false});
        assert_eq!(scene.state(index)["skin"], wanted);

        let slots = [-40, 0, -2, -40, 0, 0, -38, -2];
        scene.memory.set_bones(native, layout, 0, &slots);
        let bones: Vec<_> = slots
            .iter()
            .map(|id| if *id == 0 { Value::Null } else { of(*id) })
            .collect();
        let wanted = json!({"root_bone": null, "bones": bones, "bones_truncated": false});
        assert_eq!(scene.state(index)["skin"], wanted);

        // Another Renderer shares them, and has a root that is none of its bones.
        let other = if index == 0 { 4 } else { 0 };
        let other_layout = RENDERER_LAYOUTS[1 - version];
        let other_native = scene.natives[other];
        scene
            .memory
            .skin(other_native, other_layout, &objects, -1200, &slots);
        let wanted = json!({"root_bone": of(-1200), "bones": bones, "bones_truncated": false});
        assert_eq!(scene.state(other)["skin"], wanted);

        for count in [511, 512, 513, 600] {
            let mut slots: Vec<i32> = ids[..count].iter().rev().copied().collect();
            // What is not shown is not looked at.
            if count > 512 {
                slots[512] = 12345;
            }
            scene.memory.set_bones(native, layout, -2, &slots);
            let skin = &scene.state(index)["skin"];
            let bones: Vec<_> = slots.iter().take(512).map(|id| of(*id)).collect();
            assert_eq!(skin["bones"], json!(bones), "{count}");
            assert_eq!(skin["bones_truncated"], count > 512, "{count}");
            assert_eq!(skin["root_bone"], of(-2));
        }
    }
}

#[test]
fn the_slots_of_the_materials_keep_their_order() {
    let good = Scene::new();
    let shared = good.state(0)["materials"].clone();
    let ids: Vec<_> = shared.as_array().unwrap().iter().collect();
    assert_eq!(ids.len(), RENDERER_MATERIALS.len(), "{shared}");
    for (entry, id) in ids.iter().zip(RENDERER_MATERIALS) {
        let wanted = if id == 0 { Value::Null } else { json!(id) };
        assert_eq!(entry["instance_id"], wanted, "{shared}");
        assert_eq!(entry.is_null(), id == 0, "{shared}");
    }
    assert_eq!(ids[0], ids[3]);
    for index in 0..8 {
        let state = good.state(index);
        assert_eq!(state["materials"], shared, "{index}");
        assert_eq!(state["materials_truncated"], false, "{index}");
        for report in [good.component(index, 0..0), good.managed(index, 0..0)] {
            let error = report.get("renderer_materials_error");
            assert!(error.is_none(), "{report}");
        }
    }

    for (version, layout) in RENDERER_LAYOUTS.into_iter().enumerate() {
        // One that is skinned and one that is not.
        for index in [version * 4, version * 4 + 3] {
            let mut scene = Scene::new();
            let native = scene.natives[index];
            let at = native + u64::from(layout.materials);
            let ids: Vec<i32> = (1..=300).map(|id| id * -2).collect();
            let objects = scene.memory.native_materials(&ids);
            let of = |id: &i32| match *id {
                0 => Value::Null,
                id => json!({
                    "address": hex(objects[(id / -2 - 1) as usize].1),
                    "instance_id": id,
                }),
            };
            scene.memory.materials(native, layout, &objects, &[]);
            for slots in [&[][..], &[0], &[0, 0], &[-40, 0, -2, -40, 0, 0, -38, -2]] {
                scene.memory.set_ids(at, slots);
                let state = scene.state(index);
                let wanted: Vec<_> = slots.iter().map(of).collect();
                assert_eq!(state["materials"], json!(wanted), "{state}");
                assert_eq!(state["materials_truncated"], false, "{state}");
            }
            for count in [255, 256, 257, 300] {
                let mut slots: Vec<i32> = ids[..count].iter().rev().copied().collect();
                // What is not shown is not looked at.
                if count > 256 {
                    slots[256] = 12345;
                }
                scene.memory.set_ids(at, &slots);
                let state = scene.state(index);
                let wanted: Vec<_> = slots.iter().take(256).map(of).collect();
                assert_eq!(state["materials"], json!(wanted), "{count}");
                assert_eq!(state["materials_truncated"], count > 256, "{count}");
            }
        }
    }
}

#[test]
fn a_material_that_is_not_certain_is_an_error() {
    const PART: &str = "materials";
    const STAGE: &str = "renderer_material";
    const TYPE: &str = "renderer_material_type";
    const MISMATCH: &str = "UnityMaterialMismatch";
    for (version, layout) in RENDERER_LAYOUTS.into_iter().enumerate() {
        for index in [version * 4, version * 4 + 3] {
            let new = || {
                let mut scene = Scene::new();
                let materials = scene.memory.native_materials(&[10, -20]);
                // This one has a virtual table of its own.
                let other = scene.memory.native_materials(&[30])[0];
                let objects = [materials[0], materials[1], other];
                let native = scene.natives[index];
                let slots = [0, 10, -20, 10, 30];
                let map = scene.memory.materials(native, layout, &objects, &slots);
                (scene, map, objects.map(|(_, native)| native))
            };
            let (good, map, objects) = new();
            let native = good.natives[index];
            let at = native + u64::from(layout.materials);
            assert_eq!(good.state(index)[PART][4]["address"], hex(objects[2]));
            let fails = |scene: &Scene, wanted, id: i32, slot: usize| {
                scene.part_fails(index, PART, 0..0, wanted);
                for error in scene.part_errors(index, PART, 0..0) {
                    assert_eq!(error["instance_id"], id, "{error}");
                    assert_eq!(error["material"], slot, "{error}");
                }
            };

            // Unity does not have it, as when it is destroyed.
            let (mut scene, ..) = new();
            scene.memory.set_ids(at, &[0, 10, 999, 999]);
            fails(&scene, (STAGE, 0, "MissingUnityMaterial"), 999, 2);

            // Its memory is that of another object now.
            let (mut scene, ..) = new();
            scene.memory.put(objects[1] + 8, &(-21i32).to_le_bytes());
            fails(&scene, (STAGE, objects[1], MISMATCH), -20, 2);

            // It has the instance ID, but another type: a Transform, a Shader and none.
            let table = good.memory.word(objects[2]);
            let getter = good.memory.word(table + 0x40);
            let distance = good.memory.word(getter + 3) as i32;
            let class = (getter + 7).wrapping_add_signed(distance.into());
            for kind in [4u32, 48, u32::MAX] {
                let (mut scene, ..) = new();
                scene.memory.put(class + 0x28, &kind.to_le_bytes());
                fails(&scene, (STAGE, objects[2], MISMATCH), 30, 4);
                let [error, _] = scene.part_errors(index, PART, 0..0);
                assert_eq!(error["type_id"], kind, "{error}");
            }
            // A ProceduralMaterial is a Material.
            let (mut scene, ..) = new();
            scene.memory.put(class + 0x28, &185u32.to_le_bytes());
            assert_eq!(scene.state(index), good.state(index));

            // The code that tells the type is not known.
            for byte in [0, 1, 2, 7] {
                let (mut scene, ..) = new();
                scene.memory.put(getter + byte, &[0xcc]);
                fails(&scene, (TYPE, getter, "UnsupportedUnityRenderer"), 30, 4);
            }
            for at in [objects[2], table + 0x40] {
                let (mut scene, ..) = new();
                scene.memory.pointer(at, 0);
                fails(&scene, (TYPE, at, "InvalidUnityRenderer"), 30, 4);
            }

            // What leads to the materials is not readable or not valid.
            let data = good.memory.word(at);
            for (hole, stage) in [
                (at, "renderer_materials"),
                (data, "renderer_materials"),
                (map, "renderer_materials_objects"),
                (good.memory.word(map), "renderer_materials_objects"),
                (objects[0] + 8, STAGE),
                (objects[0], TYPE),
                (getter, TYPE),
                (class + 0x28, TYPE),
            ] {
                // The buckets are read together, so that the first of them may be another.
                if hole == good.memory.word(map) {
                    for error in good.part_errors(index, PART, hole..hole + 4 * 0x18) {
                        assert_eq!(error["stage"], stage, "{error}");
                        assert_eq!(error["error"]["code"], "ReadFailed", "{error}");
                    }
                    continue;
                }
                let wanted = (stage, hole, "ReadFailed");
                good.part_fails(index, PART, hole..hole + 1, wanted);
            }
            for (place, value, address, stage) in [
                (at, 1, at, "renderer_materials"),
                (at, 0, at, "renderer_materials"),
                (at + 0x10, u64::MAX, at, "renderer_materials"),
                (map + 8, 9, map, "renderer_materials_objects"),
                (map + 8, 16, map, "renderer_materials_objects"),
            ] {
                let (mut scene, ..) = new();
                scene.memory.pointer(place, value);
                let wanted = (stage, address, "InvalidUnityRenderer");
                scene.part_fails(index, PART, 0..0, wanted);
            }
        }
    }
}

#[test]
fn materials_are_not_guessed_in_another_version_of_unity() {
    const PART: &str = "materials";
    const STAGE: &str = "renderer_materials_layout";
    const CODE: &str = "UnsupportedUnityRenderer";
    for (version, layout) in RENDERER_LAYOUTS.into_iter().enumerate() {
        let index = version * 4 + 3;
        let good = Scene::new();
        let native = good.natives[index];
        let follow = |distance: u64| {
            let by = good.memory.word(distance) as i32;
            (distance + 4).wrapping_add_signed(by.into())
        };
        let base = good.memory.word(native + 0x28);
        let [count, get] = [0x20, 0x28].map(|slot| good.memory.word(base + slot));
        let slot = good.memory.word(native) + 0x118;
        let set = good.memory.word(slot);
        let transform = follow(set + 20) + 0x58;
        let lookup = follow(transform + 8) + 0x21;
        // All of the code but the distances.
        for (code, bytes) in [
            (count, (0..7).chain(0..0)),
            (get, (0..19).chain(0..0)),
            (set, (0..20).chain(24..31)),
            (transform, (0..8).chain(12..15)),
            (lookup, (0..3).chain(7..15)),
        ] {
            for byte in bytes {
                let mut scene = Scene::new();
                scene.memory.put(code + byte, &[0xcc]);
                scene.part_fails(index, PART, 0..0, (STAGE, code, CODE));
            }
            let wanted = (STAGE, code, "ReadFailed");
            good.part_fails(index, PART, code..code + 1, wanted);
        }
        // The offsets of the other version.
        let other = RENDERER_LAYOUTS[1 - version];
        for (code, at, offset) in [
            (count, 2, other.materials - 0x18),
            (get, 3, other.materials - 0x28),
            (transform, 3, other.transform),
        ] {
            assert_ne!(other.materials, layout.materials);
            let mut scene = Scene::new();
            scene.memory.put(code + at, &offset.to_le_bytes());
            scene.part_fails(index, PART, 0..0, (STAGE, code, CODE));
        }
        for at in [base + 0x20, base + 0x28, slot, follow(lookup + 3)] {
            let mut scene = Scene::new();
            scene.memory.pointer(at, 0);
            let wanted = (STAGE, at, "InvalidUnityRenderer");
            scene.part_fails(index, PART, 0..0, wanted);
        }
    }
}

#[test]
fn only_a_skinned_renderer_says_whether_it_is_updated_when_offscreen() {
    for (version, layout) in RENDERER_LAYOUTS.into_iter().enumerate() {
        let offset = u64::from(layout.offscreen);
        for index in version * 4..version * 4 + 4 {
            let skinned = index % 4 == 0;
            for value in [0, 1] {
                let mut scene = Scene::new();
                let at = scene.natives[index] + offset;
                // What is next to it is not looked at.
                scene.memory.put(at - 1, &[0xff, value, 0xff]);
                let state = scene.state(index);
                let wanted = skinned.then(|| json!(value == 1));
                assert_eq!(
                    state.get("update_when_offscreen"),
                    wanted.as_ref(),
                    "{state}"
                );
                for report in [scene.component(index, 0..0), scene.managed(index, 0..0)] {
                    let error = report.get("renderer_offscreen_error");
                    assert!(error.is_none(), "{report}");
                }
            }
        }
    }
}

#[test]
fn an_offscreen_state_that_is_not_certain_is_an_error() {
    const PART: &str = "update_when_offscreen";
    const STAGE: &str = "renderer_offscreen";
    const LAYOUT: &str = "renderer_offscreen_layout";
    for (version, layout) in RENDERER_LAYOUTS.into_iter().enumerate() {
        let index = version * 4;
        let good = Scene::new();
        let native = good.natives[index];
        let at = native + u64::from(layout.offscreen);
        for value in [2, 0xff] {
            let mut scene = Scene::new();
            scene.memory.put(at, &[value]);
            let wanted = (STAGE, at, "InvalidUnityRenderer");
            scene.part_fails(index, PART, 0..0, wanted);
            for error in scene.part_errors(index, PART, 0..0) {
                assert_eq!(error["value"], value, "{error}");
            }
        }
        good.part_fails(index, PART, at..at + 1, (STAGE, at, "ReadFailed"));

        let slot = good.memory.word(native) + 0xd8;
        let method = good.memory.word(slot);
        for hole in [slot, method] {
            let wanted = (LAYOUT, hole, "ReadFailed");
            good.part_fails(index, PART, hole..hole + 1, wanted);
        }
        // All but the distance of the call, with the offset of the state from 16 on.
        for byte in (0..10).chain(14..21) {
            let mut scene = Scene::new();
            scene.memory.put(method + byte, &[0xcc]);
            let wanted = (LAYOUT, method, "UnsupportedUnityRenderer");
            scene.part_fails(index, PART, 0..0, wanted);
        }
        // The offset of the other version.
        let mut scene = Scene::new();
        let other = RENDERER_LAYOUTS[1 - version].offscreen;
        scene.memory.put(method + 16, &other.to_le_bytes());
        let wanted = (LAYOUT, method, "UnsupportedUnityRenderer");
        scene.part_fails(index, PART, 0..0, wanted);

        let mut scene = Scene::new();
        scene.memory.pointer(slot, 0);
        let wanted = (LAYOUT, slot, "InvalidUnityRenderer");
        scene.part_fails(index, PART, 0..0, wanted);
    }
}

#[test]
fn a_bone_that_is_not_certain_is_an_error() {
    const STAGE: &str = "renderer_skin_bone";
    for (version, layout) in RENDERER_LAYOUTS.into_iter().enumerate() {
        let index = version * 4;
        let new = || {
            let mut scene = Scene::new();
            let bones = scene.memory.bones(&[10, 20, 30]);
            let native = scene.natives[index];
            let map = scene
                .memory
                .skin(native, layout, &bones, 10, &[0, 30, 20, 30]);
            let bones: Vec<u64> = bones.iter().map(|(_, native)| *native).collect();
            (scene, map, bones)
        };
        let (good, map, bones) = new();
        let native = good.natives[index];
        assert_eq!(good.state(index)["skin"]["bones"][1], hex(bones[2]));

        // Unity does not have it, as when it is destroyed.
        for (root, slots, name, value) in [
            (999, &[20][..], "root_bone", json!(true)),
            (10, &[0, 20, 999, 999], "bone", json!(2)),
        ] {
            let (mut scene, ..) = new();
            scene.memory.set_bones(native, layout, root, slots);
            let wanted = (STAGE, 0, "MissingUnityBone");
            scene.part_fails(index, "skin", 0..0, wanted);
            let [error, _] = scene.part_errors(index, "skin", 0..0);
            assert_eq!(error["instance_id"], 999, "{error}");
            assert_eq!(error[name], value, "{error}");
        }

        // The memory of the bone is that of another object now.
        let (mut scene, ..) = new();
        scene.memory.put(bones[1] + 8, &21i32.to_le_bytes());
        let wanted = (STAGE, bones[1], "UnityTransformMismatch");
        scene.part_fails(index, "skin", 0..0, wanted);
        // It has no hierarchy, or has the place of another Transform there.
        for (at, value) in [(0x28, 0), (0x30, 0)] {
            let (mut scene, ..) = new();
            scene.memory.pointer(bones[1] + at, value);
            scene.part_fails(index, "skin", 0..0, wanted);
            let [error, _] = scene.part_errors(index, "skin", 0..0);
            assert!(error["cause"].is_object(), "{error}");
            assert_eq!(error["bone"], 2, "{error}");
        }
        // It is a component, but no Transform.
        let (mut scene, ..) = new();
        let renderer = scene.natives[index + 1];
        scene.memory.put(renderer + 8, &40i32.to_le_bytes());
        scene
            .memory
            .skin(native, layout, &[(40, renderer)], 40, &[]);
        let wanted = (STAGE, renderer, "UnityTransformMismatch");
        scene.part_fails(index, "skin", 0..0, wanted);

        // What leads to the bones is not readable or not valid.
        let data = good.memory.word(native + layout.bones);
        for (at, address, stage) in [
            (
                native + layout.bones,
                native + layout.bones,
                "renderer_skin_bones",
            ),
            (data, data, "renderer_skin_bones"),
            (map, map, "renderer_skin_objects"),
            (bones[2] + 8, bones[2] + 8, STAGE),
        ] {
            good.part_fails(index, "skin", at..at + 1, (stage, address, "ReadFailed"));
        }
        for (at, value, address, stage) in [
            (
                layout.bones,
                1,
                native + layout.bones,
                "renderer_skin_bones",
            ),
            (
                layout.bones + 0x10,
                u64::MAX,
                native + layout.bones,
                "renderer_skin_bones",
            ),
            (map + 8 - native, 9, map, "renderer_skin_objects"),
            (map + 8 - native, 16, map, "renderer_skin_objects"),
        ] {
            let (mut scene, ..) = new();
            scene.memory.pointer(native + at, value);
            let wanted = (stage, address, "InvalidUnityRenderer");
            scene.part_fails(index, "skin", 0..0, wanted);
        }

        // All buckets had another object once, so that none ends the search.
        let (mut scene, ..) = new();
        let buckets = scene.memory.word(map);
        for bucket in 0..4 {
            let deleted = (-2i32).to_le_bytes();
            scene.memory.put(buckets + bucket * 0x18, &deleted);
        }
        let wanted = ("renderer_skin_objects", map, "InvalidUnityRenderer");
        scene.part_fails(index, "skin", 0..0, wanted);
    }
}

#[test]
fn code_of_another_version_leaves_the_flags() {
    const CODE: &str = "UnsupportedUnityRenderer";
    for (version, layout) in RENDERER_LAYOUTS.into_iter().enumerate() {
        let index = version * 4;
        let good = Scene::new();
        let table = good.memory.word(good.natives[index]);
        let [reset, awake] = [0x128, 0x10].map(|slot| good.memory.word(table + slot));
        let reset = reset + layout.reset_bounds;
        for (at, part, stage, address) in [
            (reset, "bounds", "renderer_bounds_layout", reset),
            (reset + 2, "bounds", "renderer_bounds_layout", reset),
            (reset + 16, "bounds", "renderer_bounds_layout", reset),
            (awake + 0xf, "skin", "renderer_skin_layout", awake + 0xf),
        ] {
            let mut scene = Scene::new();
            scene.memory.put(at, &[0xcc]);
            scene.part_fails(index, part, 0..0, (stage, address, CODE));
        }
        for (slot, part) in [(0x128, "bounds"), (0x10, "skin")] {
            let mut scene = Scene::new();
            scene.memory.pointer(table + slot, 0);
            let stage = format!("renderer_{part}_layout");
            let wanted = (&stage[..], table + slot, "InvalidUnityRenderer");
            scene.part_fails(index, part, 0..0, wanted);
        }

        // The code around the map, which is not the same in the two.
        let call = (awake + 0x15) as i64;
        let distance = good.memory.word(awake + 0x15) as i32;
        let code = (call + 4 + i64::from(distance)) as u64 + layout.objects;
        for at in [code, code + 7] {
            let mut scene = Scene::new();
            scene.memory.put(at, &[0xcc]);
            let wanted = ("renderer_skin_layout", code, CODE);
            scene.part_fails(index, "skin", 0..0, wanted);
        }
    }
}

/// A Renderer with a mesh of its own, and what leads to that.
struct Meshed {
    scene: Scene,
    index: usize,
    layout: RendererLayout,
    native: u64,
    /// The MeshFilter, if it is not skinned.
    filter: Option<u64>,
    /// Where the instance ID of the mesh is.
    id_at: u64,
    mesh: u64,
    map: u64,
}

const MESH: i32 = -7300;

impl Meshed {
    /// A SkinnedMeshRenderer and a MeshRenderer in each version.
    fn each() -> impl Iterator<Item = (usize, bool)> {
        [(0, true), (1, false), (0, false), (1, true)].into_iter()
    }

    fn new(version: usize, skinned: bool) -> Self {
        let mut scene = Scene::new();
        let layout = RENDERER_LAYOUTS[version];
        let index = version * 4 + if skinned { 0 } else { 3 };
        let native = scene.natives[index];
        let memory = &mut scene.memory;
        let mut objects = memory.native_materials(&[940, -52]);
        let mesh = memory.native_objects(43, &[MESH])[0];
        objects.push(mesh);
        let map = memory.materials(native, layout, &objects, &RENDERER_MATERIALS);
        let filter = if skinned {
            memory.set_mesh(native, layout, MESH, mesh.1);
            None
        } else {
            memory.pointer(native + u64::from(layout.filtered_mesh), mesh.1);
            Some(memory.mesh_filter(native, layout, MESH))
        };
        let id_at = filter.map_or(native + u64::from(layout.mesh) - 8, |filter| filter + 0x28);
        Self {
            scene,
            index,
            layout,
            native,
            filter,
            id_at,
            mesh: mesh.1,
            map,
        }
    }

    fn state(&self) -> Value {
        self.scene.state(self.index)
    }

    /// Checks the only error of a changed copy of `self`.
    #[track_caller]
    fn fails(
        &self,
        change: impl FnOnce(&mut UnityMemory),
        hole: Range<u64>,
        (stage, address, code): (&str, u64, &str),
    ) -> Value {
        let mut other = Self::new(self.index / 4, self.filter.is_none());
        change(&mut other.scene.memory);
        let [component, managed] = other
            .scene
            .without(&self.state(), self.index, &["mesh"], hole);
        for error in [&component[0], &managed[0]] {
            assert_eq!(error["stage"], stage, "{error}");
            assert_eq!(error["address"], hex(address), "{error}");
            assert_eq!(error["error"]["code"], code, "{error}");
        }
        managed[0].clone()
    }
}

#[test]
fn a_renderer_has_the_mesh_of_its_own_or_of_its_mesh_filter() {
    for (version, skinned) in Meshed::each() {
        let mut good = Meshed::new(version, skinned);
        let wanted = json!({"address": hex(good.mesh), "instance_id": MESH});
        assert_eq!(good.state()["mesh"], wanted);

        // It is null if none is set.
        let cached = if skinned {
            good.layout.mesh
        } else {
            good.layout.filtered_mesh
        };
        let cached = good.native + u64::from(cached);
        good.scene.memory.put(good.id_at, &[0; 4]);
        good.scene.memory.pointer(cached, 0);
        let state = good.state();
        assert_eq!(state.get("mesh"), Some(&Value::Null), "{state}");

        let Some(filter) = good.filter else {
            continue;
        };
        // What the MeshRenderer draws, as that of a TextMesh, is not the mesh of the MeshFilter.
        good.scene.memory.pointer(cached, good.mesh);
        assert_eq!(good.state().get("mesh"), Some(&Value::Null));

        // There is no MeshFilter.
        let memory = &mut good.scene.memory;
        memory.put(ENTRY_OBJECT + 0x30, &9u32.to_le_bytes());
        memory.pointer(filter + 0x20, 0);
        let good_state = Meshed::new(version, skinned).state();
        for errors in good.scene.without(&good_state, good.index, &["mesh"], 0..0) {
            let error = &errors[0];
            assert_eq!(error["address"], hex(cached), "{error}");
            assert_eq!(error["error"]["code"], "MissingUnityMeshFilter", "{error}");
        }
        good.scene.memory.pointer(cached, 0);
        assert_eq!(good.state().get("mesh"), Some(&Value::Null));
    }

    // Others say nothing of a mesh.
    let scene = Scene::new();
    for index in [1, 2, 3, 5, 6, 7] {
        for report in [scene.component(index, 0..0), scene.managed(index, 0..0)] {
            assert!(report["renderer"].get("mesh").is_none(), "{report}");
            assert!(report.get("renderer_mesh_error").is_none(), "{report}");
        }
    }
}

#[test]
fn a_mesh_that_is_not_certain_is_an_error() {
    const STAGE: &str = "renderer_mesh";
    const TYPE: &str = "renderer_mesh_type";
    const MISMATCH: &str = "UnityMeshMismatch";
    for (version, skinned) in Meshed::each() {
        let good = Meshed::new(version, skinned);
        let memory = &good.scene.memory;
        let (mesh, id_at) = (good.mesh, good.id_at);

        // Unity does not have it, as when it is destroyed.
        let wanted = (STAGE, 0, "MissingUnityMesh");
        let error = good.fails(
            |memory| memory.put(id_at, &999i32.to_le_bytes()),
            0..0,
            wanted,
        );
        assert_eq!(error["instance_id"], 999, "{error}");

        // Its memory is that of another object now.
        let wanted = (STAGE, mesh, MISMATCH);
        let change = |memory: &mut UnityMemory| memory.put(mesh + 8, &5i32.to_le_bytes());
        let error = good.fails(change, 0..0, wanted);
        assert_eq!(error["instance_id"], MESH, "{error}");

        // It has the instance ID, but is a Material, a MeshFilter or nothing.
        let getter = memory.word(memory.word(mesh) + 0x40);
        let distance = memory.word(getter + 3) as i32;
        let class = (getter + 7).wrapping_add_signed(distance.into());
        for kind in [21u32, 33, u32::MAX] {
            let change = |memory: &mut UnityMemory| memory.put(class + 0x28, &kind.to_le_bytes());
            let error = good.fails(change, 0..0, wanted);
            assert_eq!(error["type_id"], kind, "{error}");
        }
        // The ID is that of a real Material.
        let change = |memory: &mut UnityMemory| memory.put(id_at, &940i32.to_le_bytes());
        let material = good.state()["materials"][2]["address"].clone();
        let material = u64::from_str_radix(&material.as_str().unwrap()[2..], 16).unwrap();
        good.fails(change, 0..0, (STAGE, material, MISMATCH));

        for byte in [0, 1, 2, 7] {
            let change = |memory: &mut UnityMemory| memory.put(getter + byte, &[0xcc]);
            good.fails(change, 0..0, (TYPE, getter, "UnsupportedUnityRenderer"));
        }
        let change = |memory: &mut UnityMemory| memory.pointer(mesh, 0);
        good.fails(change, 0..0, (TYPE, mesh, "InvalidUnityRenderer"));
        for (at, stage) in [
            (id_at, STAGE),
            (mesh + 8, STAGE),
            (mesh, TYPE),
            (getter, TYPE),
            (class + 0x28, TYPE),
        ] {
            good.fails(|_| {}, at..at + 1, (stage, at, "ReadFailed"));
        }

        // The materials use the same map.
        let mut other = Meshed::new(version, skinned);
        other.scene.memory.pointer(good.map + 8, 9);
        let parts = ["materials", "mesh"];
        for errors in other.scene.without(&good.state(), good.index, &parts, 0..0) {
            assert_eq!(errors[1]["stage"], "renderer_mesh_objects");
            assert_eq!(errors[1]["address"], hex(good.map));
        }

        if skinned {
            // What it uses is not what it is said to have.
            let at = good.native + u64::from(good.layout.mesh);
            for value in [0, mesh + 0x10] {
                let change = |memory: &mut UnityMemory| memory.pointer(at, value);
                good.fails(change, 0..0, (STAGE, at, MISMATCH));
            }
            let change = |memory: &mut UnityMemory| memory.put(id_at, &[0; 4]);
            good.fails(change, 0..0, (STAGE, at, MISMATCH));
        }
    }
}

#[test]
fn a_mesh_filter_has_to_be_that_of_the_same_game_object() {
    const STAGE: &str = "renderer_mesh_filter";
    for version in [0, 1] {
        let good = Meshed::new(version, false);
        let filter = good.filter.unwrap();
        // It is detached, or belongs to another.
        for owner in [0, OBJECT] {
            let change = |memory: &mut UnityMemory| memory.pointer(filter + 0x20, owner);
            let wanted = (STAGE, filter + 0x20, "UnityMeshFilterMismatch");
            good.fails(change, 0..0, wanted);
        }
        let hole = filter + 0x20..filter + 0x28;
        good.fails(|_| {}, hole, (STAGE, filter + 0x20, "ReadFailed"));

        // A component whose type is not known could be the MeshFilter.
        let table = good.scene.memory.word(filter);
        let change = |memory: &mut UnityMemory| memory.pointer(table + 0x40, 0);
        let wanted = (
            "renderer_mesh_filter_type",
            table + 0x40,
            "InvalidUnityRenderer",
        );
        good.fails(change, 0..0, wanted);

        // The GameObject does not have the MeshRenderer, or has too many components.
        for count in [2u32, 257] {
            let mut other = Meshed::new(version, false);
            let memory = &mut other.scene.memory;
            memory.put(ENTRY_OBJECT + 0x30, &count.to_le_bytes());
            let managed = other.scene.managed(other.index, 0..0);
            let error = &managed["renderer_mesh_error"];
            assert_eq!(error["stage"], STAGE, "{managed}");
            assert_eq!(error["address"], hex(ENTRY_OBJECT), "{managed}");
            assert!(managed["renderer"].get("mesh").is_none(), "{managed}");
            let materials = &managed["renderer"]["materials"];
            assert_eq!(*materials, good.state()["materials"], "{managed}");
        }
    }
}

#[test]
fn a_mesh_is_not_guessed_in_another_version_of_unity() {
    const CODE: &str = "UnsupportedUnityRenderer";
    for (version, skinned) in Meshed::each() {
        let good = Meshed::new(version, skinned);
        let other = RENDERER_LAYOUTS[1 - version];
        let slot = good.scene.memory.word(good.native) + 0x130;
        let getter = good.scene.memory.word(slot);
        // The skin has the same getter.
        let parts: &[&str] = if skinned {
            &["mesh", "skin"]
        } else {
            &["mesh"]
        };
        // The offset of the other version, and that of the other kind of Renderer.
        let offsets = if skinned {
            [other.mesh, good.layout.filtered_mesh]
        } else {
            [other.filtered_mesh, good.layout.mesh]
        };
        let codes = [0u64, 1, 2, 7].map(|byte| (getter + byte, vec![0xcc]));
        let codes = codes
            .into_iter()
            .chain(offsets.map(|offset| (getter + 3, offset.to_le_bytes().to_vec())))
            .map(|(at, bytes)| (at, bytes, getter, CODE))
            .chain([(slot, vec![0; 8], slot, "InvalidUnityRenderer")]);
        for (at, bytes, address, code) in codes {
            let mut changed = Meshed::new(version, skinned);
            changed.scene.memory.put(at, &bytes);
            let errors = changed
                .scene
                .without(&good.state(), good.index, parts, 0..0);
            for error in errors.iter().flatten() {
                assert_eq!(error["address"], hex(address), "{error}");
                assert_eq!(error["error"]["code"], code, "{error}");
            }
            for errors in &errors {
                let stages: Vec<_> = errors.iter().map(|error| &error["stage"]).collect();
                assert!(stages.contains(&&json!("renderer_mesh_layout")));
            }
        }

        let Some(filter) = good.filter else {
            continue;
        };
        const LAYOUT: &str = "renderer_mesh_filter_layout";
        let slot = good.scene.memory.word(filter) + 0x10;
        let awake = good.scene.memory.word(slot);
        let (at, before) = good.layout.filter_assign;
        let jump = awake + at;
        let distance = jump + before.len() as u64;
        let by = good.scene.memory.word(distance) as i32;
        let assign = (distance + 4).wrapping_add_signed(by.into());
        for (code, len) in [
            (awake, good.layout.filter_awake.len()),
            (jump, before.len()),
            (assign, 10),
            (assign + 0x4c, 23),
        ] {
            for byte in 0..len as u64 {
                let change = |memory: &mut UnityMemory| memory.put(code + byte, &[0xcc]);
                good.fails(change, 0..0, (LAYOUT, code, CODE));
            }
            if len > 0 {
                good.fails(|_| {}, code..code + 1, (LAYOUT, code, "ReadFailed"));
            }
        }
        // Where the other version has the instance ID in the MeshRenderer.
        let change = |memory: &mut UnityMemory| {
            memory.put(assign + 0x4e, &other.filtered_mesh_id.to_le_bytes());
        };
        good.fails(change, 0..0, (LAYOUT, assign + 0x4c, CODE));
        let change = |memory: &mut UnityMemory| memory.pointer(slot, 0);
        good.fails(change, 0..0, (LAYOUT, slot, "InvalidUnityRenderer"));
    }
}
