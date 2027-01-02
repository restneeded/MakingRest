//! The dimensions of a primitive Collider and the bounds that they give it in the world: `center`,
//! `size`, `radius`, `height` and `direction`, and `Collider.bounds` while there is a shape.
//!
//! The virtual `EvaluateBounds` of each has the offset of the center, and the virtual `SetScale` those
//! of the rest, for a BoxCollider in `GetGlobalExtents`, which it calls. `CharacterController::GetBounds`
//! only calls `EvaluateBounds`, and that has the rest in its own `GetGlobalExtents`.
//!
//! For the others, `GetBounds` asks PhysX for the bounds of its own shape and pose. Those are made here
//! as Unity makes them from the Collider and its Transform, and the bounds as
//! `Gu::computeBounds` does, all in the same order and precision.

use super::super::camera::{Trs, columns, compose, multiply};
use super::{COLLIDER, Code, LAYOUT_BOUNDS, check_code, text};
use crate::roots::MemoryAccess;
use crate::unity::unity_bytes;
use serde_json::{Value, json};
use std::f32::consts::FRAC_1_SQRT_2;

const LAYOUT: &str = "collider_shape_layout";
const STAGE: &str = "collider_shape";

/// Where the virtual tables have `EvaluateBounds` and `SetScale`.
const EVALUATE_BOUNDS: u64 = 0xf0;
const SET_SCALE: u64 = 0x130;

/// What `BoxCollider::SetScale` has before it calls `GetGlobalExtents`, and where it does.
#[rustfmt::skip]
const BOX_SCALE: Code = &[
    (0x81, b"\x48\x8b\xcb\xf3\x0f\x11\x44\x24\x28\xf3\x0f\x11\x4c\x24\x24\x66\x89\x44\x24\x58"),
];
const BOX_CALL: u64 = 0x95;
/// `BoxCollider::GetGlobalExtents` with a scale: the three of it, times those of the size.
#[rustfmt::skip]
const BOX_EXTENTS: Code = &[
    (0xc, b"\x4c\x8b\xd2\xf3\x41\x0f\x10\x20\x48\x8b\xd1\xf3\x41\x0f\x59\x21\xf3\x41\x0f\x10\
            \x68\x04\xf3\x41\x0f\x59\x69\x04\xf3\x0f\x59\x61\x6c\xf3\x0f\x59\x69\x70\x0f\x29\
            \x34\x24\xf3\x41\x0f\x10\x70\x08\xf3\x41\x0f\x59\x71\x08\x45\x33\xc9\xf3\x0f\x59\
            \xe0\xf3\x0f\x59\x71\x74\x0f\x28\xdc\xf3\x0f\x59\xe8\xf3\x0f\x59\xf0\x0f\x28\xcd"),
];
/// `CharacterController::GetBounds` without what differs: call [rax + 0xf0]
#[rustfmt::skip]
const CHARACTER_BOUNDS: Code = &[
    (0x0, b"\x40\x53\x48\x83\xec\x20\x48\x8b\x41\x20\x48\x8b\xda\x4c\x8b\xd1\x4c\x8b\x40\x30\
            \x49\xc1\xe0\x04\x4c\x03\x40\x20\x48\x8b\x40\x20\x49\x3b\xc0\x74\x1f"),
    (0x44, b"\x45\x33\xc0\x49\x8b\x02\x48\x8b\xd3\x49\x8b\xca\xff\x90\xf0\x00\x00\x00\x48\x8b\
             \xc3\x48\x83\xc4\x20\x5b\xc3"),
];

/// The code that has the offsets, which differs between the players.
pub(super) struct ShapeCode {
    box_center: Code,
    sphere_center: Code,
    sphere_scale: Code,
    capsule_center: Code,
    capsule_scale: Code,
    character_center: Code,
    /// Where that calls `GetGlobalExtents`.
    character_call: u64,
    character_extents: Code,
}

