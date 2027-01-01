//! What is connected to the `AnimatorControllerPlayable` that an Animator plays, as `Playable.GetInput`
//! and `GetInputWeight` say of it.
//!
//! `clips` has what proves where a playable has its inputs. Only those of the one that plays are read,
//! and not what is connected to them. An input is known by its address, whatever it is. Of what kind it
//! is, is only said if its virtual table proves that, which no other playable of the Windows x64 players
//! of Unity 6000.0.85f2 and 6000.3.31f1 has like this:
//! - `GetAsset` of an `AnimationClipPlayable` and of an `AnimatorControllerPlayable` return a field that
//!   only they have. The latter also has its second virtual table.
//! - `SetInputConnection` of the mixers of animations is at a fixed distance from
//!   `Animator::CheckConsistency`. One is that of `AnimationMixerPlayable` and what inherits from it,
//!   the other that of `AnimationLayerMixerPlayable`.

use super::clips::{
    Code, GET_CLIP, GET_CLIP_CODE, INPUT, Inputs, MAX_INPUTS, aligned, check_code, inputs,
};
use super::layers::{ATTEMPTS, HANDLES, PLAYABLE, Playing, finite, playing, u32_at, u64_at};
use super::{ANIMATOR, targets};
use crate::roots::MemoryAccess;
use crate::unity::{active_error, plausible_pointer, unity_bytes, unity_pointer};
use serde_json::{Value, json};
use std::collections::HashMap;

/// The most inputs that are reported. More than [`MAX_INPUTS`] are an error.
const MAX_REPORTED: u64 = 256;
const _: () = assert!(MAX_REPORTED < MAX_INPUTS);

/// What `AnimatorControllerPlayable` has in the slot [`GET_CLIP`]: mov rax, [rcx + 0x108]; ret
const GET_CONTROLLER_CODE: &[u8] = b"\x48\x8b\x81\x08\x01\x00\x00\xc3";
/// Where the virtual table of a playable has `SetInputConnection`.
const SET_INPUT: u64 = 0x68;
/// That of `AnimationMixerPlayable` and of `AnimationLayerMixerPlayable`, which are the same in both
/// versions. Both first call that of `AnimationPlayable`.
const MIXER_CODE: [&[&[u8]]; 2] = [
    &[
        b"\x40\x57\x48\x83\xec\x20\x48\x8b\xf9\xe8",
        b"\x84\xc0\x75\x06\x48\x83\xc4\x20\x5f\xc3\x48\x8b\x47\x30\x48\x8d\x8f\x18\x01\x00\
          \x00\x48\x89\x5c\x24\x30\x48\x8b\x58\x30\x48\x8b\x41\x18\x48\xd1\xe8\x48\x3b\xd8\
          \x76\x08\x48\x8b\xd3\xe8",
        b"\x48\x8d\x8f\x38\x01\x00\x00\x48\x8b\x41\x18\x48\xd1\xe8\x48\x3b\xd8\x76\x08\x48\
          \x8b\xd3\xe8",
        b"\x48\x8b\x5c\x24\x30\xb0\x01\x48\x83\xc4\x20\x5f\xc3",
    ],
    &[
        b"\x40\x53\x48\x83\xec\x20\x48\x8b\xd9\xe8",
        b"\x84\xc0\x75\x06\x48\x83\xc4\x20\x5b\xc3\x48\x8b\xcb\xe8",
        b"\xb0\x01\x48\x83\xc4\x20\x5b\xc3",
    ],
];
/// Where these are in each version, from `Animator::CheckConsistency` on.
const MIXER_PLACES: [[u64; 2]; 2] = [[0x38da0, 0x47930], [0x3b760, 0x4a1f0]];

const LAYOUT: &str = "animator_playables_layout";
const STAGE: &str = "animator_playables";

pub(super) struct Playables {
    pub(super) inputs: Vec<Value>,
    pub(super) truncated: bool,
}

