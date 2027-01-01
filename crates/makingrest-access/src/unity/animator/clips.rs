//! The AnimationClips that the layers of an Animator play, as `GetCurrentAnimatorClipInfo` and
//! `GetNextAnimatorClipInfo` say.
//!
//! What the first handle leads to, which `layers` finds, has a mixer for the motion set of each layer.
//! The first input of that is a mixer with the clips of the current state, the second one with those
//! of the next. Each has the playables of its clips as inputs, and a last one that is none. A clip is
//! the one that is played, also where an AnimatorOverrideController has replaced it. All of that is the
//! same in the Windows x64 players of Unity 6000.0.85f2 and 6000.3.31f1, where
//! `AnimatorControllerPlayable::GetAnimatorClipInfo` and `GetAnimatorClipInfoCount` have to be exactly
//! what is known of one of them.

use super::layers::{
    ATTEMPTS, CACHE_CODE, HANDLES, INITIALIZED_CODE, LAYERS, MACHINE_MEMORIES, MAX_LAYERS, PLACES,
    Playing, VALIDATE_CODE, finite, follow, playing, read_each, read_u32s, u32_at, u64_at,
};
use super::{ANIMATOR, CHECK, targets, with_value};
use crate::roots::MemoryAccess;
use crate::unity::native::{Kind, identity};
use crate::unity::{INSTANCE_ID, active_error, plausible_pointer, unity_bytes, unity_pointer};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};

/// The most clips that are reported of one state.
const MAX_CLIPS: usize = 64;
/// The most inputs that the mixer of a state can have.
pub(super) const MAX_INPUTS: u64 = 4096;

/// An AnimationClip, which no native class inherits from.
const CLIP: Kind = Kind {
    name: "clip",
    class: "AnimationClip",
    types: &[74],
    stage: "animator_clip",
    type_stage: "animator_clip_type",
    missing: "MissingUnityAnimationClip",
    mismatch: "UnityAnimationClipMismatch",
};

/// Where an `AnimatorControllerPlayable` has the pointer to what it keeps of its state machines beside
/// their memories. That has the array of a pointer for each after 8, which leads to whether the inputs
/// for the current and the next state are swapped.
const WORKSPACE: u64 = 0x130;
const WORKSPACES: u64 = 8;
const SWAPPED: u64 = 0x1b;
/// Where it has the array of an entry for each state machine, which starts with the pointer to the array
/// of the mixers of its motion sets.
const MOTION_SETS: u64 = 0x1b0;
const MOTION_SET: u64 = 0x10;
/// Where the memory of a state machine has whether a transition was interrupted. What the current state
/// plays is no clip then, but the pose at that time.
const INTERRUPTED: u64 = 0x78;
/// Where a playable has its connections, and where those have the pointer to the inputs and after 0x10
/// their count (u64). An input has the pointer to the playable, and its weight (f32) after 8.
const CONNECTIONS: u64 = 0x30;
const INPUTS: u64 = 0x20;
pub(super) const INPUT: usize = 0x10;
/// Where the playable of a clip has the pointer to it. The slot of its virtual table that
/// `GetAnimatorClipInfo` calls for it has: mov rax, [rcx + 0x1c0]; ret
const LEAF_CLIP: u64 = 0x1c0;
pub(super) const GET_CLIP: u64 = 0x28;
pub(super) const GET_CLIP_CODE: &[u8] = b"\x48\x8b\x81\xc0\x01\x00\x00\xc3";

