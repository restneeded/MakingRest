//! Whether an Animator moves its GameObject by root motion, and when it is evaluated, as
//! `Animator.applyRootMotion`, `hasRootMotion`, `updateMode`, `cullingMode` and `isInitialized` say.
//! None of this is the root of the Transform hierarchy, nor whether the Animator is enabled.
//!
//! All but `hasRootMotion` are fields of the native Animator. Where they are is the same in the Windows
//! x64 players of Unity 6000.0.85f2 and 6000.3.31f1. Their getters are not virtual. But in each player
//! they are at a fixed distance before the virtual `Animator::CheckConsistency`, and have to be exactly
//! what is known there. Each is looked for on its own, so that one that is not known leaves the others.
//!
//! What the modes mean is what both players do with them. `Animator::SetPrepareStage` takes the stage
//! of the physics for an update mode of 1, and `UpdateAvatars` the unscaled time for 2.
//! `InitializeVisibilityCulling` takes an Animator for visible without a look at its Renderers for a
//! culling mode of 0, and `BuildJobs` leaves out one that is not visible for 2. In both
//! `Animator::Reset` sets 0.

use super::layers::{flag, u32_at};
use super::{
    ANIMATOR, AVATAR_STATE, AvatarState, CHECK, CHECK_CODE, LOOKUP_CODE, targets, with_value,
};
use crate::roots::MemoryAccess;
use crate::unity::unity_bytes;
use serde_json::{Value, json};

/// A getter of a field: where an Animator has that, the whole code of the getter, and how far before
/// `Animator::CheckConsistency` it is in 6000.0.85f2 and in 6000.3.31f1.
struct Getter {
    field: u64,
    code: &'static [u8],
    places: [u64; 2],
}

/// `GetApplyRootMotion`: movzx eax, byte ptr [rcx + 0x472]; ret
const APPLY: Getter = Getter {
    field: 0x472,
    code: b"\x0f\xb6\x81\x72\x04\x00\x00\xc3",
    places: [0x9f42d0, 0xa30920],
};
/// `GetUpdateMode`: mov eax, [rcx + 0x180]; ret
const UPDATE_MODE: Getter = Getter {
    field: 0x180,
    code: b"\x8b\x81\x80\x01\x00\x00\xc3",
    places: [0x9f4150, 0xa30770],
};
/// `GetCullingMode`: mov eax, [rcx + 0x17c]; ret
const CULLING_MODE: Getter = Getter {
    field: 0x17c,
    code: b"\x8b\x81\x7c\x01\x00\x00\xc3",
    places: [0x9f1b40, 0xa2e060],
};
/// `IsInitialized`: movzx eax, byte ptr [rcx + 0x178]; ret
const INITIALIZED: Getter = Getter {
    field: 0x178,
    code: b"\x0f\xb6\x81\x78\x01\x00\x00\xc3",
    places: [0x9f4470, 0xa30ad0],
};

/// `UnityEngine.AnimatorUpdateMode` and `UnityEngine.AnimatorCullingMode`, from 0 on.
const UPDATE_MODES: [&str; 3] = ["Normal", "AnimatePhysics", "UnscaledTime"];
const CULLING_MODES: [&str; 3] = ["AlwaysAnimate", "CullUpdateTransforms", "CullCompletely"];

/// `Animator::HasRootMotion`, with its two calls of the conversion of the `PPtr` at 0x188. It is true
/// if that is an Avatar with a constant at 0x58, which is not human and whose
/// `genericRootMotionIndex` at 0x50 is not -1.
const HAS_CODE: [&[u8]; 3] = [
    b"\x40\x53\x48\x83\xec\x20\x48\x8b\xd9\x48\x81\xc1\x88\x01\x00\x00\xe8",
    b"\x48\x85\xc0\x74\x3e\x48\x8d\x8b\x88\x01\x00\x00\xe8",
    b"\x48\x83\x78\x58\x00\x74\x2b\x48\x8b\x50\x58\x48\x83\x7a\x28\x00\x74\x12\x48\x8b\
      \x4a\x28\x48\x03\xca\x48\x8b\x41\x58\x83\x7c\x01\x58\x00\x77\x0e\x83\x7a\x50\xff\
      \x74\x08\xb0\x01\x48\x83\xc4\x20\x5b\xc3\x32\xc0\x48\x83\xc4\x20\x5b\xc3",
];
const HAS_PLACES: [u64; 2] = [0x9f4570, 0xa30bd0];
/// Where an `AvatarConstant` has that index (i32).
const ROOT_MOTION_INDEX: u64 = 0x50;

const MOTION_LAYOUT: &str = "animator_motion_layout";
const MOTION: &str = "animator_motion";
const SCHEDULE_LAYOUT: &str = "animator_schedule_layout";
const SCHEDULE: &str = "animator_schedule";

