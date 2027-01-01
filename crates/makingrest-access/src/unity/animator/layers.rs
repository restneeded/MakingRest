//! Which states the layers of an Animator play, as `Animator.GetLayerWeight`,
//! `GetCurrentAnimatorStateInfo`, `GetNextAnimatorStateInfo` and `GetAnimatorTransitionInfo` say.
//!
//! An Animator has handles to the `AnimatorControllerPlayable`s that play on it, and those getters use
//! the first. It has the `mecanim::animation::ControllerConstant` of its controller and the
//! `ControllerMemory` with what it plays now. Where all of it is, is the same in the Windows x64
//! players of Unity 6000.0.85f2 and 6000.3.31f1. None of the getters is virtual. But in each player
//! they are at a fixed distance from the virtual `Animator::CheckConsistency`, and have to be exactly
//! what is known there.
//!
//! Whether the Animator is enabled does not matter here. A disabled one can keep its state.

use super::{ANIMATOR, CHECK, targets, with_value};
use crate::roots::MemoryAccess;
use crate::unity::{
    USER_SPACE, active_error, plausible_pointer, staged_error, unity_bytes, unity_pointer,
};
use serde_json::{Value, json};

/// The most layers that are reported.
pub(super) const MAX_LAYERS: u32 = 32;
/// How often it is read until nothing has changed meanwhile.
pub(super) const ATTEMPTS: usize = 3;

/// Where a native Animator has the count of the playables that are bound to it, and the array of the
/// handles of those that play a controller, with its count after 0x10.
const BOUND_COUNT: u64 = 0x168;
pub(super) const HANDLES: u64 = 0x488;
/// Where the node that a handle leads to has the version (u32) that the handle has to have, followed
/// after 8 by the playable. The lowest bit of that in the handle does not count.
const NODE_VERSION: u64 = 0x20;
/// Where an `AnimatorControllerPlayable` has its second virtual table, which starts with
/// `IsInitialized`. Its constant is 0x18 after that and its memory 0x28.
pub(super) const PLAYABLE: u64 = 0x100;
const CONSTANT: usize = 0x18;
const MEMORY: usize = 0x28;

/// Each array here is an `OffsetPtr` to `OffsetPtr`s. Where the constant has those of the layers, each
/// of which starts with the index (u32) of its state machine, and of the state machines. Its count
/// (u32) of layers is at 0.
pub(super) const LAYERS: u64 = 8;
const MACHINES: u64 = 0x18;
/// Where the constant of a state machine has those of its states. Their count (u32) is at 0.
const STATES: u64 = 8;
/// Where the constant of a state has the hashes of its name and of its full path, and whether it loops.
const NAME: u64 = 0x30;
const FULL_PATH: u64 = 0x38;
const LOOP: u64 = 0x5a;
/// Where the memory has the memories of the state machines, and the `OffsetPtr` to the weights (f32).
pub(super) const MACHINE_MEMORIES: u64 = 8;
const WEIGHTS: u64 = 0x18;
/// Where the memory of a state machine has the index (u32) and the normalized time (f32) of the
/// current and the next state, then what a transition has.
const INDICES: [usize; 2] = [0x18, 0x1c];
const TIMES: [usize; 2] = [0x34, 0x38];
const TRANSITION_TIME: usize = 0x6c;
const TRANSITION_DURATION: usize = 0x70;
const IN_TRANSITION: usize = 0x79;
const FIXED_DURATION: usize = 0x7c;
const MACHINE_MEMORY: usize = 0x80;