/// `GetAnimatorClipInfo` and `GetAnimatorClipInfoCount` of 6000.0.85f2 and 6000.3.31f1. The first
/// distance in each is that of the call of `ValidateLayerIndex`. The third in the former is that to the 1
/// that it takes the weight of the first input from.
const CODE: [[&[&[u8]]; 2]; 2] = [
    [
        &[
            b"\x48\x89\x5c\x24\x10\x48\x89\x6c\x24\x18\x48\x89\x74\x24\x20\x57\x41\x56\x41\x57\
      \x48\x83\xec\x60\x48\x63\xf2\x49\x8b\xf9\x0f\x29\x7c\x24\x40\x8b\xd6\x44\x0f\x29\
      \x44\x24\x30\x45\x0f\xb6\xf0\x48\x8b\xd9\xe8",
            b"\x84\xc0\x0f\x84\x6f\x02\x00\x00\x4c\x8b\x93\x18\x01\x00\x00\x33\xed\x49\x83\xc2\
      \x08\x49\x8b\x02\x48\x8d\x14\xf0\x49\x03\xd2\x48\x8b\x02\x44\x8b\x0c\x02\x48\x8b\
      \x93\x28\x01\x00\x00\x48\x83\xc2\x08\x48\x8b\x02\x4e\x8d\x04\xc8\x4c\x03\xc2\x49\
      \x39\x28\x75\x04\x8b\xc5\xeb\x06\x49\x8b\x00\x49\x03\xc0\x45\x84\xf6\x74\x0a\x40\
      \x38\x68\x78\x0f\x85\x1e\x02\x00\x00\x48\x8b\x83\x30\x01\x00\x00\x48\x8b\x93\x18\
      \x01\x00\x00\xf3\x44\x0f\x10\x05",
            b"\x48\x83\xc2\x08\x48\x8b\x40\x08\x4a\x8b\x0c\xc8\x48\x8b\x02\x44\x0f\xb6\x51\x1b\
      \x4c\x8d\x04\xf0\x4c\x03\xc2\x48\x8b\x93\x18\x01\x00\x00\x48\x83\xc2\x08\x48\x8b\
      \x02\x4c\x8d\x0c\xf0\x49\x8b\x00\x4c\x03\xca\x48\x8b\x93\xb0\x01\x00\x00\x45\x8b\
      \x04\x00\x49\x8b\x01\x4d\x03\xc0\x42\x8b\x4c\x08\x04\x4a\x8b\x04\xc2\x48\x8b\x14\
      \xc8\x48\x8b\x42\x30\x48\x39\x68\x30\x77\x06\x41\x0f\x28\xc8\xeb\x09\x48\x8b\x48\
      \x20\xf3\x0f\x10\x49\x08\x48\x8b\x93\x18\x01\x00\x00\x48\x8b\x8b\x18\x01\x00\x00\
      \x48\x83\xc2\x08\xf3\x0f\x10\x3d",
            b"\x48\x83\xc1\x08\x0f\x28\xc7\xf3\x0f\x5c\xc1\x48\x8b\x02\x4c\x8d\x0c\xf1\x4c\x03\
      \x09\x4c\x8d\x04\xf0\x4c\x03\xc2\x48\x8b\x93\xb0\x01\x00\x00\x49\x8b\x00\x45\x8b\
      \x04\x00\x49\x8b\x01\x4d\x03\xc0\x42\x8b\x4c\x08\x04\x4a\x8b\x04\xc2\x48\x8b\x04\
      \xc8\x45\x84\xf6\x74\x0e\x45\x84\xd2\x75\x09\xf3\x0f\x5c\xf8\x4c\x8b\xfd\xeb\x09\
      \x0f\x28\xf8\x41\xbf\x10\x00\x00\x00\x48\x8b\x40\x30\x48\x8b\x48\x20\x4d\x8b\x3c\
      \x0f\x4d\x85\xff\x0f\x84\x15\x01\x00\x00\x45\x84\xf6\x75\x09\x45\x84\xd2\x0f\x85\
      \x07\x01\x00\x00\x4d\x8b\x77\x30\x48\x8b\x47\x18\x48\xd1\xe8\x49\x8b\x56\x30\x48\
      \x3b\xd0\x76\x08\x48\x8b\xcf\xe8",
            b"\x49\x83\x7e\x30\x01\x0f\x84\xdc\x00\x00\x00\x44\x0f\x29\x4c\x24\x20\x48\x8b\xdd\
      \x4c\x89\xa4\x24\x80\x00\x00\x00\x48\x8b\xf5\x0f\x29\x74\x24\x50\x45\x0f\x57\xc9\
      \x0f\x1f\x44\x00\x00\x49\x8b\x46\x20\x48\x8b\x0c\x06\x48\x8b\x01\xff\x50\x28\x48\
      \x85\xc0\x74\x7b\x8b\x48\x0c\xc1\xe9\x15\x2b\x0d",
            b"\x3b\x0d",
            b"\x73\x67\x44\x8b\x60\x08\x0f\x28\xf7\x49\x8b\x47\x30\x48\x3b\x58\x30\x72\x07\xf3\
      \x41\x0f\x59\xf0\xeb\x18\x48\x8b\x48\x20\xf3\x0f\x10\x44\x31\x08\x41\x0f\x2e\xc1\
      \xf3\x0f\x59\x74\x31\x08\x7a\x02\x74\x37\x48\x8b\x5f\x10\x48\x8b\x47\x18\x48\xff\
      \xc3\x48\xd1\xe8\x48\x3b\xd8\x76\x08\x48\x8b\xcf\xe8",
            b"\x48\x8b\x0f\x48\x83\xc1\xf8\x48\x89\x5f\x10\x48\x8d\x0c\xd9\x48\x85\xc9\x74\x08\
      \xf3\x0f\x11\x71\x04\x44\x89\x21\x49\x8b\x46\x30\xff\xc5\x48\x63\xdd\x48\xff\xc8\
      \x48\x83\xc6\x10\x48\x3b\xd8\x0f\x82\x59\xff\xff\xff\x44\x0f\x28\x4c\x24\x20\x0f\
      \x28\x74\x24\x50\x4c\x8b\xa4\x24\x80\x00\x00\x00\xb0\x01\xeb\x02\x32\xc0\x0f\x28\
      \x7c\x24\x40\x4c\x8d\x5c\x24\x60\x49\x8b\x5b\x28\x49\x8b\x6b\x30\x49\x8b\x73\x38\
      \x45\x0f\x28\x43\xd0\x49\x8b\xe3\x41\x5f\x41\x5e\x5f\xc3",
        ],
        &[
            b"\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x10\x57\x48\x83\xec\x20\x48\x63\xfa\x41\x0f\
      \xb6\xf0\x8b\xd7\x48\x8b\xd9\xe8",
            b"\x84\xc0\x0f\x84\xe1\x01\x00\x00\x4c\x8b\x93\x18\x01\x00\x00\x48\x8b\x93\x18\x01\
      \x00\x00\x49\x83\xc2\x08\x48\x83\xc2\x08\x49\x8b\x02\x4c\x8d\x1c\xf8\x48\x8b\x02\
      \x4d\x03\xda\x4c\x8d\x04\xf8\x4c\x03\xc2\x48\x8b\x93\x18\x01\x00\x00\x48\x83\xc2\
      \x08\x48\x8b\x02\x4c\x8d\x0c\xf8\x49\x8b\x00\x4c\x03\xca\x48\x8b\x93\xb0\x01\x00\
      \x00\x46\x8b\x04\x00\x49\x8b\x01\x4d\x03\xc0\x42\x8b\x4c\x08\x04\x4a\x8b\x04\xc2\
      \x4c\x8b\x0c\xc8\x41\x83\xb9\x58\x01\x00\x00\x00\x0f\x84\x73\x01\x00\x00\x45\x33\
      \xc0\x40\x84\xf6\x74\x1f\x49\x8b\x03\x42\x8b\x14\x18\x48\x8b\x83\x30\x01\x00\x00\
      \x48\x8b\x48\x08\x48\x8b\x04\xd1\x41\x8b\xd0\x44\x38\x40\x1b\x74\x05\xba\x10\x00\
      \x00\x00\x49\x8b\x41\x30\x48\x8b\x48\x20\x48\x8b\x14\x0a\x48\x85\xd2\x0f\x84\x32\
      \x01\x00\x00\x48\x8b\x42\x30\x41\x8b\xf0\x0f\x57\xc9\x8b\x58\x30\xff\xcb\x83\xfb\
      \x04\x0f\x8c\xc6\x00\x00\x00\x4c\x8b\x50\x30\x48\x8d\x50\x20\x8d\x43\xfc\x4d\x8b\
      \xc8\xc1\xe8\x02\xb9\x02\x00\x00\x00\xff\xc0\x8b\xf8\x8d\x34\x85\x00\x00\x00\x00\
      \x4c\x8d\x1c\x85\x00\x00\x00\x00\x0f\x1f\x84\x00\x00\x00\x00\x00\x48\x8d\x41\xfe\
      \x49\x3b\xc2\x73\x11\x48\x8b\x02\xf3\x41\x0f\x10\x44\x01\x08\x0f\x2e\xc1\x7a\x02\
      \x74\x03\x41\xff\xc0\x48\x8d\x41\xff\x49\x3b\xc2\x73\x11\x48\x8b\x02\xf3\x41\x0f\
      \x10\x44\x01\x18\x0f\x2e\xc1\x7a\x02\x74\x03\x41\xff\xc0\x49\x3b\xca\x73\x11\x48\
      \x8b\x02\xf3\x41\x0f\x10\x44\x01\x28\x0f\x2e\xc1\x7a\x02\x74\x03\x41\xff\xc0\x48\
      \x8d\x41\x01\x49\x3b\xc2\x73\x11\x48\x8b\x02\xf3\x41\x0f\x10\x44\x01\x38\x0f\x2e\
      \xc1\x7a\x02\x74\x03\x41\xff\xc0\x49\x83\xc1\x40\x48\x83\xc1\x04\x48\x83\xef\x01\
      \x75\x82\x3b\xf3\x7c\x22\x41\x8b\xc0\x48\x8b\x5c\x24\x30\x48\x8b\x74\x24\x38\x48\
      \x83\xc4\x20\x5f\xc3\x85\xdb\x7e\x3d\x4c\x8b\x50\x30\x48\x8d\x50\x20\x4d\x8b\xd8\
      \x49\xc1\xe3\x04\x2b\xde\x48\x63\xce\x44\x8b\xcb\x49\x3b\xca\x73\x11\x48\x8b\x02\
      \xf3\x41\x0f\x10\x44\x03\x08\x0f\x2e\xc1\x7a\x02\x74\x03\x41\xff\xc0\x49\x83\xc3\
      \x10\x48\xff\xc1\x49\x83\xe9\x01\x75\xda\x41\x8b\xc0\x48\x8b\x5c\x24\x30\x48\x8b\
      \x74\x24\x38\x48\x83\xc4\x20\x5f\xc3\x48\x8b\x5c\x24\x30\x33\xc0\x48\x8b\x74\x24\
      \x38\x48\x83\xc4\x20\x5f\xc3",
        ],
    ],
    [
        &[
            b"\x48\x89\x5c\x24\x10\x48\x89\x6c\x24\x18\x48\x89\x74\x24\x20\x57\x41\x56\x41\x57\
      \x48\x83\xec\x60\x48\x63\xf2\x49\x8b\xf9\x0f\x29\x7c\x24\x40\x8b\xd6\x44\x0f\x29\
      \x44\x24\x30\x45\x0f\xb6\xf0\x48\x8b\xd9\xe8",
            b"\x84\xc0\x0f\x84\x6f\x02\x00\x00\x4c\x8b\x93\x18\x01\x00\x00\x33\xed\x49\x83\xc2\
      \x08\x49\x8b\x02\x48\x8d\x14\xf0\x49\x03\xd2\x48\x8b\x02\x44\x8b\x0c\x02\x48\x8b\
      \x93\x28\x01\x00\x00\x48\x83\xc2\x08\x48\x8b\x02\x4e\x8d\x04\xc8\x4c\x03\xc2\x49\
      \x39\x28\x75\x04\x8b\xc5\xeb\x06\x49\x8b\x00\x49\x03\xc0\x45\x84\xf6\x74\x0a\x40\
      \x38\x68\x78\x0f\x85\x1e\x02\x00\x00\x48\x8b\x83\x30\x01\x00\x00\x48\x8b\x93\x18\
      \x01\x00\x00\xf3\x44\x0f\x10\x05",
            b"\x48\x83\xc2\x08\x48\x8b\x40\x08\x4a\x8b\x0c\xc8\x48\x8b\x02\x44\x0f\xb6\x51\x1b\
      \x48\x8b\x8b\x18\x01\x00\x00\x4c\x8d\x0c\xf0\x4c\x03\xca\x48\x83\xc1\x08\x48\x8b\
      \x93\xb0\x01\x00\x00\x4c\x8d\x04\xf1\x4c\x03\x01\x49\x8b\x00\x45\x8b\x04\x00\x49\
      \x8b\x01\x4d\x03\xc0\x42\x8b\x4c\x08\x04\x4a\x8b\x04\xc2\x48\x8b\x14\xc8\x48\x8b\
      \x42\x30\x48\x39\x68\x30\x77\x06\x41\x0f\x28\xc8\xeb\x09\x48\x8b\x48\x20\xf3\x0f\
      \x10\x49\x08\x48\x8b\x8b\x18\x01\x00\x00\x48\x8b\x93\x18\x01\x00\x00\x48\x83\xc1\
      \x08\xf3\x0f\x10\x3d",
            b"\x48\x83\xc2\x08\x0f\x28\xc7\xf3\x0f\x5c\xc1\x4c\x8d\x04\xf1\x4c\x03\x01\x48\x8b\
      \x02\x4c\x8d\x0c\xf0\x49\x8b\x00\x4c\x03\xca\x48\x8b\x93\xb0\x01\x00\x00\x46\x8b\
      \x04\x00\x49\x8b\x01\x4d\x03\xc0\x42\x8b\x4c\x08\x04\x4a\x8b\x04\xc2\x48\x8b\x04\
      \xc8\x45\x84\xf6\x74\x0e\x45\x84\xd2\x75\x09\xf3\x0f\x5c\xf8\x4c\x8b\xfd\xeb\x09\
      \x0f\x28\xf8\x41\xbf\x10\x00\x00\x00\x48\x8b\x40\x30\x48\x8b\x48\x20\x4d\x8b\x3c\
      \x0f\x4d\x85\xff\x0f\x84\x18\x01\x00\x00\x45\x84\xf6\x75\x09\x45\x84\xd2\x0f\x85\
      \x0a\x01\x00\x00\x4d\x8b\x77\x30\x48\x8b\x47\x18\x48\xd1\xe8\x49\x8b\x56\x30\x48\
      \x3b\xd0\x76\x08\x48\x8b\xcf\xe8",
            b"\x49\x83\x7e\x30\x01\x0f\x84\xdf\x00\x00\x00\x44\x0f\x29\x4c\x24\x20\x48\x8b\xdd\
      \x4c\x89\xa4\x24\x80\x00\x00\x00\x48\x8b\xf5\x0f\x29\x74\x24\x50\x45\x0f\x57\xc9\
      \x0f\x1f\x84\x00\x00\x00\x00\x00\x49\x8b\x46\x20\x48\x8b\x0c\x06\x48\x8b\x01\xff\
      \x50\x28\x48\x85\xc0\x74\x7b\x8b\x48\x0c\xc1\xe9\x15\x2b\x0d",
            b"\x3b\x0d",
            b"\x73\x67\x44\x8b\x60\x08\x0f\x28\xf7\x49\x8b\x47\x30\x48\x3b\x58\x30\x72\x07\xf3\
      \x41\x0f\x59\xf0\xeb\x18\x48\x8b\x48\x20\xf3\x0f\x10\x44\x31\x08\x41\x0f\x2e\xc1\
      \xf3\x0f\x59\x74\x31\x08\x7a\x02\x74\x37\x48\x8b\x5f\x10\x48\x8b\x47\x18\x48\xff\
      \xc3\x48\xd1\xe8\x48\x3b\xd8\x76\x08\x48\x8b\xcf\xe8",
            b"\x48\x8b\x0f\x48\x83\xc1\xf8\x48\x89\x5f\x10\x48\x8d\x0c\xd9\x48\x85\xc9\x74\x08\
      \x44\x89\x21\xf3\x0f\x11\x71\x04\x49\x8b\x46\x30\xff\xc5\x48\x63\xdd\x48\xff\xc8\
      \x48\x83\xc6\x10\x48\x3b\xd8\x0f\x82\x59\xff\xff\xff\x44\x0f\x28\x4c\x24\x20\x0f\
      \x28\x74\x24\x50\x4c\x8b\xa4\x24\x80\x00\x00\x00\xb0\x01\xeb\x02\x32\xc0\x0f\x28\
      \x7c\x24\x40\x4c\x8d\x5c\x24\x60\x49\x8b\x5b\x28\x49\x8b\x6b\x30\x49\x8b\x73\x38\
      \x45\x0f\x28\x43\xd0\x49\x8b\xe3\x41\x5f\x41\x5e\x5f\xc3",
        ],
        &[
            b"\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x10\x57\x48\x83\xec\x20\x48\x63\xfa\x41\x0f\
      \xb6\xf0\x8b\xd7\x48\x8b\xd9\xe8",
            b"\x84\xc0\x0f\x84\xe1\x01\x00\x00\x4c\x8b\x93\x18\x01\x00\x00\x48\x8b\x93\x18\x01\
      \x00\x00\x49\x83\xc2\x08\x48\x83\xc2\x08\x49\x8b\x02\x4c\x8d\x1c\xf8\x48\x8b\x02\
      \x4d\x03\xda\x4c\x8d\x04\xf8\x4c\x03\xc2\x48\x8b\x93\x18\x01\x00\x00\x48\x83\xc2\
      \x08\x48\x8b\x02\x4c\x8d\x0c\xf8\x49\x8b\x00\x4c\x03\xca\x48\x8b\x93\xb0\x01\x00\
      \x00\x46\x8b\x04\x00\x49\x8b\x01\x4d\x03\xc0\x42\x8b\x4c\x08\x04\x4a\x8b\x04\xc2\
      \x4c\x8b\x0c\xc8\x41\x83\xb9\x58\x01\x00\x00\x00\x0f\x84\x73\x01\x00\x00\x45\x33\
      \xc0\x40\x84\xf6\x74\x1f\x49\x8b\x03\x42\x8b\x14\x18\x48\x8b\x83\x30\x01\x00\x00\
      \x48\x8b\x48\x08\x48\x8b\x04\xd1\x41\x8b\xd0\x44\x38\x40\x1b\x74\x05\xba\x10\x00\
      \x00\x00\x49\x8b\x41\x30\x48\x8b\x48\x20\x48\x8b\x14\x0a\x48\x85\xd2\x0f\x84\x32\
      \x01\x00\x00\x48\x8b\x42\x30\x41\x8b\xf0\x0f\x57\xc9\x8b\x58\x30\xff\xcb\x83\xfb\
      \x04\x0f\x8c\xc6\x00\x00\x00\x4c\x8b\x50\x30\x48\x8d\x50\x20\x8d\x43\xfc\x4d\x8b\
      \xc8\xc1\xe8\x02\xb9\x02\x00\x00\x00\xff\xc0\x8b\xf8\x8d\x34\x85\x00\x00\x00\x00\
      \x4c\x8d\x1c\x85\x00\x00\x00\x00\x0f\x1f\x84\x00\x00\x00\x00\x00\x48\x8d\x41\xfe\
      \x49\x3b\xc2\x73\x11\x48\x8b\x02\xf3\x42\x0f\x10\x44\x08\x08\x0f\x2e\xc1\x7a\x02\
      \x74\x03\x41\xff\xc0\x48\x8d\x41\xff\x49\x3b\xc2\x73\x11\x48\x8b\x02\xf3\x42\x0f\
      \x10\x44\x08\x18\x0f\x2e\xc1\x7a\x02\x74\x03\x41\xff\xc0\x49\x3b\xca\x73\x11\x48\
      \x8b\x02\xf3\x42\x0f\x10\x44\x08\x28\x0f\x2e\xc1\x7a\x02\x74\x03\x41\xff\xc0\x48\
      \x8d\x41\x01\x49\x3b\xc2\x73\x11\x48\x8b\x02\xf3\x42\x0f\x10\x44\x08\x38\x0f\x2e\
      \xc1\x7a\x02\x74\x03\x41\xff\xc0\x49\x83\xc1\x40\x48\x83\xc1\x04\x48\x83\xef\x01\
      \x75\x82\x3b\xf3\x7c\x22\x41\x8b\xc0\x48\x8b\x5c\x24\x30\x48\x8b\x74\x24\x38\x48\
      \x83\xc4\x20\x5f\xc3\x85\xdb\x7e\x3d\x4c\x8b\x50\x30\x48\x8d\x50\x20\x4d\x8b\xd8\
      \x49\xc1\xe3\x04\x2b\xde\x48\x63\xce\x44\x8b\xcb\x49\x3b\xca\x73\x11\x48\x8b\x02\
      \xf3\x42\x0f\x10\x44\x18\x08\x0f\x2e\xc1\x7a\x02\x74\x03\x41\xff\xc0\x49\x83\xc3\
      \x10\x48\xff\xc1\x49\x83\xe9\x01\x75\xda\x41\x8b\xc0\x48\x8b\x5c\x24\x30\x48\x8b\
      \x74\x24\x38\x48\x83\xc4\x20\x5f\xc3\x48\x8b\x5c\x24\x30\x33\xc0\x48\x8b\x74\x24\
      \x38\x48\x83\xc4\x20\x5f\xc3",
        ],
    ],
];
/// Where these are, from `Animator::CheckConsistency` on.
const CODE_PLACES: [[u64; 2]; 2] = [[0x42e40, 0x42c20], [0x45560, 0x45340]];

