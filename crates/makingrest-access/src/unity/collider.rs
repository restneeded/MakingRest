//! What kind of native Collider there is and what every one of them has: `Collider.enabled`,
//! `isTrigger`, `contactOffset` and `bounds`, and the dimensions of those that are primitives.
//!
//! Where these are is the same in the Windows x64 players of Unity 6000.0.85f2 and 6000.3.31f1, whose
//! code is known with the symbols of the same build. The getter of the enabled state is virtual and
//! has the offset of that in its one instruction. Nothing virtual that all Colliders share uses the
//! other two. But they share the virtual `Collider::SupportedMessagesDidChange`, in which the distance
//! to an imported function tells the player. `Collider::SetIsTrigger` and `Collider::CreateShape`,
//! which use the two, are at a distance from it that is fixed in each player, and have to be exactly
//! what is known.
//!
//! Unity does not keep the bounds. PhysX computes them from the shape each time that they are asked
//! for. For a Collider without a shape, such as an inactive one, Unity returns the position of its
//! Transform. Those of a primitive are computed here from its dimensions and its Transform. What PhysX
//! has can be older than these until Unity next synchronizes the Transforms. Those of the others need
//! what only PhysX has, and are not known while there is a shape.

mod shape;

use super::behaviour::{find_base, first_base};
use super::camera::{compose, transform, transform_chain};
use super::native::Subject;
use super::{active_error, unity_bytes};
use crate::roots::MemoryAccess;
use serde_json::{Value, json};
use shape::{Primitive, SHAPES, Shape, ShapeCode, check_character_bounds};

const COLLIDER: Subject = Subject {
    name: "Collider",
    class_stage: "collider_class",
    native_stage: "collider_native",
    null: "NullUnityCollider",
    invalid: "InvalidUnityCollider",
    unsupported: "UnsupportedUnityCollider",
};
pub(super) const ERROR: &str = "collider_state_error";
const SHAPE_ERROR: &str = "collider_shape_error";
const BOUNDS_ERROR: &str = "collider_bounds_error";
const LAYOUT: &str = "collider_layout";
const STATE: &str = "collider_state";
const LAYOUT_BOUNDS: &str = "collider_bounds_layout";

/// The native classes that inherit from Collider: the persistent type ID, the managed class and how
/// it is reported. None inherits from another.
const KINDS: [(u32, &str, &str); 7] = [
    (64, "MeshCollider", "mesh"),
    (65, "BoxCollider", "box"),
    (135, "SphereCollider", "sphere"),
    (136, "CapsuleCollider", "capsule"),
    (143, CHARACTER, "character_controller"),
    (146, "WheelCollider", "wheel"),
    (154, "TerrainCollider", "terrain"),
];
const CHARACTER: &str = "CharacterController";

/// The handle of the shape: what made it and the shape itself (pointers). Without either there is
/// none.
const SHAPE: u64 = 0x30;
/// The contact offset (f32), and whether it is a trigger and enabled (u8).
const CONTACT_OFFSET: u64 = 0x48;
const IS_TRIGGER: u64 = 0x4c;
const ENABLED: u64 = 0x4d;