#[rustfmt::skip]
pub(super) const SHAPES: [ShapeCode; 2] = [
    // 6000.0.85f2
    ShapeCode {
        box_center: &[
            (0x1ec, b"\xf3\x0f\x59\x4f\x68\xf3\x0f\x58\xd8\x0f\x28\xd6\x0f\x28\xc5\xf3\x0f\x59\x47\x68\
                      \x0f\xc6\xd6\x55\xf3\x0f\x59\x57\x64\xf3\x0f\x58\xd8\x0f\xc6\xf6\xaa\xf3\x0f\x59\
                      \x77\x64\x0f\x28\xc7\x0f\xc6\xc7\x55\xf3\x0f\x59\x47\x60\x0f\xc6\xff\xaa\xf3\x0f\
                      \x58\xdc\xf3\x0f\x59\x7f\x60\xf3\x0f\x58\xd0\x0f\xc6\xed\xaa\xf3\x0f\x59\x6f\x68"),
        ],
        sphere_center: &[
            (0x1ec, b"\xf3\x0f\x59\x4f\x6c\xf3\x0f\x58\xd8\x0f\x28\xd6\x0f\x28\xc5\xf3\x0f\x59\x47\x6c\
                      \x0f\xc6\xd6\x55\xf3\x0f\x59\x57\x68\xf3\x0f\x58\xd8\x0f\xc6\xf6\xaa\xf3\x0f\x59\
                      \x77\x68\x0f\x28\xc7\x0f\xc6\xc7\x55\xf3\x0f\x59\x47\x64\x0f\xc6\xff\xaa\xf3\x0f\
                      \x58\xdc\xf3\x0f\x59\x7f\x64\xf3\x0f\x58\xd0\x0f\xc6\xed\xaa\xf3\x0f\x59\x6f\x6c"),
        ],
        sphere_scale: &[
            (0xda, b"\x48\x8b\x4b\x30\xf3\x0f\x10\x00\xf3\x0f\x59\x43\x60\x48\x8b\x43\x38\x0f\x54\xc1"),
        ],
        capsule_center: &[
            (0x1b4, b"\xf3\x0f\x59\x4f\x74\xf3\x0f\x58\xd8\x0f\x28\xd6\x0f\x28\xc5\xf3\x0f\x59\x47\x74\
                      \x0f\xc6\xd6\x55\xf3\x0f\x59\x57\x70\xf3\x0f\x58\xd8\x0f\xc6\xf6\xaa\xf3\x0f\x59\
                      \x77\x70\x0f\x28\xc7\x0f\xc6\xc7\x55\xf3\x0f\x59\x47\x6c\x0f\xc6\xff\xaa\xf3\x0f\
                      \x58\xdc\xf3\x0f\x59\x7f\x6c\xf3\x0f\x58\xd0\x0f\xc6\xed\xaa\xf3\x0f\x59\x6f\x74"),
        ],
        capsule_scale: &[
            (0x3f, b"\x48\x63\x43\x68\x4c\x8d\x4d\xe0\xf3\x0f\x10\x07"),
            (0xa6, b"\xf3\x0f\x59\x5b\x64\x41\xf7\xe8\x0f\x54\xda\xf3\x0f\x11\x5d\x38\xb8\x56\x55\x55\
                     \x55\x8b\xca\xc1\xe9\x1f\x03\xd1\x8d\x0c\x52\x44\x2b\xc1\x49\x63\xc8\x41\xb8\x1f\
                     \x00\x00\x10\xf3\x0f\x10\x4c\x8d\xc0\x8b\x4b\x68\x0f\x54\xca\xff\xc1\xf3\x0f\x11\
                     \x4d\x20\xf7\xe9\x8b\xc2\xc1\xe8\x1f\x03\xd0\x8d\x04\x52\x2b\xc8\x48\x8d\x55\xc0\
                     \x48\x63\xc1\x48\x8d\x4d\x28\xf3\x0f\x10\x44\x85\xc0\x48\x8d\x45\x20\x0f\x54\xc2\
                     \x0f\x2f\xc8\xf3\x0f\x11\x45\x28\x48\x0f\x46\xc1\x48\x8d\x4d\x38\x0f\x2f\xe3\xf3\
                     \x0f\x10\x10\x0f\x28\xdc\xf3\x0f\x59\x53\x60\x48\x8d\x45\x30\x48\x0f\x46\xc1\x48\
                     \x8b\x4b\x30\x0f\x28\xc2\xf3\x0f\x5f\xe2\xf3\x0f\x10\x08\xf3\x0f\x58\xc2\xb8\x03\
                     \x00\x00\x00\x66\x89\x45\xd8\x48\x8b\x43\x38\xf3\x0f\x5c\xc8\x0f\x10\x45\xc0\xf3\
                     \x0f\x10\xc4\x0f\xc6\xc0\xe1\xf3\x0f\x5f\xd9"),
        ],
        character_center: &[
            (0x1e, b"\x48\x83\x79\x38\x00\x74\x76\x4c\x8d\x81\x80\x00\x00\x00\x48\x8b\xc8\x48\x8d\x54\
                     \x24\x20"),
            (0x39, b"\x48\x8d\x54\x24\x40\x48\x8b\xcb"),
        ],
        character_call: 0x41,
        character_extents: &[
            (0x65, b"\xf3\x0f\x10\x63\x78\x0f\x28\xd3\xf3\x0f\x10\x68\x08\xf3\x0f\x10\x00\x0f\x54\xe9\
                     \xf3\x0f\x59\x60\x04\x0f\x54\xc1\x48\x8b\xc7\xf3\x0f\x5f\xe8\x0f\x54\xe1\x0f\x28\
                     \xcb\xf3\x0f\x5f\xd4\xf3\x0f\x59\x6b\x7c\x48\x8b\x5c\x24\x40\x0f\x28\xc5\xf3\x0f\
                     \x5f\xdd\xf3\x0f\x58\xc5\xf3\x0f\x11\x1f\xf3\x0f\x5c\xd0\xf3\x0f\x5f\xca\xf3\x0f\
                     \x11\x4f\x04\x48\x83\xc4\x30\x5f\xc3"),
        ],
    },
    // 6000.3.31f1
    ShapeCode {
        box_center: &[
            (0x207, b"\x66\x0f\x70\xc0\x00\x0f\x54\xd8\x0f\xc6\xcd\x55\xf3\x0f\x59\x4e\x68\x0f\x56\xe3\
                      \x0f\x28\xde\x0f\x28\xc7\xf3\x0f\x59\x46\x60\xf3\x0f\x59\x5e\x64\x0f\xc6\xf6\xaa\
                      \xf3\x0f\x59\x76\x64\xf3\x0f\x58\xd8\x0f\x28\xc5\xf3\x0f\x59\x46\x68\x0f\xc6\xed\
                      \xaa\xf3\x0f\x59\x6e\x68\xf3\x0f\x58\xd8\x0f\x28\xc7\x0f\xc6\xc7\x55\xf3\x0f\x59\
                      \x46\x60\x0f\xc6\xff\xaa\xf3\x0f\x59\x7e\x60"),
        ],
        sphere_center: &[
            (0x207, b"\x66\x0f\x70\xc0\x00\x0f\x54\xd8\x0f\xc6\xcd\x55\xf3\x0f\x59\x4e\x6c\x0f\x56\xe3\
                      \x0f\x28\xde\x0f\x28\xc7\xf3\x0f\x59\x46\x64\xf3\x0f\x59\x5e\x68\x0f\xc6\xf6\xaa\
                      \xf3\x0f\x59\x76\x68\xf3\x0f\x58\xd8\x0f\x28\xc5\xf3\x0f\x59\x46\x6c\x0f\xc6\xed\
                      \xaa\xf3\x0f\x59\x6e\x6c\xf3\x0f\x58\xd8\x0f\x28\xc7\x0f\xc6\xc7\x55\xf3\x0f\x59\
                      \x46\x64\x0f\xc6\xff\xaa\xf3\x0f\x59\x7e\x64"),
        ],
        sphere_scale: &[
            (0xcc, b"\x48\x0f\x46\xc1\x48\x8b\x4b\x30\xf3\x0f\x5f\x18\x48\x8b\x43\x38\xf3\x0f\x59\x5b\
                     \x60\x0f\x54\xd8\x0f\x10\x44\x24\x20\xf3\x0f\x5f\xcb\xf3\x0f\x10\xc1"),
        ],
        capsule_center: &[
            (0x1cd, b"\x66\x0f\x70\xc0\x00\x0f\x54\xd8\x0f\xc6\xcd\x55\xf3\x0f\x59\x4f\x74\x0f\x56\xe3\
                      \x0f\x28\xde\x0f\x28\xc7\xf3\x0f\x59\x47\x6c\xf3\x0f\x59\x5f\x70\x0f\xc6\xf6\xaa\
                      \xf3\x0f\x59\x77\x70\xf3\x0f\x58\xd8\x0f\x28\xc5\xf3\x0f\x59\x47\x74\x0f\xc6\xed\
                      \xaa\xf3\x0f\x59\x6f\x74\xf3\x0f\x58\xd8\x0f\x28\xc7\x0f\xc6\xc7\x55\xf3\x0f\x59\
                      \x47\x6c\x0f\xc6\xff\xaa\xf3\x0f\x59\x7f\x6c"),
        ],
        capsule_scale: &[
            (0x3e, b"\x48\x63\x43\x68\x4c\x8d\x4c\x24\x40\xf3\x0f\x10\x07"),
            (0xa0, b"\xb8\x56\x55\x55\x55\xf3\x0f\x59\x6b\x64\x41\xf7\xe8\x0f\x54\xe9\xb8\x56\x55\x55\
                     \x55\x8b\xca\xc1\xe9\x1f\x03\xd1\x8d\x0c\x52\x44\x2b\xc1\x49\x63\xc8\x41\xb8\x1e\
                     \x00\x00\x10\xf3\x0f\x10\x64\x8c\x20\x8b\x4b\x68\x0f\x54\xe1\xff\xc1\xf7\xe9\x8b\
                     \xc2\xc1\xe8\x1f\x03\xd0\x8d\x04\x52\x2b\xc8\x48\x8d\x54\x24\x20\x48\x63\xc1\x48\
                     \x8b\x4b\x30\xf3\x0f\x10\x44\x84\x20\xb8\x03\x00\x00\x00\x0f\x54\xc1\x66\x89\x44\
                     \x24\x38\x48\x8b\x43\x38\xf3\x0f\x5f\xe0\x0f\x28\xcb\xf3\x0f\x5f\xcd\xf3\x0f\x59\
                     \x63\x60\x0f\x28\xc4\xf3\x0f\x5f\xdc\xf3\x0f\x58\xc4\xf3\x0f\x5c\xc8\x0f\x10\x44\
                     \x24\x20\xf3\x0f\x10\xc3\x0f\xc6\xc0\xe1\xf3\x0f\x5f\xd1"),
        ],
        character_center: &[
            (0x1b, b"\x48\x83\x79\x38\x00\x0f\x84\xa4\x00\x00\x00\x49\x83\x78\x38\x00\x75\x1b\x41\x8b\
                     \x40\x08\x89\x44\x24\x28\x49\x8d\x40\x28\x48\x89\x44\x24\x20\x0f\x10\x44\x24\x20\
                     \x41\x0f\x11\x40\x38\x41\x0f\x10\x40\x38\x4c\x8d\x81\x80\x00\x00\x00\x48\x8d\x54\
                     \x24\x20\x48\x8d\x4c\x24\x30\x0f\x11\x44\x24\x30"),
            (0x68, b"\x48\x8d\x54\x24\x50\x48\x8b\xcb"),
        ],
        character_call: 0x70,
        character_extents: &[
            (0x65, b"\x0f\x28\xd3\xf3\x0f\x10\x60\x04\xf3\x0f\x10\x68\x08\xf3\x0f\x10\x00\x0f\x54\xe9\
                     \xf3\x0f\x59\x63\x78\x0f\x54\xc1\x48\x8b\xc7\xf3\x0f\x5f\xe8\x0f\x54\xe1\x0f\x28\
                     \xcb\xf3\x0f\x5f\xd4\xf3\x0f\x59\x6b\x7c\x48\x8b\x5c\x24\x40\x0f\x28\xc5\xf3\x0f\
                     \x5f\xdd\xf3\x0f\x58\xc5\xf3\x0f\x11\x1f\xf3\x0f\x5c\xd0\xf3\x0f\x5f\xca\xf3\x0f\
                     \x11\x4f\x04\x48\x83\xc4\x30\x5f\xc3"),
        ],
    },
];