const LAYOUT: &str = "animator_clips_layout";
const STAGE: &str = "animator_clips";

pub(super) struct Clips {
    pub(super) clips: Vec<Value>,
    pub(super) truncated: bool,
}

/// The clips of the controller that the Animator at `native` plays, by layer, those of the current state
/// before those of the next, in the order of the inputs, or `None` if it plays none. `objects` is the
/// address of the global pointer to the map of Unity's objects.
pub(super) fn read(
    root: &dyn MemoryAccess,
    native: u64,
    objects: u64,
) -> Result<Option<Clips>, Value> {
    let initialized = check_code(root, native, LAYOUT)?.initialized;
    for _ in 0..ATTEMPTS {
        let Some(playing) = playing(root, native, initialized, STAGE)? else {
            return Ok(None);
        };
        let mixers = mixers(root, &playing);
        let found = match &mixers {
            Ok(mixers) => clips(root, mixers, objects),
            Err(error) => Err(error.clone()),
        };
        // What was read can be of a state that has ended meanwhile, as can an error.
        if self::mixers(root, &playing) != mixers {
            continue;
        }
        let now = self::playing(root, native, initialized, STAGE);
        if now.is_ok_and(|now| now.as_ref() == Some(&playing)) {
            return found.map(Some);
        }
    }
    let message = "what the Animator plays changed each time while its clips were read";
    let code = "UnityAnimatorChanged";
    Err(active_error(STAGE, native + HANDLES, code, message.into()))
}

