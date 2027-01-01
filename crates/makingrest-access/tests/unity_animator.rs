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

const PARTS: [(&str, &str, u64); 2] = [
    (
        "controller",
        "animator_controller_error",
        ANIMATOR_CONTROLLER,
    ),
    ("avatar", "animator_avatar_error", ANIMATOR_AVATAR),
];

const STATE_ERROR: &str = "animator_avatar_state_error";

struct Scene {
    memory: UnityMemory,
    animators: Animators,
}

impl Scene {
    fn new() -> Self {
        let mut memory = UnityMemory::new();
        memory.scene();
        let animators = memory.animators();
        Self { memory, animators }
    }

    fn native(&self, index: usize) -> u64 {
        self.animators.natives[index]
    }

    /// The code that the virtual table of an Animator has at `slot`.
    fn method(&self, index: usize, slot: u64) -> u64 {
        self.memory
            .word(self.memory.word(self.native(index)) + slot)
    }

    fn set(&mut self, index: usize, offset: u64, id: i32) {
        self.memory
            .put(self.native(index) + offset, &id.to_le_bytes());
    }

    /// The component and the managed object of one Animator, which have the same of it.
    #[track_caller]
    fn reports(&self, index: usize, hole: Range<u64>) -> [Value; 2] {
        let target = Target(&self.memory, hole);
        let object = inspect_game_object(&target, ENTRY_OBJECT);
        let managed = self.memory.managed_of(self.native(index));
        let managed = inspect_managed_object(&target, managed);
        for report in [&object, &managed] {
            assert_eq!(report["ok"], true, "{report}");
        }
        let component = object["components"][index + 1].clone();
        assert!(component["enabled"].is_boolean(), "{component}");
        assert_eq!(component.get("animator"), managed.get("animator"));
        [component, managed]
    }

    #[track_caller]
    fn state(&self, index: usize) -> Value {
        let [component, managed] = self.reports(index, 0..0);
        for report in [&component, &managed] {
            for (_, error, _) in PARTS {
                assert!(report.get(error).is_none(), "{report}");
            }
            assert!(report.get(STATE_ERROR).is_none(), "{report}");
        }
        component["animator"].clone()
    }

    /// The errors of the flags of the avatar in both reports. The rest is as in a good scene.
    #[track_caller]
    fn state_errors(&self, index: usize, hole: Range<u64>) -> [Value; 2] {
        let mut wanted = Scene::new().state(index);
        let state = wanted.as_object_mut().unwrap();
        state.remove("avatar_valid").unwrap();
        state.remove("avatar_human").unwrap();
        self.reports(index, hole).map(|report| {
            assert_eq!(report["animator"], wanted, "{report}");
            for (_, error, _) in PARTS {
                assert!(report.get(error).is_none(), "{report}");
            }
            assert!(report[STATE_ERROR].is_object(), "{report}");
            report[STATE_ERROR].clone()
        })
    }

    /// The errors of one part in both reports. The other part is as in a good scene.
    #[track_caller]
    fn part_errors(&self, index: usize, part: usize, hole: Range<u64>) -> [Value; 2] {
        let (_, error, _) = PARTS[part];
        let (other, other_error, _) = PARTS[1 - part];
        let mut wanted = Scene::new().state(index);
        // The flags of an avatar are only there with it.
        let state = wanted.as_object_mut().unwrap();
        state.retain(|name, _| name.starts_with(other));
        self.reports(index, hole).map(|report| {
            assert_eq!(report["animator"], wanted, "{report}");
            assert!(report.get(other_error).is_none(), "{report}");
            assert!(report.get(STATE_ERROR).is_none(), "{report}");
            assert!(report[error].is_object(), "{report}");
            report[error].clone()
        })
    }

    /// The error in both reports that is that of both parts.
    #[track_caller]
    fn errors(&self, index: usize, hole: Range<u64>) -> [Value; 2] {
        self.reports(index, hole).map(|report| {
            assert!(report.get("animator").is_none(), "{report}");
            assert!(report.get(STATE_ERROR).is_none(), "{report}");
            let [controller, avatar] = PARTS.map(|(_, error, _)| &report[error]);
            assert!(controller.is_object(), "{report}");
            assert_eq!(controller, avatar);
            controller.clone()
        })
    }
}

fn hex(address: u64) -> Value {
    json!(format!("0x{address:x}"))
}

