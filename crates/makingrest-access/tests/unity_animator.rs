#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::unity::{inspect_game_object, inspect_managed_object};
use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::ops::Range;
use std::sync::Mutex;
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
const BONES_ERROR: &str = "animator_human_bones_error";
const LAYERS_ERROR: &str = "animator_layers_error";
const PARAMETERS_ERROR: &str = "animator_parameters_error";
const CLIPS_ERROR: &str = "animator_clips_error";
const PLAYABLES_ERROR: &str = "animator_playables_error";
const MOTION_ERROR: &str = "animator_motion_error";
const SCHEDULE_ERROR: &str = "animator_schedule_error";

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
            assert!(report.get(BONES_ERROR).is_none(), "{report}");
            assert!(report.get(LAYERS_ERROR).is_none(), "{report}");
            assert!(report.get(PARAMETERS_ERROR).is_none(), "{report}");
            assert!(report.get(CLIPS_ERROR).is_none(), "{report}");
            assert!(report.get(PLAYABLES_ERROR).is_none(), "{report}");
            assert!(report.get(MOTION_ERROR).is_none(), "{report}");
            assert!(report.get(SCHEDULE_ERROR).is_none(), "{report}");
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
        state.remove("human_bones").unwrap();
        state["root_motion"] = json!({"apply": false});
        self.reports(index, hole).map(|report| {
            assert_eq!(report["animator"], wanted, "{report}");
            for (_, error, _) in PARTS {
                assert!(report.get(error).is_none(), "{report}");
            }
            assert!(report.get(BONES_ERROR).is_none(), "{report}");
            assert!(report.get(LAYERS_ERROR).is_none(), "{report}");
            assert!(report.get(PARAMETERS_ERROR).is_none(), "{report}");
            assert!(report.get(CLIPS_ERROR).is_none(), "{report}");
            assert!(report.get(PLAYABLES_ERROR).is_none(), "{report}");
            assert!(report[STATE_ERROR].is_object(), "{report}");
            assert!(report.get(SCHEDULE_ERROR).is_none(), "{report}");
            has_no_root_motion(&report, &report[STATE_ERROR]);
            report[STATE_ERROR].clone()
        })
    }

    /// The errors of one part in both reports. The other part is as in a good scene.
    #[track_caller]
    fn part_errors(&self, index: usize, part: usize, hole: Range<u64>) -> [Value; 2] {
        let (_, error, _) = PARTS[part];
        let (other, other_error, _) = PARTS[1 - part];
        let mut wanted = Scene::new().state(index);
        // The flags and the bones of an avatar are only there with it, and the layers, the
        // parameters, the clips and the inputs always.
        let state = wanted.as_object_mut().unwrap();
        state.retain(|name, _| {
            let bones = part == 0 && name == "human_bones";
            let played = [
                "layers",
                "parameters",
                "clips",
                "playable_inputs",
                "root_motion",
                "update_mode",
                "culling_mode",
                "initialized",
            ];
            let played = played.iter().any(|played| name.starts_with(played));
            name.starts_with(other) || played || bones
        });
        if part == 1 {
            state["root_motion"] = json!({"apply": false});
        }
        self.reports(index, hole).map(|report| {
            assert_eq!(report["animator"], wanted, "{report}");
            assert!(report.get(other_error).is_none(), "{report}");
            assert!(report.get(STATE_ERROR).is_none(), "{report}");
            assert!(report.get(BONES_ERROR).is_none(), "{report}");
            assert!(report.get(LAYERS_ERROR).is_none(), "{report}");
            assert!(report.get(PARAMETERS_ERROR).is_none(), "{report}");
            assert!(report.get(CLIPS_ERROR).is_none(), "{report}");
            assert!(report.get(PLAYABLES_ERROR).is_none(), "{report}");
            assert!(report[error].is_object(), "{report}");
            assert!(report.get(SCHEDULE_ERROR).is_none(), "{report}");
            if part == 1 {
                has_no_root_motion(&report, &report[error]);
            } else {
                assert!(report.get(MOTION_ERROR).is_none(), "{report}");
            }
            report[error].clone()
        })
    }

    /// The error in both reports that is that of both parts.
    #[track_caller]
    fn errors(&self, index: usize, hole: Range<u64>) -> [Value; 2] {
        self.reports(index, hole).map(|report| {
            assert!(report.get("animator").is_none(), "{report}");
            assert!(report.get(STATE_ERROR).is_none(), "{report}");
            assert!(report.get(BONES_ERROR).is_none(), "{report}");
            assert!(report.get(LAYERS_ERROR).is_none(), "{report}");
            assert!(report.get(PARAMETERS_ERROR).is_none(), "{report}");
            assert!(report.get(CLIPS_ERROR).is_none(), "{report}");
            assert!(report.get(PLAYABLES_ERROR).is_none(), "{report}");
            assert!(report.get(MOTION_ERROR).is_none(), "{report}");
            assert!(report.get(SCHEDULE_ERROR).is_none(), "{report}");
            let [controller, avatar] = PARTS.map(|(_, error, _)| &report[error]);
            assert!(controller.is_object(), "{report}");
            assert_eq!(controller, avatar);
            controller.clone()
        })
    }
}

/// Whether an Animator has root motion is unknown because of this error of its avatar.
#[track_caller]
fn has_no_root_motion(report: &Value, error: &Value) {
    let mut wanted = error.clone();
    wanted["property"] = json!("has");
    assert_eq!(report[MOTION_ERROR], wanted, "{report}");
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
            "human_bones": (version == 0).then(|| scene.bones()),
            "layers": played_layers(),
            "layers_truncated": false,
            "parameters": reported(&played_parameters()),
            "parameters_truncated": false,
            "clips": scene.clips(version, &PLAYED_CLIPS),
            "clips_truncated": false,
            "playable_inputs": scene.inputs(version),
            "playable_inputs_truncated": false,
            "playable_inputs_recursive": false,
            "root_motion": {"apply": false, "has": version == 2},
            "update_mode": {"name": "Normal", "value": 0},
            "culling_mode": {"name": "AlwaysAnimate", "value": 0},
            "initialized": true,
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
            "human_bones": null,
            "layers": played_layers(),
            "layers_truncated": false,
            "parameters": reported(&played_parameters()),
            "parameters_truncated": false,
            "clips": scene.clips(version + 1, &PLAYED_CLIPS),
            "clips_truncated": false,
            "playable_inputs": scene.inputs(version + 1),
            "playable_inputs_truncated": false,
            "playable_inputs_recursive": false,
            "root_motion": {"apply": false, "has": false},
            "update_mode": {"name": "Normal", "value": 0},
            "culling_mode": {"name": "AlwaysAnimate", "value": 0},
            "initialized": true,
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
            "human_bones": null,
            "layers": played_layers(),
            "layers_truncated": false,
            "parameters": reported(&played_parameters()),
            "parameters_truncated": false,
            "clips": scene.clips(index, &PLAYED_CLIPS),
            "clips_truncated": false,
            "playable_inputs": scene.inputs(index),
            "playable_inputs_truncated": false,
            "playable_inputs_recursive": false,
            "root_motion": {"apply": false, "has": false},
            "update_mode": {"name": "Normal", "value": 0},
            "culling_mode": {"name": "AlwaysAnimate", "value": 0},
            "initialized": true,
        });
        assert_eq!(scene.state(index), none);
        // Only the clips are looked up then, so that the map does not matter for the rest.
        let lookup = target(&scene.memory, scene.method(index, 0x20) + 27);
        let global = target(&scene.memory, lookup + 32);
        scene.memory.pointer(global, 0);
        for report in scene.reports(index, 0..0) {
            let error = playing_error(&report, CLIPS_ERROR, &none);
            check(&error, "animator_objects", global, INVALID);
            for error in [PARTS[0].1, PARTS[1].1, STATE_ERROR, BONES_ERROR] {
                assert!(report.get(error).is_none(), "{report}");
            }
        }
        // Without clips nothing is.
        scene.play(index, &[], &[]);
        assert_eq!(scene.state(index)["clips"], json!([]));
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
        let played = json!({
            "layers": played_layers(),
            "layers_truncated": false,
            "parameters": reported(&played_parameters()),
            "parameters_truncated": false,
            "clips": scene.clips(0, &PLAYED_CLIPS),
            "clips_truncated": false,
            "playable_inputs": scene.inputs(0),
            "playable_inputs_truncated": false,
            "playable_inputs_recursive": false,
            "root_motion": {"apply": false},
            "update_mode": {"name": "Normal", "value": 0},
            "culling_mode": {"name": "AlwaysAnimate", "value": 0},
            "initialized": true,
        });
        assert_eq!(report["animator"], played, "{report}");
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
            wanted["human_bones"] = json!(human.then(|| good.bones()));
            wanted["root_motion"]["has"] = json!(valid && !human);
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
            BONES_ERROR,
            LAYERS_ERROR,
            PARAMETERS_ERROR,
            CLIPS_ERROR,
            PLAYABLES_ERROR,
            MOTION_ERROR,
            SCHEDULE_ERROR,
        ] {
            assert!(report.get(name).is_none(), "{report}");
        }
    }
}

/// The Animator of each version that has an Avatar, with each form of bindings.
const FORMS: [(usize, bool); 4] = [(0, true), (0, false), (2, true), (2, false)];
const BONES_STAGE: &str = "animator_human_bones";
const BONE_STAGE: &str = "animator_human_bone";

/// A scene where the Animator at `index` has a human Avatar and this form of bindings.
fn bound_scene(index: usize, whole: bool) -> (Scene, Bindings) {
    let mut scene = Scene::new();
    let bindings = scene.bind(index, whole);
    (scene, bindings)
}

impl Scene {
    fn bind(&mut self, index: usize, whole: bool) -> Bindings {
        let Animators {
            natives,
            avatars,
            bones,
            ..
        } = &self.animators;
        let (version, avatar) = (index / 2, avatars[index / 2]);
        let nodes = avatar_chain(&self.memory, avatar)[3];
        self.memory.put(nodes, &25u32.to_le_bytes());
        self.memory
            .bind(natives[index], avatar, version, whole, bones)
    }

    /// The `human_bones` that an Animator with a human Avatar has.
    fn bones(&self) -> Value {
        let bone = |(slot, (name, number)): (usize, (String, usize))| {
            let transform = human_bone(slot).map(|(_, node)| hex(self.animators.bones[node]));
            json!({"name": name, "human_body_bone": number, "transform": transform})
        };
        slots().into_iter().enumerate().map(bone).collect()
    }

    /// The error of the human bones, which is the same in both reports. The rest is as it should be.
    #[track_caller]
    fn bones_error(&self, index: usize, hole: Range<u64>) -> Value {
        let mut wanted = Scene::new().state(index);
        wanted["avatar_human"] = json!(true);
        wanted["root_motion"]["has"] = json!(false);
        let state = wanted.as_object_mut().unwrap();
        state.remove("human_bones").unwrap();
        let [error, other] = self.reports(index, hole).map(|report| {
            assert_eq!(report["animator"], wanted, "{report}");
            for error in [PARTS[0].1, PARTS[1].1, STATE_ERROR, LAYERS_ERROR] {
                assert!(report.get(error).is_none(), "{report}");
            }
            report[BONES_ERROR].clone()
        });
        assert!(error.is_object(), "{error}");
        assert_eq!(error, other);
        error
    }
}

/// The name and the number of `UnityEngine.HumanBodyBones` for each internal slot.
fn slots() -> Vec<(String, usize)> {
    let body = "Hips LeftUpperLeg RightUpperLeg LeftLowerLeg RightLowerLeg LeftFoot RightFoot \
        Spine Chest Neck Head LeftShoulder RightShoulder LeftUpperArm RightUpperArm LeftLowerArm \
        RightLowerArm LeftHand RightHand LeftToes RightToes LeftEye RightEye Jaw";
    let mut names: Vec<_> = body.split_whitespace().map(String::from).collect();
    for side in ["Left", "Right"] {
        for finger in ["Thumb", "Index", "Middle", "Ring", "Little"] {
            for part in ["Proximal", "Intermediate", "Distal"] {
                names.push(format!("{side}{finger}{part}"));
            }
        }
    }
    let mut slots: Vec<_> = names.into_iter().zip(0..).collect();
    // The enum has it last, and the slots have it after Chest.
    slots.insert(9, ("UpperChest".into(), 54));
    slots
}

/// Where an Avatar has the human bone of an internal slot.
fn bone_place(memory: &UnityMemory, avatar: u64, slot: usize) -> u64 {
    let follow = |at: u64| at.wrapping_add(memory.word(at));
    let human = avatar_chain(memory, avatar)[2] - 0x30;
    let (array, first) = match slot {
        0..25 => (human + 0x50, 0),
        25..40 => (follow(human + 0x40), 25),
        _ => (follow(human + 0x48), 40),
    };
    array + (slot - first) as u64 * 4
}

/// Where an Avatar has the node of the human bone of an internal slot.
fn node_place(memory: &UnityMemory, avatar: u64, slot: usize) -> u64 {
    let nodes = memory.word(avatar + 0x58) + 0x38;
    nodes.wrapping_add(memory.word(nodes)) + human_bone(slot).unwrap().0 as u64 * 4
}

/// Where the bindings have the Transform of an internal slot.
fn item_place(bindings: &Bindings, whole: bool, slot: usize) -> u64 {
    let (_, node) = human_bone(slot).unwrap();
    match whole {
        true => bindings.items + node as u64 * 8,
        false => bindings.items + (SKELETON_NODES - node) as u64 * 0x10,
    }
}

#[test]
fn every_slot_has_the_name_of_its_bone_and_its_transform() {
    for (index, whole) in FORMS {
        let (scene, _) = bound_scene(index, whole);
        let bones = scene.state(index)["human_bones"].clone();
        assert_eq!(bones, scene.bones(), "{index} {whole}");
        assert_eq!(bones.as_array().unwrap().len(), 55);
        for (slot, name, number) in [
            (0, "Hips", 0),
            (8, "Chest", 8),
            (9, "UpperChest", 54),
            (10, "Neck", 9),
            (24, "Jaw", 23),
            (25, "LeftThumbProximal", 24),
            (39, "LeftLittleDistal", 38),
            (40, "RightThumbProximal", 39),
            (54, "RightLittleDistal", 53),
        ] {
            assert_eq!(bones[slot]["name"], name);
            assert_eq!(bones[slot]["human_body_bone"], number);
            let unmapped = UNMAPPED_SLOTS.contains(&slot);
            assert_eq!(bones[slot]["transform"].is_null(), unmapped);
        }
    }
}