/// The code of a known version.
pub(super) struct Code {
    /// Which of [`PLACES`] it is.
    pub(super) version: usize,
    /// The address of `Animator::CheckConsistency`.
    pub(super) base: u64,
    /// That of `IsInitialized`.
    pub(super) initialized: u64,
}

/// Fails at the stage `layout` unless the code that uses the clips of the Animator at `native`, and
/// with them the inputs of playables, is that of a known version.
pub(super) fn check_code(
    root: &dyn MemoryAccess,
    native: u64,
    layout: &'static str,
) -> Result<Code, Value> {
    let unsupported = |address| {
        let message = "the Animator does not use its clips as a known version of Unity does";
        ANIMATOR.unsupported(layout, address, message)
    };
    let base = ANIMATOR.virtual_method(root, native, CHECK, layout)?;
    let known = PLACES.iter().zip(&CODE_PLACES).zip(&CODE);
    for (version, ((shared, places), [info, count])) in known.enumerate() {
        if targets(root, base + shared.cache, &CACHE_CODE, layout)?.is_none() {
            continue;
        }
        let of = |at, parts| targets(root, at, parts, layout)?.ok_or_else(|| unsupported(at));
        let (initialized, validate) = (base + shared.initialized, base + shared.validate);
        of(initialized, &INITIALIZED_CODE)?;
        of(validate, &VALIDATE_CODE)?;
        let [info_at, count_at] = places.map(|place| base + place);
        let info = of(info_at, info)?;
        if info[0] != validate || read_u32s(root, [info[2]], layout)?[0] != 1.0f32.to_bits() {
            return Err(unsupported(info_at));
        }
        if of(count_at, count)?[0] != validate {
            return Err(unsupported(count_at));
        }
        return Ok(Code {
            version,
            base,
            initialized,
        });
    }
    Err(unsupported(base))
}

