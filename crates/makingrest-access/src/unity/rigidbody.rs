//! How a native Rigidbody is set up and how fast it moves: `Rigidbody.mass`, `linearDamping`,
//! `angularDamping`, `useGravity`, `isKinematic`, `constraints`, `interpolation` and
//! `collisionDetectionMode`, and `linearVelocity` and `angularVelocity`.
//!
//! Where these are is known for the Windows x64 players of Unity 6000.0.85f2 and 6000.3.31f1 with the
//! symbols of the same build. The getters are not virtual. But the virtual `Rigidbody::Reset` has the
//! offset of all that Unity itself keeps, and has to be exactly what is known.
//!
//! Unity does not keep the velocities. Its getters return those of the `PxRigidDynamic` of PhysX, or
//! zero if there is none, as while the GameObject is inactive. The virtual
//! `Rigidbody::SupportedMessagesDidChange` uses the handle that has it. Its own virtual getters have
//! the offset of each velocity, and have to be exactly what is known too. The two halves are found
//! apart, so that one that is not known leaves the other.

use super::behaviour::find_base;
use super::native::{Code, Subject, has_code};
use super::{plausible_pointer, unity_bytes};
use crate::roots::MemoryAccess;
use serde_json::{Value, json};

const RIGIDBODY: Subject = Subject {
    name: "Rigidbody",
    class_stage: "rigidbody_class",
    native_stage: "rigidbody_native",
    null: "NullUnityRigidbody",
    invalid: "InvalidUnityRigidbody",
    unsupported: "UnsupportedUnityRigidbody",
};
const CONFIG_ERROR: &str = "rigidbody_config_error";
const MOTION_ERROR: &str = "rigidbody_motion_error";
const CONFIG_LAYOUT: &str = "rigidbody_config_layout";
const CONFIG: &str = "rigidbody_config";
const MOTION_LAYOUT: &str = "rigidbody_motion_layout";
const MOTION: &str = "rigidbody_motion";

/// The persistent type ID. No native class inherits from Rigidbody.
const TYPE: u32 = 54;

/// Where the virtual table has `Rigidbody::Reset`, and the code of that up to its last store into one
/// of the fields, without the distances to constants.
const RESET: u64 = 0x28;

/// Where one player has the fields: the mass, both dampings (f32), the constraints, the collision
/// detection mode (i32), the interpolation, and whether there is gravity and it is kinematic (u8).
struct Layout {
    reset: Code,
    mass: u64,
    linear_damping: u64,
    angular_damping: u64,
    constraints: u64,
    collision_detection: u64,
    interpolation: u64,
    use_gravity: u64,
    is_kinematic: u64,
}

#[rustfmt::skip]
const LAYOUTS: [Layout; 2] = [
    // 6000.0.85f2: a mass of 1 and no linear damping are one store of 8 bytes, as are no constraints
    // and a discrete detection, and gravity and not kinematic are one of 2. The interpolation is last.
    Layout {
        reset: &[
            (0, b"\x48\xc7\x81\xa0\x00\x00\x00\x00\x00\x80\x3f\x33\xd2\x48\x89\x91\xb0\x00\x00\x00\
                  \xc7\x81\xa8\x00\x00\x00\xcd\xcc\x4c\x3d\x66\xc7\x81\xbc\x00\x00\x00\x01\x00\xc6\
                  \x81\xbe\x00\x00\x00\x01\xc6\x81\xbb\x00\x00\x00\x01\xf2\x0f\x10\x05"),
            (0x3d, b"\xf2\x0f\x11\x81\x94\x00\x00\x00\x8b\x05"),
            (0x4b, b"\x0f\x28\x05"),
            (0x52, b"\x0f\x11\x41\x78\x89\x81\x9c\x00\x00\x00\xc6\x81\xba\x00\x00\x00\x01\xf2\x0f\x10\
                  \x05"),
            (0x6b, b"\xf2\x0f\x11\x81\x88\x00\x00\x00\x8b\x05"),
            (0x79, b"\x89\x81\x90\x00\x00\x00\x48\x89\x51\x70\x88\x91\xb8\x00\x00\x00\xc3"),
        ],
        mass: 0xa0,
        linear_damping: 0xa4,
        angular_damping: 0xa8,
        constraints: 0xb0,
        collision_detection: 0xb4,
        interpolation: 0xb8,
        use_gravity: 0xbc,
        is_kinematic: 0xbd,
    },
    // 6000.3.31f1: the same stores.
    Layout {
        reset: &[
            (0, b"\x48\x89\x5c\x24\x18\x55\x48\x83\xec\x30\x33\xed\x48\xc7\x81\xa8\x00\x00\x00\x00\
                  \x00\x80\x3f\x48\x8b\xd9\x48\x89\xa9\xb8\x00\x00\x00\xc7\x81\xb0\x00\x00\x00\xcd\
                  \xcc\x4c\x3d\x66\xc7\x81\xc4\x00\x00\x00\x01\x00\xc6\x81\xc6\x00\x00\x00\x01\xc6\
                  \x81\xc3\x00\x00\x00\x01\xf2\x0f\x10\x05"),
            (0x4a, b"\xf2\x0f\x11\x81\x9c\x00\x00\x00\x8b\x05"),
            (0x58, b"\x66\x0f\x6f\x05"),
            (0x60, b"\x0f\x11\x81\x80\x00\x00\x00\x89\x81\xa4\x00\x00\x00\xc6\x81\xc2\x00\x00\x00\x01\
                  \xf2\x0f\x10\x05"),
            (0x7c, b"\xf2\x0f\x11\x81\x90\x00\x00\x00\x8b\x05"),
            (0x8a, b"\x89\x81\x98\x00\x00\x00\x48\x89\x69\x78\x40\x88\xa9\xc0\x00\x00\x00\x48\x39\x69\
                  \x70\x74\x5d"),
        ],
        mass: 0xa8,
        linear_damping: 0xac,
        angular_damping: 0xb0,
        constraints: 0xb8,
        collision_detection: 0xbc,
        interpolation: 0xc0,
        use_gravity: 0xc4,
        is_kinematic: 0xc5,
    },
];

