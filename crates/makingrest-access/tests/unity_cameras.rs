//! Which Camera is the main one, and the report of all Cameras.

#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::unity::{
    CameraQuery, GameObjectManager, MAX_CAMERAS, inspect_cameras, inspect_managed_object,
};
use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use unity_memory::*;

/// Memory that fails any read of `hole`. Each read at `watched` up to the `changes`th one makes all
/// after it see the other of the `states`.
struct Target<'a> {
    states: [&'a UnityMemory; 2],
    hole: Range<u64>,
    watched: u64,
    changes: usize,
    seen: AtomicUsize,
}

impl<'a> Target<'a> {
    fn new(memory: &'a UnityMemory, hole: Range<u64>) -> Self {
        Self {
            states: [memory; 2],
            hole,
            watched: 0,
            changes: 0,
            seen: AtomicUsize::new(0),
        }
    }

    fn changing(states: [&'a UnityMemory; 2], watched: u64, changes: usize) -> Self {
        Self {
            states,
            watched,
            changes,
            ..Self::new(states[0], 0..0)
        }
    }
}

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
        let seen = self.seen.load(Ordering::Relaxed);
        if address == self.watched && seen < self.changes {
            self.seen.store(seen + 1, Ordering::Relaxed);
        }
        let hole = &self.hole;
        address
            .checked_sub(BASE)
            .filter(|_| address >= hole.end || hole.start >= address + len as u64)
            .and_then(|at| self.states[seen % 2].0.get(at as usize..)?.get(..len))
            .map(<[u8]>::to_vec)
            .ok_or_else(|| TypedFailure::read_failed(address, len, "not readable"))
    }

    fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
        Err(TypedFailure::write_failed(address, "read only"))
    }
}

/// Three Cameras `first`, `second` and `third` of one version, each of its own GameObject with the tag
/// `MainCamera`, in this order in Unity's list. Those of `UnityMemory::cameras` are there too.
#[derive(Clone)]
struct Scene {
    memory: Memory,
    /// The global that has the map of all objects.
    objects: u64,
    /// The GameObject and the Camera.
    cameras: [[u64; 2]; 3],
    others: Vec<u64>,
    list: u64,
}

struct Memory(UnityMemory);

impl Clone for Memory {
    fn clone(&self) -> Self {
        Self(UnityMemory(self.0.0.clone()))
    }
}

const IDS: [i32; 3] = [700, -700, 500];

impl Scene {
    fn new(version: usize) -> Self {
        let mut memory = UnityMemory::new();
        memory.scene();
        let others = memory.cameras();
        let objects = memory.objects_global();
        let like = others[version * 2];
        let cameras = IDS.map(|id| memory.camera_object(like, version, objects, id, 5));
        let table = memory.word(cameras[0][0]);
        memory.pointer(ENTRY_OBJECT, table);
        let list = memory.tagged(&cameras.map(|[object, _]| object));
        let memory = Memory(memory);
        Self {
            memory,
            objects,
            cameras,
            others,
            list,
        }
    }

    fn put(&mut self, address: u64, bytes: &[u8]) {
        self.memory.0.put(address, bytes);
    }

    fn pointer(&mut self, address: u64, value: u64) {
        self.memory.0.pointer(address, value);
    }

    fn word(&self, address: u64) -> u64 {
        self.memory.0.word(address)
    }

    /// Makes the list of the tag these of the three.
    fn tagged(&mut self, which: &[usize]) {
        let objects: Vec<_> = which.iter().map(|index| self.cameras[*index][0]).collect();
        self.list = self.memory.0.tagged(&objects);
    }

    fn disable(&mut self, index: usize) {
        self.put(self.cameras[index][1] + 0x28, &[0]);
    }

    /// What Unity leaves of a GameObject that is made inactive.
    fn deactivate(&mut self, index: usize) {
        let object = self.cameras[index][0];
        self.put(object + 0x46, &[0, 0]);
        self.put(object + 0x58, &[0; 0x10]);
    }

