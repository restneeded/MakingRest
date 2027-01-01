//! Which native Transforms are the human bones of an Animator, as `Animator.GetBoneTransform` says.
//!
//! That is `Animator_CUSTOM_GetBoneTransformInternal` in the Windows x64 players of Unity
//! 6000.0.85f2 and 6000.3.31f1. With `HumanTrait::GetBoneId` it goes from one of 55 internal slots to
//! a bone of the human skeleton, from that to a node of the skeleton of the Avatar, and from that to
//! the Transform that the Animator has bound to it. Both are the same in the two players, and nothing
//! in the native object leads to them. What does is the code that makes the bindings: the virtual
//! `AwakeFromLoad` calls `CreateObject`, that calls `InitializeAvatar`, and that
//! `SetupAvatarDataSet`. All of it that is used has to be exactly that of one of these players.
//!
//! Unity watches each Transform that it binds, so that it can forget those that are destroyed. So a
//! Transform that is bound has the bindings of this Animator in its list of events.

use super::{ANIMATOR, AVATAR_STATE, Human, offset_pointer};
use crate::roots::MemoryAccess;
use crate::unity::{
    USER_SPACE, active_error, check_native_transform, plausible_pointer, staged_error, unity_bytes,
    unity_pointer,
};
use serde_json::{Value, json};
use std::collections::HashSet;

/// The names of `HumanBodyBones` in the order of the internal slots: 25 of the body, and 15 of the
/// fingers of each hand. The numbers of the enum are in another order, as [`body_bone`] says.
const NAMES: [&str; 55] = [
    "Hips",
    "LeftUpperLeg",
    "RightUpperLeg",
    "LeftLowerLeg",
    "RightLowerLeg",
    "LeftFoot",
    "RightFoot",
    "Spine",
    "Chest",
    "UpperChest",
    "Neck",
    "Head",
    "LeftShoulder",
    "RightShoulder",
    "LeftUpperArm",
    "RightUpperArm",
    "LeftLowerArm",
    "RightLowerArm",
    "LeftHand",
    "RightHand",
    "LeftToes",
    "RightToes",
    "LeftEye",
    "RightEye",
    "Jaw",
    "LeftThumbProximal",
    "LeftThumbIntermediate",
    "LeftThumbDistal",
    "LeftIndexProximal",
    "LeftIndexIntermediate",
    "LeftIndexDistal",
    "LeftMiddleProximal",
    "LeftMiddleIntermediate",
    "LeftMiddleDistal",
    "LeftRingProximal",
    "LeftRingIntermediate",
    "LeftRingDistal",
    "LeftLittleProximal",
    "LeftLittleIntermediate",
    "LeftLittleDistal",
    "RightThumbProximal",
    "RightThumbIntermediate",
    "RightThumbDistal",
    "RightIndexProximal",
    "RightIndexIntermediate",
    "RightIndexDistal",
    "RightMiddleProximal",
    "RightMiddleIntermediate",
    "RightMiddleDistal",
    "RightRingProximal",
    "RightRingIntermediate",
    "RightRingDistal",
    "RightLittleProximal",
    "RightLittleIntermediate",
    "RightLittleDistal",
];
const UPPER_CHEST: usize = 9;

/// The number that `HumanBodyBones` has for an internal slot, as `HumanTrait::m_BoneIndexToMono` and
/// its inverse `m_BoneIndexFromMono` say in both players. `UpperChest` came later and is the last.
fn body_bone(slot: usize) -> usize {
    match slot {
        0..UPPER_CHEST => slot,
        UPPER_CHEST => NAMES.len() - 1,
        _ => slot - 1,
    }
}

/// Where a native Animator has the `AvatarConstant` in use, its `AvatarBindingConstant`, whether
/// those are made, and whether its GameObjects have the whole hierarchy of the Avatar.
const LIVE_CONSTANT: u64 = 0x1a8;
const BINDINGS: u64 = 0x1d0;
const INITIALIZED: u64 = 0x1e1;
const WHOLE_HIERARCHY: u64 = 0x5d5;

