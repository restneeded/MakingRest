//! What a Camera sees, as far as its native object has that in single numbers: `Camera.nearClipPlane`,
//! `farClipPlane`, `fieldOfView`, `aspect`, `cullingMask`, `orthographic`, `orthographicSize` and
//! `rect`, and how Unity makes its projection matrix. Its [`matrices`], its [`target`] and whether it
//! is the [`main`] one are apart, so that these values do not depend on them. [`all`] finds every
//! Camera that there is.
//!
//! Where these are is the same in the Windows x64 players of Unity 6000.0.85f2 and 6000.3.31f1. Their
//! getters are not virtual. But the virtual `Camera::CheckConsistency`, which differs between the two
//! players, uses all but three of them, and the virtual `Camera::SmartReset` leads to `Camera::Reset`,
//! which sets those. Both have to be exactly what is known.
//!
//! Nothing virtual uses the stereo state. `Camera::GetVerticalFieldOfView` of both players does. That
//! it is there is only known because the code of `CheckConsistency` is that of one of them.

use super::behaviour::first_base;
use super::native::Subject;
use super::unity_bytes;
use crate::roots::MemoryAccess;
use serde_json::{Value, json};
use std::ops::Range;

mod all;
mod main;
mod matrices;
mod target;

pub use all::{CameraQuery, MAX_CAMERAS, inspect_cameras};
pub(super) use matrices::{Trs, columns, compose, multiply, transform, transform_chain};

/// The persistent type ID of Camera, which no native class inherits from.
const TYPE: u32 = 20;

const CAMERA: Subject = Subject {
    name: "Camera",
    class_stage: "camera_class",
    native_stage: "camera_native",
    null: "NullUnityCamera",
    invalid: "InvalidUnityCamera",
    unsupported: "UnsupportedUnityCamera",
};
pub(super) const ERROR: &str = "camera_error";
const LAYOUT: &str = "camera_layout";
const STATE: &str = "camera_state";

/// Where a native Camera has each value. The flags are bytes, the viewport is four numbers (f32), and
/// the mask, the mode and the stereo state are an i32.
const FIELD_OF_VIEW: u64 = 0x170;
const VIEWPORT: u64 = 0x41c;
const CULLING_MASK: u64 = 0x42c;
const ORTHOGRAPHIC_SIZE: u64 = 0x450;
const NEAR: u64 = 0x454;
const FAR: u64 = 0x458;
const ASPECT: u64 = 0x4e0;
const MODE: u64 = 0x504;
const IMPLICIT_ASPECT: u64 = 0x512;
const ORTHOGRAPHIC: u64 = 0x513;
const STEREO: u64 = 0x528;
/// All of these.
const FIELDS: Range<u64> = FIELD_OF_VIEW..STEREO + 4;
/// How the projection matrix is made, from 0 on: it was set, or comes from the field of view, or from
/// the sensor and the lens (`Camera.usePhysicalProperties`).
const MODES: [&str; 3] = ["custom", "implicit", "physical"];
/// The stereo states in which Unity can take the field of view of the device instead.
const DEVICE_VIEW: [u32; 2] = [1, 8];

/// Parts of a function, each with its distance from the start. Between them are only distances to
/// constants and to other functions, or what uses nothing that is read here.
type Code = &'static [(usize, &'static [u8])];