/// The smallest half of a side of a box, and the smallest radius and height that PhysX gets.
const MIN_EXTENT: f32 = 1.0 / 8_388_608.0;
const MIN_LENGTH: f32 = 1e-5;

/// The kinds of Colliders that only have dimensions, and no other object that is their shape.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Primitive {
    Box,
    Sphere,
    Capsule,
    Character,
}

pub(super) struct Shape {
    center: [f32; 3],
    form: Form,
}

enum Form {
    Box {
        size: [f32; 3],
    },
    Sphere {
        radius: f32,
    },
    /// Along the local axis with this index.
    Capsule {
        radius: f32,
        height: f32,
        axis: usize,
    },
    Character {
        radius: f32,
        height: f32,
    },
}

impl Primitive {
    pub(super) fn of(class: &str) -> Option<Self> {
        Some(match class {
            "BoxCollider" => Self::Box,
            "SphereCollider" => Self::Sphere,
            "CapsuleCollider" => Self::Capsule,
            super::CHARACTER => Self::Character,
            _ => return None,
        })
    }

    /// Fails unless the code of the native object has the offsets that are known.
    fn check_layout(
        self,
        root: &dyn MemoryAccess,
        native: u64,
        known: &ShapeCode,
    ) -> Result<(), Value> {
        let method = |slot| COLLIDER.virtual_method(root, native, slot, LAYOUT);
        let (center, scale) = match self {
            Self::Box => (known.box_center, BOX_SCALE),
            Self::Sphere => (known.sphere_center, known.sphere_scale),
            Self::Capsule => (known.capsule_center, known.capsule_scale),
            Self::Character => (known.character_center, known.character_extents),
        };
        let evaluate = method(EVALUATE_BOUNDS)?;
        check_code(root, evaluate, center, LAYOUT)?;
        let called = |call| COLLIDER.relative(root, call, b"\xe8", &[], LAYOUT);
        if self == Self::Character {
            let extents = called(evaluate + known.character_call)?;
            return check_code(root, extents, scale, LAYOUT);
        }
        let set_scale = method(SET_SCALE)?;
        check_code(root, set_scale, scale, LAYOUT)?;
        if self == Self::Box {
            check_code(root, called(set_scale + BOX_CALL)?, BOX_EXTENTS, LAYOUT)?;
        }
        Ok(())
    }