#[test]
fn each_slot_has_a_bone_of_its_own_in_the_avatar() {
    for (index, whole) in FORMS {
        let (mut scene, _) = bound_scene(index, whole);
        let avatar = scene.animators.avatars[index / 2];
        for slot in 0..HUMAN_BONES {
            let at = bone_place(&scene.memory, avatar, slot);
            let old = scene.memory.word(at) as i32;
            // That of another slot, and none.
            let (bone, node) = human_bone((slot + 1) % 9).unwrap();
            let other = hex(scene.animators.bones[node]);
            for (bone, transform) in [(bone as i32, other), (-1, Value::Null)] {
                scene.memory.put(at, &bone.to_le_bytes());
                let mut wanted = scene.bones();
                wanted[slot]["transform"] = transform;
                assert_eq!(scene.state(index)["human_bones"], wanted, "{slot}");
            }
            scene.memory.put(at, &old.to_le_bytes());
        }
    }
}

#[test]
fn a_bone_that_is_not_bound_is_null() {
    for (index, whole) in FORMS {
        let (mut scene, bindings) = bound_scene(index, whole);
        let avatar = scene.animators.avatars[index / 2];
        let mut wanted = scene.bones();
        wanted[3]["transform"] = Value::Null;
        // The bone has no node.
        let at = node_place(&scene.memory, avatar, 3);
        let node = scene.memory.word(at) as i32;
        scene.memory.put(at, &(-1i32).to_le_bytes());
        assert_eq!(scene.state(index)["human_bones"], wanted);
        scene.memory.put(at, &node.to_le_bytes());
        assert_eq!(scene.state(index)["human_bones"], scene.bones());
        // Unity has destroyed the Transform.
        scene.memory.pointer(item_place(&bindings, whole, 3), 0);
        assert_eq!(scene.state(index)["human_bones"], wanted);

        // The Avatar has no left hand, then no hands, and then no bones at all.
        let (mut scene, _) = bound_scene(index, whole);
        let human = avatar_chain(&scene.memory, avatar)[2] - 0x30;
        let mut wanted = scene.bones();
        for (offset, slots) in [(0x40, 25..40), (0x48, 40..55), (0x50, 0..25)] {
            match offset {
                0x50 => scene.memory.put(human + offset, &[0xff; 25 * 4]),
                _ => scene.memory.pointer(human + offset, 0),
            }
            for slot in slots {
                wanted[slot]["transform"] = Value::Null;
            }
            assert_eq!(scene.state(index)["human_bones"], wanted);
        }
    }
}

#[test]
fn bindings_that_are_searched_can_lack_a_node() {
    for index in [0, 2] {
        let (mut scene, bindings) = bound_scene(index, false);
        let node = human_bone(3).unwrap().1 as i32;
        let entry = item_place(&bindings, false, 3);
        scene.memory.put(entry + 8, &(-1i32).to_le_bytes());
        let mut wanted = scene.bones();
        wanted[3]["transform"] = Value::Null;
        assert_eq!(scene.state(index)["human_bones"], wanted);
        // The first with the node counts.
        for at in [bindings.items, entry] {
            scene.memory.put(at + 8, &node.to_le_bytes());
        }
        wanted[3]["transform"] = hex(scene.animators.bones[0]);
        assert_eq!(scene.state(index)["human_bones"], wanted);
        // There are none.
        for offset in [0x18, 0x20] {
            scene.memory.pointer(bindings.address + offset, 0);
        }
        for bone in scene.state(index)["human_bones"].as_array().unwrap() {
            assert_eq!(bone["transform"], Value::Null);
        }
    }
}

#[test]
fn an_animator_that_has_not_bound_its_avatar_is_an_error() {
    for (index, whole) in FORMS {
        let (mut scene, _) = bound_scene(index, whole);
        let native = scene.native(index);
        let [constant, bindings] = [0x1a8, 0x1d0].map(|offset| scene.memory.word(native + offset));
        for offset in [0x1a8, 0x1d0] {
            scene.memory.pointer(native + offset, 0);
        }
        scene.memory.put(native + 0x1e1, &[0]);
        let error = scene.bones_error(index, 0..0);
        let code = "UninitializedUnityAnimator";
        check(&error, BONES_STAGE, native + 0x1e1, code);

        // It has the data of no Avatar, or of another one.
        scene.memory.put(native + 0x1e1, &[1]);
        scene.memory.pointer(native + 0x1d0, bindings);
        for other in [0, constant + 0x10] {
            scene.memory.pointer(native + 0x1a8, other);
            let error = scene.bones_error(index, 0..0);
            check(&error, BONES_STAGE, native + 0x1a8, "UnityAvatarMismatch");
        }
        scene.memory.pointer(native + 0x1a8, constant);
        for bindings in [0, UNREADABLE, native + 4, u64::MAX] {
            scene.memory.pointer(native + 0x1d0, bindings);
            let error = scene.bones_error(index, 0..0);
            check(&error, BONES_STAGE, native + 0x1d0, "InvalidUnityAnimator");
        }

        for at in [native + 0x1e1, native + 0x5d5] {
            let (mut scene, _) = bound_scene(index, whole);
            let error = scene.bones_error(index, at..at + 1);
            check(&error, BONES_STAGE, at, "ReadFailed");
            scene.memory.put(at, &[2]);
            let error = scene.bones_error(index, 0..0);
            check(&error, BONES_STAGE, at, "InvalidUnityAnimator");
            assert_eq!(error["value"], 2, "{error}");
        }
    }
}

#[test]
fn animators_share_bones_but_not_bindings() {
    let mut scene = Scene::new();
    let first = scene.bind(0, true);
    let second = scene.bind(2, false);
    for index in [0, 2] {
        assert_eq!(scene.state(index)["human_bones"], scene.bones());
    }
    // Only the second still watches the hips.
    let hips = scene.animators.bones[human_bone(0).unwrap().1];
    let mut event = scene.memory.word(hips + 0x10);
    while scene.memory.word(event) != first.address {
        event = scene.memory.word(event + 8);
    }
    scene.memory.pointer(event, second.address);
    let error = scene.bones_error(0, 0..0);
    check(&error, BONE_STAGE, hips + 0x10, "UnityTransformMismatch");
    assert_eq!(error["bone"], "Hips", "{error}");
    assert_eq!(scene.state(2)["human_bones"], scene.bones());
}

#[test]
fn what_is_no_transform_of_the_animator_is_an_error() {
    const SLOT: usize = 40;
    const INVALID: &str = "InvalidUnityAnimator";
    const MISMATCH: &str = "UnityTransformMismatch";
    for (index, whole) in FORMS {
        let fails = |scene: &Scene, address: u64, code: &str| {
            let error = scene.bones_error(index, 0..0);
            check(&error, BONE_STAGE, address, code);
            assert_eq!(error["bone"], "RightThumbProximal", "{error}");
            error
        };
        let (mut scene, bindings) = bound_scene(index, whole);
        let bone = scene.animators.bones[human_bone(SLOT).unwrap().1];
        let item = item_place(&bindings, whole, SLOT);
        assert_eq!(scene.memory.word(item), bone);
        for pointer in [UNREADABLE, bone + 4, u64::MAX] {
            scene.memory.pointer(item, pointer);
            fails(&scene, pointer, INVALID);
        }
        // It is an object of another type, and then a Transform that its hierarchy does not have.
        let other = scene.animators.controller;
        scene.memory.pointer(item, other);
        let error = fails(&scene, other, MISMATCH);
        assert_eq!(error["type_id"], 91, "{error}");
        let (id, hierarchy) = (scene.memory.word(other + 8), scene.memory.word(bone + 0x28));
        let as_transform = scene.memory.native_objects(4, &[id as i32])[0].1;
        scene.memory.pointer(as_transform + 0x28, hierarchy);
        scene.memory.allocate(0x200);
        scene.memory.pointer(item, as_transform);
        let error = fails(&scene, as_transform, MISMATCH);
        assert_eq!(error["cause"]["stage"], "hierarchy_root_identity");
        scene.memory.pointer(item, bone);
        assert_eq!(scene.state(index)["human_bones"], scene.bones());

        // It is destroyed.
        scene.memory.pointer(bone + 0x28, 0);
        let error = fails(&scene, bone, MISMATCH);
        assert!(error["cause"].is_object(), "{error}");
        scene.memory.pointer(bone + 0x28, hierarchy);

        // Another Transform is in its place by now, that nothing watches, or only something else.
        scene.memory.pointer(bone + 0x10, 0);
        fails(&scene, bone + 0x10, MISMATCH);
        let event = scene.memory.allocate(0x20);
        scene.memory.allocate(0x200);
        scene.memory.pointer(event, bindings.address + 0x10);
        scene.memory.pointer(bone + 0x10, event);
        fails(&scene, bone + 0x10, MISMATCH);
        // The events go in a circle, or to what cannot be one.
        scene.memory.pointer(event + 8, event);
        fails(&scene, bone + 0x10, INVALID);
        scene.memory.pointer(event + 8, UNREADABLE);
        fails(&scene, UNREADABLE, INVALID);

        // A RectTransform is a Transform too.
        let (mut scene, _) = bound_scene(index, whole);
        let table = scene.memory.word(bone);
        scene.memory.native_type(table, 224);
        scene.memory.allocate(0x200);
        assert_eq!(scene.state(index)["human_bones"], scene.bones());
    }
}

#[test]
fn bones_that_an_avatar_cannot_have_are_errors() {
    const INVALID: &str = "InvalidUnityAvatar";
    for (index, whole) in FORMS {
        let (mut scene, _) = bound_scene(index, whole);
        let avatar = scene.animators.avatars[index / 2];
        for (slot, name) in [
            (0, "Hips"),
            (30, "LeftIndexDistal"),
            (54, "RightLittleDistal"),
        ] {
            for (at, count) in [
                (bone_place(&scene.memory, avatar, slot), HUMAN_BONES),
                (node_place(&scene.memory, avatar, slot), SKELETON_NODES),
            ] {
                let old = scene.memory.word(at) as u32;
                for value in [-2, count as i32, i32::MIN, i32::MAX] {
                    scene.memory.put(at, &value.to_le_bytes());
                    let error = scene.bones_error(index, 0..0);
                    check(&error, BONES_STAGE, at, INVALID);
                    assert_eq!(error["value"], value, "{error}");
                    assert_eq!(error["bone"], name, "{error}");
                }
                scene.memory.put(at, &old.to_le_bytes());
            }
        }
        let constant = scene.memory.word(avatar + 0x58);
        for count in [4097, u32::MAX] {
            scene.memory.put(constant + 0x30, &count.to_le_bytes());
            let error = scene.bones_error(index, 0..0);
            check(&error, BONES_STAGE, constant + 0x30, INVALID);
            assert_eq!(error["value"], count, "{error}");
        }
        // There is no skeleton, or there are no nodes of the bones.
        for at in [constant, constant + 0x38] {
            let (mut scene, _) = bound_scene(index, whole);
            for distance in [0, 1] {
                scene.memory.pointer(at, distance);
                let error = scene.bones_error(index, 0..0);
                check(&error, BONES_STAGE, at, INVALID);
            }
        }
    }
}

#[test]
fn bindings_that_cannot_be_are_errors() {
    const INVALID: &str = "InvalidUnityAnimator";
    const TOO_MANY: &str = "TooManyUnityAnimatorBindings";
    for (index, whole) in FORMS {
        let cases: &[(u64, u64, &str)] = match whole {
            true => &[
                (0, SKELETON_NODES as u64 - 1, INVALID),
                (0, u64::MAX, INVALID),
                (8, 0, INVALID),
                (8, UNREADABLE, INVALID),
            ],
            false => &[
                (0, SKELETON_NODES as u64, INVALID),
                (0x18, 4097, TOO_MANY),
                (0x18, u64::MAX, TOO_MANY),
                (0x20, 0, INVALID),
            ],
        };
        for &(offset, value, code) in cases {
            let (mut scene, bindings) = bound_scene(index, whole);
            let at = bindings.address + offset;
            scene.memory.pointer(at, value);
            check(&scene.bones_error(index, 0..0), BONES_STAGE, at, code);
        }
        let (mut scene, bindings) = bound_scene(index, whole);
        let items = bindings.items;
        let error = scene.bones_error(index, items..items + 0x200);
        check(&error, BONES_STAGE, items, "ReadFailed");
        // One form is not taken for the other.
        let form = scene.native(index) + 0x5d5;
        scene.memory.put(form, &[(!whole).into()]);
        let error = scene.bones_error(index, 0..0);
        check(&error, BONES_STAGE, bindings.address, INVALID);
    }
}

#[test]
fn bindings_of_another_version_of_unity_are_not_guessed() {
    use bone_code::*;
    const STAGE: &str = "animator_human_bones_layout";
    for (index, whole) in FORMS {
        let (mut scene, bindings) = bound_scene(index, whole);
        let code = bindings.code;
        let texts = [
            AWAKE, CREATE, INITIALIZE, SETUP, BIND, DIRECT, SEARCHED, CALLBACK,
        ];
        for (part, text) in texts.into_iter().enumerate() {
            // The function that makes the other form does not matter.
            let used = part != if whole { 6 } else { 5 };
            // What is at the place of no version is an error of the whole function.
            let start = code[if part == 4 { 3 } else { part }];
            let mut at = code[part];
            let mut text = text;
            while !text.is_empty() {
                if let Some(rest) = text.strip_prefix('|') {
                    (at, text) = (at + 4, rest);
                    continue;
                }
                let byte = scene.memory.word(at) as u8;
                scene.memory.put(at, &[byte ^ 1]);
                if used {
                    let error = scene.bones_error(index, 0..0);
                    check(&error, STAGE, start, "UnsupportedUnityAnimator");
                } else {
                    assert_eq!(scene.state(index)["human_bones"], scene.bones());
                }
                scene.memory.put(at, &[byte]);
                (at, text) = (at + 1, &text[2..]);
            }
        }
        assert_eq!(scene.state(index)["human_bones"], scene.bones());
        let slot = scene.memory.word(scene.native(index)) + 0x10;
        scene.memory.pointer(slot, 0);
        let error = scene.bones_error(index, 0..0);
        check(&error, STAGE, slot, "InvalidUnityAnimator");
    }
}