/// `Animator::BuildControllerPlayableCache`: it fills the handles at 0x488, count at 0x498, from the
/// playables at 0x158, count at 0x168. Then it goes from each handle to its playable, asks that whether
/// it is initialized, and takes the count of layers from the constant at 0x118 of it.
pub(super) const CACHE_CODE: [&[u8]; 4] = [
    b"\x48\x89\x5c\x24\x10\x48\x89\x74\x24\x18\x57\x48\x83\xec\x20\x48\x8b\xd9\x48\x81\
      \xc1\x88\x04\x00\x00\xe8",
    b"\x48\x8b\xb3\x58\x01\x00\x00\x48\x8b\x83\x68\x01\x00\x00\x48\x8d\x14\x80\x48\x8d\
      \x14\xd6\x48\x3b\xf2\x74\x5c\x48\x89\x6c\x24\x30\x66\x90\x48\x8b\xce\xe8",
    b"\x48\x8b\xf8\x48\x85\xc0\x74\x21\x48\x8b\x48\x20\xe8",
    b"\x84\xc0\x75\x14\x4c\x8b\x07\x48\x8d\x93\x88\x04\x00\x00\x48\x8b\xcf\x41\xff\x90\
      \xa0\x00\x00\x00\x48\x8b\x83\x68\x01\x00\x00\x48\x83\xc6\x28\x48\x8d\x0c\x80\x48\
      \x8b\x83\x58\x01\x00\x00\x48\x8d\x0c\xc8\x48\x3b\xf1\x75\xb0\x48\x8b\x6c\x24\x30\
      \x48\x8b\xbb\x88\x04\x00\x00\x48\x8b\x83\x98\x04\x00\x00\x48\xc1\xe0\x04\x48\x03\
      \xc7\x48\x3b\xf8\x74\x6d\x90\x48\x83\x3f\x00\x74\x14\x48\x8b\x07\x8b\x4f\x08\x83\
      \xe1\xfe\x39\x48\x20\x75\x06\x48\x8b\x70\x28\xeb\x02\x33\xf6\x48\x8b\x86\x00\x01\
      \x00\x00\x48\x8d\x8e\x00\x01\x00\x00\xff\x10\x84\xc0\x75\x04\x33\xc0\xeb\x09\x48\
      \x8b\x86\x18\x01\x00\x00\x8b\x00\x3b\x83\xa8\x04\x00\x00\x7f\x06\x8b\x83\xa8\x04\
      \x00\x00\x89\x83\xa8\x04\x00\x00\x48\x83\xc7\x10\x48\x8b\x83\x98\x04\x00\x00\x48\
      \xc1\xe0\x04\x48\x03\x83\x88\x04\x00\x00\x48\x3b\xf8\x75\x94\x48\x8b\x5c\x24\x38\
      \x48\x8b\x74\x24\x40\x48\x83\xc4\x20\x5f\xc3",
];
/// `AnimatorControllerPlayable::IsInitialized`: cmp qword ptr [rcx + 0x28], 0; setne al; ret
pub(super) const INITIALIZED_CODE: [&[u8]; 1] = [b"\x48\x83\x79\x28\x00\x0f\x95\xc0\xc3"];
/// `ValidateLayerIndex`, up to where it returns true for an index below the count of layers.
pub(super) const VALIDATE_CODE: [&[u8]; 1] = [
    b"\x48\x89\x5c\x24\x18\x57\x48\x81\xec\xd0\x00\x00\x00\x48\x8b\x81\x00\x01\x00\x00\
      \x48\x8b\xd9\x48\x81\xc1\x00\x01\x00\x00\x8b\xfa\xff\x10\x84\xc0\x0f\x84\x4b\x01\
      \x00\x00\x85\xff\x78\x32\x48\x8b\x83\x00\x01\x00\x00\x48\x8d\x8b\x00\x01\x00\x00\
      \xff\x10\x84\xc0\x74\x1e\x48\x8b\x83\x18\x01\x00\x00\x3b\x38\x7d\x13\xb0\x01\x48\
      \x8b\x9c\x24\xf0\x00\x00\x00\x48\x81\xc4\xd0\x00\x00\x00\x5f\xc3",
];
/// `GetLayerWeight`, which is 1 for the first layer whatever the memory has. The first distance is that
/// to this 1, the second that of the call of `ValidateLayerIndex`.
const WEIGHT_CODE: [&[u8]; 3] = [
    b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\x48\x63\xda\x48\x8b\xf9\x85\xd2\x75\x13\
      \xf3\x0f\x10\x05",
    b"\x48\x8b\x5c\x24\x30\x48\x83\xc4\x20\x5f\xc3\x8b\xd3\xe8",
    b"\x84\xc0\x75\x0e\x0f\x57\xc0\x48\x8b\x5c\x24\x30\x48\x83\xc4\x20\x5f\xc3\x48\x8b\
      \x97\x28\x01\x00\x00\x48\x8b\x42\x18\x48\x8d\x0c\x98\x48\x8b\x5c\x24\x30\xf3\x0f\
      \x10\x44\x11\x18\x48\x83\xc4\x20\x5f\xc3",
];
/// `GetAnimatorTransitionInfo`, with its calls of `ValidateLayerIndex` and `GetTransitionConstant`.
const TRANSITION_CODE: [&[u8]; 3] = [
    b"\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18\x57\x48\x83\xec\x20\
      \x48\x63\xea\x49\x8b\xd8\x8b\xd5\x48\x8b\xf1\xe8",
    b"\x84\xc0\x0f\x84\xed\x00\x00\x00\x4c\x8b\x8e\x18\x01\x00\x00\x45\x33\xd2\x4d\x85\
      \xc9\x75\x05\x41\x8b\xfa\xeb\x32\x49\x8b\x41\x08\x49\x8d\x51\x08\x4c\x8d\x04\xe8\
      \x4c\x03\xc2\x49\x8b\x00\x42\x8b\x14\x00\x48\x83\xc2\x03\x49\x8d\x14\xd1\x49\x03\
      \x51\x18\x4c\x39\x12\x75\x05\x49\x8b\xfa\xeb\x06\x48\x8b\x3a\x48\x03\xfa\x4c\x8b\
      \x86\x18\x01\x00\x00\x4c\x8b\x8e\x28\x01\x00\x00\x49\x83\xc0\x08\x49\x83\xc1\x08\
      \x49\x8b\x00\x48\x8d\x14\xe8\x49\x03\xd0\x48\x8b\x02\x8b\x0c\x10\x49\x8b\x01\x48\
      \x8d\x14\xc8\x49\x03\xd1\x48\x83\x3a\x00\x75\x05\x4d\x8b\xda\xeb\x06\x4c\x8b\x1a\
      \x4c\x03\xda\x41\x80\x7b\x79\x00\x74\x5f\x49\x8b\xd3\x48\x8b\xcf\xe8",
    b"\x48\x85\xc0\x74\x22\x8b\x48\x14\x89\x0b\x8b\x48\x1c\x89\x4b\x04\x8b\x40\x18\x89\
      \x43\x08\x41\x83\x7b\x2c\xff\x0f\x94\xc0\x88\x43\x18\x45\x8b\x53\x30\xeb\x0f\x48\
      \xc7\x03\x00\x00\x00\x00\x44\x89\x53\x08\xc6\x43\x18\x01\x44\x89\x53\x1c\x41\x0f\
      \xb6\x43\x7c\x88\x43\x0c\x41\x8b\x43\x70\x89\x43\x10\x41\x8b\x43\x6c\x89\x43\x14\
      \xb0\x01\xeb\x02\x32\xc0\x48\x8b\x5c\x24\x30\x48\x8b\x6c\x24\x38\x48\x8b\x74\x24\
      \x40\x48\x83\xc4\x20\x5f\xc3",
];
/// `GetAnimatorStateInfo` of 6000.0.85f2 and of 6000.3.31f1, with its call of `ValidateLayerIndex`.
const STATE_CODE: [[&[u8]; 2]; 2] = [
    [
        b"\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18\x48\x89\x7c\x24\x20\
      \x41\x56\x48\x83\xec\x20\x4c\x63\xf2\x49\x8b\xf9\x41\x8b\xd6\x41\x8b\xd8\x48\x8b\
      \xe9\xe8",
        b"\x84\xc0\x0f\x84\x47\x02\x00\x00\x4c\x8b\x8d\x18\x01\x00\x00\x33\xf6\x4d\x85\xc9\
      \x75\x05\x44\x8b\xde\xeb\x32\x49\x8b\x41\x08\x49\x8d\x51\x08\x4e\x8d\x04\xf0\x4c\
      \x03\xc2\x49\x8b\x00\x42\x8b\x14\x00\x48\x83\xc2\x03\x49\x8d\x14\xd1\x49\x03\x51\
      \x18\x48\x39\x32\x75\x05\x4c\x8b\xde\xeb\x06\x4c\x8b\x1a\x4c\x03\xda\x4c\x8b\x85\
      \x18\x01\x00\x00\x4c\x8b\x8d\x28\x01\x00\x00\x49\x83\xc0\x08\x49\x83\xc1\x08\x49\
      \x8b\x00\x4a\x8d\x14\xf0\x49\x03\xd0\x48\x8b\x02\x8b\x0c\x10\x49\x8b\x01\x48\x8d\
      \x14\xc8\x49\x03\xd1\x48\x83\x3a\x00\x75\x05\x4c\x8b\xce\xeb\x06\x4c\x8b\x0a\x4c\
      \x03\xca\x8b\xcb\x85\xdb\x74\x30\x83\xe9\x01\x74\x1e\x83\xe9\x01\x74\x13\x83\xf9\
      \x01\x74\x08\x41\xba\xff\xff\xff\xff\xeb\x1d\x45\x8b\x51\x24\xeb\x17\x45\x8b\x51\
      \x20\xeb\x11\x41\x80\x79\x79\x00\x74\xe5\x45\x8b\x51\x1c\xeb\x04\x45\x8b\x51\x18\
      \x45\x3b\x13\x0f\x83\x7e\x01\x00\x00\x49\x8b\x43\x08\x49\x8d\x53\x08\x41\x8b\xca\
      \x0f\x57\xc9\x48\x8d\x0c\xc8\x48\x03\xca\x49\x8d\x53\x08\x48\x8b\x01\x8b\x4c\x08\
      \x30\x89\x0f\x48\x8b\x02\x41\x8b\xca\x48\x8d\x0c\xc8\x48\x03\xca\x49\x8d\x53\x08\
      \x48\x8b\x01\x8b\x4c\x01\x34\x89\x4f\x04\x48\x8b\x02\x41\x8b\xca\x48\x8d\x0c\xc8\
      \x48\x03\xca\x48\x8b\x01\x8b\x4c\x08\x38\x89\x4f\x08\x8b\xcb\x85\xdb\x74\x67\x83\
      \xe9\x01\x74\x4f\x83\xe9\x01\x74\x37\x83\xf9\x01\x74\x1f\xf3\x0f\x11\x4f\x0c\x8b\
      \xcb\x85\xdb\x74\x58\x83\xe9\x01\x74\x40\x83\xe9\x01\x74\x28\x83\xf9\x01\x74\x10\
      \x0f\x57\xc0\xeb\x4a\xf3\x41\x0f\x10\x41\x3c\xf3\x0f\x11\x47\x0c\xf3\x41\x0f\x10\
      \x41\x54\xeb\x37\xf3\x41\x0f\x10\x41\x40\xf3\x0f\x11\x47\x0c\xf3\x41\x0f\x10\x41\
      \x50\xeb\x24\xf3\x41\x0f\x10\x41\x38\xf3\x0f\x11\x47\x0c\xf3\x41\x0f\x10\x41\x48\
      \xeb\x11\xf3\x41\x0f\x10\x41\x34\xf3\x0f\x11\x47\x0c\xf3\x41\x0f\x10\x41\x44\xf3\
      \x0f\x11\x47\x10\x49\x8d\x53\x08\x48\x8b\x02\x41\x8b\xca\x48\x8d\x0c\xc8\x48\x03\
      \xca\x49\x8d\x53\x08\x48\x8b\x01\x8b\x4c\x08\x3c\x89\x4f\x1c\x48\x8b\x02\x41\x8b\
      \xca\x4c\x8d\x04\xc8\x41\x8b\xca\x4c\x03\xc2\x49\x8d\x53\x08\x49\x8b\x00\x41\x80\
      \x7c\x00\x5a\x00\x40\x0f\x95\xc6\x89\x77\x20\x48\x8b\x02\x48\x8d\x0c\xc8\x48\x03\
      \xca\x48\x8b\x01\x8b\x4c\x08\x50\x89\x4f\x14\x85\xdb\x74\x3d\x83\xeb\x01\x74\x29\
      \x83\xeb\x01\x74\x15\x83\xfb\x01\x75\x34\xf3\x41\x0f\x10\x49\x64\x0f\xb6\xc3\xf3\
      \x0f\x11\x4f\x18\xeb\x2f\xf3\x41\x0f\x10\x49\x60\xb0\x01\xf3\x0f\x11\x4f\x18\xeb\
      \x20\xf3\x41\x0f\x10\x49\x5c\xb0\x01\xf3\x0f\x11\x4f\x18\xeb\x11\xf3\x41\x0f\x10\
      \x49\x58\xf3\x0f\x11\x4f\x18\xb0\x01\xeb\x02\x32\xc0\x48\x8b\x5c\x24\x30\x48\x8b\
      \x6c\x24\x38\x48\x8b\x74\x24\x40\x48\x8b\x7c\x24\x48\x48\x83\xc4\x20\x41\x5e\xc3",
    ],
    [
        b"\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18\x57\x48\x83\xec\x20\
      \x48\x63\xea\x49\x8b\xf9\x8b\xd5\x41\x8b\xd8\x48\x8b\xf1\xe8",
        b"\x84\xc0\x0f\x84\x25\x02\x00\x00\x4c\x8b\x8e\x18\x01\x00\x00\x45\x33\xdb\x4d\x85\
      \xc9\x75\x05\x45\x8b\xd3\xeb\x32\x49\x8b\x41\x08\x49\x8d\x51\x08\x4c\x8d\x04\xe8\
      \x4c\x03\xc2\x49\x8b\x00\x42\x8b\x14\x00\x48\x83\xc2\x03\x49\x8d\x14\xd1\x49\x03\
      \x51\x18\x4c\x39\x1a\x75\x05\x4d\x8b\xd3\xeb\x06\x4c\x8b\x12\x4c\x03\xd2\x4c\x8b\
      \x86\x18\x01\x00\x00\x4c\x8b\x8e\x28\x01\x00\x00\x49\x83\xc0\x08\x49\x83\xc1\x08\
      \x49\x8b\x00\x48\x8d\x14\xe8\x49\x03\xd0\x48\x8b\x02\x8b\x0c\x10\x49\x8b\x01\x48\
      \x8d\x14\xc8\x49\x03\xd1\x48\x83\x3a\x00\x75\x05\x49\x8b\xd3\xeb\x03\x48\x03\x12\
      \x8b\xcb\x85\xdb\x74\x2f\x83\xe9\x01\x74\x1e\x83\xe9\x01\x74\x13\x83\xf9\x01\x74\
      \x08\x41\xb8\xff\xff\xff\xff\xeb\x1c\x44\x8b\x42\x24\xeb\x16\x44\x8b\x42\x20\xeb\
      \x10\x80\x7a\x79\x00\x74\xe6\x44\x8b\x42\x1c\xeb\x04\x44\x8b\x42\x18\x45\x3b\x02\
      \x0f\x83\x5f\x01\x00\x00\x41\x8b\xc0\x0f\x57\xc9\x48\xff\xc0\x49\x8d\x0c\xc2\x49\
      \x03\x4a\x08\x48\x8b\x01\x8b\x4c\x01\x30\x89\x0f\x41\x8b\xc0\x48\xff\xc0\x49\x8d\
      \x0c\xc2\x49\x03\x4a\x08\x48\x8b\x01\x8b\x4c\x08\x34\x89\x4f\x04\x41\x8b\xc0\x48\
      \xff\xc0\x49\x8d\x0c\xc2\x49\x03\x4a\x08\x48\x8b\x01\x8b\x4c\x01\x38\x89\x4f\x08\
      \x8b\xcb\x85\xdb\x74\x61\x83\xe9\x01\x74\x4b\x83\xe9\x01\x74\x35\x83\xf9\x01\x74\
      \x1f\xf3\x0f\x11\x4f\x0c\x8b\xcb\x85\xdb\x74\x51\x83\xe9\x01\x74\x3b\x83\xe9\x01\
      \x74\x25\x83\xf9\x01\x74\x0f\x0f\x57\xc0\xeb\x42\xf3\x0f\x10\x42\x3c\xf3\x0f\x11\
      \x47\x0c\xf3\x0f\x10\x42\x54\xeb\x31\xf3\x0f\x10\x42\x40\xf3\x0f\x11\x47\x0c\xf3\
      \x0f\x10\x42\x50\xeb\x20\xf3\x0f\x10\x42\x38\xf3\x0f\x11\x47\x0c\xf3\x0f\x10\x42\
      \x48\xeb\x0f\xf3\x0f\x10\x42\x34\xf3\x0f\x11\x47\x0c\xf3\x0f\x10\x42\x44\xf3\x0f\
      \x11\x47\x10\x41\x8b\xc0\x48\xff\xc0\x49\x8d\x0c\xc2\x49\x03\x4a\x08\x48\x8b\x01\
      \x8b\x4c\x08\x3c\x89\x4f\x1c\x41\x8b\xc0\x48\xff\xc0\x49\x8d\x0c\xc2\x49\x03\x4a\
      \x08\x48\x8b\x01\x80\x7c\x08\x5a\x00\x41\x8b\xc0\x41\x0f\x95\xc3\x48\xff\xc0\x44\
      \x89\x5f\x20\x49\x8d\x0c\xc2\x49\x03\x4a\x08\x48\x8b\x01\x8b\x4c\x08\x50\x89\x4f\
      \x14\x85\xdb\x74\x3a\x83\xeb\x01\x74\x27\x83\xeb\x01\x74\x14\x83\xfb\x01\x75\x30\
      \xf3\x0f\x10\x4a\x64\x0f\xb6\xc3\xf3\x0f\x11\x4f\x18\xeb\x2c\xf3\x0f\x10\x4a\x60\
      \xb0\x01\xf3\x0f\x11\x4f\x18\xeb\x1e\xf3\x0f\x10\x4a\x5c\xb0\x01\xf3\x0f\x11\x4f\
      \x18\xeb\x10\xf3\x0f\x10\x4a\x58\xf3\x0f\x11\x4f\x18\xb0\x01\xeb\x02\x32\xc0\x48\
      \x8b\x5c\x24\x30\x48\x8b\x6c\x24\x38\x48\x8b\x74\x24\x40\x48\x83\xc4\x20\x5f\xc3",
    ],
];
/// Where a player has this code, from `Animator::CheckConsistency` on.
pub(super) struct Places {
    pub(super) cache: u64,
    pub(super) initialized: u64,
    pub(super) validate: u64,
    weight: u64,
    state: u64,
    transition: u64,
}