    fn follow(&self, at: u64) -> u64 {
        (at + 5).wrapping_add_signed((self.word(at + 1) as i32).into())
    }

    fn bucket(&self, id: i32) -> u64 {
        let map = self.word(self.objects);
        let buckets = self.word(map);
        (0..=u64::from(self.word(map + 8) as u32 / 8))
            .map(|index| buckets + index * 0x18)
            .find(|at| self.word(*at) as u32 != u32::MAX && self.word(at + 8) as i32 == id)
            .unwrap()
    }

    fn target(&self) -> Target<'_> {
        Target::new(&self.memory.0, 0..0)
    }

    fn camera(&self, target: &Target, index: usize) -> Value {
        let managed = self.memory.0.managed_of(self.cameras[index][1]);
        let report = inspect_managed_object(target, managed);
        assert_eq!(report.get("camera_error"), None, "{report}");
        assert_eq!(report.get("camera_target_error"), None, "{report}");
        // The role is that of the GameObject, whatever Unity selects.
        let tag = self.word(self.cameras[index][0] + 0x44) as u16;
        assert_eq!(report["camera"]["main_camera_tag"], tag == 5);
        report
    }

    /// Checks which of the three is the main one, as each Camera and the report of all have it.
    #[track_caller]
    fn check_main(&self, wanted: Option<usize>) {
        let target = self.target();
        for index in 0..3 {
            let report = self.camera(&target, index);
            assert_eq!(report.get("camera_main_error"), None, "{report}");
            assert_eq!(report["camera"]["main"], wanted == Some(index), "{index}");
        }
        let all = self.all(&target);
        let main = wanted.map(|index| {
            let native = self.cameras[index][1];
            json!({"address": format!("0x{native:x}"), "instance_id": IDS[index]})
        });
        assert_eq!(all["main"], json!(main));
        assert_eq!(all.get("main_error"), None);
        assert_eq!(all["cameras"].as_array().unwrap().len(), 7);
        for camera in all["cameras"].as_array().unwrap() {
            let is_main = main.as_ref().map(|main| &main["address"]) == Some(&camera["native"]);
            assert_eq!(camera["camera"]["main"], is_main, "{camera}");
        }
    }

    /// Checks that no Camera is said to be the main one or not, and that this is the only error.
    #[track_caller]
    fn check_main_error(&self, target: &Target, stage: &str, address: u64, code: &str) {
        let report = self.camera(target, 2);
        assert_eq!(report["camera"].get("main"), None, "{report}");
        assert_eq!(report["camera"]["near"], json!(0.3f32));
        let error = &report["camera_main_error"];
        assert_eq!(error["stage"], stage, "{error}");
        assert_eq!(error["address"], format!("0x{address:x}"), "{error}");
        assert_eq!(error["error"]["code"], code, "{error}");
    }

    fn all(&self, target: &Target) -> Value {
        let report = self.query(target, MAX_CAMERAS);
        assert_eq!(report["ok"], true, "{report}");
        report
    }

    fn query(&self, target: &Target, limit: usize) -> Value {
        let manager = GameObjectManager::At(GOM);
        inspect_cameras(target, &CameraQuery { manager, limit }).unwrap()
    }
}

#[test]
fn the_first_enabled_camera_of_the_list_is_the_main_one() {
    for version in 0..2 {
        let mut scene = Scene::new(version);
        // Three GameObjects have the same tag.
        scene.check_main(Some(0));
        scene.tagged(&[1, 2, 0]);
        scene.check_main(Some(1));
        scene.disable(1);
        scene.check_main(Some(2));
        scene.disable(2);
        scene.check_main(Some(0));
        scene.disable(0);
        scene.check_main(None);
        scene.tagged(&[]);
        scene.check_main(None);
    }
}

#[test]
fn an_inactive_game_object_before_it_does_not_count() {
    let mut scene = Scene::new(0);
    scene.deactivate(0);
    scene.tagged(&[1, 2]);
    scene.check_main(Some(1));
    // One of which only the node is not removed yet.
    for state in [[0, 1], [1, 0], [0, 0xff]] {
        let mut scene = Scene::new(0);
        scene.put(scene.cameras[0][0] + 0x46, &state);
        scene.check_main(Some(1));
    }
    // Unity has not computed this one's state again yet.
    let mut scene = Scene::new(0);
    scene.put(scene.cameras[0][0] + 0x46, &[1, 0xff]);
    scene.check_main(Some(0));
}