/// The inputs of a playable.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Inputs {
    pub(super) array: u64,
    pub(super) count: u64,
}

/// The mixer of the clips of a state.
#[derive(PartialEq)]
struct Mixer {
    layer: usize,
    state: &'static str,
    /// What the weights of its inputs are multiplied by.
    weight: f32,
    inputs: Inputs,
}

/// What leads to the clips. This is read twice, so that it has all that tells whether they are still
/// those of the same states.
#[derive(PartialEq)]
struct Mixers {
    /// The flags and the inputs of the mixer of each layer.
    layers: Vec<(u8, u8, Inputs, Vec<u8>)>,
    states: Vec<Mixer>,
}

fn mixers(root: &dyn MemoryAccess, playing: &Playing) -> Result<Mixers, Value> {
    let mut out = Mixers {
        layers: Vec::new(),
        states: Vec::new(),
    };
    let all = read_u32s(root, [playing.constant], STAGE)?[0];
    if all > i32::MAX as u32 {
        let message = "the count of layers is negative";
        let error = ANIMATOR.invalid(STAGE, playing.constant, message);
        return Err(with_value(error, (all as i32).into()));
    }
    let count = u64::from(all.min(MAX_LAYERS));
    if count == 0 {
        return Ok(out);
    }
    let arrays = [playing.constant + LAYERS, playing.memory + MACHINE_MEMORIES];
    let arrays = follow(root, arrays, 8, STAGE)?;
    let layers = (0..count).map(|index| arrays[0] + index * 8);
    let layers = follow(root, layers, 4, STAGE)?;
    // The indices of the state machine and of its motion set. Synced layers differ only in the latter.
    let indices: Vec<_> = read_each(root, layers, 8, STAGE)?
        .iter()
        .map(|layer| (u64::from(u32_at(layer, 0)), u64::from(u32_at(layer, 4))))
        .collect();
    let of_machines = |array: u64, size: u64| {
        let place = move |(machine, _): &(u64, u64)| array + machine * size;
        indices.iter().map(place).collect::<Vec<_>>()
    };

    let memories = follow(root, of_machines(arrays[1], 8), 4, STAGE)?;
    let interrupted = memories.iter().map(|at| at + INTERRUPTED).collect();
    let interrupted = read_each(root, interrupted, 1, STAGE)?;
    let [workspace, sets] = [WORKSPACE, MOTION_SETS].map(|at| playing.playable + at);
    let found = pointers(root, vec![workspace, sets], STAGE)?;
    let workspaces = pointers(root, vec![found[0] + WORKSPACES], STAGE)?[0];
    let workspaces = pointers(root, of_machines(workspaces, 8), STAGE)?;
    let swapped = workspaces.iter().map(|at| at + SWAPPED).collect();
    let swapped = read_each(root, swapped, 1, STAGE)?;
    let sets = pointers(root, of_machines(found[1], MOTION_SET), STAGE)?;
    let places = sets.iter().zip(&indices).map(|(at, (_, set))| at + set * 8);
    let places = pointers(root, places.collect(), STAGE)?;

    for (layer, at) in places.into_iter().enumerate() {
        let (interrupted, swapped) = (interrupted[layer][0], swapped[layer][0]);
        let mut of_layer = || {
            let inputs = inputs(root, at, STAGE)?;
            let size = inputs.count.min(2) as usize * INPUT;
            let bytes = match size {
                0 => Vec::new(),
                _ => unity_bytes(root, inputs.array, 0, size, STAGE)?,
            };
            out.layers
                .push((interrupted, swapped, inputs, bytes.clone()));
            // Without inputs it has nothing to play.
            if bytes.is_empty() {
                return Ok(());
            }
            let first = || finite(inputs.array + 8, u32_at(&bytes, 8), STAGE);
            for (state, which, plays) in [
                ("current", usize::from(swapped != 0), interrupted == 0),
                ("next", 1, swapped == 0),
            ] {
                if !plays {
                    continue;
                }
                let of_state = || {
                    let place = inputs.array + (which * INPUT) as u64;
                    if which as u64 >= inputs.count {
                        let message = "the mixer of the layer has no input for the state";
                        return Err(ANIMATOR.invalid(STAGE, at, message));
                    }
                    let playable = u64_at(&bytes, which * INPUT);
                    if playable == 0 {
                        return Ok(None);
                    }
                    let inputs = self::inputs(root, aligned(playable, place, STAGE)?, STAGE)?;
                    // Unity rounds it twice for the first input.
                    let rest = 1.0 - first()?;
                    Ok(Some(Mixer {
                        layer,
                        state,
                        weight: if which == 0 { 1.0 - rest } else { rest },
                        inputs,
                    }))
                };
                let mixer = of_state().map_err(|error| of(layer, state, error))?;
                out.states.extend(mixer);
            }
            Ok(())
        };
        of_layer().map_err(|mut error: Value| {
            error["layer"] = json!(layer);
            error
        })?;
    }
    Ok(out)
}

