#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::unity::inspect_game_object;
use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::ops::Range;
use unity_memory::*;

/// Memory that fails any read of `hole`.
struct Target {
    memory: UnityMemory,
    hole: Range<u64>,
}

impl MemoryAccess for Target {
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
        let fail = |why: &str| Err(TypedFailure::read_failed(address, len, why));
        if address < self.hole.end && self.hole.start < address.saturating_add(len as u64) {
            return fail("a hole");
        }
        let bytes = address
            .checked_sub(BASE)
            .and_then(|at| self.memory.0.get(at as usize..)?.get(..len));
        bytes.map_or_else(|| fail("out of range"), |bytes| Ok(bytes.to_vec()))
    }

    fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
        Err(TypedFailure::write_failed(address, "read only"))
    }
}

/// A GameObject with a Transform and one more component.
struct Scene {
    memory: UnityMemory,
    object: u64,
    transform: u64,
    native: u64,
    behaviour: u64,
    mono: u64,
    renderer: u64,
}

impl Scene {
    /// The component has the class that `class` picks, and this byte for its state.
    fn new(state: u8, class: impl FnOnce(&mut UnityMemory, [u64; 3]) -> u64) -> Self {
        let mut memory = UnityMemory::new();
        let classes = memory.engine_classes();
        let class = class(&mut memory, classes);
        let [behaviour, mono, renderer] = classes;
        // A name is read with up to 64 bytes, which must not be those of a native object.
        memory.allocate(0x80);
        let object = memory.allocate(0x80);
        let parent = memory.word(renderer + 0x58);
        let transform_class = memory.class("UnityEngine", "Transform", parent);
        memory.allocate(0x80);
        let transform = memory.component(object, transform_class, 0);
        let native = memory.component(object, class, state);
        memory.transforms(&[(transform, object, -1)]);
        let components = memory.allocate(0x20);
        memory.pointer(components + 8, transform);
        memory.pointer(components + 0x18, native);
        memory.pointer(object + 0x20, components);
        memory.put(object + 0x30, &2u32.to_le_bytes());
        memory.put(object + 0x46, &[1, 0xff]);
        memory.pointer(object + 0x50, object + 0x60);
        memory.put(object + 0x60, b"Same\0");
        // The same goes for what follows its own name.
        memory.allocate(0x80);
        Self {
            memory,
            object,
            transform,
            native,
            behaviour,
            mono,
            renderer,
        }
    }

    fn script(state: u8) -> Self {
        Self::new(state, |memory, [_, mono, _]| {
            memory.class("Game", "Script", mono)
        })
    }

    fn class(&self) -> u64 {
        let handle = self.memory.word(self.native + 0x18);
        self.memory.word(self.memory.word(handle))
    }

    fn report(self) -> Value {
        self.report_without(0..0)
    }

    #[track_caller]
    fn report_without(self, hole: Range<u64>) -> Value {
        let target = Target {
            memory: self.memory,
            hole,
        };
        let report = inspect_game_object(&target, self.object);
        assert_eq!(report["ok"], true, "{report}");
        // The state that a Behaviour would have is never read from a Transform.
        let transform = &report["components"][0];
        assert_eq!(transform["transform"], true, "{report}");
        assert_eq!(transform["managed_type"]["name"], "Transform");
        assert_no_state(transform);
        report
    }
}

#[track_caller]
fn assert_no_state(component: &Value) {
    assert!(component.get("enabled").is_none(), "{component}");
    assert!(component.get("enabled_error").is_none(), "{component}");
}

/// Asserts that `report` is `good` but for one property at `path`, which is now its error.
#[track_caller]
fn assert_only_failed(report: &Value, good: &Value, path: &str, name: &str) -> Value {
    let mut wanted = good.clone();
    let failed = format!("{name}_error");
    let error = report.pointer(path).unwrap()[&failed].clone();
    assert!(error.is_object(), "{report}");
    let part = wanted.pointer_mut(path).unwrap().as_object_mut().unwrap();
    assert!(part.remove(name).is_some(), "{good}");
    part.insert(failed, error.clone());
    assert_eq!(report, &wanted);
    error
}

fn hex(address: u64) -> Value {
    json!(format!("0x{address:x}"))
}