/// Where the virtual table has `Camera::CheckConsistency`, and its code in each player.
const CHECK: u64 = 0x20;
#[rustfmt::skip]
const CHECK_CODE: [Code; 2] = [
    // 6000.0.85f2
    &[
        (
            0x0,
            b"\x48\x89\x5c\x24\x10\x57\x48\x83\xec\x70\x83\xb9\x5c\x04\x00\x00\xff\x48\x8b\xd9\
              \x0f\x29\x74\x24\x60\xbf\x03\x00\x00\x00\x0f\x29\x7c\x24\x50\x44\x0f\x29\x44\x24\
              \x40\x7d\x0c\xc7\x81\x5c\x04\x00\x00\xff\xff\xff\xff\xeb\x2b\x39\xb9\x5c\x04\x00\
              \x00\x7e\x08\x89\xb9\x5c\x04\x00\x00\xeb\x1b\x8b\x81\x5c\x04\x00\x00\x89\x81\x5c\
              \x04\x00\x00\x83\xf8\x02\x75\x0a\xc7\x81\x5c\x04\x00\x00\x01\x00\x00\x00\x80\xb9\
              \x13\x05\x00\x00\x00\xf3\x0f\x10\x0d",
        ),
        (
            0x71,
            b"\x75\x13\x0f\x2f\x89\x54\x04\x00\x00\x76\x0a\xc7\x81\x54\x04\x00\x00\x0a\xd7\x23\
              \x3c\xf3\x0f\x10\x81\x54\x04\x00\x00\xf3\x0f\x58\xc1\x0f\x2f\x81\x58\x04\x00\x00\
              \x76\x14\xf3\x0f\x10\x81\x54\x04\x00\x00\xf3\x0f\x58\xc1\xf3\x0f\x11\x81\x58\x04\
              \x00\x00\x80\xb9\x13\x05\x00\x00\x00\x74\x0a\xc7\x81\x04\x05\x00\x00\x01\x00\x00\
              \x00\xf3\x44\x0f\x10",
        ),
        (
            0x119,
            b"\x83\xbb\x04\x05\x00\x00\x02\x8b\x01\x89\x43\x5c\x75\x66\x80\xbb\x12\x05\x00\x00\
              \x00\x74\x55\x41\xb1\x01\x48\x8d\x54\x24\x30\x48\x8b\xcb\xe8",
        ),
        (
            0x15c,
            b"\xf3\x0f\x11\x83\xe0\x04\x00\x00\x83\xbb\x04\x05\x00\x00\x02\x66\xc7\x83\x00\x05\
              \x00\x00\x01\x01\xc6\x83\x12\x05\x00\x00\x01\x75\x08\x48\x8b\xcb\xe8",
        ),
        (
            0x18d,
            b"\x83\xbb\x04\x05\x00\x00\x00\x74\x07\xc6\x83\x08\x05\x00\x00\x01\xf3\x0f\x10\x0d",
        ),
        (
            0x24d,
            b"\x0f\x2f\x83\x70\x01\x00\x00\x77\x10\xf3\x0f\x10\x05",
        ),
        (
            0x25e,
            b"\xf3\x0f\x5d\x83\x70\x01\x00\x00\xf3\x0f\x11\x83\x70\x01\x00\x00",
        ),
    ],
    // 6000.3.31f1
    &[
        (
            0x0,
            b"\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x10\x57\x48\x83\xec\x70\x83\xb9\x5c\x04\x00\
              \x00\xff\x48\x8b\xd9\x0f\x29\x74\x24\x60\xbf\x03\x00\x00\x00\x0f\x29\x7c\x24\x50\
              \xbe\x01\x00\x00\x00\x44\x0f\x29\x44\x24\x40\x7d\x0c\xc7\x81\x5c\x04\x00\x00\xff\
              \xff\xff\xff\xeb\x27\x39\xb9\x5c\x04\x00\x00\x7e\x08\x89\xb9\x5c\x04\x00\x00\xeb\
              \x17\x8b\x81\x5c\x04\x00\x00\x89\x81\x5c\x04\x00\x00\x83\xf8\x02\x75\x06\x89\xb1\
              \x5c\x04\x00\x00\x80\xb9\x13\x05\x00\x00\x00\xf3\x0f\x10\x0d",
        ),
        (
            0x77,
            b"\x75\x13\x0f\x2f\x89\x54\x04\x00\x00\x76\x0a\xc7\x81\x54\x04\x00\x00\x0a\xd7\x23\
              \x3c\xf3\x0f\x10\x81\x54\x04\x00\x00\xf3\x0f\x58\xc1\x0f\x2f\x81\x58\x04\x00\x00\
              \x76\x14\xf3\x0f\x10\x81\x54\x04\x00\x00\xf3\x0f\x58\xc1\xf3\x0f\x11\x81\x58\x04\
              \x00\x00\x80\xb9\x13\x05\x00\x00\x00\x74\x06\x89\xb1\x04\x05\x00\x00\x83\xb9\x04\
              \x05\x00\x00\x02\x0f\x57\xf6",
        ),
        (
            0xfd,
            b"\x80\xb9\x12\x05\x00\x00\x00\x74\x53\x44\x0f\xb6\xce\x48\x8d\x54\x24\x30\xe8",
        ),
        (
            0x130,
            b"\xf3\x0f\x11\x83\xe0\x04\x00\x00\x83\xbb\x04\x05\x00\x00\x02\x66\xc7\x83\x00\x05\
              \x00\x00\x01\x01\x40\x88\xb3\x12\x05\x00\x00\x75\x08\x48\x8b\xcb\xe8",
        ),
        (
            0x161,
            b"\x83\xbb\x04\x05\x00\x00\x00\x74\x07\x40\x88\xb3\x08\x05\x00\x00\xf3\x0f\x10\x0d",
        ),
        (
            0x1db,
            b"\x0f\x2f\x83\x70\x01\x00\x00\x77\x10\xf3\x0f\x10\x05",
        ),
        (
            0x1ec,
            b"\xf3\x0f\x5d\x83\x70\x01\x00\x00\xf3\x0f\x11\x83\x70\x01\x00\x00",
        ),
    ],
];
/// Where it has `Camera::SmartReset`: add rcx, 0x30; jmp `Camera::Reset`. So what that has at an
/// offset is 0x30 further in the Camera.
const SMART_RESET: u64 = 0x28;
const SMART_RESET_CODE: &[u8] = b"\x48\x83\xc1\x30\xe9";
/// `Camera::Reset`, which is the same here in both players. It sets the viewport, the mode to 1, the
/// mask to -1, the orthographic size to 5 and the field of view to 60.
const RESET_CODE: Code = &[
    (0x75, b"\x0f\x11\x82\xec\x03\x00\x00"),
    (0x8f, b"\xc7\x82\xd4\x04\x00\x00\x01\x00\x00\x00"),
    (0x150, b"\xc7\x82\xfc\x03\x00\x00\xff\xff\xff\xff"),
    (
        0x168,
        b"\xc7\x82\x20\x04\x00\x00\x00\x00\xa0\x40\x48\xc7\x82\x40\x01\x00\x00\x00\x00\x70\
          \x42",
    ),
];