#[test]
fn only_the_first_camera_of_a_game_object_counts() {
    let mut scene = Scene::new(0);
    let [object, camera] = scene.cameras[0];
    let second = scene.others[1];
    scene.pointer(second + 0x20, object);
    let old = scene.word(object + 0x20);
    let components = scene.memory.0.allocate(0x230);
    for (index, kind, native) in [
        (0, CAMERA_INDEX - 1, scene.word(old + 8)),
        (1, CAMERA_INDEX + 1, scene.word(old + 8)),
        (2, CAMERA_INDEX, camera),
        (3, CAMERA_INDEX, second),
    ] {
        scene.put(components + index * 0x10, &kind.to_le_bytes());
        scene.pointer(components + index * 0x10 + 8, native);
    }
    scene.pointer(object + 0x20, components);
    scene.put(object + 0x30, &4u32.to_le_bytes());
    scene.check_main(Some(0));
    // The second is enabled, but Unity goes on to the next GameObject.
    scene.disable(0);
    scene.check_main(Some(1));
    // So it does without any Camera, or with an entry that is null.
    scene.pointer(components + 0x28, 0);
    assert_eq!(
        scene.query(&scene.target(), 1)["main"]["instance_id"],
        IDS[1]
    );
    scene.put(object + 0x30, &2u32.to_le_bytes());
    assert_eq!(
        scene.query(&scene.target(), 1)["main"]["instance_id"],
        IDS[1]
    );
    scene.put(object + 0x30, &0u32.to_le_bytes());
    assert_eq!(
        scene.query(&scene.target(), 1)["main"]["instance_id"],
        IDS[1]
    );
}

#[test]
fn a_tag_is_found_where_a_full_map_has_it() {
    let mut scene = Scene::new(0);
    let old = scene.word(GOM);
    let list = scene.word(old + 0x10);
    let buckets = scene.memory.0.allocate(8 * 0x18);
    scene.pointer(GOM, buckets);
    scene.put(GOM + 8, &56u32.to_le_bytes());
    // Other tags, and one that was removed, are where it would be first.
    let hash = MAIN_TAG_HASH & !3;
    let first = u64::from(hash) / 8 % 8;
    let places = [0, 1, 3, 6].map(|step| buckets + (first + step) % 8 * 0x18);
    for bucket in 0..8 {
        scene.put(buckets + bucket * 0x18, &u32::MAX.to_le_bytes());
    }
    for (at, hash, tag, list) in [
        (places[0], hash, 6, 0x10),
        (places[1], u32::MAX - 1, 5, 0x10),
        (places[2], hash ^ 8, 7, 0x10),
        (places[3], hash, 5, list),
    ] {
        scene.put(at, &hash.to_le_bytes());
        scene.put(at + 8, &i32::to_le_bytes(tag));
        scene.pointer(at + 0x10, list);
    }
    scene.check_main(Some(0));
    // The tag had GameObjects once, but there is no list.
    scene.pointer(places[3] + 0x10, 0);
    scene.check_main(None);
    scene.put(places[3], &u32::MAX.to_le_bytes());
    scene.check_main(None);
    for (at, bytes) in [(GOM, [0x11, 0, 0, 0]), (GOM + 8, [7, 0, 0, 0])] {
        let mut scene = scene.clone();
        scene.pointer(GOM, if at == GOM { 0 } else { buckets });
        scene.put(at, &bytes);
        let stage = "camera_main_tags";
        scene.check_main_error(&scene.target(), stage, GOM, "InvalidUnityCamera");
    }
}