const LAYERS: &str = "animator_layers";
const INVALID: &str = "InvalidUnityAnimator";
const UNINITIALIZED: &str = "UninitializedUnityAnimator";
/// What is no finite number, and how an error has it.
const NOT_FINITE: [(f32, &str); 3] = [
    (f32::NAN, "NaN"),
    (f32::INFINITY, "inf"),
    (f32::NEG_INFINITY, "-inf"),
];

/// What the reader has to say of the layers of [`played`].
fn played_layers() -> Value {
    let still = |index: usize, weight: f32| {
        json!({
            "index": index,
            "weight": weight,
            "current": {
                "name_hash": 1001,
                "full_path_hash": i32::MIN + 1001,
                "normalized_time": 12.75,
                "loop": true,
            },
            "next": null,
            "in_transition": false,
            "transition": null,
        })
    };
    let moving = json!({
        "index": 1,
        "weight": 0.5,
        "current": {
            "name_hash": 2002,
            "full_path_hash": i32::MIN + 2002,
            "normalized_time": 0.5,
            "loop": false,
        },
        "next": {
            "name_hash": 2000,
            "full_path_hash": i32::MIN + 2000,
            "normalized_time": 0.125,
            "loop": false,
        },
        "in_transition": true,
        "transition": {"normalized_time": 0.375, "duration": 0.25, "has_fixed_duration": true},
    });
    // The weight of the first is not what the memory has.
    json!([still(0, 1.0), moving, still(2, 0.25)])
}

/// The state of an Animator without its layers.
fn without_layers(mut state: Value) -> Value {
    let all = state.as_object_mut().unwrap();
    all.remove("layers").unwrap();
    all.remove("layers_truncated");
    state
}

/// The state of an Animator without its parameters.
fn without_parameters(mut state: Value) -> Value {
    let all = state.as_object_mut().unwrap();
    all.remove("parameters").unwrap();
    all.remove("parameters_truncated");
    state
}

/// The state of an Animator without its clips.
fn without_clips(mut state: Value) -> Value {
    let all = state.as_object_mut().unwrap();
    all.remove("clips").unwrap();
    all.remove("clips_truncated");
    state
}

/// The state of an Animator without the inputs of what plays.
fn without_playables(mut state: Value) -> Value {
    let all = state.as_object_mut().unwrap();
    all.remove("playable_inputs").unwrap();
    all.remove("playable_inputs_truncated");
    all.remove("playable_inputs_recursive");
    state
}

/// The error of the layers, the parameters, the clips or the inputs in a report, which has the rest of
/// `good`. Only what leads to more of them is an error of another too, and then the same.
#[track_caller]
fn playing_error(report: &Value, name: &str, good: &Value) -> Value {
    let error = report[name].clone();
    assert!(error.is_object(), "{report}");
    let mut wanted = good.clone();
    for (part, without) in [
        (LAYERS_ERROR, without_layers as fn(Value) -> Value),
        (PARAMETERS_ERROR, without_parameters),
        (CLIPS_ERROR, without_clips),
        (PLAYABLES_ERROR, without_playables),
    ] {
        if let Some(found) = report.get(part) {
            assert_eq!(found["address"], error["address"], "{report}");
            assert_eq!(found["error"]["code"], error["error"]["code"], "{report}");
            wanted = without(wanted);
        }
    }
    assert_eq!(report["animator"], wanted, "{report}");
    error
}

impl Scene {
    fn playing(&self, index: usize) -> &Playing {
        &self.animators.playing[index]
    }

    /// Lets an Animator play something else.
    fn play(&mut self, index: usize, layers: &[(u32, f32)], machines: &[Machine]) {
        let native = self.native(index);
        self.animators.playing[index] = self.memory.play(native, index / 2, layers, machines);
        self.memory.allocate(0x200);
    }

    /// The error of the layers, which is the same in both reports. The rest is as in a good scene.
    #[track_caller]
    fn layers_error(&self, index: usize, hole: Range<u64>) -> Value {
        self.playing_error(index, hole, LAYERS_ERROR)
    }

    #[track_caller]
    fn playing_error(&self, index: usize, hole: Range<u64>, name: &str) -> Value {
        let good = Scene::new().state(index);
        let [error, other] = self.reports(index, hole).map(|report| {
            for error in [PARTS[0].1, PARTS[1].1, STATE_ERROR, BONES_ERROR] {
                assert!(report.get(error).is_none(), "{report}");
            }
            playing_error(&report, name, &good)
        });
        assert_eq!(error, other);
        error
    }
}

#[test]
fn every_layer_has_its_own_state_in_each_version() {
    for index in 0..4 {
        let mut scene = Scene::new();
        let state = scene.state(index);
        assert_eq!(state["layers"], played_layers());
        assert_eq!(state["layers_truncated"], false);
        // A disabled Animator keeps what it has.
        scene.memory.put(scene.native(index) + 0x28, &[0]);
        let [component, _] = scene.reports(index, 0..0);
        assert_eq!(component["enabled"], false, "{component}");
        assert_eq!(scene.state(index), state);
    }
}

#[test]
fn a_transition_is_what_the_memory_has_of_it() {
    for index in 0..4 {
        let (layers, mut machines) = played();
        // Both state machines are in a transition, one of them to the state it is in.
        machines[0].next = (1, -0.25);
        machines[0].transition = Some((0.0, 2.5, false));
        let mut scene = Scene::new();
        scene.play(index, &layers, &machines);
        let found = scene.state(index)["layers"].clone();
        for layer in [0, 2] {
            let mut next = found[layer]["current"].clone();
            next["normalized_time"] = json!(-0.25);
            assert_eq!(found[layer]["next"], next);
            assert_eq!(found[layer]["in_transition"], true);
            let transition =
                json!({"normalized_time": 0.0, "duration": 2.5, "has_fixed_duration": false});
            assert_eq!(found[layer]["transition"], transition);
        }
        assert_eq!(found[1], played_layers()[1]);

        // None is, whatever is left of the last.
        machines[0].transition = None;
        machines[1].transition = None;
        scene.play(index, &layers, &machines);
        let mut wanted = played_layers();
        wanted[1]["next"] = Value::Null;
        wanted[1]["transition"] = Value::Null;
        wanted[1]["in_transition"] = json!(false);
        assert_eq!(scene.state(index)["layers"], wanted);
    }
}

#[test]
fn at_most_32_layers_are_read() {
    let (_, machines) = played();
    for index in [0, 2] {
        for count in [0, 1, 31, 32, 33, 1000] {
            let weight = |layer: usize| layer as f32 / 64.0;
            let layers: Vec<_> = (0..count).map(|at| (at as u32 % 2, weight(at))).collect();
            let mut scene = Scene::new();
            scene.play(index, &layers, &machines);
            let state = scene.state(index);
            assert_eq!(state["layers_truncated"], count > 32);
            let found = state["layers"].as_array().unwrap();
            assert_eq!(found.len(), count.min(32));
            for (at, layer) in found.iter().enumerate() {
                let mut wanted = played_layers()[at % 2].clone();
                wanted["index"] = json!(at);
                wanted["weight"] = json!(if at == 0 { 1.0 } else { weight(at) });
                assert_eq!(layer, &wanted);
            }
        }
        let mut scene = Scene::new();
        let at = scene.playing(index).constant;
        for count in [-1, i32::MIN] {
            scene.memory.put(at, &count.to_le_bytes());
            let error = scene.layers_error(index, 0..0);
            check(&error, LAYERS, at, INVALID);
            assert_eq!(error["value"], count, "{error}");
        }
    }
}

#[test]
fn a_state_machine_without_states_is_in_none() {
    let (layers, mut machines) = played();
    machines[0].states = 0;
    for index in [0, 2] {
        let mut scene = Scene::new();
        scene.play(index, &layers, &machines);
        let mut wanted = played_layers();
        for layer in [0, 2] {
            wanted[layer]["current"] = Value::Null;
        }
        assert_eq!(scene.state(index)["layers"], wanted);
    }
}

#[test]
fn weights_and_times_are_finite() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let (weights, memory) = (
            scene.playing(index).weights,
            scene.playing(index).machines[1].0,
        );
        for (at, path) in [
            (weights + 4, "/1/weight"),
            (memory + 0x34, "/1/current/normalized_time"),
            (memory + 0x38, "/1/next/normalized_time"),
            (memory + 0x6c, "/1/transition/normalized_time"),
            (memory + 0x70, "/1/transition/duration"),
        ] {
            let old = scene.memory.word(at) as u32;
            for value in [0.0, -0.5, 1e-40, f32::MAX, f32::MIN] {
                scene.memory.put(at, &value.to_le_bytes());
                let mut wanted = played_layers();
                *wanted.pointer_mut(path).unwrap() = json!(value);
                assert_eq!(scene.state(index)["layers"], wanted, "{path}");
            }
            for (value, text) in NOT_FINITE {
                scene.memory.put(at, &value.to_le_bytes());
                let error = scene.layers_error(index, 0..0);
                check(&error, LAYERS, at, INVALID);
                assert_eq!(error["value"], text, "{error}");
                assert_eq!(error["layer"], 1, "{error}");
            }
            scene.memory.put(at, &old.to_le_bytes());
        }
        // Unity does not look at the weight of the first.
        for value in [f32::NAN, 0.5] {
            scene.memory.put(weights, &value.to_le_bytes());
            assert_eq!(scene.state(index)["layers"], played_layers());
        }
    }
}

#[test]
fn an_animator_that_plays_no_controller_has_null() {
    for index in 0..4 {
        for offset in [0x168, 0x498] {
            let mut scene = Scene::new();
            let mut wanted = without_parameters(without_layers(scene.state(index)));
            wanted = without_playables(without_clips(wanted));
            wanted["playable_inputs"] = Value::Null;
            wanted["clips"] = Value::Null;
            wanted["layers"] = Value::Null;
            wanted["parameters"] = Value::Null;
            scene.memory.pointer(scene.native(index) + offset, 0);
            assert_eq!(scene.state(index), wanted);
        }
    }
}

#[test]
fn a_controller_that_is_not_initialized_is_an_error() {
    for index in 0..4 {
        let good = Scene::new();
        let playing = good.playing(index);
        for (at, value) in [
            (playing.handles, 0),
            (playing.node + 0x20, 8),
            (playing.playable + 0x128, 0),
        ] {
            let mut scene = Scene::new();
            scene.memory.pointer(at, value);
            check(&scene.layers_error(index, 0..0), LAYERS, at, UNINITIALIZED);
        }
    }
}

#[test]
fn what_cannot_lead_to_the_layers_is_an_error() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let playing = scene.playing(index);
        let (constant, memory, table) = (playing.constant, playing.memory, playing.table);
        let machine = playing.machines[0].1;
        for at in [
            scene.native(index) + 0x488,
            playing.handles,
            playing.node + 0x28,
            playing.playable + 0x100,
            playing.playable + 0x118,
            playing.playable + 0x128,
        ] {
            let old = scene.memory.word(at);
            for pointer in [UNREADABLE, old + 4, u64::MAX] {
                scene.memory.pointer(at, pointer);
                check(&scene.layers_error(index, 0..0), LAYERS, at, INVALID);
            }
            scene.memory.pointer(at, old);
        }
        // Something else plays.
        let initialized = scene.memory.word(table);
        scene.memory.pointer(table, initialized + 0x10);
        check(&scene.layers_error(index, 0..0), LAYERS, table, INVALID);
        scene.memory.pointer(table, initialized);

        let follow = |at: u64| at.wrapping_add(scene.memory.word(at));
        let arrays = [
            constant + 8,
            constant + 0x18,
            memory + 8,
            memory + 0x18,
            machine + 8,
        ];
        let [layers, machines, memories, _, states] = arrays.map(follow);
        // The first state machine is in its second state.
        let items = [layers, machines, memories, states + 8];
        for at in arrays.into_iter().chain(items) {
            let old = scene.memory.word(at);
            for distance in [0, 1, UNREADABLE.wrapping_sub(at), u64::MAX - at] {
                scene.memory.pointer(at, distance);
                check(&scene.layers_error(index, 0..0), LAYERS, at, INVALID);
            }
            scene.memory.pointer(at, old);
        }
        assert_eq!(scene.state(index)["layers"], played_layers());
    }
}

#[test]
fn states_and_flags_that_cannot_be_are_errors() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let (memory, _, states) = &scene.playing(index).machines[1];
        let (memory, state) = (*memory, states[2]);
        for (at, value) in [
            (memory + 0x18, 3),
            (memory + 0x18, u32::MAX),
            (memory + 0x1c, 3),
            (memory + 0x1c, u32::MAX),
        ] {
            let old = scene.memory.word(at) as u32;
            scene.memory.put(at, &value.to_le_bytes());
            let error = scene.layers_error(index, 0..0);
            check(&error, LAYERS, at, INVALID);
            assert_eq!(error["value"], value, "{error}");
            assert_eq!(error["layer"], 1, "{error}");
            scene.memory.put(at, &old.to_le_bytes());
        }
        for at in [memory + 0x79, memory + 0x7c, state + 0x5a] {
            let old = scene.memory.word(at) as u8;
            for value in [2, 0xff] {
                scene.memory.put(at, &[value]);
                let error = scene.layers_error(index, 0..0);
                check(&error, LAYERS, at, INVALID);
                assert_eq!(error["value"], value, "{error}");
                assert_eq!(error["layer"], 1, "{error}");
            }
            scene.memory.put(at, &[old]);
        }
        // There is no such state machine.
        let layer = scene.playing(index).layers[2];
        scene.memory.put(layer, &u32::MAX.to_le_bytes());
        let good = Scene::new().state(index);
        for report in scene.reports(index, 0..0) {
            // What is read first of the state machines is not the same for the layers and the clips.
            for (error, stage) in [(LAYERS_ERROR, LAYERS), (CLIPS_ERROR, CLIPS_STAGE)] {
                assert_eq!(report[error]["stage"], stage, "{report}");
                assert_eq!(report[error]["error"]["code"], "ReadFailed", "{report}");
            }
            assert!(report.get(PARAMETERS_ERROR).is_none(), "{report}");
            let wanted = without_clips(without_layers(good.clone()));
            assert_eq!(report["animator"], wanted, "{report}");
        }
    }
}