/// Those of 6000.0.85f2 and 6000.3.31f1.
pub(super) const PLACES: [Places; 2] = [
    Places {
        cache: 0xbf80,
        initialized: 0x417d0,
        validate: 0x417e0,
        weight: 0x42020,
        state: 0x43120,
        transition: 0x433c0,
    },
    Places {
        cache: 0xbf70,
        initialized: 0x43e90,
        validate: 0x43ea0,
        weight: 0x446d0,
        state: 0x45840,
        transition: 0x45ab0,
    },
];

const LAYOUT: &str = "animator_layers_layout";
const STAGE: &str = "animator_layers";

pub(super) struct Layers {
    pub(super) layers: Vec<Value>,
    pub(super) truncated: bool,
}

/// The first layers of the controller that the Animator at `native` plays, in their order, or `None`
/// if it plays none.
pub(super) fn read(root: &dyn MemoryAccess, native: u64) -> Result<Option<Layers>, Value> {
    let initialized = check_code(root, native)?;
    for _ in 0..ATTEMPTS {
        let Some(playing) = playing(root, native, initialized, STAGE)? else {
            return Ok(None);
        };
        let found = layers(root, &playing);
        // What was read can be of a controller that was replaced meanwhile, as can an error.
        let now = self::playing(root, native, initialized, STAGE);
        if !now.is_ok_and(|now| now.as_ref() == Some(&playing)) {
            continue;
        }
        let (layers, machines) = found?;
        let now = machine_memories(root, machines.iter().map(|(at, _)| *at))?;
        let same = |((_, then), now): (&(u64, Vec<u8>), &Vec<u8>)| playback(then) == playback(now);
        if machines.iter().zip(&now).all(same) {
            return Ok(Some(layers));
        }
    }
    let message = "the Animator changed each time while it was read";
    let code = "UnityAnimatorChanged";
    Err(active_error(STAGE, native + HANDLES, code, message.into()))
}