/// Where a `Human` has the bones (i32) of the slots of the body, and the `OffsetPtr`s to those of the
/// fingers of the left and the right hand. -1 is none.
const HAND_BONES: [u64; 2] = [0x40, 0x48];
const BODY_BONES: u64 = 0x50;
const BODY_SLOTS: usize = 25;
const HAND_SLOTS: usize = 15;
/// Where an `AvatarConstant` has the `OffsetPtr` to its skeleton, which starts with the count (u32) of
/// its nodes, the count (u32) of the human bones, and the `OffsetPtr` to their nodes (i32).
const AVATAR_SKELETON: u64 = 0;
const BONE_COUNT: u64 = 0x30;
const BONE_NODES: u64 = 0x38;
/// The most human bones of an Avatar, and the most bindings that are searched.
const MAX_BONES: u32 = 4096;
const MAX_BINDINGS: u64 = 4096;

/// Where a native object has the first entry of its events.
const EVENTS: u64 = 0x10;
/// The most entries that are looked at for one Transform.
const MAX_EVENTS: usize = 256;
/// The persistent type IDs of Transform and RectTransform.
const TRANSFORM_TYPES: [u32; 2] = [4, 224];

/// Where the virtual table of an Animator has `AwakeFromLoad`. In this code and the next, each part
/// but the last ends right before the distance of a call or jump.
const AWAKE: u64 = 0x10;
const AWAKE_CODE: [&[u8]; 3] = [
    b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\x8b\xda\x48\x8b\xf9\xe8",
    // cmp ebx, 0x10; je; test byte ptr [rdi + 0x184], 0x10; jne; mov rcx, rdi; call CreateObject
    b"\x83\xfb\x10\x74\x21\xf6\x87\x84\x01\x00\x00\x10\x75\x18\x48\x8b\xcf\xe8",
    b"\x48\x8b\xcf\xe8",
];
/// `Animator::CreateObject`: its third call is that of `InitializeAvatar`, after which it looks at
/// whether there is a constant at 0x1a8.
const CREATE_CODE: [&[u8]; 4] = [
    b"\x40\x53\x48\x83\xec\x30\xf6\x81\x84\x01\x00\x00\x10\x48\x8b\xd9\x0f\x85\x3f\x01\
      \x00\x00\x48\x8b\x49\x20\x48\x85\xc9\x0f\x84\x32\x01\x00\x00\xe8",
    b"\x84\xc0\x0f\x84\x25\x01\x00\x00\x48\x8b\xcb\xe8",
    b"\x48\x8b\xcb\xe8",
    b"\x48\x83\xbb\xa8\x01\x00\x00\x00\x0f\x84\x07\x01\x00\x00",
];
/// `Animator::InitializeAvatar`: the constant at 0x58 of the Avatar whose instance ID is at 0x188
/// goes with the address of 0x1a8 to `SetupAvatarDataSet`, which is the jump at the end.
const INITIALIZE_CODE: [&[u8]; 5] = [
    b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\x48\x8b\xd9\x33\xff\x48\x81\xc1\x88\x01\
      \x00\x00\xe8",
    b"\x48\x85\xc0\x74\x2f\x48\x8d\x8b\x88\x01\x00\x00\xe8",
    b"\x48\x8d\x8b\x88\x01\x00\x00\x48\x8b\x78\x58\xe8",
    b"\x48\x8d\x93\xf0\x04\x00\x00\x48\x8d\x88\x10\x01\x00\x00\xe8",
    b"\x4c\x8d\x83\xa8\x01\x00\x00\x48\x8b\xd7\x48\x8b\xcb\x48\x8b\x5c\x24\x30\x48\x83\
      \xc4\x20\x5f\xe9",
];
/// How `Animator::SetupAvatarDataSet` starts: with mov [r8], rdx, and then r8 in rsi, rcx in r15.
const SETUP_CODE: &[u8] =
    b"\x48\x89\x5c\x24\x10\x48\x89\x6c\x24\x18\x56\x57\x41\x54\x41\x56\x41\x57\x48\x83\
      \xec\x60\x45\x33\xe4\x49\x89\x10\x4c\x8b\x71\x40\x49\x8b\xf0\x48\x8b\xfa\x4c\x8b\xf9";