/// Where the virtual table has `Collider::GetEnabled`, which no native class overrides:
/// movzx eax, byte ptr [rcx + 0x4d]; ret
const GET_ENABLED: u64 = 0xc8;
const GET_ENABLED_CODE: Code = &[(0, b"\x0f\xb6\x41\x4d\xc3")];
/// Where it has `Collider::SupportedMessagesDidChange`, which none overrides either, and the code of
/// that around the distance (i32) that differs.
const MESSAGES: u64 = 0xa8;
#[rustfmt::skip]
const MESSAGES_CODE: Code = &[
    (0, b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x50\x48\x83\x79\x30\x00\x8b\xfa\x48\x8b\xd9\
          \x74\x51\x48\x83\x79\x38\x00\x74\x4a\x33\xc0\x4c\x8d\x4c\x24\x30\x48\x89\x44\x24\
          \x38\x48\x8d\x54\x24\x20\x66\x89\x44\x24\x40\x41\xb8\x03\x00\x00\x10\x48\x8b\x41\
          \x38\x48\x89\x44\x24\x20\x48\x8b\x41\x40\x48\x8b\x49\x30\x48\x89\x44\x24\x28\xff\
          \x15"),
    (0x55, b"\x48\x83\x7c\x24\x38\x00\x75\x0a\x8b\xd7\x48\x8b\xcb\xe8\x19\x00\x00\x00\x48\x8b\
          \x5c\x24\x60\x48\x83\xc4\x50\x5f\xc3"),
];
const IMPORT: usize = 0x51;
/// Where it has `Collider::GetBounds`, which only a CharacterController overrides, and the code of
/// that without its distances and the part that `Player` has.
const GET_BOUNDS: u64 = 0xe8;
#[rustfmt::skip]
const GET_BOUNDS_CODE: Code = &[
    (0, b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x30\x48\x83\x79\x30\x00\x48\x8b\xfa\x48\x8b\
          \xd9\x74\x36\x48\x83\x79\x38\x00\x74\x2f\x48\x8b\x05"),
    (0x33, b"\x48\x8d\x4b\x30\x48\x8b\xd7\xe8"),
    (0x3f, b"\x48\x8b\xc7\x48\x8b\x5c\x24\x40\x48\x83\xc4\x30\x5f\xc3\x48\x8b\x41\x20\x48\x8b\
          \x50\x30\x48\xc1\xe2\x04\x48\x03\x50\x20\x48\x8b\x40\x20\x48\x3b\xc2\x74\x21\x44\
          \x8b\x05"),
    (0x6d, b"\x44\x8b\x0d"),
    (0x74, b"\x8b\x08\x41\x2b\xc9\x41\x3b\xc8\x72\x47\x48\x83\xc0\x10\x48\x3b\xc2\x75\xed\x33\
          \xc9\x48\x8d\x54\x24\x20\xe8"),
    (0x93, b"\x48\x8b\x5c\x24\x40\xf2\x0f\x10\x00\xf2\x0f\x11\x07\x8b\x40\x08\x89\x47\x08\xf2\
          \x0f\x10\x05"),
    (0xae, b"\xf2\x0f\x11\x47\x0c\x8b\x05"),
    (0xb9, b"\x89\x47\x14\x48\x8b\xc7\x48\x83\xc4\x30\x5f\xc3\x48\x8b\x48\x08\xeb\xbe"),
];

/// Parts of the code of a function, each with its offset there.
type Code = &'static [(usize, &'static [u8])];

/// What differs between the players.
struct Player {
    /// The distance in `SupportedMessagesDidChange`.
    import: i32,
    /// Where `CreateShape` is from there, and where that gives PhysX the contact offset:
    /// movss xmm0, [rsi + 0x48]
    create_shape: i64,
    create_shape_code: Code,
    /// Where `SetIsTrigger` is from there, which starts with a comparison with the state and a store:
    /// cmp [rcx + 0x4c], dl; je; ...; mov [rcx + 0x4c], dl
    set_trigger: i64,
    set_trigger_code: Code,
    /// What `GetBounds` looks at to know whether Transforms have to be synchronized.
    get_bounds_code: Code,
    shapes: &'static ShapeCode,
}

#[rustfmt::skip]
const PLAYERS: [Player; 2] = [
    // 6000.0.85f2
    Player {
        import: 0x1948d33,
        create_shape: -0x540,
        create_shape_code: &[(
            0x2c9,
            b"\x48\x8b\x46\x38\x4c\x8d\x4d\x60\xf3\x0f\x10\x46\x48\x48\x8d\x54\x24\x30\x48\x8b\
              \x4e\x30\x41\xb8\x10\x00\x00\x10\x48\x89\x44\x24\x30\x48\x8b\x46\x40\x48\x89\x44\
              \x24\x38\xf3\x0f\x11\x45\x60\xff\x15",
        )],
        set_trigger: 0x3e0,
        set_trigger_code: &[
            (0, b"\x48\x89\x7c\x24\x18\x55\x48\x8b\xec\x48\x83\xec\x60\x48\x8b\xf9\x3a\x51\x4c\x0f\
                  \x84\x8c\x01\x00\x00\x80\x3d"),
            (0x1f, b"\x00\x88\x51\x4c"),
        ],
        get_bounds_code: &[(0x25, b"\x80\xb8\xda\x00\x00\x00\x00\x74\x05\xe8")],
        shapes: &SHAPES[0],
    },
    // 6000.3.31f1
    Player {
        import: 0x1b7847b,
        create_shape: -0x4f0,
        create_shape_code: &[(
            0x2c9,
            b"\x48\x8b\x46\x38\x4c\x8d\x4d\x60\xf3\x0f\x10\x46\x48\x48\x8d\x54\x24\x30\x48\x8b\
              \x4e\x30\x41\xb8\x0f\x00\x00\x10\x48\x89\x44\x24\x30\x48\x8b\x46\x40\x48\x89\x44\
              \x24\x38\xf3\x0f\x11\x45\x60\xff\x15",
        )],
        set_trigger: 0x3c0,
        set_trigger_code: &[
            (0, b"\x48\x89\x7c\x24\x18\x55\x48\x8b\xec\x48\x83\xec\x60\x48\x8b\xf9\x3a\x51\x4c\x0f\
                  \x84\x8b\x01\x00\x00\x80\x3d"),
            (0x1f, b"\x00\x88\x51\x4c"),
        ],
        get_bounds_code: &[(0x25, b"\x80\xb8\xd6\x00\x00\x00\x00\x74\x05\xe8")],
        shapes: &SHAPES[1],
    },
];

