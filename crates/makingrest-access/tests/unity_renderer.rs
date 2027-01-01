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

    /// The state in both reports of one Renderer.
    #[track_caller]
    fn states(&self, index: usize) -> Value {
        let [component, managed] = [self.component(index, 0..0), self.managed(index, 0..0)];
        assert_eq!(component["renderer"], managed["renderer"], "{managed}");
        for report in [&component, &managed] {
            assert!(report.get("renderer_error").is_none(), "{report}");
            assert!(report.get("enabled").is_none(), "{report}");
            assert!(report.get("enabled_error").is_none(), "{report}");
        }
        component["renderer"].clone()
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
                assert_eq!(scene.states(index), wanted, "{index}");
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
            assert_eq!(scene.states(index)["visible"], visible, "{bit}");
        }
        // What is not in the renderer scene is not visible whatever the bits are.
        scene.memory.put(native + 0x118, &[0xff; 5]);
        assert_eq!(scene.states(index)["visible"], true);
        scene
            .memory
            .put(native + layout.node, &(-1i32).to_le_bytes());
        let wanted = json!({"enabled": true, "visible": false});
        assert_eq!(scene.states(index), wanted);
        scene.memory.put(native + layout.node, &0i32.to_le_bytes());
        assert_eq!(scene.states(index)["visible"], true);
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
