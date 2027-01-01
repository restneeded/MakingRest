//! Which native RuntimeAnimatorController and Avatar an Animator has, as
//! `Animator.runtimeAnimatorController` and `Animator.avatar` say, and whether that Avatar is valid
//! and human, as `Avatar.isValid` and `Avatar.isHuman` say. Nothing else of either is read but what
//! tells that it is that one.
//!
//! An Animator keeps both as instance IDs. Where is the same in the Windows x64 players of Unity
//! 6000.0.85f2 and 6000.3.31f1, as `Animator_Get_Custom_PropRuntimeAnimatorController` and
//! `Animator_Get_Custom_PropAvatar` of their symbols say. Those getters are not virtual, so that
//! nothing in the native object leads to them. Virtual methods that use the same two have to be
//! exactly those of one of these players.
//!
//! The same is so of an Avatar. `Avatar_Get_Custom_PropIsValid` and `Avatar::IsHuman` are not virtual
//! and have the same code in both players. Its virtual `Avatar::CheckConsistency` starts with the
//! same checks, on the same offsets.
//!
//! Which Transforms are the human bones of an Animator is in `human_bones`, which states its
//! layers play in `layers`, the clips of those in `clips`, the parameters of its controller in
//! `parameters`, what is connected to what plays that in `playables`, and its root motion and when it
//! is evaluated in `motion`.

mod clips;
mod human_bones;
mod layers;
mod motion;
mod parameters;
mod playables;

use super::behaviour::first_base;
use super::native::{Kind, Subject, identity};
use super::{USER_SPACE, plausible_pointer, unity_bytes, unity_pointer};
use crate::roots::MemoryAccess;
use serde_json::{Value, json};
use std::collections::HashSet;

/// Where a native Animator has the instance IDs (i32) of its Avatar and its controller.
const AVATAR_ID: u64 = 0x188;
const CONTROLLER_ID: u64 = 0x18c;
/// The persistent type ID of Animator, which no native class inherits from.
const TYPE: u32 = 95;

const ANIMATOR: Subject = Subject {
    name: "Animator",
    class_stage: "animator_class",
    native_stage: "animator_native",
    null: "NullUnityAnimator",
    invalid: "InvalidUnityAnimator",
    unsupported: "UnsupportedUnityAnimator",
};
/// A RuntimeAnimatorController, or the AnimatorController or AnimatorOverrideController that
/// inherits from it.
const CONTROLLER: Kind = Kind {
    name: "controller",
    class: "RuntimeAnimatorController",
    types: &[93, 91, 221],
    stage: "animator_controller",
    type_stage: "animator_controller_type",
    missing: "MissingUnityAnimatorController",
    mismatch: "UnityAnimatorControllerMismatch",
};
/// An Avatar, which no native class inherits from.
const AVATAR: Kind = Kind {
    name: "avatar",
    class: "Avatar",
    types: &[90],
    stage: "animator_avatar",
    type_stage: "animator_avatar_type",
    missing: "MissingUnityAvatar",
    mismatch: "UnityAvatarMismatch",
};

/// How the errors call an Avatar whose own state is read.
const AVATAR_STATE: Subject = Subject {
    name: "Avatar",
    class_stage: "animator_avatar_class",
    native_stage: "animator_avatar_native",
    null: "NullUnityAvatar",
    invalid: "InvalidUnityAvatar",
    unsupported: "UnsupportedUnityAvatar",
};