/// What the memory of a state machine has of which states it plays, without the times, which every
/// frame changes.
fn playback(memory: &[u8]) -> ([u32; 2], u8) {
    (INDICES.map(|at| u32_at(memory, at)), memory[IN_TRANSITION])
}

/// Fails unless the code that uses the layers of the Animator at `native` is that of a known version.
/// Returns the address of `IsInitialized`.
fn check_code(root: &dyn MemoryAccess, native: u64) -> Result<u64, Value> {
    let unsupported = |address| {
        let message = "the Animator does not use its layers as a known version of Unity does";
        ANIMATOR.unsupported(LAYOUT, address, message)
    };
    let base = ANIMATOR.virtual_method(root, native, CHECK, LAYOUT)?;
    for (places, state) in PLACES.iter().zip(&STATE_CODE) {
        if targets(root, base + places.cache, &CACHE_CODE, LAYOUT)?.is_none() {
            continue;
        }
        let validate = base + places.validate;
        // With which of its distances each calls `ValidateLayerIndex`.
        for (place, parts, call) in [
            (places.initialized, &INITIALIZED_CODE[..], None),
            (places.validate, &VALIDATE_CODE, None),
            (places.weight, &WEIGHT_CODE, Some(1)),
            (places.state, state, Some(0)),
            (places.transition, &TRANSITION_CODE, Some(0)),
        ] {
            let at = base + place;
            let targets = targets(root, at, parts, LAYOUT)?.ok_or_else(|| unsupported(at))?;
            if call.is_some_and(|call| targets[call] != validate) {
                return Err(unsupported(at));
            }
        }
        return Ok(base + places.initialized);
    }
    Err(unsupported(base))
}