#[test]
fn layers_that_cannot_be_read_leave_the_rest() {
    for index in [0, 2] {
        let scene = Scene::new();
        let (native, playing) = (scene.native(index), scene.playing(index));
        let (memory, constant, states) = &playing.machines[0];
        for at in [
            native + 0x168,
            native + 0x488,
            playing.handles,
            playing.node + 0x20,
            playing.playable + 0x100,
            playing.table,
            playing.constant,
            playing.constant + 8,
            playing.memory + 0x18,
            playing.weights + 4,
            playing.layers[0],
            *memory,
            *constant,
            constant + 8,
            states[1] + 0x30,
        ] {
            let error = scene.layers_error(index, at..at + 1);
            check(&error, LAYERS, at, "ReadFailed");
        }
    }
}

#[test]
fn layers_of_another_version_of_unity_are_not_guessed() {
    use layer_code::*;
    const LAYOUT: &str = "animator_layers_layout";
    for index in [0, 2] {
        let mut scene = Scene::new();
        let good = scene.state(index);
        let managed = scene.memory.managed_of(scene.native(index));
        let start = scene.method(index, 0x20);
        let report = |scene: &Scene| inspect_managed_object(&Target(&scene.memory, 0..0), managed);
        let fails = |scene: &Scene, address: u64| {
            let report = report(scene);
            let error = playing_error(&report, LAYERS_ERROR, &good);
            check(&error, LAYOUT, address, "UnsupportedUnityAnimator");
        };
        let texts = [
            CACHE,
            INITIALIZED,
            VALIDATE,
            WEIGHT,
            STATE[index / 2],
            TRANSITION,
        ];
        // Which distance of each has to lead to `VALIDATE`.
        let calls = [None, None, None, Some(1), Some(0), Some(0)];
        for (part, text) in texts.into_iter().enumerate() {
            let code = start + PLACES[index / 2][part];
            // What is at the place of no version is an error of where it is looked for from.
            let address = if part == 0 { start } else { code };
            let mut at = code;
            for (number, bytes) in text.split('|').enumerate() {
                if number > 0 {
                    let distance = scene.memory.word(at) as u32;
                    scene.memory.put(at, &(distance + 1).to_le_bytes());
                    if calls[part] == Some(number - 1) {
                        fails(&scene, address);
                    } else {
                        assert_eq!(report(&scene)["animator"], good);
                    }
                    scene.memory.put(at, &distance.to_le_bytes());
                    at += 4;
                }
                for _ in 0..bytes.len() / 2 {
                    let byte = scene.memory.word(at) as u8;
                    scene.memory.put(at, &[byte ^ 1]);
                    fails(&scene, address);
                    scene.memory.put(at, &[byte]);
                    at += 1;
                }
            }
            let error = scene.layers_error(index, code..code + 1);
            check(&error, LAYOUT, code, "ReadFailed");
        }
        assert_eq!(scene.state(index), good);
    }
}

/// Memory in which something changes after each read of one address.
struct Changing<F> {
    /// Also how often it was read.
    memory: Mutex<(UnityMemory, usize)>,
    at: u64,
    change: F,
}

impl<F: Fn(usize, &mut UnityMemory) + Send + Sync> MemoryAccess for Changing<F> {
    fn info(&self) -> RootInfo {
        Target(&self.memory.lock().unwrap().0, 0..0).info()
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        Ok(vec![])
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        Ok(vec![])
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        let (memory, count) = &mut *self.memory.lock().unwrap();
        let bytes = Target(memory, 0..0).read(address, len);
        if address == self.at {
            *count += 1;
            (self.change)(*count, memory);
        }
        bytes
    }

    fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
        Err(TypedFailure::write_failed(address, "read only"))
    }
}

/// The report of an Animator of a scene in which this changes each time that the memory of the second
/// state machine was read, and how often that was.
fn while_changing(
    scene: Scene,
    index: usize,
    change: impl Fn(usize, &mut UnityMemory) + Send + Sync,
) -> (Value, usize) {
    let at = scene.playing(index).machines[1].0;
    changing_after(scene, index, at, change)
}

/// The same when this changes each time that `at` was read.
fn changing_after(
    scene: Scene,
    index: usize,
    at: u64,
    change: impl Fn(usize, &mut UnityMemory) + Send + Sync,
) -> (Value, usize) {
    let root = Changing {
        at,
        memory: Mutex::new((scene.memory, 0)),
        change,
    };
    let (memory, native) = (&root.memory, scene.animators.natives[index]);
    let managed = memory.lock().unwrap().0.managed_of(native);
    let report = inspect_managed_object(&root, managed);
    let count = memory.lock().unwrap().1;
    (report, count)
}

#[test]
fn layers_that_change_while_they_are_read_are_read_again() {
    for index in [0, 2] {
        // The transition ends after the first read.
        let scene = Scene::new();
        let memory = scene.playing(index).machines[1].0;
        let (report, count) = while_changing(scene, index, |count, target| {
            if count == 1 {
                target.put(memory + 0x18, &0u32.to_le_bytes());
                target.put(memory + 0x79, &[0]);
            }
        });
        let layer = &report["animator"]["layers"][1];
        assert_eq!(layer["current"]["name_hash"], 2000, "{report}");
        assert_eq!(layer["in_transition"], false, "{report}");
        assert_eq!(layer["next"], Value::Null, "{report}");
        assert_eq!(count, 4);

        // It is in another state each time.
        for offset in [0x18, 0x1c] {
            let scene = Scene::new();
            let native = scene.native(index);
            let good = without_layers(scene.state(index));
            let (report, count) = while_changing(scene, index, |count, target| {
                target.put(memory + offset, &(count as u32 % 2).to_le_bytes());
            });
            let error = &report[LAYERS_ERROR];
            check(error, LAYERS, native + 0x488, "UnityAnimatorChanged");
            assert_eq!(report["animator"], good);
            assert_eq!(count, 6);
        }

        // Only the time goes on, as it always does.
        let (report, count) = while_changing(Scene::new(), index, |count, target| {
            target.put(memory + 0x34, &(count as f32).to_le_bytes());
        });
        assert_eq!(report["animator"]["layers"], played_layers());
        assert_eq!(count, 2);
    }
}

#[test]
fn a_controller_that_is_replaced_while_it_is_read_is_not_mixed() {
    for index in [0, 2] {
        // Another one plays in the same place, and what is left of the first is no longer valid.
        let mut scene = Scene::new();
        let old = scene.playing(index);
        let (node, playable, machine) = (old.node, old.playable, old.machines[0].1);
        let (_, machines) = played();
        let native = scene.native(index);
        let fields = [0x168, 0x488, 0x498].map(|at| (native + at, scene.memory.word(native + at)));
        let new = scene
            .memory
            .play(native, index / 2, &[(0, 1.0)], &machines[1..]);
        scene.memory.allocate(0x200);
        for (at, value) in fields {
            scene.memory.pointer(at, value);
        }
        assert_eq!(scene.state(index)["layers"], played_layers());
        let (report, count) = while_changing(scene, index, |_, target| {
            target.pointer(node + 0x28, new.playable);
            target.pointer(machine + 8, 0);
            target.pointer(playable + 0x128, 0);
        });
        let layers = report["animator"]["layers"].as_array().unwrap();
        assert_eq!(layers.len(), 1, "{report}");
        assert_eq!(layers[0]["current"]["name_hash"], 1002, "{report}");
        assert_eq!(layers[0]["next"]["name_hash"], 1000, "{report}");
        assert_eq!(count, 1);

        // None plays any more.
        let (report, count) = while_changing(Scene::new(), index, |_, target| {
            target.pointer(native + 0x498, 0);
        });
        assert_eq!(report["animator"]["layers"], Value::Null, "{report}");
        assert!(report["animator"].get("layers_truncated").is_none());
        assert!(report.get(LAYERS_ERROR).is_none(), "{report}");
        assert_eq!(count, 1);

        // It is a new one each time.
        let handles = Scene::new().playing(index).handles;
        let (report, count) = while_changing(Scene::new(), index, |count, target| {
            let version = 6 + 2 * count as u32;
            for at in [handles + 8, node + 0x20] {
                target.put(at, &version.to_le_bytes());
            }
        });
        let error = &report[LAYERS_ERROR];
        check(error, LAYERS, native + 0x488, "UnityAnimatorChanged");
        assert_eq!(count, 3);
    }
}

const PARAMETERS: &str = "animator_parameters";

/// What the reader has to say of these parameters.
fn reported(parameters: &[Parameter]) -> Value {
    let report = |(index, parameter): (usize, &Parameter)| {
        let (kind, value) = match *parameter {
            Parameter::Float(value) => ("float", json!(value)),
            Parameter::Int(value) => ("int", json!(value)),
            Parameter::Bool(value) => ("bool", json!(value)),
            Parameter::Trigger(value) => ("trigger", json!(value)),
        };
        json!({
            "index": index,
            "name": null,
            "name_hash": parameter_hash(index),
            "type": kind,
            "value": value,
        })
    };
    parameters.iter().enumerate().map(report).collect()
}

impl Scene {
    /// Gives the controller that an Animator plays other parameters.
    fn set_parameters(&mut self, index: usize, all: &[Parameter]) {
        let Playing {
            constant, memory, ..
        } = *self.playing(index);
        self.animators.playing[index].parameters = self.memory.parameters(constant, memory, all);
        self.memory.allocate(0x200);
    }

    /// The error of the parameters, like that of the layers.
    #[track_caller]
    fn parameters_error(&self, index: usize, hole: Range<u64>) -> Value {
        self.playing_error(index, hole, PARAMETERS_ERROR)
    }
}

#[test]
fn every_parameter_has_its_type_and_value_in_each_version() {
    for index in 0..4 {
        let mut scene = Scene::new();
        let state = scene.state(index);
        assert_eq!(state["parameters"], reported(&played_parameters()));
        assert_eq!(state["parameters_truncated"], false);
        assert_eq!(state["parameters"][1]["value"], -7);
        assert_eq!(state["parameters"][2]["value"], false);
        assert_eq!(state["parameters"][5]["value"], true);

        use Parameter::*;
        let others = [
            Int(i32::MIN),
            Int(-1),
            Int(0),
            Float(-0.5),
            Float(1e-40),
            Float(f32::MAX),
            Float(f32::MIN),
            Trigger(true),
            Trigger(false),
        ];
        scene.set_parameters(index, &others);
        assert_eq!(scene.state(index)["parameters"], reported(&others));
        // One type is enough.
        for parameter in [Float(1.5), Int(-2), Bool(true), Trigger(true)] {
            scene.set_parameters(index, &[parameter]);
            assert_eq!(scene.state(index)["parameters"], reported(&[parameter]));
        }
    }
}

#[test]
fn at_most_256_parameters_are_read() {
    for index in [0, 2] {
        for count in [0, 1, 255, 256, 257, 1000] {
            let all = played_parameters().into_iter().cycle().take(count);
            let all: Vec<_> = all.collect();
            let mut scene = Scene::new();
            scene.set_parameters(index, &all);
            let state = scene.state(index);
            assert_eq!(state["parameters"], reported(&all[..count.min(256)]));
            assert_eq!(state["parameters_truncated"], count > 256);
        }
        // A controller without the list has none either.
        let mut scene = Scene::new();
        let constant = scene.playing(index).constant;
        scene.memory.pointer(constant + 0x20, 0);
        assert_eq!(scene.state(index)["parameters"], json!([]));

        let mut scene = Scene::new();
        let at = scene.playing(index).parameters.constant;
        for count in [-1, i32::MIN] {
            scene.memory.put(at, &count.to_le_bytes());
            let error = scene.parameters_error(index, 0..0);
            check(&error, PARAMETERS, at, INVALID);
            assert_eq!(error["value"], count, "{error}");
        }
    }
}

#[test]
fn parameters_that_cannot_be_are_errors() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let parameters = &scene.playing(index).parameters;
        let (entries, values) = (parameters.entries, parameters.values.clone());
        let fails = |scene: &Scene, parameter: usize, at: u64, value: Value| {
            let error = scene.parameters_error(index, 0..0);
            check(&error, PARAMETERS, at, INVALID);
            assert_eq!(error["value"], value, "{error}");
            assert_eq!(error["parameter"], parameter, "{error}");
        };
        for (value, text) in NOT_FINITE {
            scene.memory.put(values[4], &value.to_le_bytes());
            fails(&scene, 4, values[4], json!(text));
        }
        scene.memory.put(values[4], &(-1.25f32).to_le_bytes());
        for parameter in [2, 3] {
            let old = scene.memory.word(values[parameter]) as u8;
            for value in [2, 0xff] {
                scene.memory.put(values[parameter], &[value]);
                fails(&scene, parameter, values[parameter], json!(value));
            }
            scene.memory.put(values[parameter], &[old]);
        }
        let at = entries + 3 * 0xc;
        for kind in [0u32, 2, 5, 8, 10, u32::MAX] {
            scene.memory.put(at + 4, &kind.to_le_bytes());
            fails(&scene, 3, at + 4, json!(kind));
        }
        scene.memory.put(at + 4, &4u32.to_le_bytes());
        // The bools and the triggers are 4 together.
        let old = scene.memory.word(at + 8) as u32;
        for value in [4, u32::MAX] {
            scene.memory.put(at + 8, &value.to_le_bytes());
            fails(&scene, 3, at + 8, json!(value));
        }
        scene.memory.put(at + 8, &old.to_le_bytes());
        assert_eq!(scene.state(index), Scene::new().state(index));
    }
}