/// Where a native Avatar has the pointer to its `mecanim::animation::AvatarConstant`, which it has
/// only if it is valid.
const CONSTANT: u64 = 0x58;
/// Where that has the `OffsetPtr` to its `mecanim::human::Human`, and where this has the one to its
/// `mecanim::skeleton::Skeleton`, which starts with the count (u32) of its nodes. An `OffsetPtr` is
/// the distance (i64) from itself, and 0 if it is null.
const HUMAN: u64 = 0x28;
const SKELETON: u64 = 0x30;
/// Where the virtual table of an Avatar has `Avatar::CheckConsistency`. This is its code in each
/// player up to where it returns if the human skeleton has no nodes.
const AVATAR_CHECK: u64 = 0x20;
const AVATAR_CHECK_CODE: [&[u8]; 2] = [
    // 6000.0.85f2: push rbx; sub rsp, 0x20; mov rbx, [rcx + 0x58]; mov r8, rcx; test rbx, rbx; je;
    // cmp qword ptr [rbx + 0x28], 0; je; mov rdx, [rbx + 0x28]; add rdx, rbx; mov rax, [rdx + 0x58];
    // cmp dword ptr [rdx + rax + 0x58], 0; jbe
    b"\x40\x53\x48\x83\xec\x20\x48\x8b\x59\x58\x4c\x8b\xc1\x48\x85\xdb\x0f\x84\xc1\x00\
      \x00\x00\x48\x83\x7b\x28\x00\x0f\x84\xb6\x00\x00\x00\x48\x8b\x53\x28\x48\x03\xd3\
      \x48\x8b\x42\x58\x83\x7c\x02\x58\x00\x0f\x86\xa0\x00\x00\x00",
    // 6000.3.31f1: the same with r12 for rbx, after a longer start.
    b"\x4c\x8b\xdc\x49\x89\x4b\x08\x55\x41\x54\x49\x8d\xab\x68\xff\xff\xff\x48\x81\xec\
      \x88\x01\x00\x00\x4c\x8b\x61\x58\x4d\x85\xe4\x0f\x84\xe3\x07\x00\x00\x49\x83\x7c\
      \x24\x28\x00\x0f\x84\xd7\x07\x00\x00\x49\x8b\x54\x24\x28\x49\x03\xd4\x48\x8b\x42\
      \x58\x83\x7c\x02\x58\x00\x0f\x86\xc0\x07\x00\x00",
];

/// Where the virtual table of an Animator has `Animator::VirtualRedirectTransfer`, which replaces
/// the instance ID of the Avatar and then that of the controller. This is its code up to the distance
/// of its call of `Component::Transfer`, and from there to the second replacement, in each player.
const REDIRECT: u64 = 0x88;
const REDIRECT_CODE: [(&[u8], &[u8]); 2] = [
    // 6000.0.85f2
    (
        b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\x48\x8b\xda\xc6\x42\x65\x00\x48\x8b\xf9\xe8",
        b"\x48\x8b\x43\x38\x48\x8b\x4b\x38\xc6\x43\x65\x00\x8b\x97\x88\x01\x00\x00\x4c\x8b\
          \x00\x49\x8b\x00\x44\x8b\x43\x60\xff\xd0\x80\x7b\x64\x00\x74\x06\x89\x87\x88\x01\
          \x00\x00\x48\x8b\x43\x38\x48\x8b\x4b\x38\xc6\x43\x65\x00\x8b\x97\x8c\x01\x00\x00\
          \x4c\x8b\x00\x49\x8b\x00\x44\x8b\x43\x60\xff\xd0\x80\x7b\x64\x00\x74\x0a\x89\x87\
          \x8c\x01\x00\x00",
    ),
    // 6000.3.31f1
    (
        b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\x48\x8b\xda\xc6\x42\x6d\x00\x48\x8b\xf9\xe8",
        b"\x48\x8b\x43\x38\x48\x8d\x54\x24\x38\x44\x8b\x4b\x68\x48\x8b\xc8\xc6\x43\x6d\x00\
          \x44\x8b\x87\x88\x01\x00\x00\x4c\x8b\x10\x41\xff\x12\x80\x7b\x6c\x00\x74\x0a\x8b\
          \x44\x24\x38\x89\x87\x88\x01\x00\x00\x48\x8b\x43\x38\x48\x8d\x54\x24\x38\x44\x8b\
          \x4b\x68\x48\x8b\xc8\xc6\x43\x6d\x00\x44\x8b\x87\x8c\x01\x00\x00\x4c\x8b\x10\x41\
          \xff\x12\x80\x7b\x6c\x00\x74\x0e\x8b\x44\x24\x38\x89\x87\x8c\x01\x00\x00",
    ),
];
/// Where it has `Animator::CheckConsistency`, which compares the controller with the one that is
/// playing. This is its code around the distance of its call of the conversion of a `PPtr`:
/// push rbx; sub rsp, 0x20; cmp qword ptr [rcx + 0x5f8], 0; mov rbx, rcx; je; add rcx, 0x18c; call;
/// mov rdx, [rbx + 0x5f8]; cmp [rdx + 0x108], rax; je
const CHECK: u64 = 0x20;
const CHECK_CODE: (&[u8], &[u8]) = (
    b"\x40\x53\x48\x83\xec\x20\x48\x83\xb9\xf8\x05\x00\x00\x00\x48\x8b\xd9\x74\x29\
      \x48\x81\xc1\x8c\x01\x00\x00\xe8",
    b"\x48\x8b\x93\xf8\x05\x00\x00\x48\x39\x82\x08\x01\x00\x00\x74\x0d",
);
/// How that conversion starts, around the distance to the global `Object::ms_IDToPointer`:
/// push rsi; sub rsp, 0x20; cmp dword ptr [rcx], 0; mov rsi, rcx; jne; xor eax, eax; add rsp, 0x20;
/// pop rsi; ret; mov eax, [rcx]; mov [rsp + 0x40], rdi; mov rdi, [rip + distance];
/// mov [rsp + 0x30], eax; test rdi, rdi; je
const LOOKUP_CODE: (&[u8], &[u8]) = (
    b"\x40\x56\x48\x83\xec\x20\x83\x39\x00\x48\x8b\xf1\x75\x08\x33\xc0\x48\x83\xc4\x20\
      \x5e\xc3\x8b\x01\x48\x89\x7c\x24\x40\x48\x8b\x3d",
    b"\x89\x44\x24\x30\x48\x85\xff\x74\x54",
);