/// What leads to the state of the controller that an Animator plays.
#[derive(PartialEq)]
pub(super) struct Playing {
    handles: u64,
    node: u64,
    version: u32,
    pub(super) playable: u64,
    pub(super) constant: u64,
    pub(super) memory: u64,
}

pub(super) fn playing(
    root: &dyn MemoryAccess,
    native: u64,
    initialized: u64,
    stage: &'static str,
) -> Result<Option<Playing>, Value> {
    let aligned = |pointer, at| {
        if plausible_pointer(pointer) {
            return Ok(pointer);
        }
        let message = "what plays is not at an aligned user-space address";
        Err(ANIMATOR.invalid(stage, at, message))
    };
    let uninitialized = |at, message: &str| {
        let code = "UninitializedUnityAnimator";
        active_error(stage, at, code, message.into())
    };
    let bound = unity_pointer(root, native, BOUND_COUNT, stage)?;
    let array = unity_bytes(root, native, HANDLES, 0x18, stage)?;
    if bound == 0 || u64_at(&array, 0x10) == 0 {
        return Ok(None);
    }
    let handles = aligned(u64_at(&array, 0), native + HANDLES)?;
    let handle = unity_bytes(root, handles, 0, 0x10, stage)?;
    let (node, version) = (u64_at(&handle, 0), u32_at(&handle, 8) & !1);
    if node == 0 {
        let message = "the Animator has an empty handle to what plays its controller";
        return Err(uninitialized(handles, message));
    }
    aligned(node, handles)?;
    let found = unity_bytes(root, node, NODE_VERSION, 0x10, stage)?;
    if u32_at(&found, 0) != version {
        let message = "what played the controller of the Animator is destroyed";
        return Err(uninitialized(node + NODE_VERSION, message));
    }
    let playable = aligned(u64_at(&found, 8), node + NODE_VERSION + 8)?;
    let state = unity_bytes(root, playable, PLAYABLE, MEMORY + 8, stage)?;
    let state_at = playable + PLAYABLE;
    let table = aligned(u64_at(&state, 0), state_at)?;
    if unity_pointer(root, table, 0, stage)? != initialized {
        let message = "what plays is no AnimatorControllerPlayable";
        return Err(ANIMATOR.invalid(stage, table, message));
    }
    let memory = u64_at(&state, MEMORY);
    if memory == 0 {
        let message = "the controller of the Animator has no state yet";
        return Err(uninitialized(state_at + MEMORY as u64, message));
    }
    Ok(Some(Playing {
        handles,
        node,
        version,
        playable,
        constant: aligned(u64_at(&state, CONSTANT), state_at + CONSTANT as u64)?,
        memory: aligned(memory, state_at + MEMORY as u64)?,
    }))
}