#[test]
fn a_list_that_does_not_hold_has_no_main_camera() {
    const CODE: &str = "InvalidUnityCamera";
    const LIST: &str = "camera_main_list";
    let mut whole = Scene::new(0);
    // All have to be read.
    for index in 0..3 {
        whole.disable(index);
    }
    let node = |index: usize| whole.cameras[index][0] + 0x58;
    let list = whole.list;
    for (at, value, address) in [
        // It ends in the middle, or leads to what is no address.
        (node(1) + 8, 0, node(1) + 8),
        (node(2) + 8, 0x11, node(2) + 8),
        (list + 8, 0, list + 8),
        // A cycle, and a node that is left out.
        (node(2) + 8, node(0), node(0)),
        (node(1) + 8, node(1), node(1)),
        (node(0) + 8, node(2), node(2)),
        (node(1) + 8, list, list),
        (list + 8, list, list),
        // The entry of another GameObject.
        (node(1) + 0x10, whole.cameras[0][0], node(1) + 0x10),
        (node(1) + 0x10, 0, node(1) + 0x10),
    ] {
        let mut scene = whole.clone();
        scene.pointer(at, value);
        scene.check_main_error(&scene.target(), LIST, address, CODE);
    }
    let mut scene = whole.clone();
    scene.pointer(scene.word(GOM) + 0x10, 0x11);
    scene.check_main_error(&scene.target(), LIST, 0x11, CODE);
    let mut scene = whole.clone();
    scene.put(scene.cameras[1][0] + 0x44, &6u16.to_le_bytes());
    let address = scene.cameras[1][0] + 0x44;
    scene.check_main_error(&scene.target(), LIST, address, CODE);
    // What is after the main one is not needed.
    let mut scene = Scene::new(0);
    scene.pointer(node(0) + 8, 0);
    scene.check_main(Some(0));
}

#[test]
fn a_list_has_at_most_1024_game_objects() {
    let mut scene = Scene::new(0);
    let mut objects = Vec::new();
    for _ in 0..1023 {
        let object = scene.memory.0.allocate(0x80);
        scene.put(object + 0x44, &[5, 0, 1, 1]);
        objects.push(object);
    }
    objects.push(scene.cameras[0][0]);
    scene.list = scene.memory.0.tagged(&objects);
    scene.check_main(Some(0));
    objects.insert(0, scene.cameras[1][0]);
    scene.disable(1);
    scene.list = scene.memory.0.tagged(&objects);
    let node = scene.cameras[0][0] + 0x58;
    let stage = "camera_main_list";
    scene.check_main_error(&scene.target(), stage, node, "InvalidUnityCamera");
}

#[test]
fn a_destroyed_or_wrong_camera_in_the_list_is_not_passed_over() {
    const CODE: &str = "InvalidUnityCamera";
    const STAGE: &str = "camera_main_component";
    let whole = Scene::new(0);
    let [object, camera] = whole.cameras[0];
    let entry = whole.word(object + 0x20) + 0x10;
    let transform = whole.word(entry - 8);
    for (at, value, address) in [
        // The virtual table of what was there is gone, or that of something else is there.
        (camera, 0, camera),
        (camera, whole.word(object), camera),
        (entry + 8, transform, transform),
        (entry + 8, 0x11, entry + 8),
        (camera + 0x20, whole.cameras[1][0], camera + 0x20),
        (object + 0x20, 0, object + 0x20),
    ] {
        let mut scene = whole.clone();
        scene.pointer(at, value);
        scene.check_main_error(&scene.target(), STAGE, address, CODE);
    }
    let mut scene = whole.clone();
    scene.put(object + 0x30, &257u32.to_le_bytes());
    scene.check_main_error(&scene.target(), STAGE, object + 0x30, CODE);
    for (hole, stage) in [
        (whole.list, "camera_main_list"),
        (object + 0x58, "camera_main_object"),
        (entry, STAGE),
        (camera, STAGE),
        (camera + 0x20, STAGE),
        (camera + 0x28, "behaviour_enabled"),
    ] {
        let target = Target::new(&whole.memory.0, hole..hole + 1);
        let error = &whole.camera(&target, 2)["camera_main_error"];
        assert_eq!(error["stage"], stage, "{error}");
        assert_eq!(error["error"]["code"], "ReadFailed", "{error}");
    }
    // An enabled state that cannot be is no reason to take the next.
    let mut scene = whole.clone();
    scene.put(camera + 0x28, &[7]);
    let report = scene.camera(&scene.target(), 2);
    assert_eq!(report["camera"].get("main"), None);
    assert_eq!(report["camera_main_error"]["stage"], "behaviour_enabled");
}