    /// The dimensions as the getters of Unity return them. An error for a value has its name as
    /// `property`.
    pub(super) fn read(
        self,
        root: &dyn MemoryAccess,
        native: u64,
        known: &ShapeCode,
    ) -> Result<Shape, Value> {
        self.check_layout(root, native, known)?;
        // Where the center (3 f32) is, and the rest.
        let (start, center, end) = match self {
            Self::Box => (0x60, 0x60, 0x78),
            Self::Sphere => (0x60, 0x64, 0x70),
            Self::Capsule => (0x60, 0x6c, 0x78),
            Self::Character => (0x78, 0x80, 0x8c),
        };
        let bytes = unity_bytes(root, native, start, (end - start) as usize, STAGE)?;
        let word = |offset: u64| {
            let at = (offset - start) as usize;
            <[u8; 4]>::try_from(&bytes[at..at + 4]).unwrap()
        };
        let invalid = |offset: u64, name: &str, value: Value, message: &str| {
            let mut error = COLLIDER.invalid(STAGE, native + offset, message);
            error["value"] = value;
            error["property"] = json!(name);
            error
        };
        let float = |offset: u64, name: &str| {
            let value = f32::from_le_bytes(word(offset));
            if value.is_finite() {
                return Ok(value);
            }
            let message = "the dimension is not finite";
            Err(invalid(offset, name, json!(value.to_string()), message))
        };
        let vector = |offset: u64, name: &str| {
            let [x, y, z] = [0, 4, 8].map(|at| float(offset + at, name));
            Ok::<_, Value>([x?, y?, z?])
        };
        let center = vector(center, "center")?;
        let form = match self {
            Self::Box => Form::Box {
                size: vector(0x6c, "size")?,
            },
            Self::Sphere => Form::Sphere {
                radius: float(0x60, "radius")?,
            },
            Self::Capsule => Form::Capsule {
                radius: float(0x60, "radius")?,
                height: float(0x64, "height")?,
                axis: match i32::from_le_bytes(word(0x68)) {
                    axis @ 0..=2 => axis as usize,
                    other => {
                        let message = "the direction is 0, 1 or 2";
                        return Err(invalid(0x68, "direction", json!(other), message));
                    }
                },
            },
            Self::Character => Form::Character {
                radius: float(0x7c, "radius")?,
                height: float(0x78, "height")?,
            },
        };
        Ok(Shape { center, form })
    }
}