/// The address and the bytes of the memory of a state machine.
type Machine = (u64, Vec<u8>);

/// The layers of what plays, and the memory of the state machine of each. Layers can share one.
fn layers(root: &dyn MemoryAccess, playing: &Playing) -> Result<(Layers, Vec<Machine>), Value> {
    let (constant, memory) = (playing.constant, playing.memory);
    let all = read_u32s(root, [constant], STAGE)?[0];
    if all > i32::MAX as u32 {
        let error = ANIMATOR.invalid(STAGE, constant, "the count of layers is negative");
        return Err(with_value(error, (all as i32).into()));
    }
    let count = u64::from(all.min(MAX_LAYERS));
    let mut out = Layers {
        layers: Vec::new(),
        truncated: all > MAX_LAYERS,
    };
    if count == 0 {
        return Ok((out, Vec::new()));
    }
    let arrays = [
        constant + LAYERS,
        constant + MACHINES,
        memory + MACHINE_MEMORIES,
    ];
    let arrays = follow(root, arrays, 8, STAGE)?;
    let layers = follow(
        root,
        (0..count).map(|index| arrays[0] + index * 8),
        4,
        STAGE,
    )?;
    let indices = read_u32s(root, layers, STAGE)?;
    let entries = |array: u64| {
        indices
            .iter()
            .map(move |index| array + u64::from(*index) * 8)
    };
    let machines = follow(root, entries(arrays[1]), 8, STAGE)?;
    let memories = follow(root, entries(arrays[2]), 4, STAGE)?;
    let counts = read_u32s(root, machines.iter().copied(), STAGE)?;
    // Unity does not read that of the first layer.
    let mut weights = vec![(0, 1.0f32.to_bits())];
    if count > 1 {
        let array = follow(root, [memory + WEIGHTS], 4, STAGE)?[0];
        let places = (1..count).map(|index| array + index * 4);
        weights.extend(places.clone().zip(read_u32s(root, places, STAGE)?));
    }

    let bytes = machine_memories(root, memories.iter().copied())?;
    let memories: Vec<_> = memories.into_iter().zip(bytes).collect();
    for (index, (at, memory)) in memories.iter().enumerate() {
        let layer = || {
            let weight = finite(weights[index].0, weights[index].1, STAGE)?;
            let time = |offset| finite(at + offset as u64, u32_at(memory, offset), STAGE);
            let state = |which: usize| {
                let place = at + INDICES[which] as u64;
                let found = u32_at(memory, INDICES[which]);
                if found >= counts[index] {
                    let message = "the state machine has no such state";
                    return Err(with_value(
                        ANIMATOR.invalid(STAGE, place, message),
                        found.into(),
                    ));
                }
                state(root, machines[index], found, time(TIMES[which])?)
            };
            let in_transition = flag(at + IN_TRANSITION as u64, memory[IN_TRANSITION], STAGE)?;
            // A state machine without states plays nothing.
            let current = (counts[index] > 0).then(|| state(0)).transpose()?;
            let next = in_transition.then(|| state(1)).transpose()?;
            let transition = in_transition.then(|| {
                let fixed = flag(at + FIXED_DURATION as u64, memory[FIXED_DURATION], STAGE)?;
                Ok::<_, Value>(json!({
                    "normalized_time": time(TRANSITION_TIME)?,
                    "duration": time(TRANSITION_DURATION)?,
                    "has_fixed_duration": fixed,
                }))
            });
            Ok(json!({
                "index": index,
                "weight": weight,
                "current": current,
                "next": next,
                "in_transition": in_transition,
                "transition": transition.transpose()?,
            }))
        };
        let layer = layer().map_err(|mut error: Value| {
            error["layer"] = json!(index);
            error
        })?;
        out.layers.push(layer);
    }
    Ok((out, memories))
}