/// The inputs of the playable at `playable`.
pub(super) fn inputs(
    root: &dyn MemoryAccess,
    playable: u64,
    stage: &'static str,
) -> Result<Inputs, Value> {
    let at = pointers(root, vec![playable + CONNECTIONS], stage)?[0] + INPUTS;
    let bytes = unity_bytes(root, at, 0, 0x18, stage)?;
    let (array, count) = (u64_at(&bytes, 0), u64_at(&bytes, 0x10));
    if count > MAX_INPUTS {
        let error = ANIMATOR.invalid(stage, at + 0x10, "the playable has too many inputs");
        return Err(with_value(error, count.into()));
    }
    // Without inputs it can be null.
    if count > 0 {
        aligned(array, at, stage)?;
    }
    Ok(Inputs { array, count })
}

/// A clip that a state plays.
struct Played<'a> {
    mixer: &'a Mixer,
    weight: f32,
    leaf: u64,
    clip: u64,
    id: i32,
}

/// The clips of these mixers, if each is the one that Unity has for its instance ID.
fn clips(root: &dyn MemoryAccess, mixers: &Mixers, objects: u64) -> Result<Clips, Value> {
    const OBJECTS_STAGE: &str = "animator_objects";
    let mut played = Vec::new();
    let mut truncated = false;
    let mut tables = HashSet::new();
    for mixer in &mixers.states {
        truncated |= leaves(root, mixer, &mut tables, &mut played)
            .map_err(|error| of(mixer.layer, mixer.state, error))?;
    }
    if played.is_empty() {
        let clips = Vec::new();
        return Ok(Clips { clips, truncated });
    }

    let ids: BTreeSet<_> = played.iter().map(|played| played.id).collect();
    let map = ANIMATOR.global(root, objects, OBJECTS_STAGE)?;
    let found = ANIMATOR.find_objects(root, map, ids.into_iter(), OBJECTS_STAGE)?;
    let mut tables = HashSet::new();
    let mut checked = HashSet::new();
    let mut clip = |played: &Played| {
        let Played { clip, id, .. } = *played;
        if checked.insert((clip, id)) {
            let known = found.get(&id).copied();
            let known = ANIMATOR.check_object(root, id, known, &CLIP, &mut tables)?;
            if known != clip {
                let message = "Unity has another object for the instance ID of the clip";
                let mut error = active_error(CLIP.stage, clip, CLIP.mismatch, message.into());
                error["instance_id"] = json!(id);
                return Err(error);
            }
        }
        Ok(json!({
            "layer": played.mixer.layer,
            "state": played.mixer.state,
            "clip": identity(clip, id),
            "weight": played.weight,
            "leaf": format!("0x{:x}", played.leaf),
        }))
    };
    let clips = played
        .iter()
        .map(|played| {
            clip(played).map_err(|error| of(played.mixer.layer, played.mixer.state, error))
        })
        .collect::<Result<_, Value>>()?;
    Ok(Clips { clips, truncated })
}