#[track_caller]
fn check(error: &Value, stage: &str, address: u64, code: &str) {
    assert_eq!(error["stage"], stage, "{error}");
    assert_eq!(error["address"], hex(address), "{error}");
    assert_eq!(error["error"]["code"], code, "{error}");
}

#[test]
fn an_animator_has_its_controller_and_avatar_in_each_version() {
    let scene = Scene::new();
    let made = &scene.animators;
    for version in [0, 2] {
        let plain = json!({
            "controller": {"address": hex(made.controller), "instance_id": CONTROLLER_ID},
            "avatar": {"address": hex(made.avatars[version / 2]), "instance_id": AVATAR_ID},
            "avatar_valid": true,
            "avatar_human": version == 0,
        });
        assert_eq!(scene.state(version), plain);
        // One of a class of the game, with an override controller.
        let custom = json!({
            "controller": {
                "address": hex(made.override_controller),
                "instance_id": OVERRIDE_ID,
            },
            "avatar": null,
            "avatar_valid": null,
            "avatar_human": null,
        });
        assert_eq!(scene.state(version + 1), custom);
        let [component, _] = scene.reports(version + 1, 0..0);
        let class = json!({"name": "CustomAnimator", "namespace": "Game"});
        assert_eq!(component["managed_type"], class);
    }
}

#[test]
fn what_is_not_set_is_null() {
    for index in 0..4 {
        let mut scene = Scene::new();
        scene.set(index, ANIMATOR_CONTROLLER, 0);
        let avatar = scene.state(index)["avatar"].clone();
        assert_eq!(avatar.is_null(), index % 2 == 1);
        assert_eq!(scene.state(index)["controller"], Value::Null);
        scene.set(index, ANIMATOR_AVATAR, 0);
        let none = json!({
            "controller": null,
            "avatar": null,
            "avatar_valid": null,
            "avatar_human": null,
        });
        assert_eq!(scene.state(index), none);
        // Nothing is looked up then, so that the map does not matter.
        let lookup = target(&scene.memory, scene.method(index, 0x20) + 27);
        let global = target(&scene.memory, lookup + 32);
        scene.memory.pointer(global, 0);
        assert_eq!(scene.state(index), none);
    }
}

/// Where the distance at `at` leads.
fn target(memory: &UnityMemory, at: u64) -> u64 {
    (at + 4).wrapping_add_signed((memory.word(at) as i32).into())
}

#[test]
fn an_object_that_unity_does_not_know_is_missing() {
    for index in [0, 2] {
        for (part, code) in [
            (0, "MissingUnityAnimatorController"),
            (1, "MissingUnityAvatar"),
        ] {
            let (name, _, offset) = PARTS[part];
            let mut scene = Scene::new();
            scene.set(index, offset, 31337);
            for error in scene.part_errors(index, part, 0..0) {
                check(&error, &format!("animator_{name}"), 0, code);
                assert_eq!(error["instance_id"], 31337, "{error}");
            }
        }
    }
}

#[test]
fn an_object_that_is_another_by_now_is_an_error() {
    for index in [0, 2] {
        for (part, id, code) in [
            (0, CONTROLLER_ID, "UnityAnimatorControllerMismatch"),
            (1, AVATAR_ID, "UnityAvatarMismatch"),
        ] {
            let mut scene = Scene::new();
            let made = &scene.animators;
            let object = [made.controller, made.avatars[index / 2]][part];
            scene.memory.put(object + 8, &77i32.to_le_bytes());
            let stage = format!("animator_{}", PARTS[part].0);
            for error in scene.part_errors(index, part, 0..0) {
                check(&error, &stage, object, code);
                assert_eq!(error["instance_id"], id, "{error}");
            }
            // It cannot be read.
            let scene = Scene::new();
            for error in scene.part_errors(index, part, object + 8..object + 12) {
                check(&error, &stage, object + 8, "ReadFailed");
                assert_eq!(error["instance_id"], id, "{error}");
            }
        }
    }
}