/// A state of the state machine whose constant is at `machine`.
fn state(root: &dyn MemoryAccess, machine: u64, index: u32, time: f32) -> Result<Value, Value> {
    let states = follow(root, [machine + STATES], 8, STAGE)?[0];
    let at = follow(root, [states + u64::from(index) * 8], 4, STAGE)?[0];
    let bytes = unity_bytes(root, at, NAME, (LOOP + 1 - NAME) as usize, STAGE)?;
    // Unity has them as an int, like `Animator.StringToHash`.
    let hash = |offset| u32_at(&bytes, (offset - NAME) as usize) as i32;
    Ok(json!({
        "name_hash": hash(NAME),
        "full_path_hash": hash(FULL_PATH),
        "normalized_time": time,
        "loop": flag(at + LOOP, bytes[(LOOP - NAME) as usize], STAGE)?,
    }))
}

fn machine_memories(
    root: &dyn MemoryAccess,
    places: impl IntoIterator<Item = u64>,
) -> Result<Vec<Vec<u8>>, Value> {
    read_each(root, places.into_iter().collect(), MACHINE_MEMORY, STAGE)
}

/// Where the `OffsetPtr`s at these places lead, none of which can be null. What is there is aligned to
/// `align`.
pub(super) fn follow(
    root: &dyn MemoryAccess,
    places: impl IntoIterator<Item = u64>,
    align: u64,
    stage: &'static str,
) -> Result<Vec<u64>, Value> {
    let places: Vec<_> = places.into_iter().collect();
    let read = read_each(root, places.clone(), 8, stage)?;
    let target = |(at, bytes): (u64, Vec<u8>)| {
        let distance = u64_at(&bytes, 0);
        let target = at.wrapping_add(distance);
        if distance == 0 || !USER_SPACE.contains(&target) || !target.is_multiple_of(align) {
            let message = "the offset does not lead to an aligned user-space address";
            return Err(ANIMATOR.invalid(stage, at, message));
        }
        Ok(target)
    };
    places.into_iter().zip(read).map(target).collect()
}