/// Whether the IL2CPP class at `class` is or inherits from `UnityEngine.Camera`. Nothing above
/// `Behaviour` is looked at, which a Camera is.
pub(super) fn is_camera(root: &dyn MemoryAccess, class: u64) -> Result<bool, Value> {
    let found = first_base(root, class, &["Camera", "Behaviour"], CAMERA.class_stage)?;
    Ok(found.is_some_and(|(name, _)| name == "Camera"))
}

/// Adds the `camera` state of the managed Camera at `object`, whose class is at `class`, or a
/// `camera_error` if the native object or the version of Unity is not certain. `listed` is the native
/// component that led to the object, if one did. A value that is none that there can be is left out,
/// and the first of those is the error, with its name as `property`. If the Camera is certain, its
/// [`matrices`], its [`target`] and whether it is the [`main`] one are added to the `camera` too, each
/// with an error of its own.
pub(super) fn add_state(
    root: &dyn MemoryAccess,
    object: u64,
    class: u64,
    listed: Option<u64>,
    out: &mut Value,
) {
    match CAMERA.native(root, object, class, listed) {
        Ok(native) => add_native_state(root, native, None, out),
        Err(error) => out[ERROR] = error,
    }
}

/// Adds what [`add_state`] does for the native Camera at `native`. `main` is which one is the main one,
/// if that is known already.
fn add_native_state(
    root: &dyn MemoryAccess,
    native: u64,
    main: Option<&main::Main>,
    out: &mut Value,
) {
    let found = check_layout(root, native).and_then(|version| {
        // One read has all, so that the matrices match the values. If only what the matrices need
        // cannot be read, the values still can.
        let all = State::read(root, native, matrices::FIELDS, matrices::STATE);
        let own = match &all {
            Ok(_) => None,
            Err(_) => Some(State::read(root, native, FIELDS, STATE)?),
        };
        Ok((version, all, own))
    });
    let (version, all, own) = match found {
        Ok(found) => found,
        Err(error) => {
            out[ERROR] = error;
            return;
        }
    };
    let (state, all) = match (&all, &own) {
        (Ok(all), _) => (all, Ok(all)),
        (Err(error), Some(own)) => (own, Err(error.clone())),
        (Err(_), None) => unreachable!("the values are read if not all could be"),
    };
    let field_of_view = state.number(FIELD_OF_VIEW);
    let effective = field_of_view
        .is_ok()
        .then(|| !DEVICE_VIEW.contains(&state.word(STEREO)));
    let values = [
        ("near", state.number(NEAR)),
        ("far", state.number(FAR)),
        ("field_of_view", field_of_view),
        ("aspect", state.number(ASPECT)),
        (
            "implicit_aspect",
            state.flag(IMPLICIT_ASPECT).map(Value::from),
        ),
        ("culling_mask", Ok(json!(state.word(CULLING_MASK) as i32))),
        ("orthographic", state.flag(ORTHOGRAPHIC).map(Value::from)),
        ("orthographic_size", state.number(ORTHOGRAPHIC_SIZE)),
        ("viewport", state.viewport()),
        ("projection_mode", state.mode()),
    ];
    for (name, value) in values {
        match value {
            Ok(value) => out["camera"][name] = value,
            Err(_) if out.get(ERROR).is_some() => {}
            Err(invalid) => {
                let mut error = invalid.error(native, STATE);
                error["property"] = json!(name);
                out[ERROR] = error;
            }
        }
    }
    if let Some(effective) = effective {
        out["camera"]["field_of_view_effective"] = json!(effective);
    }
    target::add(root, native, version, state, out);
    main::add(root, native, main, out);
    matrices::add(root, native, version, all, out);
}