/// Whether the IL2CPP class at `class` is or inherits from `UnityEngine.Collider`.
pub(super) fn is_collider(root: &dyn MemoryAccess, class: u64) -> Result<bool, Value> {
    Ok(find_base(root, class, "Collider", COLLIDER.class_stage)?.is_some())
}

/// Adds the `collider` state of the managed Collider at `object`, whose class is at `class`, or only a
/// `collider_state_error` if the native object is not certain. `listed` is the native component that
/// led to the object, if one did. A value that is not certain is left out, and the first of those is
/// the error, with its name as `property`. Dimensions that are not certain are a
/// `collider_shape_error`, and bounds that are not known a `collider_bounds_error`, beside all of this.
pub(super) fn add_state(
    root: &dyn MemoryAccess,
    object: u64,
    class: u64,
    listed: Option<u64>,
    out: &mut Value,
) {
    let found = COLLIDER
        .native(root, object, class, listed)
        .and_then(|native| Ok((native, kind(root, native, class)?)));
    let (native, (name, kind)) = match found {
        Ok(found) => found,
        Err(error) => {
            out[ERROR] = error;
            return;
        }
    };
    out["collider"] = json!({"kind": kind});
    let player = player(root, native);
    let known = || player.as_ref().map_err(Value::clone);
    let values = [
        ("enabled", enabled(root, native)),
        (
            "is_trigger",
            known().and_then(|player| is_trigger(root, native, player)),
        ),
        (
            "contact_offset",
            known().and_then(|player| contact_offset(root, native, player)),
        ),
    ];
    for (name, value) in values {
        match value {
            Ok(value) => out["collider"][name] = value,
            Err(_) if out.get(ERROR).is_some() => {}
            Err(mut error) => {
                error["property"] = json!(name);
                out[ERROR] = error;
            }
        }
    }
    let primitive = Primitive::of(name);
    let shape = primitive.map(|primitive| {
        known().and_then(|(_, player)| primitive.read(root, native, player.shapes))
    });
    match &shape {
        Some(Ok(shape)) => out["collider"]["shape"] = shape.report(),
        Some(Err(error)) => out[SHAPE_ERROR] = error.clone(),
        None => {}
    }
    let character = primitive == Some(Primitive::Character);
    let bounds = known().and_then(|(_, player)| bounds(root, native, player, character, shape));
    match bounds {
        Ok(bounds) => out["collider"]["bounds"] = bounds,
        Err(error) => out[BOUNDS_ERROR] = error,
    }
}

/// The managed class of the native object and how its kind is reported. The managed object has to be
/// of the same one.
fn kind(
    root: &dyn MemoryAccess,
    native: u64,
    class: u64,
) -> Result<(&'static str, &'static str), Value> {
    const STAGE: &str = "collider_type";
    let id = COLLIDER.type_id(root, native, STAGE)?;
    let failed = |message: &str| {
        let mut error = COLLIDER.invalid(STAGE, native, message);
        error["type_id"] = json!(id);
        error
    };
    let found = KINDS.iter().find(|(known, ..)| *known == id);
    let &(_, name, kind) = found.ok_or_else(|| failed("the native object is no known Collider"))?;
    let names = KINDS.map(|(_, name, _)| name);
    match first_base(root, class, &names, COLLIDER.class_stage)? {
        Some((managed, _)) if managed != name => Err(failed(&format!(
            "the native object is a {name}, but the managed one a {managed}"
        ))),
        _ => Ok((name, kind)),
    }
}

/// Where the `SupportedMessagesDidChange` of the native object is, and the player that has it.
fn player(root: &dyn MemoryAccess, native: u64) -> Result<(u64, &'static Player), Value> {
    let messages = COLLIDER.virtual_method(root, native, MESSAGES, LAYOUT)?;
    check_code(root, messages, MESSAGES_CODE, LAYOUT)?;
    let import = unity_bytes(root, messages, IMPORT as u64, 4, LAYOUT)?;
    let import = i32::from_le_bytes(import.try_into().unwrap());
    let player = PLAYERS.iter().find(|player| player.import == import);
    let player = player.ok_or_else(|| unsupported(messages, LAYOUT))?;
    Ok((messages, player))
}

fn enabled(root: &dyn MemoryAccess, native: u64) -> Result<Value, Value> {
    let getter = COLLIDER.virtual_method(root, native, GET_ENABLED, LAYOUT)?;
    check_code(root, getter, GET_ENABLED_CODE, LAYOUT)?;
    flag(root, native, ENABLED)
}