/// `UnityEngine.RigidbodyInterpolation` and `UnityEngine.CollisionDetectionMode`, from 0 on.
const INTERPOLATIONS: [&str; 3] = ["None", "Interpolate", "Extrapolate"];
const COLLISION_DETECTIONS: [&str; 4] = [
    "Discrete",
    "Continuous",
    "ContinuousDynamic",
    "ContinuousSpeculative",
];
/// The flags of `UnityEngine.RigidbodyConstraints`, from bit 1 on.
const CONSTRAINTS: [&str; 6] = [
    "FreezePositionX",
    "FreezePositionY",
    "FreezePositionZ",
    "FreezeRotationX",
    "FreezeRotationY",
    "FreezeRotationZ",
];

/// Where the virtual table has `Rigidbody::SupportedMessagesDidChange`, and the code of that around
/// its three calls. It does nothing unless both pointers of the handle at 0x50 are set, as the
/// getters of the velocities do.
const MESSAGES: u64 = 0xa8;
#[rustfmt::skip]
const MESSAGES_CODE: Code = &[
    (0, b"\x40\x55\x48\x83\xec\x40\x48\x83\x79\x50\x00\x8b\xea\x74\x67\x48\x83\x79\x58\x00\
          \x74\x60\x48\x89\x5c\x24\x50\x48\x8d\x54\x24\x20\x48\x83\xc1\x50\x48\x89\x7c\x24\
          \x60\xe8"),
    (0x2e, b"\x48\x8b\x7c\x24\x30\x33\xdb\x48\x85\xff\x74\x28\x48\x89\x74\x24\x58\x48\x8b\x74\
          \x24\x20\x48\x8b\x0c\xde\x80\x79\x4f\x00\x75\x07\x8b\xd5\xe8"),
    (0x55, b"\x48\xff\xc3\x48\x3b\xdf\x72\xe7\x48\x8b\x74\x24\x58\x48\x8d\x4c\x24\x20\xe8"),
    (0x6c, b"\x48\x8b\x7c\x24\x60\x48\x8b\x5c\x24\x50\x48\x83\xc4\x40\x5d\xc3"),
];
/// Where the distances (i32) of the calls are, and those of 6000.0.85f2 and 6000.3.31f1.
const CALLS: [usize; 3] = [0x2a, 0x51, 0x68];
const PLAYER_CALLS: [[i32; 3]; 2] = [
    [-0xb80e, -0x36115, -0x5c60ac],
    [-0x9a1e, -0x35005, -0x5de50c],
];
/// The handle: the `PxRigidDynamic` and what made it (pointers).
const BODY: u64 = 0x50;

/// A velocity of a `PxRigidDynamic`: where its virtual table has the getter, the code of that, which
/// copies three f32, and where they are.
struct Velocity {
    name: &'static str,
    slot: u64,
    code: Code,
    field: u64,
}

#[rustfmt::skip]
const VELOCITIES: [Velocity; 2] = [
    Velocity {
        name: "linear_velocity",
        slot: 0x130,
        code: &[(0, b"\x8b\x81\x5c\x01\x00\x00\x89\x02\x8b\x81\x60\x01\x00\x00\x89\x42\x04\x8b\x81\x64\
                      \x01\x00\x00\x89\x42\x08\x48\x8b\xc2\xc3")],
        field: 0x15c,
    },
    Velocity {
        name: "angular_velocity",
        slot: 0x140,
        code: &[(0, b"\x8b\x81\x68\x01\x00\x00\x89\x02\x8b\x81\x6c\x01\x00\x00\x89\x42\x04\x8b\x81\x70\
                      \x01\x00\x00\x89\x42\x08\x48\x8b\xc2\xc3")],
        field: 0x168,
    },
];