#[test]
fn what_cannot_lead_to_the_parameters_is_an_error() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let playing = scene.playing(index);
        let Parameters {
            constant,
            entries,
            arrays,
            ref values,
        } = playing.parameters;
        let first = values[0];
        let (native, node, playable) = (scene.native(index), playing.node, playing.playable);
        let places = [
            (playing.constant + 0x20, false),
            (constant + 8, true),
            (playing.memory + 0x20, true),
            (arrays + 0x38, true),
            (arrays + 0x48, true),
            (arrays + 0x58, true),
        ];
        for (at, needed) in places {
            let old = scene.memory.word(at);
            for distance in [0, UNREADABLE.wrapping_sub(at), u64::MAX - at] {
                // Without a list there are no parameters.
                if distance == 0 && !needed {
                    continue;
                }
                scene.memory.pointer(at, distance);
                let error = scene.parameters_error(index, 0..0);
                check(&error, PARAMETERS, at, INVALID);
            }
            scene.memory.pointer(at, old);
            let error = scene.parameters_error(index, at..at + 1);
            check(&error, PARAMETERS, at, "ReadFailed");
        }
        for at in [constant, entries, arrays + 0x30, first] {
            let error = scene.parameters_error(index, at..at + 1);
            check(&error, PARAMETERS, at, "ReadFailed");
        }
        // What leads to the layers too is an error of both.
        for (at, value) in [(node + 0x20, 8), (playable + 0x128, 0)] {
            let old = scene.memory.word(at);
            scene.memory.pointer(at, value);
            let error = scene.parameters_error(index, 0..0);
            check(&error, PARAMETERS, at, UNINITIALIZED);
            scene.memory.pointer(at, old);
        }
        let at = native + 0x488;
        check(
            &scene.parameters_error(index, at..at + 1),
            PARAMETERS,
            at,
            "ReadFailed",
        );
        assert_eq!(scene.state(index), Scene::new().state(index));
    }
}

#[test]
fn parameters_of_another_version_of_unity_are_not_guessed() {
    use parameter_code::*;
    const LAYOUT: &str = "animator_parameters_layout";
    for index in [0, 2] {
        let mut scene = Scene::new();
        let good = scene.state(index);
        let managed = scene.memory.managed_of(scene.native(index));
        let start = scene.method(index, 0x20);
        let report = |scene: &Scene| inspect_managed_object(&Target(&scene.memory, 0..0), managed);
        for (place, text) in PLACES[index / 2].into_iter().zip(TEXTS[index / 2]) {
            let code = start + place;
            let mut at = code;
            for (number, bytes) in text.split('|').enumerate() {
                if number > 0 {
                    // Where the call leads does not matter.
                    let distance = scene.memory.word(at) as u32;
                    scene.memory.put(at, &(distance + 1).to_le_bytes());
                    assert_eq!(report(&scene)["animator"], good);
                    scene.memory.put(at, &distance.to_le_bytes());
                    at += 4;
                }
                for _ in 0..bytes.len() / 2 {
                    let byte = scene.memory.word(at) as u8;
                    scene.memory.put(at, &[byte ^ 1]);
                    let report = report(&scene);
                    let error = playing_error(&report, PARAMETERS_ERROR, &good);
                    check(&error, LAYOUT, code, "UnsupportedUnityAnimator");
                    assert!(report.get(LAYERS_ERROR).is_none(), "{report}");
                    scene.memory.put(at, &[byte]);
                    at += 1;
                }
            }
            let error = scene.parameters_error(index, code..code + 1);
            check(&error, LAYOUT, code, "ReadFailed");
        }
        // Nor is what both need.
        for place in &layer_code::PLACES[index / 2][..2] {
            let at = start + place;
            let byte = scene.memory.word(at) as u8;
            scene.memory.put(at, &[byte ^ 1]);
            let error = scene.parameters_error(index, 0..0);
            assert_eq!(error["stage"], LAYOUT, "{error}");
            assert_eq!(error["error"]["code"], "UnsupportedUnityAnimator");
            scene.memory.put(at, &[byte]);
        }
        assert_eq!(scene.state(index), good);
    }
}

#[test]
fn parameters_that_change_while_they_are_read_are_not_mixed() {
    for index in [0, 2] {
        let good = Scene::new();
        let native = good.native(index);
        let parameters = &good.playing(index).parameters;
        let (entries, values) = (parameters.entries, parameters.values.clone());
        let state = good.state(index);

        // Two change together once, after the values or only the entries were read.
        for at in [values[0], entries] {
            let (report, count) = changing_after(Scene::new(), index, at, |count, target| {
                if count == 1 {
                    target.put(values[0], &0.75f32.to_le_bytes());
                    target.put(values[5], &[0]);
                }
            });
            let mut wanted = state.clone();
            wanted["parameters"][0]["value"] = json!(0.75);
            wanted["parameters"][5]["value"] = json!(false);
            assert_eq!(report["animator"], wanted, "{report}");
            assert_eq!(count, if at == entries { 2 } else { 4 });
        }

        // A value, a type or a hash is another one each time.
        let float = |count: usize| (count as f32).to_le_bytes();
        let hash = |count: usize| (count as u32).to_le_bytes();
        let kind = |count: usize| (if count.is_multiple_of(2) { 9u32 } else { 4 }).to_le_bytes();
        let unknown = |count: usize| (count as u32 + 100).to_le_bytes();
        for (at, value) in [
            (values[0], &float as &(dyn Fn(usize) -> [u8; 4] + Sync)),
            (entries, &hash),
            (entries + 2 * 0xc + 4, &kind),
            (entries + 2 * 0xc + 4, &unknown),
        ] {
            let change = |count: usize, target: &mut UnityMemory| target.put(at, &value(count));
            let (report, count) = changing_after(Scene::new(), index, entries, change);
            let error = playing_error(&report, PARAMETERS_ERROR, &state);
            check(&error, PARAMETERS, native + 0x488, "UnityAnimatorChanged");
            assert!(report.get(LAYERS_ERROR).is_none(), "{report}");
            assert_eq!(count, 6);
        }
    }
}

#[test]
fn a_controller_that_is_replaced_while_its_parameters_are_read_is_not_mixed() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let native = scene.native(index);
        let old = scene.playing(index);
        let (handles, node, entries) = (old.handles, old.node, old.parameters.entries);
        let fields = [0x168, 0x488, 0x498].map(|at| (native + at, scene.memory.word(native + at)));
        let (layers, machines) = played();
        let new = scene.memory.play(native, index / 2, &layers, &machines);
        let others = [Parameter::Int(-3), Parameter::Trigger(true)];
        scene.memory.parameters(new.constant, new.memory, &others);
        scene.memory.allocate(0x200);
        for (at, value) in fields {
            scene.memory.pointer(at, value);
        }
        // What is left of the first does not change, so that only the controller says so.
        let (report, count) = changing_after(scene, index, entries, |_, target| {
            target.pointer(node + 0x28, new.playable);
        });
        assert_eq!(report["animator"]["parameters"], reported(&others));
        assert_eq!(count, 2);

        // None plays any more.
        let (report, count) = changing_after(Scene::new(), index, entries, |_, target| {
            target.pointer(native + 0x498, 0);
        });
        assert_eq!(report["animator"]["parameters"], Value::Null, "{report}");
        assert!(report["animator"].get("parameters_truncated").is_none());
        assert!(report.get(PARAMETERS_ERROR).is_none(), "{report}");
        assert_eq!(count, 2);

        // It is a new one each time.
        let state = Scene::new().state(index);
        let (report, count) = changing_after(Scene::new(), index, entries, |count, target| {
            let version = 6 + 2 * count as u32;
            for at in [handles + 8, node + 0x20] {
                target.put(at, &version.to_le_bytes());
            }
        });
        let error = playing_error(&report, PARAMETERS_ERROR, &state);
        check(&error, PARAMETERS, native + 0x488, "UnityAnimatorChanged");
        assert_eq!(count, 6);
    }
}

const CLIPS_STAGE: &str = "animator_clips";

/// A clip that should be reported: its layer, whether the next state plays it, its input, its index in
/// [`CLIPS`] and its weight.
type Wanted = (usize, bool, usize, usize, f32);

/// The clips of [`played`]. Layers with the same state machine have a motion set each.
const PLAYED_CLIPS: [Wanted; 5] = [
    (0, false, 0, 0, 1.0),
    (1, false, 0, 0, 0.25 * 0.625),
    (1, false, 1, 1, 0.75 * 0.625),
    (1, true, 0, 2, 0.375),
    (2, false, 0, 3, 1.0),
];

/// What the reader has to say of these clips of what is played.
fn reported_clips(playing: &Playing, clips: &[(i32, u64)], wanted: &[Wanted]) -> Value {
    let report = |&(layer, next, input, clip, weight): &Wanted| {
        let (id, address) = clips[clip];
        json!({
            "layer": layer,
            "state": if next { "next" } else { "current" },
            "clip": {"address": hex(address), "instance_id": id},
            "weight": weight,
            "leaf": hex(playing.clips[layer].states[usize::from(next)].playables[input]),
        })
    };
    wanted.iter().map(report).collect()
}

impl Scene {
    fn clips(&self, index: usize, wanted: &[Wanted]) -> Value {
        reported_clips(self.playing(index), &self.animators.clips, wanted)
    }

    #[track_caller]
    fn has_clips(&self, index: usize, wanted: &[Wanted]) {
        let state = self.state(index);
        assert_eq!(state["clips"], self.clips(index, wanted));
        assert_eq!(state["clips_truncated"], false);
    }

    /// The error of the clips, like that of the layers.
    #[track_caller]
    fn clips_error(&self, index: usize, hole: Range<u64>) -> Value {
        self.playing_error(index, hole, CLIPS_ERROR)
    }

    /// Lets a state of a layer play other clips, which are their indices in [`CLIPS`] and weights.
    fn set_clips(&mut self, index: usize, layer: usize, state: usize, clips: &[(usize, f32)]) {
        let clips: Vec<_> = clips
            .iter()
            .map(|(at, weight)| (CLIPS[*at], *weight))
            .collect();
        let mixer = self.memory.clip_mixer(self.native(index), &clips);
        self.memory.allocate(0x200);
        let of_layer = &mut self.animators.playing[index].clips[layer];
        let at = of_layer.mixer.inputs + state as u64 * 0x10;
        self.memory.pointer(at, mixer.playable);
        of_layer.states[state] = mixer;
    }

    /// Where the second layer has whether its transition was interrupted, and whether its inputs are
    /// swapped.
    fn clip_flags(&self, index: usize) -> [u64; 2] {
        let playing = self.playing(index);
        [playing.machines[1].0 + 0x78, playing.workspaces[1] + 0x1b]
    }
}

#[test]
fn every_state_has_its_clips_in_each_version() {
    for index in 0..4 {
        let mut scene = Scene::new();
        scene.has_clips(index, &PLAYED_CLIPS);
        // A disabled Animator keeps what it has.
        scene.memory.put(scene.native(index) + 0x28, &[0]);
        let [component, _] = scene.reports(index, 0..0);
        assert_eq!(component["enabled"], false, "{component}");
        scene.has_clips(index, &PLAYED_CLIPS);
    }
}

#[test]
fn the_clips_of_a_blend_are_in_order_and_can_repeat() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        // Neither do the weights have to be from 0 to 1, nor is their sum 1.
        let blend = [
            (2, 0.5),
            (0, 0.0),
            (2, 0.25),
            (1, -0.0),
            (1, -0.5),
            (3, 7.0),
            (0, 1e-40),
            (3, 1.0),
            (1, 1.0),
        ];
        scene.set_clips(index, 0, 0, &blend);
        let mixer = scene.playing(index).clips[0].states[0].clone();
        // A playable without a clip, no playable, and one in the last input, which is that of none.
        scene.memory.pointer(mixer.playables[7] + 0x1c0, 0);
        scene.memory.pointer(mixer.inputs + 8 * 0x10, 0);
        let last = mixer.inputs + 9 * 0x10;
        scene.memory.pointer(last, mixer.playables[0]);
        scene.memory.put(last + 8, &1f32.to_le_bytes());
        // What is not played is not looked at.
        scene.memory.pointer(mixer.playables[1], UNREADABLE);
        let mut wanted = vec![
            (0, false, 0, 2, 0.5),
            (0, false, 2, 2, 0.25),
            (0, false, 4, 1, -0.5),
            (0, false, 5, 3, 7.0),
            (0, false, 6, 0, 1e-40),
        ];
        wanted.extend(&PLAYED_CLIPS[1..]);
        scene.has_clips(index, &wanted);

        // One playable can be there twice too.
        scene
            .memory
            .pointer(mixer.inputs + 2 * 0x10, mixer.playables[0]);
        let clips = scene.state(index)["clips"].clone();
        assert_eq!(clips[0]["leaf"], clips[1]["leaf"]);
        assert_eq!(clips[1]["weight"], 0.25);
    }
}

#[test]
fn a_clip_is_the_one_that_replaced_that_of_the_controller() {
    for index in [1, 3] {
        let mut scene = Scene::new();
        let leaf = scene.playing(index).clips[0].states[0].playables[0];
        let clip = scene.animators.clips[3].1;
        scene.memory.pointer(leaf + 0x1c0, clip);
        let mut wanted = PLAYED_CLIPS;
        wanted[0].3 = 3;
        scene.has_clips(index, &wanted);
    }
}

#[test]
fn a_transition_has_the_clips_that_unity_has_for_it() {
    let [first, a, b, c, last] = PLAYED_CLIPS;
    let swapped = (1, false, 0, 2, 0.375);
    for index in 0..4 {
        for (flags, moving) in [
            ([0, 0], &[a, b, c][..]),
            // The current state is a pose then.
            ([1, 0], &[c]),
            // What was the next state is the current one.
            ([0, 1], &[swapped]),
            ([1, 1], &[]),
            ([0xff, 0], &[c]),
        ] {
            let mut scene = Scene::new();
            for (at, flag) in scene.clip_flags(index).into_iter().zip(flags) {
                scene.memory.put(at, &[flag]);
            }
            let mut wanted = [&[first][..], moving, &[last]].concat();
            if flags == [0, 1] {
                // The playable is that of the other input.
                let state = scene.state(index);
                let playable = scene.playing(index).clips[1].states[1].playables[0];
                assert_eq!(state["clips"][1]["leaf"], hex(playable));
                let of_layer = &mut scene.animators.playing[index].clips[1];
                of_layer.states[0] = of_layer.states[1].clone();
            }
            scene.has_clips(index, &wanted);

            // A synced layer has its own motion set, but the flags of the state machine.
            let layers = [(1, 1.0), (1, 1.0)];
            scene.play(index, &layers, &played().1);
            for (at, flag) in scene.clip_flags(index).into_iter().zip(flags) {
                scene.memory.put(at, &[flag]);
            }
            let synced = moving.iter().map(|one| (0, one.1, one.2, one.3, one.4));
            wanted = synced.chain(moving.iter().copied()).collect();
            if flags == [0, 1] {
                for of_layer in &mut scene.animators.playing[index].clips {
                    of_layer.states[0] = of_layer.states[1].clone();
                }
            }
            scene.has_clips(index, &wanted);
        }
    }
}