/// Whether the IL2CPP class at `class` is or inherits from `UnityEngine.Animator`. Nothing above
/// `Behaviour` is looked at, which an Animator is.
pub(super) fn is_animator(root: &dyn MemoryAccess, class: u64) -> Result<bool, Value> {
    let names = ["Animator", "Behaviour"];
    let found = first_base(root, class, &names, ANIMATOR.class_stage)?;
    Ok(found.is_some_and(|(name, _)| name == "Animator"))
}

/// Adds the `animator` state of the managed Animator at `object`, whose class is at `class`.
/// `listed` is the native component that led to the object, if one did. A controller or an avatar
/// that is not certain is an error of its own instead. An avatar that is certain has its flags beside
/// it, null if it is not set, or an error of their own. With those are the human bones, null if the
/// Avatar is not human, or an error of their own. The layers, their clips, the parameters and the
/// inputs of what plays depend on none of these and not on each other. Each is null if no controller
/// plays, or an error of its own.
/// The modes depend on none of these either, and the root motion only on the avatar for whether it
/// has any.
pub(super) fn add_state(
    root: &dyn MemoryAccess,
    object: u64,
    class: u64,
    listed: Option<u64>,
    out: &mut Value,
) {
    let found = ANIMATOR
        .native(root, object, class, listed)
        .and_then(|native| Ok((native, objects(root, native)?)));
    let (native, objects) = match found {
        Ok(found) => found,
        Err(error) => return add_error(error, out),
    };
    for (name, error_name, offset, kind) in [
        ("controller", CONTROLLER_ERROR, CONTROLLER_ID, CONTROLLER),
        ("avatar", AVATAR_ERROR, AVATAR_ID, AVATAR),
    ] {
        match referenced(root, native + offset, objects, &kind) {
            Ok(found) => {
                out["animator"][name] = found.map_or(Value::Null, |(at, id)| identity(at, id));
                if name == AVATAR.name {
                    add_avatar_state(root, native, found.map(|(at, _)| at), out);
                }
            }
            Err(error) => {
                if name == AVATAR.name {
                    motion::add_root_motion(root, native, Err(error.clone()), out);
                }
                out[error_name] = error;
            }
        }
    }
    motion::add_schedule(root, native, out);
    match layers::read(root, native) {
        Ok(Some(found)) => {
            out["animator"]["layers"] = json!(found.layers);
            out["animator"]["layers_truncated"] = json!(found.truncated);
        }
        Ok(None) => out["animator"]["layers"] = Value::Null,
        Err(error) => out["animator_layers_error"] = error,
    }
    match clips::read(root, native, objects) {
        Ok(Some(found)) => {
            out["animator"]["clips"] = json!(found.clips);
            out["animator"]["clips_truncated"] = json!(found.truncated);
        }
        Ok(None) => out["animator"]["clips"] = Value::Null,
        Err(error) => out["animator_clips_error"] = error,
    }
    match parameters::read(root, native) {
        Ok(Some(found)) => {
            out["animator"]["parameters"] = json!(found.parameters);
            out["animator"]["parameters_truncated"] = json!(found.truncated);
        }
        Ok(None) => out["animator"]["parameters"] = Value::Null,
        Err(error) => out["animator_parameters_error"] = error,
    }
    match playables::read(root, native) {
        Ok(Some(found)) => {
            out["animator"]["playable_inputs"] = json!(found.inputs);
            out["animator"]["playable_inputs_truncated"] = json!(found.truncated);
            // What is connected to these is not looked at.
            out["animator"]["playable_inputs_recursive"] = json!(false);
        }
        Ok(None) => out["animator"]["playable_inputs"] = Value::Null,
        Err(error) => out["animator_playables_error"] = error,
    }
}

