//! Where a Camera renders to, `Camera.targetTexture` and `targetDisplay`, and whether it has the role
//! of a main one.
//!
//! The getters of the two are not virtual. But `Camera::CheckConsistency` calls `GetCameraRect`, and
//! that a function without a name, which uses both: it looks up the RenderTexture for its size, and
//! else takes that of the display. Its lookup has the global `Object::ms_IDToPointer`. All of this has
//! to be exactly what is known of the same player.
//!
//! The role is only that the GameObject has the tag ID 5, which
//! `TagManager::RegisterDefaultTagsAndLayerMasks` of both players registers as `MainCamera`. Several
//! Cameras can have it, and [`super::main`] has which of them is `Camera.main`.

use super::super::native::{Kind, identity};
use super::super::{
    MAX_COMPONENTS, TAG, component_array, component_count, plausible_pointer, unity_bytes,
    unity_pointer,
};
use super::{CAMERA, CHECK, Code, State, check_code};
use crate::roots::MemoryAccess;
use serde_json::{Value, json};
use std::collections::HashSet;

const ERROR: &str = "camera_target_error";
const LAYOUT: &str = "camera_target_layout";
const OBJECTS: &str = "camera_target_objects";
const OWNER: &str = "camera_owner";

/// Where a native Camera has the instance ID of its target texture and the index of its display, each
/// an i32. The setter takes any index, and the getter returns it as it is.
const TARGET_TEXTURE: u64 = 0x33c;
const TARGET_DISPLAY: u64 = 0x3d0;
/// The ID of the tag `MainCamera`.
pub(super) const MAIN_CAMERA: u16 = 5;

/// A RenderTexture, or the CustomRenderTexture that inherits from it. No other native class does.
const TEXTURE: Kind = Kind {
    name: "target texture",
    class: "RenderTexture",
    types: &[84, 86],
    stage: "camera_target_texture",
    type_stage: "camera_target_texture_type",
    missing: "MissingUnityRenderTexture",
    mismatch: "UnityRenderTextureMismatch",
};

/// Where `CheckConsistency` of 6000.0.85f2 and 6000.3.31f1 calls `GetCameraRect`.
const CALLS_RECT: [u64; 2] = [0x13b, 0x10f];
/// `GetCameraRect`, which passes its Camera on and then uses the viewport.
#[rustfmt::skip]
const CAMERA_RECT: [Code; 2] = [
    &[
        (0x17, b"\x48\x8b\xf9"),
        (0x64, b"\x40\x88\x74\x24\x20\x48\x8b\xd7\x48\x8d\x4c\x24\x30\xe8"),
        (0x76, b"\x0f\x10\x8f\x1c\x04\x00\x00"),
    ],
    &[
        (0xf, b"\x48\x8b\xf9"),
        (0x4a, b"\x40\x88\x74\x24\x20\x48\x8b\xd7\x48\x8d\x4c\x24\x30\xe8"),
        (0x5c, b"\x0f\x10\x8f\x1c\x04\x00\x00"),
    ],
];
/// Where that calls the function that has the size of the target.
const CALLS_TARGET: [u64; 2] = [0x71, 0x57];
/// How that looks up the texture, and where it compares the display.
#[rustfmt::skip]
const TARGET_RECT: Code = &[
    (0x0, b"\x48\x89\x5c\x24\x10\x56\x57\x41\x56\x48\x83\xec\x50\x48\x8b\xf9\x0f\x29\x74\x24\
          \x40\x48\x8d\x8a\x3c\x03\x00\x00\x41\x0f\xb6\xf1\x4c\x8b\xf2\xe8"),
    (0x28, b"\x48\x8b\xd8\x48\x85\xc0\x74\x67\x80\xbc\x24\x90\x00\x00\x00\x00\x74\x32\x48\x8b\
          \xc8\xe8"),
    (0x42, b"\x48\x8b\xcb\x66\x0f\x6e\xf0\x0f\x5b\xf6\xe8"),
];
#[rustfmt::skip]
const DISPLAY_RECT: [Code; 2] = [
    &[(0x1f8, b"\x4d\x63\x86\xd0\x03\x00\x00\x33\xc9\x44\x3b\x05")],
    &[(0x262, b"\x4d\x63\x86\xd0\x03\x00\x00\x33\xc9\x44\x3b\x05")],
];
const CALLS_LOOKUP: u64 = 0x23;
/// The lookup of an instance ID, which has null for 0, and where it loads the global.
#[rustfmt::skip]
const LOOKUP: Code = &[
    (0x0, b"\x40\x56\x48\x83\xec\x20\x83\x39\x00\x48\x8b\xf1\x75\x08\x33\xc0\x48\x83\xc4\x20\
          \x5e\xc3\x8b\x01\x48\x89\x7c\x24\x40\x48\x8b\x3d"),
    (0x24, b"\x89\x44\x24\x30\x48\x85\xff\x74\x54\x8b\x47\x08\x48\x8d\x54\x24\x30\x48\x83\xc0\
          \x08\x48\x89\x5c\x24\x38\x48\x8b\xcf\x48\x8d\x1c\x40\x48\x03\x1f\xe8"),
    (0x4d, b"\x48\x3b\xc3\x73\x0e\x83\x38\xfe\x72\x09\x48\x83\xc0\x18\x48\x3b\xc3\x72\xf2\x8b\
          \x4f\x08\x48\x8b\x5c\x24\x38\x48\x83\xc1\x08\x48\x8d\x14\x49\x48\x03\x17\x48\x3b\
          \xd0\x74\x09\x48\x8b\x40\x10\x48\x85\xc0\x75\x07\x8b\x0e\xe8"),
];
const LOADS_OBJECTS: u64 = 0x1d;