#[test]
fn the_weight_of_a_clip_is_rounded_as_in_unity() {
    for index in [0, 2] {
        for weight in [0.1f32, 0.3, 1e-10, 0.99, -0.5, 1.5] {
            let mut scene = Scene::new();
            let at = scene.playing(index).clips[1].mixer.inputs + 8;
            scene.memory.put(at, &weight.to_le_bytes());
            // The weight of the other input does not count.
            scene.memory.put(at + 0x10, &f32::NAN.to_le_bytes());
            let (rest, mut wanted) = (1.0 - weight, PLAYED_CLIPS);
            wanted[1].4 = (1.0 - rest) * 0.25;
            wanted[2].4 = (1.0 - rest) * 0.75;
            wanted[3].4 = rest;
            scene.has_clips(index, &wanted);
        }
    }
}

#[test]
fn weights_of_clips_are_finite() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let LayerClips { mixer, states } = scene.playing(index).clips[1].clone();
        for (at, state) in [
            (mixer.inputs + 8, "current"),
            (states[0].inputs + 0x18, "current"),
            (states[1].inputs + 8, "next"),
        ] {
            let old = scene.memory.word(at) as u32;
            for (value, text) in NOT_FINITE {
                scene.memory.put(at, &value.to_le_bytes());
                let error = scene.clips_error(index, 0..0);
                check(&error, CLIPS_STAGE, at, INVALID);
                assert_eq!(error["value"], text, "{error}");
                assert_eq!(error["layer"], 1, "{error}");
                assert_eq!(error["state"], state, "{error}");
            }
            scene.memory.put(at, &old.to_le_bytes());
        }
        // Each is, but not both together.
        scene.memory.put(mixer.inputs + 8, &4f32.to_le_bytes());
        scene
            .memory
            .put(states[0].inputs + 8, &f32::MAX.to_le_bytes());
        let error = scene.clips_error(index, 0..0);
        check(&error, CLIPS_STAGE, states[0].inputs + 8, INVALID);
        assert_eq!(error["value"], "inf", "{error}");
    }
}

#[test]
fn at_most_64_clips_of_a_state_are_read() {
    for index in [0, 2] {
        for count in [63, 64, 65, 200] {
            let mut scene = Scene::new();
            // Those that do not play are not counted.
            let mut all: Vec<_> = (0..count).map(|at| (at % 4, 0.5)).collect();
            all.extend([(0, 0.0); 5]);
            scene.set_clips(index, 1, 0, &all);
            let clips = |next: bool, weight: f32| {
                let clip = move |at: usize| (1, next, at, at % 4, 0.5 * weight);
                (0..count.min(64)).map(clip)
            };
            let [first, .., c, last] = PLAYED_CLIPS;
            let wanted = |next: Vec<Wanted>| {
                let all = [first].into_iter().chain(clips(false, 0.625));
                all.chain(next).chain([last]).collect::<Vec<_>>()
            };
            let state = scene.state(index);
            assert_eq!(state["clips"], scene.clips(index, &wanted(vec![c])));
            assert_eq!(state["clips_truncated"], count > 64);
            // The other state has as many.
            scene.set_clips(index, 1, 1, &all);
            let state = scene.state(index);
            let next = clips(true, 0.375).collect();
            assert_eq!(state["clips"], scene.clips(index, &wanted(next)));
            assert_eq!(state["clips_truncated"], count > 64);
        }
    }
}

#[test]
fn a_mixer_without_inputs_plays_no_clip() {
    for index in [0, 2] {
        let scene = Scene::new();
        let LayerClips { mixer, states } = scene.playing(index).clips[0].clone();
        // No inputs, only the last one, or no mixer for the state.
        for (at, value) in [
            (mixer.connections + 0x30, 0),
            (states[0].connections + 0x30, 0),
            (states[0].connections + 0x30, 1),
            (mixer.inputs, 0),
        ] {
            let mut scene = Scene::new();
            scene.memory.pointer(at, value);
            if at != mixer.inputs && value == 0 {
                scene.memory.pointer(at - 0x10, 0);
            }
            scene.has_clips(index, &PLAYED_CLIPS[1..]);
        }
        // None plays at all.
        let mut scene = Scene::new();
        scene.play(index, &[], &played().1);
        scene.has_clips(index, &[]);

        for at in [mixer.connections, states[0].connections].map(|at| at + 0x30) {
            for count in [4097, u64::MAX] {
                let mut scene = Scene::new();
                scene.memory.pointer(at, count);
                let error = scene.clips_error(index, 0..0);
                check(&error, CLIPS_STAGE, at, INVALID);
                assert_eq!(error["value"], count, "{error}");
                assert_eq!(error["layer"], 0, "{error}");
            }
        }
        // The mixer of the layer has no input for the next state.
        let mut scene = Scene::new();
        scene.memory.pointer(mixer.connections + 0x30, 1);
        let error = scene.clips_error(index, 0..0);
        check(&error, CLIPS_STAGE, mixer.playable, INVALID);
        assert_eq!(error["state"], "next", "{error}");
    }
}

#[test]
fn a_clip_has_to_be_the_one_that_unity_knows() {
    const STAGE: &str = "animator_clip";
    const MISMATCH: &str = "UnityAnimationClipMismatch";
    for index in [0, 2] {
        let good = Scene::new();
        let clips = good.animators.clips.clone();
        let (id, clip) = clips[2];
        let fails = |scene: &Scene, address: u64, code: &str, id: i32| {
            let error = scene.clips_error(index, 0..0);
            check(&error, STAGE, address, code);
            assert_eq!(error["instance_id"], id, "{error}");
            assert_eq!(error["layer"], 1, "{error}");
            assert_eq!(error["state"], "next", "{error}");
            error
        };
        // Unity does not know it, or has another clip for its ID.
        for (other, address, code) in [
            (31337, 0, "MissingUnityAnimationClip"),
            (clips[0].0, clip, MISMATCH),
        ] {
            let mut scene = Scene::new();
            scene.memory.put(clip + 8, &other.to_le_bytes());
            fails(&scene, address, code, other);
        }
        // Another object with its ID is where it was.
        let leaf = good.playing(index).clips[1].states[1].playables[0];
        let mut scene = Scene::new();
        let copy = scene.memory.native_objects(74, &[id])[0].1;
        scene.memory.allocate(0x200);
        scene.memory.pointer(leaf + 0x1c0, copy);
        fails(&scene, copy, MISMATCH, id);
        // It is no clip.
        for kind in [91, 90, 73, 75, 0] {
            let mut scene = Scene::new();
            let table = scene.memory.allocate(0x80);
            scene.memory.native_type(table, kind);
            scene.memory.allocate(0x200);
            scene.memory.pointer(clip, table);
            let error = fails(&scene, clip, MISMATCH, id);
            assert_eq!(error["type_id"], kind, "{error}");
        }
        let error = good.clips_error(index, clip + 8..clip + 12);
        check(&error, STAGE, clip + 8, "ReadFailed");
    }
}

#[test]
fn what_cannot_lead_to_the_clips_is_an_error() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let playing = scene.playing(index);
        let word = |at: u64| scene.memory.word(at);
        let LayerClips { mixer, states } = playing.clips[1].clone();
        let [workspace, sets] = [0x130, 0x1b0].map(|at| playing.playable + at);
        let leaf = states[0].playables[1];
        // Those after the first ones can be null.
        let places = [
            workspace,
            word(workspace) + 8,
            word(word(workspace) + 8) + 8,
            sets,
            word(sets) + 0x10,
            word(word(sets) + 0x10),
            mixer.playable + 0x30,
            mixer.connections + 0x20,
            states[0].playable + 0x30,
            states[0].connections + 0x20,
            mixer.inputs,
            states[0].inputs + 0x10,
            leaf + 0x1c0,
        ];
        let flags = scene.clip_flags(index);
        for (number, at) in places.into_iter().enumerate() {
            let old = scene.memory.word(at);
            for pointer in [UNREADABLE, old + 4, u64::MAX, 0] {
                if pointer == 0 && number >= 10 {
                    continue;
                }
                scene.memory.pointer(at, pointer);
                check(&scene.clips_error(index, 0..0), CLIPS_STAGE, at, INVALID);
            }
            scene.memory.pointer(at, old);
        }
        // What is read at once has the address of the first, which is that of the first layer.
        let playing = scene.playing(index);
        let word = |at: u64| scene.memory.word(at);
        let firsts = [
            (places[2], word(places[1])),
            (places[3], workspace),
            (places[4], word(sets)),
            (places[5], word(word(sets))),
            (flags[1], playing.workspaces[0] + 0x1b),
        ];
        let others = [&places[..2], &places[6..11], &[leaf, leaf + 0x1c0]].concat();
        let others = others.into_iter().map(|at| (at, at));
        for (at, first) in others.chain(firsts) {
            let error = scene.clips_error(index, at..at + 1);
            check(&error, CLIPS_STAGE, first, "ReadFailed");
        }
        // The layers read this with the rest of the memory of the state machine.
        for report in scene.reports(index, flags[0]..flags[0] + 1) {
            let first = playing.machines[0].0 + 0x78;
            check(&report[CLIPS_ERROR], CLIPS_STAGE, first, "ReadFailed");
            assert!(report.get(LAYERS_ERROR).is_some(), "{report}");
            assert!(report.get(PARAMETERS_ERROR).is_none(), "{report}");
        }
        let error = scene.clips_error(index, states[0].inputs..states[0].inputs + 1);
        check(&error, CLIPS_STAGE, states[0].inputs, "ReadFailed");
        assert_eq!(error["layer"], 1, "{error}");
        assert_eq!(error["state"], "current", "{error}");
        scene.has_clips(index, &PLAYED_CLIPS);
    }
}

#[test]
fn clips_of_another_version_of_unity_are_not_guessed() {
    use clip_code::*;
    const LAYOUT: &str = "animator_clips_layout";
    const UNSUPPORTED: &str = "UnsupportedUnityAnimator";
    for index in [0, 2] {
        let mut scene = Scene::new();
        let good = scene.state(index);
        let managed = scene.memory.managed_of(scene.native(index));
        let start = scene.method(index, 0x20);
        let report = |scene: &Scene| inspect_managed_object(&Target(&scene.memory, 0..0), managed);
        let fails = |scene: &Scene, address: u64| {
            let report = report(scene);
            let error = playing_error(&report, CLIPS_ERROR, &good);
            check(&error, LAYOUT, address, UNSUPPORTED);
            report
        };
        // Which distances matter: those to `VALIDATE` and to the 1.
        let needed = [&[0, 2][..], &[0]];
        let parts = PLACES[index / 2].into_iter().zip(TEXTS[index / 2]);
        for ((place, text), needed) in parts.zip(needed) {
            let code = start + place;
            let mut at = code;
            for (number, bytes) in text.split('|').enumerate() {
                if number > 0 {
                    let distance = scene.memory.word(at) as u32;
                    scene.memory.put(at, &(distance + 1).to_le_bytes());
                    if needed.contains(&(number - 1)) {
                        fails(&scene, code);
                    } else {
                        assert_eq!(report(&scene)["animator"], good);
                    }
                    scene.memory.put(at, &distance.to_le_bytes());
                    at += 4;
                }
                for _ in 0..bytes.len() / 2 {
                    let byte = scene.memory.word(at) as u8;
                    scene.memory.put(at, &[byte ^ 1]);
                    let report = fails(&scene, code);
                    assert!(report.get(LAYERS_ERROR).is_none(), "{report}");
                    assert!(report.get(PARAMETERS_ERROR).is_none(), "{report}");
                    scene.memory.put(at, &[byte]);
                    at += 1;
                }
            }
            let error = scene.clips_error(index, code..code + 1);
            check(&error, LAYOUT, code, "ReadFailed");
        }
        // Nor is what the layers need too.
        for place in &layer_code::PLACES[index / 2][..3] {
            let at = start + place;
            let byte = scene.memory.word(at) as u8;
            scene.memory.put(at, &[byte ^ 1]);
            let error = scene.clips_error(index, 0..0);
            assert_eq!(error["stage"], LAYOUT, "{error}");
            assert_eq!(error["error"]["code"], UNSUPPORTED, "{error}");
            scene.memory.put(at, &[byte]);
        }

        // What plays is not known to be a clip.
        let leaf = scene.playing(index).clips[1].states[1].playables[0];
        let slot = scene.memory.word(leaf) + 0x28;
        let code = scene.memory.word(slot);
        for at in code..code + GET_CLIP.len() as u64 {
            let byte = scene.memory.word(at) as u8;
            scene.memory.put(at, &[byte ^ 1]);
            let error = scene.clips_error(index, 0..0);
            check(&error, LAYOUT, code, UNSUPPORTED);
            assert_eq!(error["layer"], 1, "{error}");
            assert_eq!(error["state"], "next", "{error}");
            scene.memory.put(at, &[byte]);
        }
        scene.memory.pointer(slot, 0);
        check(&scene.clips_error(index, 0..0), LAYOUT, slot, INVALID);
        scene.memory.pointer(slot, code);
        assert_eq!(scene.state(index), good);
    }
}