/// Adds the `root_motion` of the Animator at `native`. `avatar` is the state of its Avatar, if it has
/// one, or why that is not known. What is not certain is left out, and the first of that is an error.
pub(super) fn add_root_motion(
    root: &dyn MemoryAccess,
    native: u64,
    avatar: Result<Option<&AvatarState>, Value>,
    out: &mut Value,
) {
    let apply = read_flag(root, native, &APPLY, MOTION_LAYOUT, MOTION);
    let has = avatar.and_then(|avatar| has(root, native, avatar));
    for (name, found) in [("apply", apply), ("has", has)] {
        match found {
            Ok(value) => out["animator"]["root_motion"][name] = json!(value),
            Err(error) => add_error("animator_motion_error", name, error, out),
        }
    }
}

/// Adds the `update_mode` and the `culling_mode` of the Animator at `native`, and whether it is
/// `initialized`. What is not certain is left out, and the first of that is an error.
pub(super) fn add_schedule(root: &dyn MemoryAccess, native: u64, out: &mut Value) {
    let update = read_mode(root, native, &UPDATE_MODE, &UPDATE_MODES);
    let culling = read_mode(root, native, &CULLING_MODE, &CULLING_MODES);
    let initialized = read_flag(root, native, &INITIALIZED, SCHEDULE_LAYOUT, SCHEDULE);
    for (name, found) in [
        ("update_mode", update),
        ("culling_mode", culling),
        ("initialized", initialized.map(Value::from)),
    ] {
        match found {
            Ok(value) => out["animator"][name] = value,
            Err(error) => add_error("animator_schedule_error", name, error, out),
        }
    }
}

fn add_error(name: &str, property: &str, mut error: Value, out: &mut Value) {
    if out.get(name).is_none() {
        error["property"] = json!(property);
        out[name] = error;
    }
}

fn read_flag(
    root: &dyn MemoryAccess,
    native: u64,
    getter: &Getter,
    layout: &'static str,
    stage: &'static str,
) -> Result<bool, Value> {
    find(root, native, &[getter.code], getter.places, layout)?;
    let byte = unity_bytes(root, native, getter.field, 1, stage)?[0];
    flag(native + getter.field, byte, stage)
}

/// The name and the number of a mode, of which there are only these `names`.
fn read_mode(
    root: &dyn MemoryAccess,
    native: u64,
    getter: &Getter,
    names: &[&str],
) -> Result<Value, Value> {
    let parts = [getter.code];
    find(root, native, &parts, getter.places, SCHEDULE_LAYOUT)?;
    let value = u32_at(&unity_bytes(root, native, getter.field, 4, SCHEDULE)?, 0);
    let Some(name) = names.get(value as usize) else {
        let message = "Unity has no such mode";
        let error = ANIMATOR.invalid(SCHEDULE, native + getter.field, message);
        return Err(with_value(error, (value as i32).into()));
    };
    Ok(json!({"name": name, "value": value}))
}

/// What `HasRootMotion` returns for an Animator with this Avatar.
fn has(root: &dyn MemoryAccess, native: u64, avatar: Option<&AvatarState>) -> Result<bool, Value> {
    let (code, calls) = find(root, native, &HAS_CODE, HAS_PLACES, MOTION_LAYOUT)?;
    // It converts the Avatar as `CheckConsistency` does the controller.
    let check = ANIMATOR.virtual_method(root, native, CHECK, MOTION_LAYOUT)?;
    let (before, after) = CHECK_CODE;
    let lookup = ANIMATOR.relative(root, check, before, after, MOTION_LAYOUT)?;
    let (before, after) = LOOKUP_CODE;
    ANIMATOR.relative(root, lookup, before, after, MOTION_LAYOUT)?;
    if calls != [lookup; 2] {
        return Err(unsupported(MOTION_LAYOUT, code));
    }
    let Some(constant) = avatar.and_then(|avatar| avatar.constant) else {
        return Ok(false);
    };
    if avatar.is_some_and(|avatar| avatar.human.is_some()) {
        return Ok(false);
    }
    let index = u32_at(
        &unity_bytes(root, constant, ROOT_MOTION_INDEX, 4, MOTION)?,
        0,
    ) as i32;
    if index < -1 {
        let message = "the index of the root motion is negative";
        let error = AVATAR_STATE.invalid(MOTION, constant + ROOT_MOTION_INDEX, message);
        return Err(with_value(error, index.into()));
    }
    Ok(index != -1)
}

/// Where the code with these parts is, which has to be at the place of a known version, and where its
/// distances lead.
fn find(
    root: &dyn MemoryAccess,
    native: u64,
    parts: &[&[u8]],
    places: [u64; 2],
    layout: &'static str,
) -> Result<(u64, Vec<u64>), Value> {
    let check = ANIMATOR.virtual_method(root, native, CHECK, layout)?;
    let mut failed = None;
    for place in places {
        // The place of the other version can be in no memory at all.
        let Some(at) = check.checked_sub(place) else {
            continue;
        };
        match targets(root, at, parts, layout) {
            Ok(Some(targets)) => return Ok((at, targets)),
            Ok(None) => {}
            Err(error) => failed = failed.or(Some(error)),
        }
    }
    Err(failed.unwrap_or_else(|| unsupported(layout, check)))
}

fn unsupported(layout: &'static str, address: u64) -> Value {
    let message = "the Animator does not have this property where a known version of Unity has it";
    ANIMATOR.unsupported(layout, address, message)
}
