//! Which native RuntimeAnimatorController and Avatar an Animator has, as
//! `Animator.runtimeAnimatorController` and `Animator.avatar` say. Nothing of either is read but what
//! tells that it is that one.
//!
//! An Animator keeps both as instance IDs. Where is the same in the Windows x64 players of Unity
//! 6000.0.85f2 and 6000.3.31f1, as `Animator_Get_Custom_PropRuntimeAnimatorController` and
//! `Animator_Get_Custom_PropAvatar` of their symbols say. Those getters are not virtual, so that
//! nothing in the native object leads to them. Virtual methods that use the same two have to be
//! exactly those of one of these players.

use super::behaviour::first_base;
use super::native::{Kind, Subject, identity};
use super::unity_bytes;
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
/// that is not certain is an error of its own instead, and there is no state if neither is.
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
            Ok(found) => out["animator"][name] = found,
            Err(error) => out[error_name] = error,
        }
    }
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

/// The object whose instance ID is at `address`, and null if that is 0. `objects` is the address of
/// the global pointer to the map that has it.
fn referenced(
    root: &dyn MemoryAccess,
    address: u64,
    objects: u64,
    kind: &Kind,
) -> Result<Value, Value> {
    const STAGE: &str = "animator_objects";
    let id = unity_bytes(root, address, 0, 4, kind.stage)?;
    let id = i32::from_le_bytes(id.try_into().unwrap());
    if id == 0 {
        return Ok(Value::Null);
    }
    let map = ANIMATOR.global(root, objects, STAGE)?;
    let found = ANIMATOR.find_objects(root, map, [id].into_iter(), STAGE)?;
    let found = found.get(&id).copied();
    let native = ANIMATOR.check_object(root, id, found, kind, &mut HashSet::new())?;
    Ok(identity(native, id))
}