#[test]
fn clips_that_change_while_they_are_read_are_not_mixed() {
    for index in [0, 2] {
        let good = Scene::new();
        let (native, state) = (good.native(index), good.state(index));
        let LayerClips { mixer, states } = good.playing(index).clips[1].clone();
        let [interrupted, swapped] = good.clip_flags(index);
        // This is read once each time, after all that leads to the clips.
        let at = good.playing(index).clips[0].states[0].inputs;
        let [first, .., c, last] = PLAYED_CLIPS;

        // The transition is interrupted after the first read.
        let (report, count) = changing_after(Scene::new(), index, at, |count, target| {
            if count == 1 {
                target.put(interrupted, &[1]);
            }
        });
        let mut wanted = state.clone();
        wanted["clips"] = good.clips(index, &[first, c, last]);
        assert_eq!(report["animator"], wanted, "{report}");
        assert_eq!(count, 2);

        // What was read first is gone, which is no error.
        let (leaf, other) = (states[0].playables[0], states[1].playable);
        let (report, count) = changing_after(Scene::new(), index, at, |_, target| {
            target.pointer(leaf, 0);
            target.pointer(mixer.inputs, other);
        });
        assert!(report.get(CLIPS_ERROR).is_none(), "{report}");
        let clips = &report["animator"]["clips"];
        assert_eq!(clips.as_array().unwrap().len(), 4, "{report}");
        assert_eq!(clips[1]["leaf"], hex(states[1].playables[0]), "{report}");
        assert_eq!(clips[1]["weight"], 0.625, "{report}");
        assert_eq!(count, 2);

        // Something is another one each time.
        let weight = |count: usize| u64::from((count as f32 / 8.0).to_bits());
        let flag = |count: usize| count as u64 % 2;
        let inputs = |count: usize| 2 - count as u64 % 2;
        let playable = |count: usize| states[count % 2].playable;
        let array = |count: usize| states[count % 2].inputs;
        for (at_change, size, value) in [
            (interrupted, 1, &flag as &(dyn Fn(usize) -> u64 + Sync)),
            (swapped, 1, &flag),
            (mixer.inputs, 8, &playable),
            (mixer.inputs + 8, 4, &weight),
            (states[0].connections + 0x20, 8, &array),
            (states[0].connections + 0x30, 8, &inputs),
        ] {
            let change = |count: usize, target: &mut UnityMemory| {
                target.put(at_change, &value(count).to_le_bytes()[..size]);
            };
            let (report, count) = changing_after(Scene::new(), index, at, change);
            let error = playing_error(&report, CLIPS_ERROR, &state);
            check(&error, CLIPS_STAGE, native + 0x488, "UnityAnimatorChanged");
            assert!(report.get(LAYERS_ERROR).is_none(), "{report}");
            assert_eq!(count, 3);
        }
    }
}

#[test]
fn a_controller_that_is_replaced_while_its_clips_are_read_is_not_mixed() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let native = scene.native(index);
        let old = scene.playing(index);
        let (handles, node, at) = (old.handles, old.node, old.clips[0].states[0].inputs);
        let fields = [0x168, 0x488, 0x498].map(|at| (native + at, scene.memory.word(native + at)));
        let (layers, machines) = played();
        let new = scene.memory.play(native, index / 2, &layers, &machines);
        scene.memory.allocate(0x200);
        for (at, value) in fields {
            scene.memory.pointer(at, value);
        }
        let wanted = reported_clips(&new, &scene.animators.clips, &PLAYED_CLIPS);
        // What is left of the first does not change, so that only the controller says so.
        let (report, count) = changing_after(scene, index, at, |_, target| {
            target.pointer(node + 0x28, new.playable);
        });
        assert_eq!(report["animator"]["clips"], wanted, "{report}");
        assert_eq!(count, 1);

        // None plays any more.
        let (report, count) = changing_after(Scene::new(), index, at, |_, target| {
            target.pointer(native + 0x498, 0);
        });
        assert_eq!(report["animator"]["clips"], Value::Null, "{report}");
        assert!(report["animator"].get("clips_truncated").is_none());
        assert!(report.get(CLIPS_ERROR).is_none(), "{report}");
        assert_eq!(count, 1);

        // It is a new one each time.
        let state = Scene::new().state(index);
        let (report, count) = changing_after(Scene::new(), index, at, |count, target| {
            let version = 6 + 2 * count as u32;
            for at in [handles + 8, node + 0x20] {
                target.put(at, &version.to_le_bytes());
            }
        });
        let error = playing_error(&report, CLIPS_ERROR, &state);
        check(&error, CLIPS_STAGE, native + 0x488, "UnityAnimatorChanged");
        assert_eq!(count, 3);
    }
}

const PLAYABLES: &str = "animator_playables";

/// What the reader has to say of these inputs: their playable, kind and weight.
fn reported_inputs(all: &[Option<(u64, &str, f32)>]) -> Value {
    let inputs = all.iter().enumerate().map(|(index, input)| {
        input.map_or(Value::Null, |(playable, kind, weight)| {
            json!({
                "index": index,
                "playable": hex(playable),
                "kind": kind,
                "weight": weight,
            })
        })
    });
    inputs.collect()
}

/// The same of what [`UnityMemory::play`] connects.
fn first_inputs(playing: &Playing) -> Value {
    let inputs = CONNECTED.iter().zip(&playing.connected.playables);
    let inputs = inputs.map(|(input, at)| input.map(|(kind, weight)| (*at, kind, weight)));
    reported_inputs(&inputs.collect::<Vec<_>>())
}

impl Scene {
    fn inputs(&self, index: usize) -> Value {
        first_inputs(self.playing(index))
    }

    /// Connects something else to the controller that an Animator plays.
    fn connect(&mut self, index: usize, all: &[(u64, f32)]) {
        let playable = self.playing(index).playable;
        self.animators.playing[index].connected = self.memory.connect(playable, all);
        self.memory.allocate(0x1000);
    }

    #[track_caller]
    fn has_inputs(&self, index: usize, all: &[Option<(u64, &str, f32)>], truncated: bool) {
        let state = self.state(index);
        assert_eq!(state["playable_inputs"], reported_inputs(all));
        assert_eq!(state["playable_inputs_truncated"], truncated);
        assert_eq!(state["playable_inputs_recursive"], false);
    }

    /// The error of the inputs, like that of the layers.
    #[track_caller]
    fn inputs_error(&self, index: usize, hole: Range<u64>) -> Value {
        self.playing_error(index, hole, PLAYABLES_ERROR)
    }
}

#[test]
fn inputs_are_in_order_and_can_be_null_or_repeat() {
    for index in 0..4 {
        let mut scene = Scene::new();
        let Sources { clip, custom, .. } = scene.playing(index).sources;
        let good = scene.state(index);
        // Nothing is read of a weight where nothing is connected.
        scene.connect(
            index,
            &[
                (0, f32::NAN),
                (custom, 0.5),
                (clip, 1.0),
                (custom, -0.25),
                (custom, 0.5),
                (0, 1.0),
            ],
        );
        let wanted = [
            None,
            Some((custom, "custom", 0.5)),
            Some((clip, "animation_clip", 1.0)),
            Some((custom, "custom", -0.25)),
            Some((custom, "custom", 0.5)),
            None,
        ];
        scene.has_inputs(index, &wanted, false);
        let state = scene.state(index);
        assert_eq!(without_playables(state), without_playables(good));
        // What is connected to an input is not looked at, whatever it is.
        scene.memory.pointer(custom + 0x30, UNREADABLE);
        scene.has_inputs(index, &wanted, false);
    }
}

#[test]
fn a_playable_is_custom_unless_its_kind_is_proven() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let sources = scene.playing(index).sources;
        let other = scene.playing(2 - index).sources;
        let kind = |scene: &Scene, input: usize| {
            scene.state(index)["playable_inputs"][input]["kind"].clone()
        };
        // The code that returns what a clip or a controller plays has to be exactly this.
        for (playable, input) in [(sources.clip, 3), (sources.controller, 4)] {
            let getter = scene.memory.word(scene.memory.word(playable) + 0x28);
            for at in getter..getter + 8 {
                let byte = scene.memory.word(at) as u8;
                scene.memory.put(at, &[byte ^ 1]);
                assert_eq!(kind(&scene, input), "custom");
                scene.memory.put(at, &[byte]);
            }
        }
        // A controller has its second virtual table too.
        let at = sources.controller + 0x100;
        let second = scene.memory.word(at);
        for table in [0, second + 8, scene.memory.word(other.controller + 0x100)] {
            scene.memory.pointer(at, table);
            assert_eq!(kind(&scene, 4), "custom");
        }
        scene.memory.pointer(at, second);
        // Nor is a function near that of a mixer one, or that of the other version.
        for (playable, other, input) in [
            (sources.layer_mixer, other.layer_mixer, 0),
            (sources.mixer, other.mixer, 5),
        ] {
            let slot = scene.memory.word(playable) + 0x68;
            let code = scene.memory.word(slot);
            for function in [
                code + 1,
                code - 0x10,
                scene.memory.word(scene.memory.word(other) + 0x68),
            ] {
                scene.memory.pointer(slot, function);
                assert_eq!(kind(&scene, input), "custom");
            }
            scene.memory.pointer(slot, code);
        }
        assert_eq!(scene.state(index)["playable_inputs"], scene.inputs(index));
    }
}

#[test]
fn at_most_256_inputs_are_read() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let custom = scene.playing(index).sources.custom;
        for count in [0, 1, 256, 257, 4096] {
            let mut inputs: Vec<_> = (0..count).map(|at| (custom, at as f32)).collect();
            // Those that are not reported do not matter.
            for input in inputs.iter_mut().skip(256) {
                *input = (UNREADABLE, f32::NAN);
            }
            scene.connect(index, &inputs);
            let wanted = inputs.iter().take(256);
            let wanted: Vec<_> = wanted
                .map(|(at, weight)| Some((*at, "custom", *weight)))
                .collect();
            scene.has_inputs(index, &wanted, count > 256);
        }
        let header = scene.playing(index).connected.connections + 0x20;
        for count in [4097, 1 << 32, u64::MAX] {
            scene.memory.pointer(header + 0x10, count);
            let error = scene.inputs_error(index, 0..0);
            check(&error, PLAYABLES, header + 0x10, INVALID);
            assert_eq!(error["value"], count, "{error}");
        }
        // Without inputs there is no need for where they are.
        scene.memory.pointer(header + 0x10, 0);
        for array in [0, UNREADABLE] {
            scene.memory.pointer(header, array);
            scene.has_inputs(index, &[], false);
        }
    }
}

#[test]
fn weights_of_inputs_are_finite() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let at = scene.playing(index).connected.inputs + 2 * 0x10 + 8;
        for value in [0.0, -0.5, 1e-40, f32::MAX, f32::MIN] {
            scene.memory.put(at, &value.to_le_bytes());
            let mut wanted = scene.inputs(index);
            wanted[2]["weight"] = json!(value);
            assert_eq!(scene.state(index)["playable_inputs"], wanted);
        }
        for (value, text) in NOT_FINITE {
            scene.memory.put(at, &value.to_le_bytes());
            let error = scene.inputs_error(index, 0..0);
            check(&error, PLAYABLES, at, INVALID);
            assert_eq!(error["value"], text, "{error}");
            assert_eq!(error["input"], 2, "{error}");
        }
    }
}

#[test]
fn what_cannot_lead_to_the_inputs_is_an_error() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let playing = scene.playing(index);
        let Mixer {
            playable,
            connections,
            inputs,
            ..
        } = playing.connected;
        let (custom, native) = (playing.sources.custom, scene.native(index));
        let table = scene.memory.word(custom);
        let getter = scene.memory.word(table + 0x28);
        // Of these only the second input can be null.
        for (at, null) in [
            (playable + 0x30, true),
            (connections + 0x20, true),
            (inputs + 0x20, false),
            (custom, true),
        ] {
            let old = scene.memory.word(at);
            for pointer in [old + 4, u64::MAX, 0] {
                if pointer == 0 && !null {
                    continue;
                }
                scene.memory.pointer(at, pointer);
                check(&scene.inputs_error(index, 0..0), PLAYABLES, at, INVALID);
            }
            scene.memory.pointer(at, old);
        }
        for at in [table + 0x28, table + 0x68] {
            let old = scene.memory.word(at);
            scene.memory.pointer(at, 0);
            let error = scene.inputs_error(index, 0..0);
            check(&error, PLAYABLES, at, INVALID);
            assert_eq!(error["input"], 2, "{error}");
            scene.memory.pointer(at, old);
        }
        for at in [
            native + 0x488,
            playable + 0x30,
            connections + 0x20,
            inputs,
            custom,
            table + 0x28,
            getter,
            table + 0x68,
        ] {
            let error = scene.inputs_error(index, at..at + 1);
            check(&error, PLAYABLES, at, "ReadFailed");
        }
        assert_eq!(scene.state(index), Scene::new().state(index));
    }
}

#[test]
fn inputs_of_another_version_of_unity_are_not_guessed() {
    use playable_code::*;
    const LAYOUT: &str = "animator_playables_layout";
    const UNSUPPORTED: &str = "UnsupportedUnityAnimator";
    for index in [0, 2] {
        let mut scene = Scene::new();
        let good = scene.state(index);
        let managed = scene.memory.managed_of(scene.native(index));
        let start = scene.method(index, 0x20);
        let report = |scene: &Scene| inspect_managed_object(&Target(&scene.memory, 0..0), managed);
        let places = PLACES[index / 2].map(|place| start + place);
        let fails = |scene: &Scene, address: u64| {
            let report = report(scene);
            let error = playing_error(&report, PLAYABLES_ERROR, &good);
            check(&error, LAYOUT, address, UNSUPPORTED);
            for error in [LAYERS_ERROR, PARAMETERS_ERROR, CLIPS_ERROR] {
                assert!(report.get(error).is_none(), "{report}");
            }
        };
        for (code, text) in places.into_iter().zip(TEXTS) {
            let mut at = code;
            for (number, bytes) in text.split('|').enumerate() {
                if number > 0 {
                    let distance = scene.memory.word(at) as u32;
                    scene.memory.put(at, &(distance + 1).to_le_bytes());
                    if number == 1 {
                        // Both have to call the same first, which is only known at the second.
                        fails(&scene, places[1]);
                    } else {
                        assert_eq!(report(&scene)["animator"], good);
                    }
                    scene.memory.put(at, &distance.to_le_bytes());
                    at += 4;
                }
                for _ in 0..bytes.len() / 2 {
                    let byte = scene.memory.word(at) as u8;
                    scene.memory.put(at, &[byte ^ 1]);
                    fails(&scene, code);
                    scene.memory.put(at, &[byte]);
                    at += 1;
                }
            }
            let error = scene.inputs_error(index, code..code + 1);
            check(&error, LAYOUT, code, "ReadFailed");
        }
        // Nor is what proves where the inputs are.
        for place in clip_code::PLACES[index / 2] {
            let at = start + place;
            let byte = scene.memory.word(at) as u8;
            scene.memory.put(at, &[byte ^ 1]);
            check(&scene.inputs_error(index, 0..0), LAYOUT, at, UNSUPPORTED);
            scene.memory.put(at, &[byte]);
        }
        assert_eq!(scene.state(index), good);
    }
}