#[test]
fn only_the_right_native_types_are_accepted() {
    for (part, good, bad) in [
        (0, &[91, 93, 221][..], &[90, 74, 95, 21, 0][..]),
        (1, &[90], &[91, 93, 221, 95, 43]),
    ] {
        let (name, _, _) = PARTS[part];
        for &kind in good.iter().chain(bad) {
            let mut scene = Scene::new();
            let made = &scene.animators;
            let object = [made.controller, made.avatars[1]][part];
            let table = scene.memory.word(object);
            scene.memory.native_type(table, kind);
            if good.contains(&kind) {
                assert_eq!(scene.state(2), Scene::new().state(2), "{kind}");
                continue;
            }
            let code = ["UnityAnimatorControllerMismatch", "UnityAvatarMismatch"][part];
            for error in scene.part_errors(2, part, 0..0) {
                check(&error, &format!("animator_{name}"), object, code);
                assert_eq!(error["type_id"], kind, "{error}");
            }
        }
    }

    // The two are not taken for each other.
    let mut scene = Scene::new();
    scene.set(0, ANIMATOR_CONTROLLER, AVATAR_ID);
    scene.set(0, ANIMATOR_AVATAR, CONTROLLER_ID);
    for report in scene.reports(0, 0..0) {
        assert!(report.get("animator").is_none(), "{report}");
        assert_eq!(report["animator_controller_error"]["type_id"], 90);
        assert_eq!(report["animator_avatar_error"]["type_id"], 91);
        assert!(report.get(STATE_ERROR).is_none(), "{report}");
    }
}

#[test]
fn an_instance_id_that_cannot_be_read_leaves_the_other() {
    for index in 0..4 {
        for (part, (name, _, offset)) in PARTS.into_iter().enumerate() {
            let scene = Scene::new();
            let at = scene.native(index) + offset;
            for error in scene.part_errors(index, part, at..at + 4) {
                check(&error, &format!("animator_{name}"), at, "ReadFailed");
            }
        }
    }
}

#[test]
fn an_animator_without_its_native_object_is_an_error() {
    let good = Scene::new();
    let object = good.memory.managed_of(good.native(0));
    for (pointer, code) in [
        (0, "NullUnityAnimator"),
        (UNREADABLE, "InvalidUnityAnimator"),
        (good.native(0) + 1, "InvalidUnityAnimator"),
        (u64::MAX, "InvalidUnityAnimator"),
        // An Animator, but that of another object.
        (good.native(1), "InvalidUnityAnimator"),
    ] {
        let mut scene = Scene::new();
        scene.memory.pointer(object + 0x10, pointer);
        for error in scene.errors(0, 0..0) {
            assert_eq!(error["stage"], "animator_native", "{error}");
            assert_eq!(error["error"]["code"], code, "{error}");
        }
        assert_eq!(scene.state(1), good.state(1));
    }
    for error in good.errors(0, object + 0x10..object + 0x18) {
        check(&error, "animator_native", object + 0x10, "ReadFailed");
    }
}

#[test]
fn a_native_object_of_another_type_is_no_animator() {
    let mut scene = Scene::new();
    let native = scene.native(0);
    let table = scene.memory.word(native);
    scene.memory.native_type(table, 111);
    for error in scene.errors(0, 0..0) {
        check(&error, "animator_type", native, "InvalidUnityAnimator");
        assert_eq!(error["type_id"], 111, "{error}");
    }
}

#[test]
fn another_version_of_unity_is_not_guessed() {
    for index in [0, 2] {
        let good = Scene::new();
        let [redirect, check_code] = [0x88, 0x20].map(|slot| good.method(index, slot));
        let lookup = target(&good.memory, check_code + 27);
        // All of the code but the distances.
        let size = [109, 0, 123][index];
        let code = (0..size)
            .filter(|at| !(21..25).contains(at))
            .map(|at| (redirect, at))
            .chain(
                (0..47)
                    .filter(|at| !(27..31).contains(at))
                    .map(|at| (check_code, at)),
            )
            .chain(
                (0..45)
                    .filter(|at| !(32..36).contains(at))
                    .map(|at| (lookup, at)),
            );
        for (start, at) in code {
            let mut scene = Scene::new();
            let byte = scene.memory.word(start + at) as u8;
            scene.memory.put(start + at, &[byte ^ 1]);
            for error in scene.errors(index, 0..0) {
                check(&error, "animator_layout", start, "UnsupportedUnityAnimator");
            }
        }
        for slot in [0x88, 0x20] {
            let mut scene = Scene::new();
            let at = scene.memory.word(scene.native(index)) + slot;
            scene.memory.pointer(at, 0);
            for error in scene.errors(index, 0..0) {
                check(&error, "animator_layout", at, "InvalidUnityAnimator");
            }
        }
    }
}

/// Where an Avatar leads to the count of the nodes of its human skeleton: the pointer to its constant
/// data, the two distances that follow, and the count.
fn avatar_chain(memory: &UnityMemory, avatar: u64) -> [u64; 4] {
    let follow = |at: u64| at.wrapping_add(memory.word(at));
    let human = memory.word(avatar + 0x58) + 0x28;
    let skeleton = follow(human) + 0x30;
    [avatar + 0x58, human, skeleton, follow(skeleton)]
}