#[test]
fn instance_ids_are_signed() {
    for id in [0, 1, 4242, i32::MAX, -1, -70000, i32::MIN] {
        let mut scene = Scene::script(1);
        for (at, id) in [
            (scene.object, id),
            (scene.transform, id.wrapping_add(1)),
            (scene.native, id.wrapping_sub(1)),
        ] {
            scene.memory.put(at + 8, &id.to_le_bytes());
            // The flags after it are no part of it.
            scene.memory.put(at + 0xc, &0xffe0_0000u32.to_le_bytes());
        }
        let report = scene.report();
        assert_eq!(report["instance_id"], id);
        let components = &report["components"];
        assert_eq!(components[0]["instance_id"], id.wrapping_add(1));
        assert_eq!(components[1]["instance_id"], id.wrapping_sub(1));
    }
}

#[test]
fn an_unreadable_instance_id_leaves_the_rest() {
    let good = Scene::script(1).report();
    for (index, path) in ["", "/components/0", "/components/1"].iter().enumerate() {
        let scene = Scene::script(1);
        let at = [scene.object, scene.transform, scene.native][index] + 8;
        let report = scene.report_without(at..at + 4);
        let error = assert_only_failed(&report, &good, path, "instance_id");
        assert_eq!(error["stage"], "instance_id");
        assert_eq!(error["address"], hex(at));
        assert_eq!(error["error"]["code"], "ReadFailed");
    }
}

#[test]
fn a_behaviour_has_its_own_enabled_state() {
    for (state, enabled) in [(0, false), (1, true)] {
        for depth in [0, 1, 2, 12] {
            let mut scene = Scene::new(state, |memory, [behaviour, mono, _]| match depth {
                0 => behaviour,
                1 => mono,
                _ => (2..=depth).fold(mono, |parent, _| memory.class("Game", "Script", parent)),
            });
            // That of the GameObject is another.
            scene.memory.put(scene.object + 0x46, &[0]);
            let report = scene.report();
            assert_eq!(report["active_self"], false);
            let component = &report["components"][1];
            assert_eq!(component["enabled"], enabled, "{component}");
            assert!(component.get("enabled_error").is_none(), "{component}");
        }
    }
}

#[test]
fn a_composite_collider_is_always_enabled() {
    // Its native `GetEnabled` does not look at the state that other Behaviours have.
    for state in [0, 1, 7] {
        for (namespace, always) in [("UnityEngine", true), ("Game", false)] {
            let scene = Scene::new(state, |memory, [behaviour, ..]| {
                let collider = memory.class("UnityEngine", "Collider2D", behaviour);
                memory.class(namespace, "CompositeCollider2D", collider)
            });
            let report = scene.report();
            let component = &report["components"][1];
            let wanted = match state {
                _ if always => json!(true),
                7 => Value::Null,
                _ => json!(state == 1),
            };
            assert_eq!(component["enabled"], wanted, "{component}");
        }
    }
}

#[test]
fn an_obfuscated_class_is_a_behaviour_by_its_parents() {
    let long = "\u{e000}".repeat(100);
    for (name, readable) in [
        ("\u{e000}\u{200b}a", true),
        (long.as_str(), false),
        ("a\nb", false),
        ("", false),
    ] {
        for (state, enabled) in [(0, false), (1, true)] {
            let scene = Scene::new(state, |memory, [_, mono, _]| {
                let parent = memory.class("", name, mono);
                memory.class("", name, parent)
            });
            let report = scene.report();
            let component = &report["components"][1];
            assert_eq!(component["enabled"], enabled, "{component}");
            assert_eq!(component.get("managed_type").is_some(), readable);
            assert_eq!(component.get("managed_type_error").is_none(), readable);
        }
    }

    // The bytes of a name that are no text only make it another.
    let mut scene = Scene::script(1);
    let name = scene.memory.word(scene.class() + 0x10);
    scene.memory.put(name, &[0xff, 0xfe]);
    assert_eq!(scene.report()["components"][1]["enabled"], true);
}

#[test]
fn other_components_have_no_enabled_state() {
    type Pick = fn(&mut UnityMemory, [u64; 3]) -> u64;
    let picks: [Pick; 6] = [
        |_, [.., renderer]| renderer,
        |memory, [.., renderer]| memory.class("UnityEngine", "MeshRenderer", renderer),
        // Only the exact name and namespace count.
        |memory, [.., renderer]| memory.class("Game", "Behaviour", renderer),
        |memory, [.., renderer]| memory.class("", "Behaviour", renderer),
        |memory, [.., renderer]| memory.class("UnityEngine", "Behaviour2", renderer),
        |memory, [.., renderer]| memory.class("UnityEngine.UI", "Behaviour", renderer),
    ];
    for pick in picks {
        for state in [0, 1, 7] {
            let report = Scene::new(state, pick).report();
            assert!(report["components"][1]["managed_type"].is_object());
            assert_no_state(&report["components"][1]);
        }
    }

    // Nothing is known of one without a managed object.
    let mut scene = Scene::script(1);
    scene.memory.pointer(scene.native + 0x18, 0);
    let report = scene.report();
    assert!(report["components"][1].get("managed").is_none());
    assert_no_state(&report["components"][1]);
}