/// Where it makes the bindings: cmp byte ptr [r15 + 0x5d5], r12b; je; call
/// CreateAvatarBindingConstant; jmp; call CreateAvatarBindingConstantOpt; mov [rsi + 0x28], rax;
/// mov byte ptr [rsi + 0x39], 1
const BIND_CODE: [&[u8]; 4] = [
    b"\x49\x8b\xcf\x4c\x89\x76\x10\xe8",
    b"\x4c\x8d\x46\x40\x48\x8b\x16\x48\x8b\xc8\x45\x38\xa7\xd5\x05\x00\x00\x74\x07\xe8",
    b"\xeb\x05\xe8",
    b"\x48\x89\x46\x28\xc6\x46\x39\x01",
];
/// Where `CreateAvatarBindingConstant` goes through the nodes of the human bones, count at 0x30 and
/// distance at 0x38, and puts the Transform of each in the array at 8 of the bindings.
const DIRECT_CODE: &[u8] =
    b"\x8b\xc2\x48\x8d\x0c\x87\x48\x8b\x47\x38\x4c\x63\x44\x01\x38\x41\x83\xf8\xff\x74\
      \x08\x48\x8b\x43\x08\x4a\x89\x34\xc0\xff\xc2\x3b\x57\x30\x72\xdc\x4c\x8b\x54\x24\
      \x40\x45\x8b\xcc\x4d\x85\xd2\x74\x4e\x4c\x8b\x5c\x24\x30\x49\x8b\xd4\x0f\x1f\x80\
      \x00\x00\x00\x00\x48\x8d\x04\x52\x4d\x63\x44\xc3\x10\x41\x83\xf8\xff\x74\x25\x48\
      \x8b\x43\x08\x4a\x39\x34\xc0\x75\x1b\x48\x8b\x4b\x08\x48\x8d\x04\x52\x49\x8b\x44\
      \xc3\x08\x4a\x89\x04\xc1";
/// Where `CreateAvatarBindingConstantOpt` makes an entry: a Transform, and 8 after that its node.
const SEARCHED_CODE: &[u8] =
    b"\x48\x89\x43\xf4\x48\xc7\x43\xfc\xff\xff\xff\xff\x83\x79\x10\xff\x74\x0b\x8b\x41\
      \x10\x89\x43\xfc\x8b\x41\x10\x89\x03\x48\x8b\x41\x08";
/// Where the last three are in their functions in 6000.0.85f2 and in 6000.3.31f1.
const PLACES: [[u64; 3]; 2] = [[0x47f, 0x160, 0x1cb], [0x488, 0x170, 0xf6]];
/// `AvatarBindingCallback`, which makes a destroyed Transform null in the bindings that it is given:
/// in the array at 8 with the count at 0, and in the entries at 0x20 with the count at 0x18.
const CALLBACK_CODE: &[u8] =
    b"\x4c\x8b\xd2\x4c\x8b\xc9\x41\x83\xf8\x02\x75\x57\x4d\x63\x01\x45\x33\xdb\x48\x8b\
      \x49\x08\x4d\x85\xc0\x7e\x17\x41\x8b\xc3\x66\x90\x4c\x39\x14\xc1\x75\x04\x4c\x89\
      \x1c\xc1\x48\xff\xc0\x49\x3b\xc0\x7c\xee\x45\x8b\xc3\x4d\x39\x41\x18\x76\x28\x49\
      \x8b\xd3\x66\x90\x49\x8b\x41\x20\x48\x8b\xca\x48\x03\xc9\x4c\x39\x14\xc8\x75\x07\
      \x48\x03\xd2\x4c\x89\x1c\xd0\x41\xff\xc0\x41\x8b\xd0\x49\x3b\x51\x18\x72\xdd\xc3";