#[test]
fn a_list_that_changes_while_it_is_read_is_read_again() {
    let first = Scene::new(0);
    let mut second = first.clone();
    // The list stays where it is, and the first GameObject is no longer in it.
    let [gone, next] = [0, 1].map(|index| second.cameras[index][0] + 0x58);
    second.deactivate(0);
    second.pointer(second.list + 8, next);
    second.pointer(next, second.list);
    let states = [&first.memory.0, &second.memory.0];
    // Once from the first to the second, before or after the list leads to the first.
    for watched in [first.list, gone - 0x38] {
        let target = Target::changing(states, watched, 1);
        assert_eq!(first.camera_main(&target, 0), json!(false));
        let target = Target::changing(states, watched, 1);
        assert_eq!(first.camera_main(&target, 1), json!(true));
    }
    let target = Target::changing(states, first.list, usize::MAX);
    let report = inspect_managed_object(&target, first.memory.0.managed_of(first.cameras[1][1]));
    assert_eq!(report["camera"].get("main"), None, "{report}");
    let error = &report["camera_main_error"];
    assert_eq!(error["stage"], "camera_main_list", "{error}");
    assert_eq!(error["error"]["code"], "UnityCameraChanged", "{error}");
}

impl Scene {
    #[track_caller]
    fn camera_main(&self, target: &Target, index: usize) -> Value {
        let managed = self.memory.0.managed_of(self.cameras[index][1]);
        let report = inspect_managed_object(target, managed);
        assert_eq!(report.get("camera_main_error"), None, "{report}");
        report["camera"]["main"].clone()
    }
}

/// Changes each known byte of these functions, one at a time.
fn each_byte(
    scene: &mut Scene,
    functions: &[(u64, camera_code::Parts)],
    mut check: impl FnMut(&Scene, u64),
) {
    for (function, parts) in functions {
        for (start, text) in *parts {
            for at in *start..start + text.len() as u64 / 2 {
                let byte = scene.word(function + at) as u8;
                scene.put(function + at, &[!byte]);
                check(scene, *function);
                scene.put(function + at, &[byte]);
            }
        }
    }
}

#[test]
fn the_main_camera_needs_the_known_code_of_its_game_object() {
    for version in 0..2 {
        let mut scene = Scene::new(version);
        let table = scene.word(scene.cameras[2][0]);
        let awake = scene.word(table + 0x10);
        let update = scene.follow(awake + 0x2c);
        let functions = [
            (awake, camera_code::AWAKE),
            (update, camera_code::UPDATE_NODE),
        ];
        let stage = "camera_main_layout";
        each_byte(&mut scene, &functions, |scene, function| {
            let code = "UnsupportedUnityCamera";
            scene.check_main_error(&scene.target(), stage, function, code);
        });
        scene.check_main(Some(0));
        scene.pointer(GOM_POINTER, 0);
        let stage = "camera_main_manager";
        scene.check_main_error(&scene.target(), stage, GOM_POINTER, "InvalidUnityCamera");
    }
}