/// Whether the IL2CPP class at `class` is or inherits from `UnityEngine.Rigidbody`.
pub(super) fn is_rigidbody(root: &dyn MemoryAccess, class: u64) -> Result<bool, Value> {
    Ok(find_base(root, class, "Rigidbody", RIGIDBODY.class_stage)?.is_some())
}

/// Adds the `rigidbody` state of the managed Rigidbody at `object`, whose class is at `class`, or only
/// both errors if the native object is not certain. `listed` is the native component that led to the
/// object, if one did. A value that is not certain is left out. The first of the velocities is the
/// `rigidbody_motion_error` and the first of the others the `rigidbody_config_error`, each with its
/// name as `property`.
pub(super) fn add_state(
    root: &dyn MemoryAccess,
    object: u64,
    class: u64,
    listed: Option<u64>,
    out: &mut Value,
) {
    let found = RIGIDBODY
        .native(root, object, class, listed)
        .and_then(|native| check_type(root, native).map(|()| native));
    let native = match found {
        Ok(native) => native,
        Err(error) => return add_error(error, out),
    };
    out["rigidbody"] = json!({});
    add_config(root, native, out);
    add_motion(root, native, out);
}

/// Adds the error that leaves nothing of a Rigidbody.
pub(super) fn add_error(error: Value, out: &mut Value) {
    out[MOTION_ERROR] = error.clone();
    out[CONFIG_ERROR] = error;
}

/// Adds a value of the Rigidbody, or the error of the first that is not certain.
fn add(name: &str, value: Result<Value, Value>, key: &str, out: &mut Value) {
    match value {
        Ok(value) => out["rigidbody"][name] = value,
        Err(_) if out.get(key).is_some() => {}
        Err(mut error) => {
            error["property"] = json!(name);
            out[key] = error;
        }
    }
}

fn check_type(root: &dyn MemoryAccess, native: u64) -> Result<(), Value> {
    const STAGE: &str = "rigidbody_type";
    let id = RIGIDBODY.type_id(root, native, STAGE)?;
    if id != TYPE {
        let mut error = RIGIDBODY.invalid(STAGE, native, "the native object is no Rigidbody");
        error["type_id"] = json!(id);
        return Err(error);
    }
    Ok(())
}

fn add_config(root: &dyn MemoryAccess, native: u64, out: &mut Value) {
    let layout = match layout(root, native) {
        Ok(layout) => layout,
        Err(error) => return add("mass", Err(error), CONFIG_ERROR, out),
    };
    let values = [
        ("mass", float(root, native + layout.mass)),
        (
            "linear_damping",
            float(root, native + layout.linear_damping),
        ),
        (
            "angular_damping",
            float(root, native + layout.angular_damping),
        ),
        ("use_gravity", flag(root, native + layout.use_gravity)),
        ("is_kinematic", flag(root, native + layout.is_kinematic)),
        (
            "constraints",
            constraints(root, native + layout.constraints),
        ),
        (
            "interpolation",
            byte(root, native + layout.interpolation).and_then(|value| {
                let at = native + layout.interpolation;
                mode(at, value.into(), &INTERPOLATIONS)
            }),
        ),
        (
            "collision_detection_mode",
            int(root, native + layout.collision_detection).and_then(|value| {
                let at = native + layout.collision_detection;
                mode(at, value, &COLLISION_DETECTIONS)
            }),
        ),
    ];
    for (name, value) in values {
        add(name, value, CONFIG_ERROR, out);
    }
}

/// Where the player that has the `Reset` of the native object has the fields.
fn layout(root: &dyn MemoryAccess, native: u64) -> Result<&'static Layout, Value> {
    let reset = RIGIDBODY.virtual_method(root, native, RESET, CONFIG_LAYOUT)?;
    for layout in &LAYOUTS {
        if has_code(root, reset, layout.reset, CONFIG_LAYOUT)? {
            return Ok(layout);
        }
    }
    Err(unsupported(reset, CONFIG_LAYOUT))
}

fn float(root: &dyn MemoryAccess, at: u64) -> Result<Value, Value> {
    let bytes = unity_bytes(root, at, 0, 4, CONFIG)?;
    let value = f32::from_le_bytes(bytes.try_into().unwrap());
    if !value.is_finite() {
        let text = json!(value.to_string());
        return Err(invalid_value(at, text, "the value is not finite"));
    }
    Ok(json!(value))
}