#[test]
fn an_avatar_is_valid_with_its_data_and_human_with_a_human_skeleton() {
    for index in [0, 2] {
        let good = Scene::new();
        let avatar = good.animators.avatars[index / 2];
        let chain = avatar_chain(&good.memory, avatar);
        // What is not zero, with what follows from that.
        for (nodes, zero, valid, human) in [
            (1u32, None, true, true),
            (25, None, true, true),
            (u32::MAX, None, true, true),
            (0, None, true, false),
            (25, Some(chain[2]), true, false),
            (25, Some(chain[1]), true, false),
            (25, Some(chain[0]), false, false),
        ] {
            let mut scene = Scene::new();
            scene.memory.put(chain[3], &nodes.to_le_bytes());
            if let Some(at) = zero {
                scene.memory.pointer(at, 0);
            }
            let mut wanted = good.state(index);
            wanted["avatar_valid"] = json!(valid);
            wanted["avatar_human"] = json!(human);
            assert_eq!(scene.state(index), wanted, "{nodes} {zero:x?}");
        }
    }
}

#[test]
fn flags_that_are_not_certain_leave_the_avatar() {
    for index in [0, 2] {
        let good = Scene::new();
        let avatar = good.animators.avatars[index / 2];
        let chain = avatar_chain(&good.memory, avatar);
        for (at, size) in chain.into_iter().zip([8, 8, 8, 4]) {
            for error in good.state_errors(index, at..at + size) {
                check(&error, "animator_avatar_state", at, "ReadFailed");
            }
        }
        for (step, at) in chain[..3].iter().enumerate() {
            // These are where it leads, which a distance is from itself.
            for target in [UNREADABLE, avatar + 4, 0x7fff_ffff_0000, u64::MAX] {
                let mut scene = Scene::new();
                let from = if step == 0 { 0 } else { *at };
                scene.memory.pointer(*at, target.wrapping_sub(from));
                for error in scene.state_errors(index, 0..0) {
                    check(&error, "animator_avatar_state", *at, "InvalidUnityAvatar");
                }
            }
        }
    }
}

#[test]
fn an_avatar_of_another_version_of_unity_has_no_flags() {
    for index in [0, 2] {
        let good = Scene::new();
        let avatar = good.animators.avatars[index / 2];
        let slot = good.memory.word(avatar) + 0x20;
        let code = good.memory.word(slot);
        let size = [55, 0, 72][index];
        assert_eq!(AVATAR_CODE[index / 2].concat().len(), size);
        for at in 0..size as u64 {
            let mut scene = Scene::new();
            let byte = scene.memory.word(code + at) as u8;
            scene.memory.put(code + at, &[byte ^ 1]);
            for error in scene.state_errors(index, 0..0) {
                check(
                    &error,
                    "animator_avatar_layout",
                    code,
                    "UnsupportedUnityAvatar",
                );
            }
        }
        for error in good.state_errors(index, code..code + 1) {
            check(&error, "animator_avatar_layout", code, "ReadFailed");
        }
        let mut scene = Scene::new();
        scene.memory.pointer(slot, 0);
        for error in scene.state_errors(index, 0..0) {
            check(&error, "animator_avatar_layout", slot, "InvalidUnityAvatar");
        }
    }
}

#[test]
fn another_behaviour_has_nothing_of_an_animator() {
    let mut memory = UnityMemory::new();
    memory.scene();
    memory.classless_component();
    memory.behaviours();
    // One that is only called so.
    let [_, mono, _] = memory.engine_classes();
    let class = memory.class("Game", "Animator", mono);
    let components = memory.word(ENTRY_OBJECT + 0x20);
    let native = memory.word(components + 0x28);
    memory.pointer(memory.managed_of(native), class);
    memory.allocate(0x200);
    let root = Target(&memory, 0..0);
    let report = inspect_game_object(&root, ENTRY_OBJECT);
    let components = report["components"].as_array().unwrap();
    assert_eq!(components[2]["managed_type"]["name"], "Animator");
    assert_eq!(components[2]["enabled"], false);
    let managed = inspect_managed_object(&root, memory.managed_of(native));
    for report in components.iter().chain([&managed]) {
        for name in [
            "animator",
            "animator_controller_error",
            "animator_avatar_error",
            STATE_ERROR,
        ] {
            assert!(report.get(name).is_none(), "{report}");
        }
    }
}