/// Fails unless `getter` is the `GetBounds` of a CharacterController, and its `EvaluateBounds` known.
pub(super) fn check_character_bounds(
    root: &dyn MemoryAccess,
    native: u64,
    getter: u64,
    known: &ShapeCode,
) -> Result<(), Value> {
    check_code(root, getter, CHARACTER_BOUNDS, LAYOUT_BOUNDS)?;
    Primitive::Character.check_layout(root, native, known)
}

impl Shape {
    pub(super) fn report(&self) -> Value {
        let mut out = match self.form {
            Form::Box { size } => json!({"size": size}),
            Form::Sphere { radius } => json!({"radius": radius}),
            Form::Capsule {
                radius,
                height,
                axis,
            } => json!({"radius": radius, "height": height, "direction": (["x", "y", "z"][axis])}),
            Form::Character { radius, height } => json!({"radius": radius, "height": height}),
        };
        out["center"] = json!(self.center);
        out
    }

    /// The center and the extents of the bounds in the world, for a Transform with these ancestors.
    /// `address` is for the error if they are not finite.
    pub(super) fn bounds(&self, chain: &[Trs], address: u64) -> Result<[[f32; 3]; 2], Value> {
        let (_, rotation) = compose(chain, None);
        let (center, _) = compose(chain, Some(self.center));
        let scale = lossy_scale(chain, rotation);
        let bounds = self.place(center, rotation, scale);
        // A maximum would hide a scale that is none.
        let finite = |values: &[f32]| values.iter().all(|value| value.is_finite());
        if let Some(bounds) = bounds
            && finite(&scale)
            && finite(bounds.as_flattened())
        {
            return Ok(bounds);
        }
        let message = "the Transform gives the shape bounds that are not finite";
        let mut error = COLLIDER.invalid("collider_bounds", address, message);
        error["value"] = json!({
            "position": text(center),
            "rotation": text(rotation),
            "lossy_scale": text(scale),
        });
        Err(error)
    }