fn is_trigger(
    root: &dyn MemoryAccess,
    native: u64,
    (messages, player): &(u64, &Player),
) -> Result<Value, Value> {
    let setter = messages.wrapping_add_signed(player.set_trigger);
    check_code(root, setter, player.set_trigger_code, LAYOUT)?;
    flag(root, native, IS_TRIGGER)
}

fn contact_offset(
    root: &dyn MemoryAccess,
    native: u64,
    (messages, player): &(u64, &Player),
) -> Result<Value, Value> {
    let create = messages.wrapping_add_signed(player.create_shape);
    check_code(root, create, player.create_shape_code, LAYOUT)?;
    let bytes = unity_bytes(root, native, CONTACT_OFFSET, 4, STATE)?;
    let value = f32::from_le_bytes(bytes.try_into().unwrap());
    if !value.is_finite() {
        let message = "the contact offset is not finite";
        let mut error = COLLIDER.invalid(STATE, native + CONTACT_OFFSET, message);
        error["value"] = json!(value.to_string());
        return Err(error);
    }
    Ok(json!(value))
}

fn flag(root: &dyn MemoryAccess, native: u64, offset: u64) -> Result<Value, Value> {
    let state = unity_bytes(root, native, offset, 1, STATE)?[0];
    if state > 1 {
        let mut error = COLLIDER.invalid(STATE, native + offset, "the state is 0 or 1");
        error["value"] = json!(state);
        return Err(error);
    }
    Ok(json!(state == 1))
}

/// The bounds that `GetBounds` returns. Without a shape in PhysX, those are the position of the
/// Transform, without a size. `shape` are the dimensions of a primitive.
fn bounds(
    root: &dyn MemoryAccess,
    native: u64,
    player: &Player,
    character: bool,
    shape: Option<Result<Shape, Value>>,
) -> Result<Value, Value> {
    const STAGE: &str = "collider_bounds";
    let getter = COLLIDER.virtual_method(root, native, GET_BOUNDS, LAYOUT_BOUNDS)?;
    if character {
        check_character_bounds(root, native, getter, player.shapes)?;
    } else {
        for code in [GET_BOUNDS_CODE, player.get_bounds_code] {
            check_code(root, getter, code, LAYOUT_BOUNDS)?;
        }
    }
    let handle = unity_bytes(root, native, SHAPE, 16, STAGE)?;
    let has_shape = handle.as_chunks::<8>().0.iter().all(|part| *part != [0; 8]);
    let shape = match shape {
        _ if !has_shape => None,
        Some(shape) => Some(shape?),
        None => {
            let message = "PhysX computes the bounds of the shape when asked for them";
            return Err(uncached(native, message));
        }
    };
    let place = transform(root, &COLLIDER, STAGE, native)?;
    let chain = transform_chain(root, &COLLIDER, STAGE, &place)?;
    if let Some(shape) = shape {
        let [center, extents] = shape.bounds(&chain, place.native)?;
        return Ok(json!({"center": center, "extents": extents}));
    }
    let (center, _) = compose(&chain, None);
    if center.iter().any(|value| !value.is_finite()) {
        let message = "the position of the Transform is not finite";
        let mut error = COLLIDER.invalid(STAGE, place.native, message);
        error["value"] = text(center);
        return Err(error);
    }
    Ok(json!({"center": center, "extents": [0.0, 0.0, 0.0]}))
}

/// Numbers of an error as text, as JSON has none for those that are not finite.
fn text<const N: usize>(values: [f32; N]) -> Value {
    json!(values.map(|value| value.to_string()).to_vec())
}

/// The error for bounds that are nowhere in memory.
fn uncached(native: u64, message: &str) -> Value {
    let code = "UncachedUnityColliderBounds";
    active_error("collider_bounds", native + SHAPE, code, message.into())
}

/// Fails unless the function at `address` has all of this code.
fn check_code(
    root: &dyn MemoryAccess,
    address: u64,
    code: Code,
    stage: &'static str,
) -> Result<(), Value> {
    let start = code.iter().map(|(at, _)| *at).min().unwrap_or(0);
    let end = code.iter().map(|(at, part)| at + part.len()).max();
    let size = end.unwrap_or(0) - start;
    let bytes = unity_bytes(root, address, start as u64, size, stage)?;
    let same = |(at, part): &(usize, &[u8])| bytes[at - start..].starts_with(part);
    if code.iter().all(same) {
        return Ok(());
    }
    Err(unsupported(address, stage))
}

fn unsupported(address: u64, stage: &str) -> Value {
    let message = "the native object is no Collider of a known version of Unity";
    COLLIDER.unsupported(stage, address, message)
}