#[test]
fn a_bad_enabled_state_leaves_the_rest() {
    let good = Scene::script(1).report();
    assert_eq!(good["components"][1]["enabled"], true);
    for state in [2, 7, 0xff] {
        let scene = Scene::script(state);
        let at = scene.native + 0x28;
        let error = assert_only_failed(&scene.report(), &good, "/components/1", "enabled");
        assert_eq!(error["stage"], "behaviour_enabled");
        assert_eq!(error["address"], hex(at));
        assert_eq!(error["value"], state);
        assert_eq!(error["error"]["code"], "InvalidUnityBehaviour");
    }

    let scene = Scene::script(1);
    let at = scene.native + 0x28;
    let report = scene.report_without(at..at + 1);
    let error = assert_only_failed(&report, &good, "/components/1", "enabled");
    assert_eq!(error["stage"], "behaviour_enabled");
    assert_eq!(error["address"], hex(at));
    assert_eq!(error["error"]["code"], "ReadFailed");
    assert!(error.get("value").is_none(), "{error}");
}

#[test]
fn a_broken_chain_of_parents_is_an_error() {
    let good = Scene::script(1).report();
    let gone = BASE + 0x100_0000;
    for (parent, code) in [
        (gone, "ReadFailed"),
        (UNREADABLE, "InvalidManagedClass"),
        (gone + 4, "InvalidManagedClass"),
        (u64::MAX, "InvalidManagedClass"),
    ] {
        let mut scene = Scene::script(1);
        let class = scene.class();
        scene.memory.pointer(class + 0x58, parent);
        let error = assert_only_failed(&scene.report(), &good, "/components/1", "enabled");
        assert_eq!(error["stage"], "behaviour_class", "{error}");
        assert_eq!(error["error"]["code"], code, "{error}");
    }

    // A cycle, and more parents than are followed.
    let mut scene = Scene::script(1);
    let (class, mono) = (scene.class(), scene.mono);
    scene.memory.pointer(mono + 0x58, class);
    let error = assert_only_failed(&scene.report(), &good, "/components/1", "enabled");
    assert_eq!(error["address"], hex(class));
    assert_eq!(error["error"]["code"], "InvalidManagedClass");
    let scene = Scene::new(1, |memory, [_, mono, _]| {
        (0..64).fold(mono, |parent, _| memory.class("Game", "Script", parent))
    });
    let report = scene.report();
    let component = &report["components"][1];
    assert_eq!(component["enabled_error"]["stage"], "behaviour_class");
    assert!(component.get("enabled").is_none(), "{component}");

    // The parent pointer of the class and the name of a parent cannot be read.
    let scene = Scene::script(1);
    let parent = scene.class() + 0x58;
    let name = scene.memory.word(scene.behaviour + 0x10);
    for at in [parent, name] {
        let report = Scene::script(1).report_without(at..at + 8);
        let error = assert_only_failed(&report, &good, "/components/1", "enabled");
        assert_eq!(error["address"], hex(at));
        assert_eq!(error["error"]["code"], "ReadFailed");
    }

    // Without a class there is no answer either.
    let mut scene = Scene::script(1);
    let managed = scene.memory.word(scene.memory.word(scene.native + 0x18));
    scene.memory.pointer(managed, 0);
    let report = scene.report();
    let component = &report["components"][1];
    assert_eq!(component["enabled_error"]["stage"], "managed_class");
    assert_eq!(component["enabled_error"], component["managed_type_error"]);
}

#[test]
fn a_component_keeps_its_managed_object_and_type() {
    let scene = Scene::script(0);
    let handle = scene.memory.word(scene.native + 0x18);
    let (native, managed) = (scene.native, scene.memory.word(handle));
    let renderer = scene.renderer;
    assert_ne!(scene.class(), renderer);
    assert_eq!(
        scene.report()["components"][1],
        json!({
            "index": 1,
            "native": hex(native),
            "instance_id": 0,
            "transform": false,
            "managed_handle": hex(handle),
            "managed": hex(managed),
            "managed_type": {"name": "Script", "namespace": "Game"},
            "enabled": false,
        })
    );
}