#[test]
fn all_cameras_are_reported_at_once_in_the_order_of_their_ids() {
    for version in 0..2 {
        let mut scene = Scene::new(version);
        scene.disable(1);
        scene.deactivate(2);
        scene.tagged(&[1, 0]);
        scene.put(scene.cameras[1][1] + 0x170, &75.0f32.to_le_bytes());
        // One without a managed object.
        scene.pointer(scene.cameras[2][1] + 0x18, 0);
        let all = scene.all(&scene.target());
        assert_eq!(all["order"], "instance_id");
        assert_eq!(all["camera_count"], 7);
        assert_eq!(all["truncated"], false);
        assert_eq!(all.get("object_error_count"), None, "{all}");
        let cameras = all["cameras"].as_array().unwrap();
        let ids: Vec<_> = cameras
            .iter()
            .map(|camera| &camera["instance_id"])
            .collect();
        assert_eq!(
            json!(ids),
            json!([-9000, -8006, -700, 500, 700, 8002, 8004])
        );
        let find = |index: usize| {
            let id = json!(IDS[index]);
            cameras.iter().find(|camera| camera["instance_id"] == id)
        };
        for (index, enabled, active) in [(0, true, true), (1, false, true), (2, true, false)] {
            let camera = find(index).unwrap();
            let [object, native] = scene.cameras[index];
            assert_eq!(camera["native"], format!("0x{native:x}"));
            assert_eq!(camera["enabled"], enabled);
            assert_eq!(camera["camera"]["main"], index == 0);
            assert_eq!(camera["camera"]["main_camera_tag"], true);
            let owner = &camera["game_object"];
            assert_eq!(owner["object"], format!("0x{object:x}"));
            assert_eq!(owner["name"], format!("Camera {}", IDS[index]));
            assert_eq!(owner["instance_id"], IDS[index] + 1);
            assert_eq!(owner["active_self"], active, "{owner}");
            assert_eq!(owner["active_in_hierarchy"], active, "{owner}");
            if index == 2 {
                assert_eq!(camera.get("managed"), None);
                continue;
            }
            // The same as what its own inspection has.
            let single = scene.camera(&scene.target(), index);
            assert_eq!(camera["camera"], single["camera"]);
            assert_eq!(camera["managed_type"]["name"], "Camera");
        }
        assert_eq!(find(1).unwrap()["camera"]["field_of_view"], 75.0);
        assert_eq!(scene.all(&scene.target()), all);
    }
}

#[test]
fn a_limit_leaves_out_cameras_but_not_the_main_one() {
    let scene = Scene::new(0);
    let all = scene.all(&scene.target());
    for limit in 1..=8 {
        let some = scene.query(&scene.target(), limit);
        assert_eq!(some["camera_count"], 7);
        assert_eq!(some["truncated"], limit < 7);
        assert_eq!(some["main"], all["main"]);
        let wanted = &all["cameras"].as_array().unwrap()[..limit.min(7)];
        assert_eq!(some["cameras"], json!(wanted));
    }
    for limit in [0, MAX_CAMERAS + 1] {
        let manager = GameObjectManager::At(UNREADABLE);
        let query = CameraQuery { manager, limit };
        let error = inspect_cameras(&scene.target(), &query).unwrap_err();
        assert_eq!(error.code, "InvalidArgument");
    }
}

#[test]
fn a_bad_camera_does_not_change_the_others() {
    let whole = Scene::new(0);
    let wanted = whole.all(&whole.target());
    let native = whole.cameras[2][1];
    let compare = |found: &Value, name: &str| {
        for (found, wanted) in found["cameras"]
            .as_array()
            .unwrap()
            .iter()
            .zip(wanted["cameras"].as_array().unwrap())
        {
            if found["instance_id"] == IDS[2] {
                assert!(found.get(name).is_some(), "{found}");
            } else {
                assert_eq!(found, wanted);
            }
        }
        assert_eq!(found["camera_count"], 7);
        assert_eq!(found["main"], wanted["main"]);
    };
    let mut scene = whole.clone();
    scene.put(native + 0x454, &f32::NAN.to_le_bytes());
    compare(&scene.all(&scene.target()), "camera_error");
    let mut scene = whole.clone();
    scene.put(native + 0x28, &[7]);
    compare(&scene.all(&scene.target()), "enabled_error");
    let mut scene = whole.clone();
    scene.pointer(native + 0x20, 0);
    compare(&scene.all(&scene.target()), "game_object_error");
    for (at, name) in [
        (native + 0x450, "camera_error"),
        (native + 0x28, "enabled_error"),
        (native + 0x18, "managed_error"),
    ] {
        let target = Target::new(&whole.memory.0, at..at + 1);
        compare(&whole.all(&target), name);
    }
    // No list of the tag that holds is the error of none of them.
    let mut scene = whole.clone();
    scene.pointer(scene.list + 8, 0);
    let found = scene.all(&scene.target());
    assert_eq!(found.get("main"), None);
    assert_eq!(found["main_error"]["stage"], "camera_main_list");
    for camera in found["cameras"].as_array().unwrap() {
        assert_eq!(camera["camera"].get("main"), None);
        assert_eq!(camera["camera_main_error"], found["main_error"]);
        assert_eq!(camera["camera"]["near"], json!(0.3f32));
    }
}