/// The first inputs of what plays the controller of the Animator at `native`, in their order and null
/// where nothing is connected, or `None` if none plays.
pub(super) fn read(root: &dyn MemoryAccess, native: u64) -> Result<Option<Playables>, Value> {
    let code = check_code(root, native, LAYOUT)?;
    let mixers = mixers(root, &code)?;
    for _ in 0..ATTEMPTS {
        let Some(playing) = playing(root, native, code.initialized, STAGE)? else {
            return Ok(None);
        };
        let connected = connected(root, &playing);
        let found = match &connected {
            Ok(connected) => playables(root, connected, code.initialized, mixers),
            Err(error) => Err(error.clone()),
        };
        // What was read can be of what is no longer connected, as can an error.
        if self::connected(root, &playing) != connected {
            continue;
        }
        let now = self::playing(root, native, code.initialized, STAGE);
        if now.is_ok_and(|now| now.as_ref() == Some(&playing)) {
            return found.map(Some);
        }
    }
    let message = "what is connected to the controller changed each time while it was read";
    let code = "UnityAnimatorChanged";
    Err(active_error(STAGE, native + HANDLES, code, message.into()))
}

/// The addresses of `SetInputConnection` of the mixers. Fails unless they are what is known of the
/// version.
fn mixers(root: &dyn MemoryAccess, code: &Code) -> Result<[u64; 2], Value> {
    let places = MIXER_PLACES[code.version].map(|place| code.base + place);
    let mut shared = None;
    for (at, parts) in places.into_iter().zip(MIXER_CODE) {
        let called = targets(root, at, parts, LAYOUT)?.map(|targets| targets[0]);
        if called.is_none() || called != *shared.get_or_insert(called) {
            let message = "the mixers are not those of a known version of Unity";
            return Err(ANIMATOR.unsupported(LAYOUT, at, message));
        }
    }
    Ok(places)
}

/// Where the inputs of what plays are, and the bytes of those that are reported.
fn connected(root: &dyn MemoryAccess, playing: &Playing) -> Result<(Inputs, Vec<u8>), Value> {
    let inputs = inputs(root, playing.playable, STAGE)?;
    let bytes = match inputs.count.min(MAX_REPORTED) as usize * INPUT {
        0 => Vec::new(),
        size => unity_bytes(root, inputs.array, 0, size, STAGE)?,
    };
    Ok((inputs, bytes))
}

fn playables(
    root: &dyn MemoryAccess,
    (inputs, bytes): &(Inputs, Vec<u8>),
    initialized: u64,
    mixers: [u64; 2],
) -> Result<Playables, Value> {
    // The kind for each virtual table.
    let mut kinds = HashMap::new();
    let mut input = |index: usize, input: &[u8]| {
        let at = inputs.array + (index * INPUT) as u64;
        let playable = u64_at(input, 0);
        if playable == 0 {
            return Ok(Value::Null);
        }
        aligned(playable, at, STAGE)?;
        let weight = finite(at + 8, u32_at(input, 8), STAGE)?;
        let table = unity_pointer(root, playable, 0, STAGE)?;
        let kind = match kinds.get(&table) {
            Some(kind) => *kind,
            None => {
                let kind = kind(root, playable, initialized, mixers)?;
                kinds.insert(table, kind);
                kind
            }
        };
        Ok(json!({
            "index": index,
            "playable": format!("0x{playable:x}"),
            "kind": kind,
            "weight": weight,
        }))
    };
    let entries = bytes.as_chunks::<INPUT>().0.iter().enumerate();
    let found = entries.map(|(index, bytes)| {
        input(index, bytes).map_err(|mut error: Value| {
            error["input"] = json!(index);
            error
        })
    });
    Ok(Playables {
        inputs: found.collect::<Result<_, _>>()?,
        truncated: inputs.count > MAX_REPORTED,
    })
}

/// What the virtual table of the playable at `playable` proves it to be, and `custom` if nothing.
fn kind(
    root: &dyn MemoryAccess,
    playable: u64,
    initialized: u64,
    mixers: [u64; 2],
) -> Result<&'static str, Value> {
    let asset = ANIMATOR.virtual_method(root, playable, GET_CLIP, STAGE)?;
    let code = unity_bytes(root, asset, 0, GET_CLIP_CODE.len(), STAGE)?;
    if code == GET_CLIP_CODE {
        return Ok("animation_clip");
    }
    if code == GET_CONTROLLER_CODE {
        let second = unity_pointer(root, playable, PLAYABLE, STAGE)?;
        if plausible_pointer(second) && unity_pointer(root, second, 0, STAGE)? == initialized {
            return Ok("animator_controller");
        }
    }
    let set_input = ANIMATOR.virtual_method(root, playable, SET_INPUT, STAGE)?;
    Ok(match mixers.contains(&set_input) {
        true => "mixer",
        false => "custom",
    })
}