fn int(root: &dyn MemoryAccess, at: u64) -> Result<i32, Value> {
    let bytes = unity_bytes(root, at, 0, 4, CONFIG)?;
    Ok(i32::from_le_bytes(bytes.try_into().unwrap()))
}

fn byte(root: &dyn MemoryAccess, at: u64) -> Result<u8, Value> {
    Ok(unity_bytes(root, at, 0, 1, CONFIG)?[0])
}

fn flag(root: &dyn MemoryAccess, at: u64) -> Result<Value, Value> {
    match byte(root, at)? {
        0 => Ok(json!(false)),
        1 => Ok(json!(true)),
        other => Err(invalid_value(at, json!(other), "the state is 0 or 1")),
    }
}

fn mode(at: u64, value: i32, names: &[&str]) -> Result<Value, Value> {
    let name = usize::try_from(value).ok().and_then(|at| names.get(at));
    let name = name.ok_or_else(|| invalid_value(at, json!(value), "the mode is not known"))?;
    Ok(json!({"name": name, "value": value}))
}

fn constraints(root: &dyn MemoryAccess, at: u64) -> Result<Value, Value> {
    let value = int(root, at)?;
    let flags = || {
        CONSTRAINTS
            .iter()
            .zip(1..)
            .map(|(name, bit)| (name, 1 << bit))
    };
    if value & !flags().fold(0, |all, (_, flag)| all | flag) != 0 {
        let message = "the constraints have a flag that is not known";
        return Err(invalid_value(at, json!(value), message));
    }
    let set = flags().filter(|(_, flag)| value & flag != 0);
    let names: Vec<_> = set.map(|(name, _)| name).collect();
    Ok(json!({"names": names, "value": value}))
}

fn add_motion(root: &dyn MemoryAccess, native: u64, out: &mut Value) {
    let body = body(root, native);
    for velocity in &VELOCITIES {
        let value = match &body {
            Ok(Some(body)) => velocity.read(root, *body),
            Ok(None) => Ok(json!([0.0, 0.0, 0.0])),
            Err(error) => Err(error.clone()),
        };
        add(velocity.name, value, MOTION_ERROR, out);
    }
}

/// The `PxRigidDynamic` of the native object, if it has one.
fn body(root: &dyn MemoryAccess, native: u64) -> Result<Option<u64>, Value> {
    let messages = RIGIDBODY.virtual_method(root, native, MESSAGES, MOTION_LAYOUT)?;
    if !has_code(root, messages, MESSAGES_CODE, MOTION_LAYOUT)? {
        return Err(unsupported(messages, MOTION_LAYOUT));
    }
    let code = unity_bytes(root, messages, 0, CALLS[2] + 4, MOTION_LAYOUT)?;
    let calls = CALLS.map(|at| i32::from_le_bytes(code[at..at + 4].try_into().unwrap()));
    if !PLAYER_CALLS.contains(&calls) {
        return Err(unsupported(messages, MOTION_LAYOUT));
    }
    let handle = unity_bytes(root, native, BODY, 16, MOTION)?;
    let [body, maker] = [0, 8].map(|at| u64::from_le_bytes(handle[at..at + 8].try_into().unwrap()));
    if body == 0 || maker == 0 {
        return Ok(None);
    }
    if !plausible_pointer(body) {
        let message = "the body of PhysX is not at an aligned user-space address";
        return Err(RIGIDBODY.invalid(MOTION, native + BODY, message));
    }
    Ok(Some(body))
}

impl Velocity {
    fn read(&self, root: &dyn MemoryAccess, body: u64) -> Result<Value, Value> {
        let getter = RIGIDBODY.virtual_method(root, body, self.slot, MOTION_LAYOUT)?;
        if !has_code(root, getter, self.code, MOTION_LAYOUT)? {
            return Err(unsupported(getter, MOTION_LAYOUT));
        }
        let bytes = unity_bytes(root, body, self.field, 12, MOTION)?;
        let values: [f32; 3] = std::array::from_fn(|index| {
            f32::from_le_bytes(bytes[index * 4..][..4].try_into().unwrap())
        });
        if values.iter().any(|value| !value.is_finite()) {
            let message = "the velocity is not finite";
            let mut error = RIGIDBODY.invalid(MOTION, body + self.field, message);
            // JSON has no numbers that are not finite.
            error["value"] = json!(values.map(|value| value.to_string()));
            return Err(error);
        }
        Ok(json!(values))
    }
}

fn invalid_value(at: u64, value: Value, message: &str) -> Value {
    let mut error = RIGIDBODY.invalid(CONFIG, at, message);
    error["value"] = value;
    error
}

fn unsupported(address: u64, stage: &str) -> Value {
    let message = "the native object is no Rigidbody of a known version of Unity";
    RIGIDBODY.unsupported(stage, address, message)
}