/// Adds whether the Avatar of the Animator at `native` is valid and human, which is null without one,
/// its human bones, and the root motion.
fn add_avatar_state(root: &dyn MemoryAccess, native: u64, avatar: Option<u64>, out: &mut Value) {
    let state = match avatar.map(|at| avatar_state(root, at)).transpose() {
        Ok(state) => state,
        Err(error) => {
            motion::add_root_motion(root, native, Err(error.clone()), out);
            out["animator_avatar_state_error"] = error;
            return;
        }
    };
    motion::add_root_motion(root, native, Ok(state.as_ref()), out);
    let valid = state.as_ref().map(|state| state.constant.is_some());
    out["animator"]["avatar_valid"] = json!(valid);
    out["animator"]["avatar_human"] = json!(state.as_ref().map(|state| state.human.is_some()));
    let human = state.and_then(|state| state.human);
    match human
        .map(|human| human_bones::read(root, native, &human))
        .transpose()
    {
        Ok(bones) => out["animator"]["human_bones"] = json!(bones),
        Err(error) => out["animator_human_bones_error"] = error,
    }
}

struct AvatarState {
    /// Where it has its `AvatarConstant`. Only a valid one has this.
    constant: Option<u64>,
    /// Only a human one has this.
    human: Option<Human>,
}

/// Where a human Avatar has its `AvatarConstant`, and where that has its `Human`.
struct Human {
    constant: u64,
    human: u64,
}

/// Whether the native Avatar at `native` is valid, and whether it is human.
fn avatar_state(root: &dyn MemoryAccess, native: u64) -> Result<AvatarState, Value> {
    const LAYOUT: &str = "animator_avatar_layout";
    const STAGE: &str = "animator_avatar_state";
    let check = AVATAR_STATE.virtual_method(root, native, AVATAR_CHECK, LAYOUT)?;
    let most = AVATAR_CHECK_CODE.iter().map(|code| code.len()).max();
    let code = unity_bytes(root, check, 0, most.unwrap_or(0), LAYOUT)?;
    if !AVATAR_CHECK_CODE
        .iter()
        .any(|known| code.starts_with(known))
    {
        let message = "the native object is no Avatar of a known version of Unity";
        return Err(AVATAR_STATE.unsupported(LAYOUT, check, message));
    }

    let constant = unity_pointer(root, native, CONSTANT, STAGE)?;
    if constant == 0 {
        return Ok(AvatarState {
            constant: None,
            human: None,
        });
    }
    if !plausible_pointer(constant) {
        let message = "the constant data is not at an aligned user-space address";
        return Err(AVATAR_STATE.invalid(STAGE, native + CONSTANT, message));
    }
    let generic = AvatarState {
        constant: Some(constant),
        human: None,
    };
    let Some(human) = offset_pointer(root, constant + HUMAN, 8, STAGE)? else {
        return Ok(generic);
    };
    let Some(skeleton) = offset_pointer(root, human + SKELETON, 8, STAGE)? else {
        return Ok(generic);
    };
    let nodes = unity_bytes(root, skeleton, 0, 4, STAGE)?;
    if nodes == [0; 4] {
        return Ok(generic);
    }
    Ok(AvatarState {
        constant: Some(constant),
        human: Some(Human { constant, human }),
    })
}

/// Where the `OffsetPtr` at `address` leads, if it is not null. What is there is aligned to `align`.
fn offset_pointer(
    root: &dyn MemoryAccess,
    address: u64,
    align: u64,
    stage: &'static str,
) -> Result<Option<u64>, Value> {
    let distance = unity_pointer(root, address, 0, stage)?;
    if distance == 0 {
        return Ok(None);
    }
    let target = address.wrapping_add(distance);
    if !USER_SPACE.contains(&target) || !target.is_multiple_of(align) {
        let message = "the offset does not lead to an aligned user-space address";
        return Err(AVATAR_STATE.invalid(stage, address, message));
    }
    Ok(Some(target))
}