#[test]
fn what_is_gone_from_the_map_is_no_camera() {
    let whole = Scene::new(0);
    let native = whole.cameras[2][1];
    let bucket = whole.bucket(IDS[2]);
    // Destroyed in Unity's own way, as the map had it before.
    let mut scene = whole.clone();
    scene.put(bucket, &(u32::MAX - 1).to_le_bytes());
    let found = scene.all(&scene.target());
    assert_eq!(found["camera_count"], 6);
    assert_eq!(found.get("object_errors"), None);

    let check = |found: &Value, address: u64, code: &str| {
        assert_eq!(found["ok"], true, "{found}");
        assert_eq!(found["camera_count"], 6);
        assert_eq!(found["cameras"].as_array().unwrap().len(), 6);
        assert_eq!(found["object_error_count"], 1);
        let error = &found["object_errors"][0];
        assert_eq!(error["instance_id"], IDS[2], "{error}");
        assert_eq!(error["address"], format!("0x{address:x}"), "{error}");
        assert_eq!(error["error"]["code"], code, "{error}");
        assert_eq!(found["main"]["instance_id"], IDS[0]);
    };
    // Destroyed while it is read: another object is there, or nothing.
    let mut scene = whole.clone();
    scene.put(native + 8, &501i32.to_le_bytes());
    check(&scene.all(&scene.target()), native, "InvalidUnityCamera");
    let mut scene = whole.clone();
    scene.pointer(bucket + 0x10, 0x11);
    check(&scene.all(&scene.target()), 0x11, "InvalidUnityCamera");
    let target = Target::new(&whole.memory.0, native..native + 1);
    check(&whole.all(&target), native, "ReadFailed");
}

#[test]
fn only_the_first_16_bad_objects_are_described() {
    let mut scene = Scene::new(0);
    let map = scene.memory.0.allocate(0x10);
    let buckets = scene.memory.0.allocate(64 * 0x18);
    scene.pointer(map, buckets);
    scene.put(map + 8, &504u32.to_le_bytes());
    for index in 0..64 {
        let used = index < 20;
        let hash = if used { 4 } else { u32::MAX };
        scene.put(buckets + index * 0x18, &hash.to_le_bytes());
        scene.put(buckets + index * 0x18 + 8, &(index as i32).to_le_bytes());
        scene.pointer(buckets + index * 0x18 + 0x10, 0x11);
    }
    scene.pointer(scene.objects, map);
    let found = scene.all(&scene.target());
    assert_eq!(found["object_error_count"], 20);
    assert_eq!(found["object_errors"].as_array().unwrap().len(), 16);
    // Without any Camera there is no main one.
    assert_eq!(found["camera_count"], 0);
    assert_eq!(found["cameras"], json!([]));
    assert_eq!(found["main"], Value::Null);
}