    /// The same with the scale that it has in the world. None if PhysX has no such rotation.
    fn place(
        &self,
        center: [f32; 3],
        rotation: [f32; 4],
        scale: [f32; 3],
    ) -> Option<[[f32; 3]; 2]> {
        let extents = match self.form {
            Form::Character { radius, height } => {
                let side = scale[2].abs().max(scale[0].abs());
                let (radius, length) = capsule(side * radius, (height * scale[1]).abs());
                // Unity does not turn it, nor ask PhysX.
                return Some([center, [radius, length * 0.5 + radius, radius]]);
            }
            Form::Box { size } => {
                let half = |axis: usize| (scale[axis] * size[axis] * 0.5f32).abs().max(MIN_EXTENT);
                turned_box(normalize(rotation)?, std::array::from_fn(half))
            }
            Form::Sphere { radius } => {
                normalize(rotation)?;
                let [x, y, z] = scale.map(f32::abs);
                [(x.max(y).max(z) * radius).abs().max(MIN_LENGTH); 3]
            }
            Form::Capsule {
                radius,
                height,
                axis,
            } => {
                let side = scale[(axis + 2) % 3].abs().max(scale[(axis + 1) % 3].abs());
                let (radius, length) = capsule(side * radius, (scale[axis] * height).abs());
                // That of PhysX is along x.
                let rotation = match axis {
                    1 => multiply(rotation, [0.0, -0.0, -FRAC_1_SQRT_2, FRAC_1_SQRT_2]),
                    2 => multiply(rotation, [0.0, FRAC_1_SQRT_2, 0.0, FRAC_1_SQRT_2]),
                    _ => rotation,
                };
                turned_capsule(normalize(rotation)?, radius, length * 0.5)
            }
        };
        // PhysX returns the corners, and Unity has the center and the extents from those.
        let low: [f32; 3] = std::array::from_fn(|axis| center[axis] - extents[axis]);
        let high: [f32; 3] = std::array::from_fn(|axis| center[axis] + extents[axis]);
        Some([
            std::array::from_fn(|axis| (low[axis] + high[axis]) * 0.5),
            std::array::from_fn(|axis| (high[axis] - low[axis]) * 0.5),
        ])
    }
}