/// Where the distances (i32) between the parts of the code at `code` lead, or `None` if it is not
/// exactly these.
fn targets(
    root: &dyn MemoryAccess,
    code: u64,
    parts: &[&[u8]],
    stage: &'static str,
) -> Result<Option<Vec<u64>>, Value> {
    let size = parts.iter().map(|part| part.len() + 4).sum::<usize>() - 4;
    let bytes = unity_bytes(root, code, 0, size, stage)?;
    let mut targets = Vec::new();
    let mut at = 0;
    for part in parts {
        if at > 0 {
            let distance = i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            at += 4;
            let target = (code + at as u64).wrapping_add_signed(distance.into());
            if !USER_SPACE.contains(&target) {
                let message = "the code does not lead to a user-space address";
                return Err(ANIMATOR.invalid(stage, code, message));
            }
            targets.push(target);
        }
        if !bytes[at..].starts_with(part) {
            return Ok(None);
        }
        at += part.len();
    }
    Ok(Some(targets))
}

fn with_value(mut error: Value, value: Value) -> Value {
    error["value"] = value;
    error
}

const CONTROLLER_ERROR: &str = "animator_controller_error";
const AVATAR_ERROR: &str = "animator_avatar_error";

/// Adds what keeps both the controller and the avatar unknown.
pub(super) fn add_error(error: Value, out: &mut Value) {
    out[CONTROLLER_ERROR] = error.clone();
    out[AVATAR_ERROR] = error;
}

/// The address of the global pointer to Unity's map of its objects by their instance IDs. Fails
/// unless `native` is an Animator whose code is that of a known version.
fn objects(root: &dyn MemoryAccess, native: u64) -> Result<u64, Value> {
    const TYPE_STAGE: &str = "animator_type";
    const STAGE: &str = "animator_layout";
    let found = ANIMATOR.type_id(root, native, TYPE_STAGE)?;
    if found != TYPE {
        let mut error = ANIMATOR.invalid(TYPE_STAGE, native, "the native object is no Animator");
        error["type_id"] = json!(found);
        return Err(error);
    }

    let redirect = ANIMATOR.virtual_method(root, native, REDIRECT, STAGE)?;
    let size = |(before, after): &(&[u8], &[u8])| before.len() + 4 + after.len();
    let most = REDIRECT_CODE.iter().map(size).max().unwrap_or(0);
    let code = unity_bytes(root, redirect, 0, most, STAGE)?;
    let known = REDIRECT_CODE.iter().any(|(before, after)| {
        code.starts_with(before) && code[before.len() + 4..].starts_with(after)
    });
    if !known {
        let message = "the native object is no Animator of a known version of Unity";
        return Err(ANIMATOR.unsupported(STAGE, redirect, message));
    }

    let check = ANIMATOR.virtual_method(root, native, CHECK, STAGE)?;
    let (before, after) = CHECK_CODE;
    let lookup = ANIMATOR.relative(root, check, before, after, STAGE)?;
    let (before, after) = LOOKUP_CODE;
    ANIMATOR.relative(root, lookup, before, after, STAGE)
}

/// The object whose instance ID is at `address`, with that ID, and `None` if that is 0. `objects` is
/// the address of the global pointer to the map that has it.
fn referenced(
    root: &dyn MemoryAccess,
    address: u64,
    objects: u64,
    kind: &Kind,
) -> Result<Option<(u64, i32)>, Value> {
    const STAGE: &str = "animator_objects";
    let id = unity_bytes(root, address, 0, 4, kind.stage)?;
    let id = i32::from_le_bytes(id.try_into().unwrap());
    if id == 0 {
        return Ok(None);
    }
    let map = ANIMATOR.global(root, objects, STAGE)?;
    let found = ANIMATOR.find_objects(root, map, [id].into_iter(), STAGE)?;
    let found = found.get(&id).copied();
    let native = ANIMATOR.check_object(root, id, found, kind, &mut HashSet::new())?;
    Ok(Some((native, id)))
}
