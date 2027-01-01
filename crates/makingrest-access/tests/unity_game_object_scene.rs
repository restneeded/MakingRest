#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::unity::inspect_game_object;
use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::ops::Range;
use unity_memory::*;

/// Memory that fails any read of `hole`, and any that goes over the end of a page when `paged`.
struct Target {
    memory: UnityMemory,
    hole: Range<u64>,
    paged: bool,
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
        let Some(end) = address.checked_add(len as u64) else {
            return fail("overflow");
        };
        if address < self.hole.end && self.hole.start < end {
            return fail("a hole");
        }
        if self.paged && len > 0 && address / 0x1000 != (end - 1) / 0x1000 {
            return fail("two pages");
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

/// The places of a hierarchy of a root, its child and the child of that.
struct Tree {
    natives: [u64; 3],
    objects: [u64; 3],
}

/// Adds such a hierarchy. All of its GameObjects have the name `Same`.
fn tree(memory: &mut UnityMemory) -> Tree {
    let natives = [0; 3].map(|_| memory.allocate(0xb0));
    let objects = [0; 3].map(|_| memory.allocate(0x80));
    for (native, object) in natives.into_iter().zip(objects) {
        let components = memory.allocate(0x10);
        memory.pointer(components + 8, native);
        memory.pointer(object + 0x20, components);
        memory.put(object + 0x30, &1u32.to_le_bytes());
        memory.put(object + 0x46, &[1, 0xff]);
        memory.pointer(object + 0x50, object + 0x60);
        memory.put(object + 0x60, b"Same\0");
    }
    memory.transforms(&[
        (natives[0], objects[0], -1),
        (natives[1], objects[1], 0),
        (natives[2], objects[2], 1),
    ]);
    // Names are read with what follows them.
    memory.allocate(0x80);
    Tree { natives, objects }
}

/// A [`Tree`] of which the root has a scene at `offset`, and the address of that.
fn in_scene(offset: u64) -> (UnityMemory, Tree, u64) {
    let mut memory = UnityMemory::new();
    let tree = tree(&mut memory);
    let scene = memory.unity_scene(77, "Main", "Assets/Main.unity", 0, 2);
    memory.pointer(tree.natives[0] + offset, scene);
    (memory, tree, scene)
}

fn main_scene() -> Value {
    json!({
        "handle": 77,
        "name": "Main",
        "path": "Assets/Main.unity",
        "build_index": 0,
        "loading_state": 2,
        "loaded": true,
    })
}

/// The report of a GameObject, after asserting that its scene is all that can be unknown.
#[track_caller]
fn report(target: &Target, object: u64) -> Value {
    let report = inspect_game_object(target, object);
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["name"], "Same", "{report}");
    assert!(
        report["scene"].is_object() != report["scene_error"].is_object(),
        "{report}"
    );
    report
}

fn whole(memory: UnityMemory) -> Target {
    Target {
        memory,
        hole: 0..0,
        paged: false,
    }
}

#[track_caller]
fn scene(memory: UnityMemory, object: u64) -> Value {
    let report = report(&whole(memory), object);
    assert!(report["scene"].is_object(), "{report}");
    report["scene"].clone()
}

#[track_caller]
fn error(memory: UnityMemory, object: u64) -> Value {
    let report = report(&whole(memory), object);
    assert_eq!(report["active_in_hierarchy"], true, "{report}");
    assert!(report["scene_error"].is_object(), "{report}");
    report["scene_error"].clone()
}

fn hex(address: u64) -> Value {
    json!(format!("0x{address:x}"))
}

#[test]
fn every_object_of_a_hierarchy_has_the_scene_of_its_root() {
    for offset in [0x88, 0xa0] {
        for index in 0..3 {
            let (mut memory, tree, _) = in_scene(offset);
            // What a child has there is not looked at.
            let other = memory.unity_scene(78, "Other", "", 1, 2);
            memory.pointer(tree.natives[2] + 0x88, other);
            memory.pointer(tree.natives[2] + 0xa0, UNREADABLE);
            assert_eq!(scene(memory, tree.objects[index]), main_scene());
        }
    }
}

#[test]
fn objects_of_the_same_name_are_told_apart_by_their_scenes() {
    let (mut memory, first, _) = in_scene(0x88);
    let second = tree(&mut memory);
    let kept = memory.unity_scene(-12, "DontDestroyOnLoad", "", -1, 2);
    memory.pointer(second.natives[0] + 0x88, kept);
    let target = whole(memory);
    assert_eq!(report(&target, first.objects[1])["scene"], main_scene());
    // Nothing lists the scenes here, and the second is one that Unity does not list either.
    assert_eq!(
        report(&target, second.objects[1])["scene"],
        json!({
            "handle": -12,
            "name": "DontDestroyOnLoad",
            "path": "",
            "build_index": -1,
            "loading_state": 2,
            "loaded": true,
        })
    );
}

#[test]
fn a_scene_has_its_raw_loading_state() {
    for state in [0i32, 1, 2, 3, 99, -1] {
        let (mut memory, tree, at) = in_scene(0x88);
        memory.put(at + 0x9c, &state.to_le_bytes());
        let scene = scene(memory, tree.objects[1]);
        assert_eq!(scene["loading_state"], state);
        assert_eq!(scene["loaded"], state == 2);
    }
}

#[test]
fn a_scene_has_inline_and_separate_unicode_names() {
    let names = [
        String::new(),
        "x".repeat(31),
        "x".repeat(32),
        "x".repeat(4096),
        "\u{6226}\u{95d8}".into(),
        "\u{6226}\u{95d8}\u{1f600}".repeat(20),
    ];
    for name in &names {
        for path in &names {
            let (mut memory, tree, at) = in_scene(0xa0);
            memory.native_string(at + 0x38, name);
            memory.native_string(at + 0x10, path);
            let scene = scene(memory, tree.objects[1]);
            assert_eq!(scene["name"], **name);
            assert_eq!(scene["path"], **path);
        }
    }
}

#[test]
fn a_name_and_a_scene_can_be_on_two_pages() {
    let (mut memory, tree, _) = in_scene(0x88);
    let page = memory.allocate_page(0x3000);
    // The end of the first page is between two fields of the scene.
    let at = page + 0x1000 - 0x38;
    let original = memory.unity_scene(77, "Main", "Assets/Main.unity", 0, 2) - BASE;
    let bytes = memory.0[original as usize..][..0xa0].to_vec();
    memory.put(at, &bytes);
    let name = "\u{6226}".repeat(20);
    let text = page + 0x2000 - 31;
    memory.put(text, name.as_bytes());
    memory.pointer(at + 0x38, text);
    memory.pointer(at + 0x48, name.len() as u64);
    memory.put(at + 0x57, &[0x40]);
    memory.pointer(tree.natives[0] + 0x88, at);
    let mut target = Target {
        memory,
        hole: 0..0,
        paged: true,
    };
    let mut wanted = main_scene();
    wanted["name"] = json!(name);
    let found = report(&target, tree.objects[1]);
    assert_eq!(found["scene"], wanted, "{found}");

    // A text whose second page is missing is no shorter name.
    target.hole = page + 0x2000..page + 0x3000;
    let error = report(&target, tree.objects[1])["scene_error"].clone();
    assert_eq!(error["stage"], "scene_name", "{error}");
    assert_eq!(error["error"]["code"], "ReadFailed");
    assert_eq!(error["address"], hex(text));
    assert_eq!(error["handle"], 77);
    assert_eq!(error["loaded"], true);
    assert!(error.get("name").is_none(), "{error}");
}

#[test]
fn a_root_without_one_valid_scene_is_an_error() {
    // Both pointers are null, or lead to no scene.
    let junk = BASE + 0x3000;
    let gone = BASE + 0x100_0000;
    for (first, second, code) in [
        (0, 0, "NullUnityScene"),
        (junk, 0, "InvalidUnityScene"),
        (0, junk, "InvalidUnityScene"),
        (UNREADABLE, gone, "InvalidUnityScene"),
        (junk + 4, u64::MAX, "InvalidUnityScene"),
    ] {
        let (mut memory, tree, _) = in_scene(0x88);
        memory.pointer(tree.natives[0] + 0x88, first);
        memory.pointer(tree.natives[0] + 0xa0, second);
        let error = error(memory, tree.objects[2]);
        assert_eq!(error["stage"], "scene_pointer", "{error}");
        assert_eq!(error["error"]["code"], code, "{error}");
        assert_eq!(error["address"], hex(tree.natives[0]));
        assert_eq!(error["candidates"].as_array().unwrap().len(), 2, "{error}");
        assert!(error.get("handle").is_none(), "{error}");
    }

    // One that is no scene does not hide the other.
    for (offset, other) in [(0x88, 0xa0), (0xa0, 0x88)] {
        for value in [junk, gone, UNREADABLE, junk + 4] {
            let (mut memory, tree, at) = in_scene(offset);
            memory.pointer(tree.natives[0] + other, value);
            assert_eq!(scene(memory, tree.objects[2]), main_scene());

            let (mut memory, tree, _) = in_scene(offset);
            memory.pointer(tree.natives[0] + other, at);
            assert_eq!(scene(memory, tree.objects[2]), main_scene());
        }
    }
}

#[test]
fn two_scenes_of_one_root_are_ambiguous() {
    for bad in [false, true] {
        let (mut memory, tree, first) = in_scene(0x88);
        let second = memory.unity_scene(78, "Other", "", 1, 0);
        memory.pointer(tree.natives[0] + 0xa0, second);
        if bad {
            // Neither is complete, and nothing makes one better.
            for at in [first, second] {
                memory.put(at + 0x57, &[0x3f]);
            }
        }
        let error = error(memory, tree.objects[1]);
        assert_eq!(error["error"]["code"], "AmbiguousUnityScene", "{error}");
        let candidates = error["candidates"].as_array().unwrap();
        for (candidate, (offset, handle, loaded)) in candidates
            .iter()
            .zip([("0x88", 77, true), ("0xa0", 78, false)])
        {
            assert_eq!(candidate["offset"], offset, "{error}");
            assert_eq!(candidate["handle"], handle, "{error}");
            assert_eq!(candidate["loaded"], loaded, "{error}");
        }
    }

    // A complete scene is preferred to one that is not.
    let (mut memory, tree, _) = in_scene(0x88);
    let second = memory.unity_scene(78, "Other", "", 1, 0);
    memory.put(second + 0x57, &[0x3f]);
    memory.pointer(tree.natives[0] + 0xa0, second);
    assert_eq!(scene(memory, tree.objects[1]), main_scene());
}

/// Asserts that `error` has the fields of the scene but for these.
#[track_caller]
fn assert_kept(error: &Value, failed: &[&str]) {
    for (name, value) in main_scene().as_object().unwrap() {
        let wanted = (!failed.contains(&name.as_str())).then_some(value);
        assert_eq!(error.get(name), wanted, "{name}: {error}");
    }
}

#[test]
fn a_bad_field_leaves_the_others_of_its_scene() {
    let gone = BASE + 0x100_0000;
    let heap = |text: u64, length: u64| {
        let mut bytes = vec![0; 0x20];
        bytes[..8].copy_from_slice(&text.to_le_bytes());
        bytes[0x10..0x18].copy_from_slice(&length.to_le_bytes());
        bytes[0x1f] = 0x40;
        bytes
    };
    let inline = |text: &[u8]| {
        let mut bytes = vec![0; 0x20];
        bytes[..text.len()].copy_from_slice(text);
        bytes[0x1f] = 0x1f - text.len() as u8;
        bytes
    };
    let string = "InvalidUnityString";
    let mut cases = vec![
        (0x8, vec![0; 4], "handle", "InvalidUnityScene"),
        (
            0x98,
            (-2i32).to_le_bytes().to_vec(),
            "build_index",
            "InvalidUnityScene",
        ),
        (
            0x98,
            i32::MAX.to_le_bytes().to_vec(),
            "build_index",
            "InvalidUnityScene",
        ),
    ];
    for (at, name) in [(0x10, "path"), (0x38, "name")] {
        cases.extend([
            (at + 0x1f, vec![0x20], name, string),
            (at, inline(&[0xff]), name, string),
            (at, inline(b"a\n"), name, string),
            (at, heap(BASE, 4097), name, string),
            (at, heap(0, 1), name, string),
            (at, heap(gone, 40), name, "ReadFailed"),
        ]);
    }
    for (at, bytes, name, code) in cases {
        let (mut memory, tree, scene) = in_scene(0x88);
        memory.put(scene + at, &bytes);
        let error = error(memory, tree.objects[1]);
        assert_eq!(error["stage"], format!("scene_{name}"), "{error}");
        assert_eq!(error["error"]["code"], code, "{error}");
        assert_eq!(error["scene"], hex(scene));
        assert_eq!(error["offset"], "0x88");
        assert!(error.get("more_errors").is_none(), "{error}");
        assert_kept(&error, &[name]);
    }

    // Without both texts there are still the numbers.
    let (mut memory, tree, scene) = in_scene(0xa0);
    memory.put(scene + 0x10, &heap(gone, 40));
    memory.put(scene + 0x38, &heap(gone, 40));
    let error = error(memory, tree.objects[1]);
    assert_eq!(error["stage"], "scene_name", "{error}");
    assert_eq!(error["more_errors"][0]["stage"], "scene_path", "{error}");
    assert_kept(&error, &["name", "path"]);
}

#[test]
fn an_unreadable_field_leaves_the_others_of_its_scene() {
    for (at, len, name) in [
        (0x8, 4, "handle"),
        (0x10, 0x20, "path"),
        (0x38, 0x20, "name"),
        (0x98, 4, "build_index"),
        (0x9c, 4, "loading_state"),
    ] {
        let (memory, tree, scene) = in_scene(0x88);
        let target = Target {
            memory,
            hole: scene + at..scene + at + len,
            paged: false,
        };
        let error = report(&target, tree.objects[1])["scene_error"].clone();
        assert_eq!(error["stage"], format!("scene_{name}"), "{error}");
        assert_eq!(error["error"]["code"], "ReadFailed", "{error}");
        assert_eq!(error["address"], hex(scene + at));
        match name {
            "loading_state" => assert_kept(&error, &[name, "loaded"]),
            _ => assert_kept(&error, &[name]),
        }
    }
    // What is between the fields does not matter.
    let (memory, tree, scene) = in_scene(0x88);
    let target = Target {
        memory,
        hole: scene + 0x60..scene + 0x90,
        paged: false,
    };
    assert_eq!(report(&target, tree.objects[1])["scene"], main_scene());
}

#[test]
fn a_broken_way_to_the_root_is_an_error() {
    // The first Transform is another, null, or of another hierarchy.
    for broken in 0..3 {
        let (mut memory, tree, _) = in_scene(0x88);
        let pointers = memory.word(memory.word(tree.natives[1] + 0x28) + 0x30);
        match broken {
            0 => memory.pointer(pointers, tree.natives[2]),
            1 => memory.pointer(pointers, 0),
            _ => memory.pointer(tree.natives[0] + 0x28, HIERARCHY),
        }
        let report = report(&whole(memory), tree.objects[2]);
        let error = &report["scene_error"];
        assert_eq!(error["stage"], "scene_root", "{error}");
        assert_eq!(error["error"]["code"], "InvalidUnityHierarchy", "{error}");
    }

    // The object has no Transform of its own.
    let (mut memory, tree, _) = in_scene(0x88);
    memory.pointer(tree.natives[2] + 0x20, tree.objects[1]);
    let found = report(&whole(memory), tree.objects[2]);
    let error = &found["scene_error"];
    assert_eq!(error["stage"], "scene_transform", "{error}");
    assert_eq!(error["error"]["code"], "UnityTransformMismatch");

    let (mut memory, tree, _) = in_scene(0x88);
    memory.put(tree.natives[2] + 0x30, &9i32.to_le_bytes());
    let found = report(&whole(memory), tree.objects[2]);
    let error = &found["scene_error"];
    assert_eq!(error["stage"], "scene_transform", "{error}");
    assert_eq!(error["error"]["code"], "MissingUnityTransform");
    assert_eq!(error["cause"]["stage"], "hierarchy_header");
}

#[test]
fn an_unreadable_property_leaves_the_scene() {
    for (start, end, error) in [
        (0x40, 0x44, "layer_error"),
        (0x44, 0x46, "tag_error"),
        (0x46, 0x47, "active_error"),
    ] {
        let (memory, tree, _) = in_scene(0x88);
        let object = tree.objects[1];
        let target = Target {
            memory,
            hole: object + start..object + end,
            paged: false,
        };
        let report = report(&target, object);
        assert!(report[error].is_object(), "{report}");
        assert_eq!(report["scene"], main_scene());
    }
}