#[test]
fn inputs_that_change_while_they_are_read_are_not_mixed() {
    for index in [0, 2] {
        let good = Scene::new();
        let (native, state) = (good.native(index), good.state(index));
        let (connected, sources) = (&good.playing(index).connected, good.playing(index).sources);
        let (header, inputs) = (connected.connections + 0x20, connected.inputs);

        // Another playable with another weight is connected after the first read.
        let (report, count) = changing_after(Scene::new(), index, inputs, |count, target| {
            if count == 1 {
                target.pointer(inputs, sources.clip);
                target.put(inputs + 8, &0.75f32.to_le_bytes());
            }
        });
        let mut wanted = state.clone();
        wanted["playable_inputs"][0]["playable"] = hex(sources.clip);
        wanted["playable_inputs"][0]["kind"] = json!("animation_clip");
        wanted["playable_inputs"][0]["weight"] = json!(0.75);
        assert_eq!(report["animator"], wanted, "{report}");
        assert_eq!(count, 4);

        // What was read first is gone, which is no error.
        let (report, count) = changing_after(Scene::new(), index, inputs, |_, target| {
            target.pointer(sources.layer_mixer, 0);
            target.pointer(inputs, 0);
        });
        let mut wanted = state.clone();
        wanted["playable_inputs"][0] = Value::Null;
        assert_eq!(report["animator"], wanted, "{report}");
        assert_eq!(count, 4);

        // Something is another one each time.
        let playable = |count: usize| [sources.clip, sources.custom][count % 2];
        let weight = |count: usize| u64::from((count as f32).to_bits());
        let array = |count: usize| inputs + 0x10 * (count as u64 % 2);
        let length = |count: usize| 3 - count as u64 % 2;
        for (at, size, value) in [
            (inputs, 8, &playable as &(dyn Fn(usize) -> u64 + Sync)),
            (inputs + 0x28, 4, &weight),
            (header, 8, &array),
            (header + 0x10, 8, &length),
        ] {
            let (report, count) = changing_after(Scene::new(), index, header, |count, target| {
                target.put(at, &value(count).to_le_bytes()[..size]);
            });
            let error = playing_error(&report, PLAYABLES_ERROR, &state);
            check(&error, PLAYABLES, native + 0x488, "UnityAnimatorChanged");
            for error in [LAYERS_ERROR, PARAMETERS_ERROR, CLIPS_ERROR] {
                assert!(report.get(error).is_none(), "{report}");
            }
            assert_eq!(count, 6);
        }
    }
}

#[test]
fn a_controller_that_is_replaced_while_its_inputs_are_read_is_not_mixed() {
    for index in [0, 2] {
        let mut scene = Scene::new();
        let native = scene.native(index);
        let old = scene.playing(index);
        let (handles, node, at) = (old.handles, old.node, old.connected.inputs);
        let fields = [0x168, 0x488, 0x498].map(|at| (native + at, scene.memory.word(native + at)));
        let (layers, machines) = played();
        let new = scene.memory.play(native, index / 2, &layers, &machines);
        scene.memory.allocate(0x200);
        for (at, value) in fields {
            scene.memory.pointer(at, value);
        }
        // What is left of the first does not change, so that only the controller says so.
        let (report, count) = changing_after(scene, index, at, |_, target| {
            target.pointer(node + 0x28, new.playable);
        });
        let found = &report["animator"]["playable_inputs"];
        assert_eq!(found, &first_inputs(&new), "{report}");
        assert_eq!(count, 2);

        // None plays any more.
        let (report, count) = changing_after(Scene::new(), index, at, |_, target| {
            target.pointer(native + 0x498, 0);
        });
        let state = report["animator"].as_object().unwrap();
        assert_eq!(state["playable_inputs"], Value::Null, "{report}");
        assert!(!state.contains_key("playable_inputs_truncated"), "{report}");
        assert!(!state.contains_key("playable_inputs_recursive"), "{report}");
        assert!(report.get(PLAYABLES_ERROR).is_none(), "{report}");
        assert_eq!(count, 2);

        // It is a new one each time.
        let state = Scene::new().state(index);
        let (report, count) = changing_after(Scene::new(), index, at, |count, target| {
            let version = 6 + 2 * count as u32;
            for at in [handles + 8, node + 0x20] {
                target.put(at, &version.to_le_bytes());
            }
        });
        let error = playing_error(&report, PLAYABLES_ERROR, &state);
        check(&error, PLAYABLES, native + 0x488, "UnityAnimatorChanged");
        assert_eq!(count, 6);
    }
}

const MOTION: &str = "animator_motion";
const SCHEDULE: &str = "animator_schedule";
/// Each property that an Animator has of its own: where, its size, its error and the stage of that, its
/// name, and where the report has it.
const PROPERTIES: [(u64, usize, &str, &str, &str, &str); 4] = [
    (
        0x472,
        1,
        MOTION_ERROR,
        MOTION,
        "apply",
        "/root_motion/apply",
    ),
    (
        0x180,
        4,
        SCHEDULE_ERROR,
        SCHEDULE,
        "update_mode",
        "/update_mode",
    ),
    (
        0x17c,
        4,
        SCHEDULE_ERROR,
        SCHEDULE,
        "culling_mode",
        "/culling_mode",
    ),
    (
        0x178,
        1,
        SCHEDULE_ERROR,
        SCHEDULE,
        "initialized",
        "/initialized",
    ),
];

impl Scene {
    /// The error `name` of `property`, which is the same in both reports and the only one. The rest is
    /// that of `good`.
    #[track_caller]
    fn property_error(
        &self,
        index: usize,
        hole: Range<u64>,
        [name, property]: [&str; 2],
        good: &Value,
    ) -> Value {
        let mut wanted = good.clone();
        let all = wanted.as_object_mut().unwrap();
        let removed = match name {
            MOTION_ERROR => all["root_motion"].as_object_mut().unwrap().remove(property),
            _ => all.remove(property),
        };
        assert!(removed.is_some());
        let [error, other] = self.reports(index, hole).map(|report| {
            assert_eq!(report["animator"], wanted, "{report}");
            let errors = report.as_object().unwrap().keys();
            let errors: Vec<_> = errors
                .filter(|key| key.starts_with("animator_") && key.ends_with("_error"))
                .collect();
            assert_eq!(errors, [name], "{report}");
            report[name].clone()
        });
        assert_eq!(error, other);
        assert_eq!(error["property"], property, "{error}");
        error
    }
}

#[test]
fn root_motion_and_modes_have_each_of_their_states() {
    let flags = [json!(false), json!(true)];
    let modes = |names: [&str; 3]| {
        let mode = |(value, name)| json!({"name": name, "value": value});
        names.iter().enumerate().map(mode).collect::<Vec<_>>()
    };
    let states = [
        flags.to_vec(),
        modes(["Normal", "AnimatePhysics", "UnscaledTime"]),
        modes(["AlwaysAnimate", "CullUpdateTransforms", "CullCompletely"]),
        flags.to_vec(),
    ];
    for index in 0..4 {
        let mut scene = Scene::new();
        let (native, good) = (scene.native(index), scene.state(index));
        for ((offset, size, _, _, _, path), states) in PROPERTIES.into_iter().zip(&states) {
            let old = scene.memory.word(native + offset).to_le_bytes();
            for (value, state) in states.iter().enumerate() {
                let bytes = (value as u32).to_le_bytes();
                scene.memory.put(native + offset, &bytes[..size]);
                let mut wanted = good.clone();
                *wanted.pointer_mut(path).unwrap() = state.clone();
                assert_eq!(scene.state(index), wanted, "{path} {value}");
            }
            scene.memory.put(native + offset, &old[..size]);
        }
        // Whether it is enabled is something else, and so is what is beside the fields.
        for (offset, value) in [(0x28, 0), (0x179, 1), (0x473, 1), (0x475, 1)] {
            scene.memory.put(native + offset, &[value]);
        }
        let [component, _] = scene.reports(index, 0..0);
        assert_eq!(component["enabled"], false, "{component}");
        assert_eq!(scene.state(index), good);
    }
}

#[test]
fn a_flag_or_a_mode_that_cannot_be_leaves_the_rest() {
    for index in 0..4 {
        let mut scene = Scene::new();
        let (native, good) = (scene.native(index), scene.state(index));
        for (offset, size, name, stage, property, _) in PROPERTIES {
            let at = native + offset;
            let old = scene.memory.word(at).to_le_bytes();
            let values: &[i32] = match size {
                1 => &[2, 0x80, 0xff],
                _ => &[3, 256, -1, i32::MIN, i32::MAX],
            };
            for value in values {
                scene.memory.put(at, &value.to_le_bytes()[..size]);
                let error = scene.property_error(index, 0..0, [name, property], &good);
                check(&error, stage, at, INVALID);
                assert_eq!(error["value"], *value, "{error}");
            }
            scene.memory.put(at, &old[..size]);
            let hole = at..at + size as u64;
            let error = scene.property_error(index, hole, [name, property], &good);
            check(&error, stage, at, "ReadFailed");
        }
        // The first of two is the error, and both are missing.
        for offset in [0x180, 0x17c] {
            scene.memory.put(native + offset, &9u32.to_le_bytes());
        }
        for report in scene.reports(index, 0..0) {
            let error = &report[SCHEDULE_ERROR];
            check(error, SCHEDULE, native + 0x180, INVALID);
            assert_eq!(error["property"], "update_mode", "{report}");
            assert!(report["animator"].get("update_mode").is_none());
            assert!(report["animator"].get("culling_mode").is_none());
            assert_eq!(report["animator"]["initialized"], true, "{report}");
            assert_eq!(report["animator"]["root_motion"], good["root_motion"]);
        }
    }
}

#[test]
fn only_a_generic_avatar_with_a_node_for_it_has_root_motion() {
    let property = [MOTION_ERROR, "has"];
    for index in [0, 2] {
        let mut scene = Scene::new();
        let avatar = scene.animators.avatars[index / 2];
        let nodes = avatar_chain(&scene.memory, avatar)[3];
        let at = scene.memory.word(avatar + 0x58) + 0x50;
        // A human one has none, whatever its index is, which is not looked at.
        scene.memory.put(nodes, &25u32.to_le_bytes());
        for node in [-1i32, 0, 3, -2] {
            scene.memory.put(at, &node.to_le_bytes());
            for report in scene.reports(index, at..at + 4) {
                assert_eq!(report["animator"]["avatar_human"], true, "{report}");
                let wanted = json!({"apply": false, "has": false});
                assert_eq!(report["animator"]["root_motion"], wanted, "{report}");
                assert!(report.get(MOTION_ERROR).is_none(), "{report}");
            }
        }
        scene.memory.put(nodes, &0u32.to_le_bytes());
        for (node, has) in [(-1i32, false), (0, true), (3, true), (i32::MAX, true)] {
            scene.memory.put(at, &node.to_le_bytes());
            let state = scene.state(index);
            assert_eq!(state["avatar_human"], false);
            let wanted = json!({"apply": false, "has": has});
            assert_eq!(state["root_motion"], wanted, "{node}");
        }
        let good = scene.state(index);
        let error = scene.property_error(index, at..at + 4, property, &good);
        check(&error, MOTION, at, "ReadFailed");
        for node in [-2, i32::MIN] {
            scene.memory.put(at, &node.to_le_bytes());
            let error = scene.property_error(index, 0..0, property, &good);
            check(&error, MOTION, at, "InvalidUnityAvatar");
            assert_eq!(error["value"], node, "{error}");
        }
    }
}

#[test]
fn motion_and_modes_of_another_version_of_unity_are_not_guessed() {
    use motion_code::*;
    const UNSUPPORTED: &str = "UnsupportedUnityAnimator";
    let layouts = ["animator_motion_layout", "animator_schedule_layout"];
    for index in 0..4 {
        let mut scene = Scene::new();
        let good = scene.state(index);
        let start = scene.method(index, 0x20);
        let properties = PROPERTIES.map(|(_, _, name, _, property, _)| [name, property]);
        let properties = properties.into_iter().chain([[MOTION_ERROR, "has"]]);
        let places = PLACES[index / 2].into_iter().zip(TEXTS);
        for (property, (place, text)) in properties.zip(places) {
            let layout = layouts[usize::from(property[0] == SCHEDULE_ERROR)];
            let code = start - place;
            let mut at = code;
            for (number, bytes) in text.split('|').enumerate() {
                if number > 0 {
                    // It calls something else.
                    let distance = scene.memory.word(at) as u32;
                    scene.memory.put(at, &(distance + 1).to_le_bytes());
                    let error = scene.property_error(index, 0..0, property, &good);
                    check(&error, layout, code, UNSUPPORTED);
                    scene.memory.put(at, &distance.to_le_bytes());
                    at += 4;
                }
                for _ in 0..bytes.len() / 2 {
                    let byte = scene.memory.word(at) as u8;
                    scene.memory.put(at, &[byte ^ 1]);
                    let error = scene.property_error(index, 0..0, property, &good);
                    check(&error, layout, start, UNSUPPORTED);
                    scene.memory.put(at, &[byte]);
                    at += 1;
                }
            }
            let error = scene.property_error(index, code..code + 1, property, &good);
            check(&error, layout, code, "ReadFailed");
        }
        assert_eq!(scene.state(index), good);
    }
}