const LAYOUT: &str = "animator_human_bones_layout";
const STAGE: &str = "animator_human_bones";
const BONE_STAGE: &str = "animator_human_bone";

/// Every internal slot in its order, with the name and the number of its `HumanBodyBones` and the
/// address of its native Transform, which is null if the Avatar or the Animator has none for it.
/// `avatar` is that of the Animator at `native`.
pub(super) fn read(
    root: &dyn MemoryAccess,
    native: u64,
    avatar: &Human,
) -> Result<Vec<Value>, Value> {
    let whole = flag(root, native, WHOLE_HIERARCHY)?;
    check_code(root, native, whole)?;
    if !flag(root, native, INITIALIZED)? {
        // Unity binds them when they are first asked for.
        let message = "the Animator has not bound its Avatar yet";
        let code = "UninitializedUnityAnimator";
        return Err(active_error(
            STAGE,
            native + INITIALIZED,
            code,
            message.into(),
        ));
    }
    let live = unity_pointer(root, native, LIVE_CONSTANT, STAGE)?;
    if live != avatar.constant {
        let message = "the Animator has bound the data of another Avatar";
        let (at, code) = (native + LIVE_CONSTANT, "UnityAvatarMismatch");
        return Err(active_error(STAGE, at, code, message.into()));
    }
    let bindings = unity_pointer(root, native, BINDINGS, STAGE)?;
    if !plausible_pointer(bindings) {
        let message = "the bindings are not at an aligned user-space address";
        return Err(ANIMATOR.invalid(STAGE, native + BINDINGS, message));
    }

    let Some(skeleton) = offset_pointer(root, avatar.constant + AVATAR_SKELETON, 8, STAGE)? else {
        let message = "a human Avatar has a skeleton";
        return Err(AVATAR_STATE.invalid(STAGE, avatar.constant + AVATAR_SKELETON, message));
    };
    let node_count = read_u32(root, skeleton)?;
    let nodes = slot_nodes(root, avatar, node_count)?;
    let bound = if whole {
        direct(root, bindings, node_count, &nodes)?
    } else {
        searched(root, bindings, &nodes)?
    };

    let mut checked = Checked::default();
    for (slot, transform) in bound.iter().enumerate() {
        if let Some(transform) = *transform {
            check_bone(root, transform, bindings, &mut checked)
                .map_err(|error| with_bone(error, slot))?;
        }
    }
    let bone = |(slot, transform): (usize, Option<u64>)| {
        json!({
            "name": NAMES[slot],
            "human_body_bone": body_bone(slot),
            "transform": transform.map(|at| format!("0x{at:x}")),
        })
    };
    Ok(bound.into_iter().enumerate().map(bone).collect())
}

/// Fails unless the code that binds the Avatar of the Animator at `native` is that of a known version.
/// Only the function that makes the form of bindings in use is looked at.
fn check_code(root: &dyn MemoryAccess, native: u64, whole: bool) -> Result<(), Value> {
    let unsupported = |address| {
        let message = "the Animator does not bind its Avatar as a known version of Unity does";
        ANIMATOR.unsupported(LAYOUT, address, message)
    };
    let mut code = ANIMATOR.virtual_method(root, native, AWAKE, LAYOUT)?;
    for (parts, call) in [
        (&AWAKE_CODE[..], 1),
        (&CREATE_CODE, 2),
        (&INITIALIZE_CODE, 4),
    ] {
        // The jump at the end has nothing after its distance.
        let ended: Vec<_> = parts.iter().copied().chain([&[][..]]).collect();
        let parts = if call == parts.len() - 1 {
            &ended
        } else {
            parts
        };
        let targets = targets(root, code, parts)?.ok_or_else(|| unsupported(code))?;
        code = targets[call];
    }
    let setup = code;
    targets(root, setup, &[SETUP_CODE])?.ok_or_else(|| unsupported(setup))?;
    for [bind, direct, searched] in PLACES {
        let Some(targets) = targets(root, setup + bind, &BIND_CODE)? else {
            continue;
        };
        let (at, known) = if whole {
            (targets[1] + direct, DIRECT_CODE)
        } else {
            (targets[2] + searched, SEARCHED_CODE)
        };
        if unity_bytes(root, at, 0, known.len(), LAYOUT)? != known {
            return Err(unsupported(at));
        }
        return Ok(());
    }
    Err(unsupported(setup))
}