#[test]
fn all_cameras_need_the_known_code_of_a_game_object() {
    for version in 0..2 {
        let mut scene = Scene::new(version);
        let transfer = scene.word(scene.word(ENTRY_OBJECT) + 0x90);
        let components = scene.follow(transfer + 0x10);
        let pointer = scene.follow(components + 0xa7);
        let lookup = scene.follow(pointer + camera_code::LOOKUP_CALLS[version]);
        let functions = [
            (transfer, camera_code::TRANSFER),
            (components, camera_code::TRANSFER_COMPONENTS[version]),
            (pointer, camera_code::TRANSFER_POINTER[version]),
            (lookup, camera_code::LOOKUP),
        ];
        each_byte(&mut scene, &functions, |scene, function| {
            let found = scene.query(&scene.target(), 1);
            assert_eq!(found["ok"], false, "{found}");
            assert_eq!(found["cameras"], json!([]));
            let error = &found["error"];
            assert_eq!(error["stage"], "camera_objects_layout", "{error}");
            assert_eq!(error["address"], format!("0x{function:x}"), "{error}");
            assert_eq!(error["error"]["code"], "UnsupportedUnityCamera");
        });
        assert_eq!(scene.query(&scene.target(), 1)["ok"], true);
    }
}

#[test]
fn a_map_of_objects_that_does_not_hold_has_no_cameras() {
    let whole = Scene::new(0);
    let map = whole.word(whole.objects);
    let check = |found: &Value, stage: &str, code: &str| {
        assert_eq!(found["ok"], false, "{found}");
        assert_eq!(found["error"]["stage"], stage, "{found}");
        assert_eq!(found["error"]["error"]["code"], code, "{found}");
        assert_eq!(found.get("main"), None);
    };
    let objects = "camera_objects";
    let bad = "InvalidUnityCamera";
    for (at, value) in [(whole.objects, 0), (map, 0)] {
        let mut scene = whole.clone();
        scene.pointer(at, value);
        check(&scene.query(&scene.target(), 1), objects, bad);
    }
    // A mask that none has, and one of more objects than are read.
    for mask in [7u32, 16, (1 << 26) - 8] {
        let mut scene = whole.clone();
        scene.put(map + 8, &mask.to_le_bytes());
        check(&scene.query(&scene.target(), 1), objects, bad);
    }
    let hole = whole.word(map) + 0x18;
    let target = Target::new(&whole.memory.0, hole..hole + 1);
    check(&whole.query(&target, 1), objects, "ReadFailed");
    // No list has a GameObject, or the manager is not there.
    let mut scene = whole.clone();
    scene.pointer(GOM + 0x18, 0);
    let found = scene.query(&scene.target(), 1);
    assert_eq!(found["ok"], false, "{found}");
    assert_eq!(found["cameras"], json!([]));
    let query = CameraQuery {
        manager: GameObjectManager::PointedToBy(UNREADABLE),
        limit: 1,
    };
    let found = inspect_cameras(&whole.target(), &query).unwrap();
    check(&found, "gom_pointer", "ReadFailed");
}

#[test]
fn a_map_of_objects_that_is_replaced_is_read_again() {
    let first = Scene::new(0);
    let mut second = first.clone();
    let known = second.memory.0.known_objects(second.objects);
    let old = second.word(second.word(second.objects));
    // A new map has all of them in other buckets, and what the old one had is gone.
    let buckets = second
        .memory
        .0
        .allocate(known.len().next_power_of_two() * 2 * 0x18);
    let count = known.len().next_power_of_two() as u64 * 2;
    for index in 0..count {
        second.put(buckets + index * 0x18, &u32::MAX.to_le_bytes());
    }
    for (index, (id, object)) in known.iter().enumerate() {
        let bucket = buckets + index as u64 * 0x18;
        second.put(bucket, &4u32.to_le_bytes());
        second.put(bucket + 8, &id.to_le_bytes());
        second.pointer(bucket + 0x10, *object);
    }
    let map = second.word(second.objects);
    second.pointer(map, buckets);
    second.put(map + 8, &(count as u32 * 8 - 8).to_le_bytes());
    second.put(old, &[0xff; 0x18]);
    let states = [&first.memory.0, &second.memory.0];
    let target = Target::changing(states, map, 1);
    let found = first.all(&target);
    assert_eq!(found["camera_count"], 7);
    assert_eq!(found["main"]["instance_id"], IDS[0]);
    let target = Target::changing(states, map, usize::MAX);
    let found = first.query(&target, 1);
    assert_eq!(found["ok"], false);
    assert_eq!(found["error"]["error"]["code"], "UnityCameraChanged");
}