/// The radius of a capsule and the length between the centers of its ends, from its radius and height
/// in the world.
fn capsule(radius: f32, height: f32) -> (f32, f32) {
    let length = height.max(MIN_LENGTH) - (radius + radius);
    (radius.max(MIN_LENGTH), length.max(MIN_LENGTH))
}

/// `Transform.lossyScale`: the diagonal of the scale and rotation of all ancestors, without the
/// rotation in the world.
fn lossy_scale(chain: &[Trs], [x, y, z, w]: [f32; 4]) -> [f32; 3] {
    let scaled = |place: &Trs| {
        let mut matrix = matrix(place.rotation);
        for (column, scale) in matrix.iter_mut().zip(place.scale) {
            *column = column.map(|value| value * scale);
        }
        matrix
    };
    let mut all = [[0.0; 3]; 3];
    for (at, place) in chain.iter().enumerate() {
        let [a, b, c] = scaled(place);
        all = match at {
            0 => [a, b, c],
            _ => all
                .map(|[x, y, z]| std::array::from_fn(|row| a[row] * x + (b[row] * y + c[row] * z))),
        };
    }
    let back = matrix([-x, -y, -z, w]);
    std::array::from_fn(|axis| {
        let part = |at: usize| back[at][axis] * all[axis][at];
        (part(2) + part(1)) + part(0)
    })
}

/// The columns of the matrix of a rotation.
fn matrix(rotation: [f32; 4]) -> [[f32; 3]; 3] {
    let mut matrix = columns(rotation);
    for (axis, column) in matrix.iter_mut().enumerate() {
        column[axis] += 1.0;
    }
    matrix
}

/// As PhysX does with the rotation of every pose. None if it has no length that is a number.
fn normalize([x, y, z, w]: [f32; 4]) -> Option<[f32; 4]> {
    let scale = 1.0 / ((w * w + z * z) + (x * x + y * y)).sqrt();
    (scale.is_finite() && scale > 0.0).then(|| [x, y, z, w].map(|value| value * scale))
}

fn turned_box([x, y, z, w]: [f32; 4], half: [f32; 3]) -> [f32; 3] {
    let [x2, y2, z2, w2] = [x, y, z, w].map(|value| value + value);
    let same = w * w2 - 1.0;
    let columns = [
        [x * x2 + same, y * x2 + w * z2, z * x2 - w * y2],
        [x * y2 - w * z2, y * y2 + same, z * y2 + w * x2],
        [x * z2 + w * y2, y * z2 - w * x2, z * z2 + same],
    ];
    std::array::from_fn(|row| {
        let part = |at: usize| (columns[at][row] * half[at]).abs();
        (part(0) + part(1)) + part(2)
    })
}

/// One along x, where `half` is that of the length between the centers of its ends.
fn turned_capsule([x, y, z, w]: [f32; 4], radius: f32, half: f32) -> [f32; 3] {
    let [x2, w2] = [x, w].map(|value| value + value);
    let axis = [w * w2 + x * x2 - 1.0, y * x2 + z * w2, z * x2 - y * w2];
    axis.map(|value: f32| value.abs() * half + radius)
}