/// Which of [`CHECK_CODE`] the Camera at `native` has. Fails unless it is a Camera and its code is that
/// of a known version.
fn check_layout(root: &dyn MemoryAccess, native: u64) -> Result<usize, Value> {
    const TYPE_STAGE: &str = "camera_type";
    let found = CAMERA.type_id(root, native, TYPE_STAGE)?;
    if found != TYPE {
        let mut error = CAMERA.invalid(TYPE_STAGE, native, "the native object is no Camera");
        error["type_id"] = json!(found);
        return Err(error);
    }
    let check = CAMERA.virtual_method(root, native, CHECK, LAYOUT)?;
    let version = check_code(root, check, &CHECK_CODE, LAYOUT)?;
    let reset = reset_function(root, native, LAYOUT)?;
    check_code(root, reset, &[RESET_CODE], LAYOUT)?;
    Ok(version)
}

/// Where `Camera::Reset` is.
fn reset_function(root: &dyn MemoryAccess, native: u64, stage: &'static str) -> Result<u64, Value> {
    let smart = CAMERA.virtual_method(root, native, SMART_RESET, stage)?;
    CAMERA.relative(root, smart, SMART_RESET_CODE, &[], stage)
}

/// Which of these the function at `address` is.
fn check_code(
    root: &dyn MemoryAccess,
    address: u64,
    known: &[Code],
    stage: &'static str,
) -> Result<usize, Value> {
    let ends = known.iter().copied().flatten();
    let size = ends.map(|(at, part)| at + part.len()).max().unwrap_or(0);
    let bytes = unity_bytes(root, address, 0, size, stage)?;
    let is = |code: &Code| code.iter().all(|(at, part)| bytes[*at..].starts_with(part));
    known.iter().position(is).ok_or_else(|| {
        let message = "the native object is no Camera of a known version of Unity";
        CAMERA.unsupported(stage, address, message)
    })
}

/// A value that Unity cannot have.
struct Invalid {
    offset: u64,
    value: Value,
    message: &'static str,
}

impl Invalid {
    fn error(self, native: u64, stage: &'static str) -> Value {
        let mut error = CAMERA.invalid(stage, native + self.offset, self.message);
        error["value"] = self.value;
        error
    }
}

/// What a native Camera has from one offset on, all from one read.
struct State {
    start: u64,
    bytes: Vec<u8>,
}

impl State {
    fn read(
        root: &dyn MemoryAccess,
        native: u64,
        fields: Range<u64>,
        stage: &'static str,
    ) -> Result<Self, Value> {
        let start = fields.start;
        let size = (fields.end - start) as usize;
        let bytes = unity_bytes(root, native, start, size, stage)?;
        Ok(Self { start, bytes })
    }

    fn word(&self, offset: u64) -> u32 {
        let at = (offset - self.start) as usize;
        u32::from_le_bytes(self.bytes[at..at + 4].try_into().unwrap())
    }

    fn float(&self, offset: u64) -> f32 {
        f32::from_bits(self.word(offset))
    }

    fn number(&self, offset: u64) -> Result<Value, Invalid> {
        let value = self.float(offset);
        if value.is_finite() {
            return Ok(json!(value));
        }
        Err(Invalid {
            offset,
            value: json!(value.to_string()),
            message: "the number is not finite",
        })
    }

    fn flag(&self, offset: u64) -> Result<bool, Invalid> {
        match self.bytes[(offset - self.start) as usize] {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(Invalid {
                offset,
                value: json!(other),
                message: "the state is 0 or 1",
            }),
        }
    }

    fn viewport(&self) -> Result<Value, Invalid> {
        let mut viewport = json!({});
        for (name, offset) in ["x", "y", "width", "height"]
            .iter()
            .zip((VIEWPORT..).step_by(4))
        {
            viewport[*name] = self.number(offset)?;
        }
        Ok(viewport)
    }

    fn mode(&self) -> Result<Value, Invalid> {
        let value = self.word(MODE);
        let name = MODES.get(value as usize).ok_or(Invalid {
            offset: MODE,
            value: json!(value as i32),
            message: "Unity has no such mode",
        })?;
        Ok(json!({"name": name, "value": value}))
    }
}