/// Where the distances (i32) between the parts of the code at `code` lead, or `None` if it is not
/// exactly these.
fn targets(root: &dyn MemoryAccess, code: u64, parts: &[&[u8]]) -> Result<Option<Vec<u64>>, Value> {
    let size = parts.iter().map(|part| part.len() + 4).sum::<usize>() - 4;
    let bytes = unity_bytes(root, code, 0, size, LAYOUT)?;
    let mut targets = Vec::new();
    let mut at = 0;
    for part in parts {
        if at > 0 {
            let distance = i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            at += 4;
            let target = (code + at as u64).wrapping_add_signed(distance.into());
            if !USER_SPACE.contains(&target) {
                let message = "the code does not lead to a user-space address";
                return Err(ANIMATOR.invalid(LAYOUT, code, message));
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

/// The node of the skeleton of the Avatar for each slot that has one.
fn slot_nodes(
    root: &dyn MemoryAccess,
    avatar: &Human,
    node_count: u32,
) -> Result<Vec<Option<u32>>, Value> {
    let mut places: Vec<_> = (0..BODY_SLOTS as u64)
        .map(|slot| avatar.human + BODY_BONES + slot * 4)
        .collect();
    let mut bones = read_i32s(root, places[0], BODY_SLOTS)?;
    for hand in HAND_BONES {
        // An Avatar without fingers can have no hands.
        let at = offset_pointer(root, avatar.human + hand, 4, STAGE)?;
        bones.extend(match at {
            Some(at) => read_i32s(root, at, HAND_SLOTS)?,
            None => vec![-1; HAND_SLOTS],
        });
        places.extend((0..HAND_SLOTS as u64).map(|slot| at.unwrap_or(0) + slot * 4));
    }

    let count_at = avatar.constant + BONE_COUNT;
    let count = read_u32(root, count_at)?;
    if count > MAX_BONES {
        let message = "the Avatar has too many human bones";
        return Err(with_value(
            AVATAR_STATE.invalid(STAGE, count_at, message),
            count.into(),
        ));
    }
    let mut last = None;
    for (slot, bone) in bones.iter().enumerate() {
        if *bone < -1 || *bone >= count as i32 {
            let message = "the human skeleton has no such bone";
            let error = AVATAR_STATE.invalid(STAGE, places[slot], message);
            return Err(with_bone(with_value(error, (*bone).into()), slot));
        }
        last = last.max(usize::try_from(*bone).ok());
    }
    let Some(last) = last else {
        return Ok(vec![None; NAMES.len()]);
    };
    let nodes_at = avatar.constant + BONE_NODES;
    let Some(nodes_at) = offset_pointer(root, nodes_at, 4, STAGE)? else {
        let message = "the human bones have no nodes";
        return Err(AVATAR_STATE.invalid(STAGE, nodes_at, message));
    };
    let nodes = read_i32s(root, nodes_at, last + 1)?;
    let node = |(slot, bone): (usize, &i32)| {
        let Ok(bone) = usize::try_from(*bone) else {
            return Ok(None);
        };
        // What makes the bindings skips those that are -1.
        match nodes[bone] {
            -1 => Ok(None),
            node if node >= 0 && (node as u32) < node_count => Ok(Some(node as u32)),
            node => {
                let message = "the skeleton of the Avatar has no such node";
                let error = AVATAR_STATE.invalid(STAGE, nodes_at + bone as u64 * 4, message);
                Err(with_bone(with_value(error, node.into()), slot))
            }
        }
    };
    bones.iter().enumerate().map(node).collect()
}

/// The Transforms of these nodes in bindings that have a pointer for each node of the skeleton.
fn direct(
    root: &dyn MemoryAccess,
    bindings: u64,
    node_count: u32,
    nodes: &[Option<u32>],
) -> Result<Vec<Option<u64>>, Value> {
    let count = unity_pointer(root, bindings, 0, STAGE)?;
    let array = unity_pointer(root, bindings, 8, STAGE)?;
    if count != u64::from(node_count) {
        let message = "the bindings are not those of the skeleton of the Avatar";
        let error = ANIMATOR.invalid(STAGE, bindings, message);
        return Err(with_value(error, count.into()));
    }
    if !plausible_pointer(array) {
        let message = "the Transforms are not at an aligned user-space address";
        return Err(ANIMATOR.invalid(STAGE, bindings + 8, message));
    }
    let reads: Vec<_> = nodes
        .iter()
        .flatten()
        .map(|node| (array + u64::from(*node) * 8, 8))
        .collect();
    let mut read = root
        .read_batch(&reads)
        .map_err(|error| staged_error(STAGE, array, error))?
        .into_iter();
    let mut transform = || read.next().and_then(|bytes| pointer(&bytes));
    Ok(nodes
        .iter()
        .map(|node| node.and_then(|_| transform()))
        .collect())
}

/// Those in bindings that have an entry for each Transform below the Animator. The first entry of a
/// node counts.
fn searched(
    root: &dyn MemoryAccess,
    bindings: u64,
    nodes: &[Option<u32>],
) -> Result<Vec<Option<u64>>, Value> {
    const ENTRY: usize = 0x10;
    let header = unity_bytes(root, bindings, 0, 0x28, STAGE)?;
    let word = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().unwrap());
    if header[..0x10] != [0; 0x10] {
        let message = "the bindings are not those of an optimized hierarchy";
        return Err(ANIMATOR.invalid(STAGE, bindings, message));
    }
    let (count, entries) = (word(0x18), word(0x20));
    if count == 0 {
        return Ok(vec![None; nodes.len()]);
    }
    if count > MAX_BINDINGS {
        // Without the rest, a bone could seem to have no Transform.
        let message = format!("only up to {MAX_BINDINGS} bindings are searched");
        let error = active_error(
            STAGE,
            bindings + 0x18,
            "TooManyUnityAnimatorBindings",
            message,
        );
        return Err(with_value(error, count.into()));
    }
    if !plausible_pointer(entries) {
        let message = "the bindings are not at an aligned user-space address";
        return Err(ANIMATOR.invalid(STAGE, bindings + 0x20, message));
    }
    let bytes = unity_bytes(root, entries, 0, count as usize * ENTRY, STAGE)?;
    let find = |node: u32| {
        let mut entries = bytes.as_chunks::<ENTRY>().0.iter();
        let entry = entries.find(|entry| entry[8..12] == node.to_le_bytes())?;
        pointer(&entry[..8])
    };
    Ok(nodes.iter().map(|node| node.and_then(find)).collect())
}

/// The pointer that these 8 bytes are, if it is not null.
fn pointer(bytes: &[u8]) -> Option<u64> {
    let pointer = u64::from_le_bytes(bytes.try_into().unwrap());
    (pointer != 0).then_some(pointer)
}

/// What the Transforms so far have shown.
#[derive(Default)]
struct Checked {
    transforms: HashSet<u64>,
    /// The virtual tables of Transforms.
    tables: HashSet<u64>,
    callback: Option<u64>,
}

/// Fails unless the object at `native` is a Transform that is watched for these bindings.
fn check_bone(
    root: &dyn MemoryAccess,
    native: u64,
    bindings: u64,
    checked: &mut Checked,
) -> Result<(), Value> {
    let mismatch = |address, message: &str| {
        active_error(
            BONE_STAGE,
            address,
            "UnityTransformMismatch",
            message.into(),
        )
    };
    if !plausible_pointer(native) {
        let message = "the bone is not at an aligned user-space address";
        return Err(ANIMATOR.invalid(BONE_STAGE, native, message));
    }
    if checked.transforms.contains(&native) {
        return Ok(());
    }
    let table = unity_pointer(root, native, 0, BONE_STAGE)?;
    if !checked.tables.contains(&table) {
        let found = ANIMATOR.type_id(root, native, BONE_STAGE)?;
        if !TRANSFORM_TYPES.contains(&found) {
            let mut error = mismatch(native, "the bone is no Transform");
            error["type_id"] = json!(found);
            return Err(error);
        }
        checked.tables.insert(table);
    }
    check_native_transform(root, native).map_err(|cause| {
        let mut error = mismatch(native, "the bone is no Transform of its hierarchy");
        error["cause"] = cause;
        error
    })?;

    let mut at = unity_pointer(root, native, EVENTS, BONE_STAGE)?;
    for _ in 0..MAX_EVENTS {
        if at == 0 {
            let message = "the Transform is not bound to this Animator";
            return Err(mismatch(native + EVENTS, message));
        }
        if !plausible_pointer(at) {
            let message = "an event is not at an aligned user-space address";
            return Err(ANIMATOR.invalid(BONE_STAGE, at, message));
        }
        let entry = unity_bytes(root, at, 0, 0x18, BONE_STAGE)?;
        let word = |at: usize| u64::from_le_bytes(entry[at..at + 8].try_into().unwrap());
        if word(0) != bindings {
            at = word(8);
            continue;
        }
        let callback = word(0x10);
        if checked.callback != Some(callback) {
            if unity_bytes(root, callback, 0, CALLBACK_CODE.len(), LAYOUT)? != CALLBACK_CODE {
                let message = "the bindings are not those of a known version of Unity";
                return Err(ANIMATOR.unsupported(LAYOUT, callback, message));
            }
            checked.callback = Some(callback);
        }
        checked.transforms.insert(native);
        return Ok(());
    }
    let message = "the events of the Transform have no end";
    Err(ANIMATOR.invalid(BONE_STAGE, native + EVENTS, message))
}

/// A state (u8) of the Animator at `native` that is 0 or 1.
fn flag(root: &dyn MemoryAccess, native: u64, offset: u64) -> Result<bool, Value> {
    match unity_bytes(root, native, offset, 1, STAGE)?[0] {
        0 => Ok(false),
        1 => Ok(true),
        other => {
            let error = ANIMATOR.invalid(STAGE, native + offset, "the state is 0 or 1");
            Err(with_value(error, other.into()))
        }
    }
}

fn read_u32(root: &dyn MemoryAccess, address: u64) -> Result<u32, Value> {
    let bytes = unity_bytes(root, address, 0, 4, STAGE)?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

fn read_i32s(root: &dyn MemoryAccess, address: u64, count: usize) -> Result<Vec<i32>, Value> {
    let bytes = unity_bytes(root, address, 0, count * 4, STAGE)?;
    let values = bytes.as_chunks::<4>().0.iter();
    Ok(values.map(|value| i32::from_le_bytes(*value)).collect())
}

fn with_value(mut error: Value, value: Value) -> Value {
    error["value"] = value;
    error
}

fn with_bone(mut error: Value, slot: usize) -> Value {
    error["bone"] = json!(NAMES[slot]);
    error
}