/// Adds the target and the role to the `camera` of the one at `native`, whose code is that of
/// `version` and whose values are `fields`. What is not certain is left out, and the first of those is
/// the `camera_target_error`, with its name as `property`. Without one, the code is not known, and
/// only the role can still be there.
pub(super) fn add(
    root: &dyn MemoryAccess,
    native: u64,
    version: usize,
    fields: &State,
    out: &mut Value,
) {
    match objects(root, native, version) {
        Ok(objects) => {
            let id = fields.word(TARGET_TEXTURE) as i32;
            add_value(out, "target_texture", texture(root, objects, id));
            out["camera"]["target_display"] = json!(fields.word(TARGET_DISPLAY) as i32);
        }
        Err(error) => out[ERROR] = error,
    }
    let main = owner(root, native).and_then(|object| {
        let tag = unity_bytes(root, object, TAG, 2, "camera_tag")?;
        Ok(json!(tag == MAIN_CAMERA.to_le_bytes()))
    });
    add_value(out, "main_camera_tag", main);
}

fn add_value(out: &mut Value, name: &str, value: Result<Value, Value>) {
    match value {
        Ok(value) => out["camera"][name] = value,
        Err(_) if out.get(ERROR).is_some() => {}
        Err(mut error) => {
            error["property"] = json!(name);
            out[ERROR] = error;
        }
    }
}

/// Where the global `Object::ms_IDToPointer` is. Fails unless all code up to it is what is known.
fn objects(root: &dyn MemoryAccess, native: u64, version: usize) -> Result<u64, Value> {
    let call = |at: u64| CAMERA.relative(root, at, b"\xe8", &[], LAYOUT);
    let check = CAMERA.virtual_method(root, native, CHECK, LAYOUT)?;
    let rect = call(check + CALLS_RECT[version])?;
    check_code(root, rect, &[CAMERA_RECT[version]], LAYOUT)?;
    let target = call(rect + CALLS_TARGET[version])?;
    check_code(root, target, &[TARGET_RECT], LAYOUT)?;
    check_code(root, target, &[DISPLAY_RECT[version]], LAYOUT)?;
    let lookup = call(target + CALLS_LOOKUP)?;
    looked_up_in(root, lookup, LAYOUT)
}

/// The global that the lookup of an instance ID at `lookup` uses. Fails unless it is one.
pub(super) fn looked_up_in(
    root: &dyn MemoryAccess,
    lookup: u64,
    stage: &'static str,
) -> Result<u64, Value> {
    check_code(root, lookup, &[LOOKUP], stage)?;
    CAMERA.relative(root, lookup + LOADS_OBJECTS, b"\x48\x8b\x3d", &[], stage)
}

/// The native RenderTexture with this instance ID, or null for 0.
fn texture(root: &dyn MemoryAccess, objects: u64, id: i32) -> Result<Value, Value> {
    if id == 0 {
        return Ok(Value::Null);
    }
    let map = CAMERA.global(root, objects, OBJECTS)?;
    let found = CAMERA.find_objects(root, map, [id].into_iter(), OBJECTS)?;
    let object = found.get(&id).copied();
    let native = CAMERA.check_object(root, id, object, &TEXTURE, &mut HashSet::new())?;
    Ok(identity(native, id))
}

/// The native GameObject of the Camera at `native`, which has to have it as a component.
pub(super) fn owner(root: &dyn MemoryAccess, native: u64) -> Result<u64, Value> {
    let pointer = |address: u64, offset: u64, found: u64| {
        if plausible_pointer(found) {
            return Ok(found);
        }
        let message = "the pointer is not an aligned user-space address";
        Err(CAMERA.invalid(OWNER, address + offset, message))
    };
    let object = pointer(native, 0x20, unity_pointer(root, native, 0x20, OWNER)?)?;
    let count = component_count(root, object)?;
    if count > MAX_COMPONENTS {
        let message = "the GameObject has too many components";
        let mut error = CAMERA.invalid(OWNER, object + 0x30, message);
        error["value"] = json!(count);
        return Err(error);
    }
    if count > 0 {
        let array = pointer(object, 0x20, component_array(root, object)?)?;
        let entries = unity_bytes(root, array, 0, count as usize * 0x10, OWNER)?;
        let own = native.to_le_bytes();
        if entries
            .as_chunks::<0x10>()
            .0
            .iter()
            .any(|entry| entry[8..] == own)
        {
            return Ok(object);
        }
    }
    let message = "the GameObject does not have the Camera as a component";
    Err(CAMERA.invalid(OWNER, object, message))
}