pub(super) fn read_u32s(
    root: &dyn MemoryAccess,
    places: impl IntoIterator<Item = u64>,
    stage: &'static str,
) -> Result<Vec<u32>, Value> {
    let read = read_each(root, places.into_iter().collect(), 4, stage)?;
    Ok(read.iter().map(|bytes| u32_at(bytes, 0)).collect())
}

pub(super) fn read_each(
    root: &dyn MemoryAccess,
    places: Vec<u64>,
    size: usize,
    stage: &'static str,
) -> Result<Vec<Vec<u8>>, Value> {
    let reads: Vec<_> = places.iter().map(|at| (*at, size)).collect();
    root.read_batch(&reads)
        .map_err(|error| staged_error(stage, places[0], error))
}

/// The number with these bits, which are at `address`.
pub(super) fn finite(address: u64, bits: u32, stage: &'static str) -> Result<f32, Value> {
    let value = f32::from_bits(bits);
    if value.is_finite() {
        return Ok(value);
    }
    let error = ANIMATOR.invalid(stage, address, "the number is not finite");
    Err(with_value(error, value.to_string().into()))
}

pub(super) fn flag(address: u64, byte: u8, stage: &'static str) -> Result<bool, Value> {
    match byte {
        0 => Ok(false),
        1 => Ok(true),
        other => {
            let error = ANIMATOR.invalid(stage, address, "the state is 0 or 1");
            Err(with_value(error, other.into()))
        }
    }
}

pub(super) fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

pub(super) fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}