/// Adds the first clips that `mixer` plays, and returns whether there are more. `tables` are the
/// virtual tables that are known to be those of the playable of a clip.
fn leaves<'a>(
    root: &dyn MemoryAccess,
    mixer: &'a Mixer,
    tables: &mut HashSet<u64>,
    played: &mut Vec<Played<'a>>,
) -> Result<bool, Value> {
    let Inputs { array, count } = mixer.inputs;
    // The last input is not that of a clip.
    let size = count.saturating_sub(1) as usize * INPUT;
    if size == 0 {
        return Ok(false);
    }
    let bytes = unity_bytes(root, array, 0, size, STAGE)?;
    let mut added = 0;
    for (index, input) in bytes.as_chunks::<INPUT>().0.iter().enumerate() {
        let at = array + (index * INPUT) as u64;
        let (leaf, bits) = (u64_at(input, 0), u32_at(input, 8));
        if leaf == 0 || f32::from_bits(bits) == 0.0 {
            continue;
        }
        aligned(leaf, at, STAGE)?;
        let table = unity_pointer(root, leaf, 0, STAGE)?;
        if !tables.contains(&table) {
            let code = ANIMATOR.virtual_method(root, leaf, GET_CLIP, LAYOUT)?;
            if unity_bytes(root, code, 0, GET_CLIP_CODE.len(), LAYOUT)? != GET_CLIP_CODE {
                let message = "what plays is not the clip of a known version of Unity";
                return Err(ANIMATOR.unsupported(LAYOUT, code, message));
            }
            tables.insert(table);
        }
        let clip = unity_pointer(root, leaf, LEAF_CLIP, STAGE)?;
        if clip == 0 {
            continue;
        }
        if added == MAX_CLIPS {
            return Ok(true);
        }
        aligned(clip, leaf + LEAF_CLIP, STAGE)?;
        let weight = mixer.weight * finite(at + 8, bits, STAGE)?;
        let id = unity_bytes(root, clip, INSTANCE_ID, 4, CLIP.stage)?;
        played.push(Played {
            mixer,
            weight: finite(at + 8, weight.to_bits(), STAGE)?,
            leaf,
            clip,
            id: u32_at(&id, 0) as i32,
        });
        added += 1;
    }
    Ok(false)
}

/// The pointers at these places, none of which can be null.
fn pointers(
    root: &dyn MemoryAccess,
    places: Vec<u64>,
    stage: &'static str,
) -> Result<Vec<u64>, Value> {
    let read = read_each(root, places.clone(), 8, stage)?;
    let found = places.into_iter().zip(read);
    found
        .map(|(at, bytes)| aligned(u64_at(&bytes, 0), at, stage))
        .collect()
}

/// `pointer`, which is at `at`, if it can be one.
pub(super) fn aligned(pointer: u64, at: u64, stage: &'static str) -> Result<u64, Value> {
    if plausible_pointer(pointer) {
        return Ok(pointer);
    }
    let message = "what plays is not at an aligned user-space address";
    Err(ANIMATOR.invalid(stage, at, message))
}

/// An error of a state of the layer at `layer`.
fn of(layer: usize, state: &str, mut error: Value) -> Value {
    error["layer"] = json!(layer);
    error["state"] = json!(state);
    error
}
