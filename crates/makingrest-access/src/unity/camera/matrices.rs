//! The matrices of a Camera: `Camera.worldToCameraMatrix`, `projectionMatrix` and
//! `nonJitteredProjectionMatrix`, as their getters would return them now.
//!
//! The native Camera has each of them, but only as it was when something last asked. So one that Unity
//! would make again is made here as Unity does, in the same order and precision:
//!
//! - The view matrix, unless one was set, is made by every call from the position and the rotation of
//!   the Transform. What is stored can be of an earlier frame.
//! - The projection matrix is made again if it is marked as outdated and was not set itself.
//! - The one without jitter is stored if it was set, and is the projection matrix otherwise.
//!
//! The virtual `Camera::AddToManager` ends with a jump to `InitializePreviousViewProjectionMatrix`,
//! which calls the two functions that make them. These are the same in both players, and so is what
//! they call. Nothing virtual leads to the matrix without jitter, nor to the formulas themselves. That
//! they are as here is only known because `Camera::CheckConsistency` is that of one of the players.

use super::super::native::Subject;
use super::super::{
    HierarchyPlace, MAX_TRANSFORM_DEPTH, TRS_SIZE, hierarchy_place, plausible_pointer, unity_bytes,
    unity_pointer,
};
use super::{
    ASPECT, CAMERA, Code, DEVICE_VIEW, FAR, FIELD_OF_VIEW, Invalid, MODE, NEAR, ORTHOGRAPHIC,
    ORTHOGRAPHIC_SIZE, STEREO, State, check_code, reset_function,
};
use crate::roots::MemoryAccess;
use serde_json::{Value, json};
use std::f32::consts::PI;
use std::ops::Range;

const ERROR: &str = "camera_matrix_error";
const LAYOUT: &str = "camera_matrix_layout";
pub(super) const STATE: &str = "camera_matrix_state";
const TRANSFORM: &str = "camera_transform";

/// Four columns of four numbers, as Unity stores them.
type Matrix = [f32; 16];
const MATRIX_SIZE: u64 = 64;

/// Where a native Camera has what its projection matrix is made of if it is physical: the focal length,
/// the sensor size and the lens shift, which are two numbers (f32) each, and the gate fit (i32).
const FOCAL_LENGTH: u64 = 0x40;
const SENSOR: u64 = 0x58;
const LENS_SHIFT: u64 = 0x60;
const GATE_FIT: u64 = 0x68;
/// Where it has the matrices, and the bytes that say whether the projection matrix is outdated and
/// whether the view matrix is that of the Transform.
const VIEW: u64 = 0x70;
const PROJECTION: u64 = 0xb0;
const OUTDATED: u64 = 0x500;
const IMPLICIT_VIEW: u64 = 0x502;
const NON_JITTERED: u64 = 0x748;
/// Where 6000.0.85f2 and 6000.3.31f1 say whether the matrix without jitter was set.
const HAS_NON_JITTERED: [u64; 2] = [0x545, 0x546];
/// All of that.
pub(super) const FIELDS: Range<u64> = FOCAL_LENGTH..NON_JITTERED + MATRIX_SIZE;

/// Where the virtual table has `Camera::AddToManager`, and its end: add rsp, 0x30; pop rbx; jmp.
const ADD_TO_MANAGER: u64 = 0xf0;
const ADD_TO_MANAGER_END: (u64, &[u8]) = (0x9c, b"\x48\x83\xc4\x30\x5b\xe9");
/// `Camera::InitializePreviousViewProjectionMatrix`, and where it calls the other two.
const CALLS_PROJECTION: u64 = 0x34;
const CALLS_VIEW: u64 = 0x8c;
#[rustfmt::skip]
const INITIALIZE: Code = &[
    (0x34, b"\xe8"),
    (0x7c, b"\x80\xbb\x02\x05\x00\x00\x00\x74\x0c\x48\x8d\x53\x70\x48\x8b\xcb\xe8"),
    (0x9a, b"\x0f\x10\x53\x70"),
];
/// `Camera::GetProjectionMatrix`
#[rustfmt::skip]
const GET_PROJECTION: Code = &[
    (0x0, b"\x48\x8b\xc4\x53\x48\x83\xec\x70\x80\xb9\x00\x05\x00\x00\x00\x48\x8b\xd9\x0f\x84\
          \x5f\x01\x00\x00\x83\xb9\x04\x05\x00\x00\x01\x48\x89\x78\x10\x0f\x29\x70\xe8\x0f\
          \x29\x78\xd8\x44\x0f\x29\x40\xc8\x0f\x85\xa2\x00\x00\x00\x80\xb9\x13\x05\x00\x00\
          \x00\xf3\x0f\x10\xb9\x58\x04\x00\x00\xf3\x44\x0f\x10\x81\x54\x04\x00\x00\xf3\x0f\
          \x10\xb1\xe0\x04\x00\x00\x75\x26\xe8"),
    (0x5d, b"\x41\x0f\x28\xd8\xf3\x0f\x11\x7c\x24\x20\x0f\x28\xd6\x48\x8d\x8b\xb0\x00\x00\x00\
          \x0f\x28\xc8\xe8"),
    (0x79, b"\xe9\xcd\x00\x00\x00\xf3\x0f\x10\x89\x50\x04\x00\x00\xf3\x0f\x59\xb1\x50\x04\x00\
          \x00\xf3\x0f\x10\x99\x50\x04\x00\x00\xf3\x0f\x10\x81\x50\x04\x00\x00\x0f\x57\x0d"),
    (0xa5, b"\x0f\x28\xd6\xf3\x0f\x59\x89\xe0\x04\x00\x00\x48\x81\xc1\xb0\x00\x00\x00\x0f\x57\
          \x1d"),
    (0xbe, b"\xf3\x0f\x11\x7c\x24\x30\xf3\x44\x0f\x11\x44\x24\x28\xf3\x0f\x11\x44\x24\x20\xe8"),
    (0xd6, b"\xeb\x73\x83\xb9\x04\x05\x00\x00\x02\x75\x6a\xf3\x0f\x10\x41\x60\x4c\x8d\x41\x58\
          \xf3\x0f\x10\x49\x64\x4c\x8d\x8c\x24\x80\x00\x00\x00\x8b\x43\x68\x48\x81\xc1\xb0\
          \x00\x00\x00\x89\x44\x24\x38\xf3\x0f\x11\x84\x24\x80\x00\x00\x00\xf3\x0f\x10\x83\
          \xe0\x04\x00\x00\xf3\x0f\x11\x44\x24\x30\xf3\x0f\x10\x83\x54\x04\x00\x00\xf3\x0f\
          \x11\x8c\x24\x84\x00\x00\x00\xf3\x0f\x10\x8b\x58\x04\x00\x00\xf3\x0f\x11\x4c\x24\
          \x28\xf3\x0f\x10\x4b\x40\xf3\x0f\x11\x44\x24\x20\xe8"),
    (0x14b, b"\x44\x0f\x28\x44\x24\x40\x48\x8d\x83\xb0\x00\x00\x00\x0f\x28\x7c\x24\x50\x0f\x28\
          \x74\x24\x60\x48\x8b\xbc\x24\x88\x00\x00\x00\xc6\x83\x00\x05\x00\x00\x00\x48\x83\
          \xc4\x70\x5b\xc3\x48\x8d\x81\xb0\x00\x00\x00\x48\x83\xc4\x70\x5b\xc3"),
];
/// `Camera::GetImplicitWorldToCameraMatrix`
#[rustfmt::skip]
const GET_IMPLICIT_VIEW: Code = &[
    (0x72, b"\x48\x8b\x41\x20\x48\x8b\x50\x30\x48\x8b\x48\x20\x48\xc1\xe2\x04\x48\x03\x50\x20\
          \x48\x3b\xca\x74\x2c\x44\x8b\x05"),
    (0xa0, b"\x8b\x01\x41\x2b\xc1\x41\x3b\xc0\x0f\x82"),
    (0xae, b"\x48\x83\xc1\x10\x48\x3b\xca\x75\xe9\x48\x8b\xf5\x48\x8b\x7e\x28\x48\x39\x2f\x74\
          \x29"),
    (0xe6, b"\x48\x89\x2f\x89\x6f\x08\x0f\x10\x46\x28\x48\x8d\x54\x24\x20\x48\x8d\x4c\x24\x70\
          \x0f\x29\x44\x24\x20\xe8"),
];
/// What else `Camera::Reset` sets: the focal length to 50, the gate fit, the sensor size to 36 and 24,
/// and the lens shift to 0.
const RESET_LENS: Code = &[
    (0x25, b"\xc7\x41\x10\x00\x00\x48\x42"),
    (0x6e, b"\x89\x4a\x38"),
    (
        0x7c,
        b"\xc7\x42\x28\x00\x00\x10\x42\x48\xc7\x42\x2c\x00\x00\xc0\x41\x44\x89\x42\x34",
    ),
];

/// Adds the matrices to the `camera` of the one at `native`, whose code is that of `version`, or a
/// `camera_matrix_error`. `fields` are its [`FIELDS`]. A matrix that is not certain is left out, and
/// the error is that of the first, with its name as `property`.
pub(super) fn add(
    root: &dyn MemoryAccess,
    native: u64,
    version: usize,
    fields: Result<&State, Value>,
    out: &mut Value,
) {
    let fields = match fields.and_then(|fields| check_layout(root, native).map(|()| fields)) {
        Ok(fields) => fields,
        Err(error) => {
            out[ERROR] = error;
            return;
        }
    };
    let invalid = |invalid: Invalid| invalid.error(native, STATE);
    let projection = projection(fields, native);
    let non_jittered = match fields.flag(HAS_NON_JITTERED[version]) {
        Ok(true) => stored(fields, NON_JITTERED).map_err(invalid),
        Ok(false) => projection.clone(),
        Err(error) => Err(invalid(error)),
    };
    for (name, matrix) in [
        ("world_to_camera", view(root, fields, native)),
        ("projection", projection),
        ("non_jittered_projection", non_jittered),
    ] {
        match matrix {
            Ok(matrix) => {
                out["camera"]["matrix_order"] = json!("column_major");
                out["camera"][name] = json!(matrix);
            }
            Err(_) if out.get(ERROR).is_some() => {}
            Err(mut error) => {
                error["property"] = json!(name);
                out[ERROR] = error;
            }
        }
    }
}

/// Fails unless the functions that make the matrices are those that are known.
fn check_layout(root: &dyn MemoryAccess, native: u64) -> Result<(), Value> {
    check_code(
        root,
        reset_function(root, native, LAYOUT)?,
        &[RESET_LENS],
        LAYOUT,
    )?;
    let add = CAMERA.virtual_method(root, native, ADD_TO_MANAGER, LAYOUT)?;
    let (end, code) = ADD_TO_MANAGER_END;
    let initialize = CAMERA.relative(root, add + end, code, &[], LAYOUT)?;
    check_code(root, initialize, &[INITIALIZE], LAYOUT)?;
    for (call, code) in [
        (CALLS_PROJECTION, GET_PROJECTION),
        (CALLS_VIEW, GET_IMPLICIT_VIEW),
    ] {
        let function = CAMERA.relative(root, initialize + call, b"\xe8", &[], LAYOUT)?;
        check_code(root, function, &[code], LAYOUT)?;
    }
    Ok(())
}

/// The matrix at `offset` as it is.
fn stored(fields: &State, offset: u64) -> Result<Matrix, Invalid> {
    let matrix = std::array::from_fn(|at| fields.float(offset + at as u64 * 4));
    finite(matrix, offset, "the matrix has a number that is not finite")
}

/// Fails at the first number that is not finite. `offset` is where Unity has the matrix.
fn finite(matrix: Matrix, offset: u64, message: &'static str) -> Result<Matrix, Invalid> {
    match matrix.iter().position(|number| !number.is_finite()) {
        None => Ok(matrix),
        Some(at) => Err(Invalid {
            offset: offset + at as u64 * 4,
            value: json!(matrix[at].to_string()),
            message,
        }),
    }
}

fn projection(fields: &State, native: u64) -> Result<Matrix, Value> {
    let invalid = |invalid: Invalid| invalid.error(native, STATE);
    let outdated = fields.flag(OUTDATED).map_err(invalid)?;
    let mode = fields.mode().map(|_| fields.word(MODE));
    // Unity only looks at the mode if the matrix is outdated, and keeps one that was set even then.
    if !outdated || mode.map_err(invalid)? == 0 {
        return stored(fields, PROJECTION).map_err(invalid);
    }
    let [aspect, near, far] = [ASPECT, NEAR, FAR].map(|offset| fields.float(offset));
    let matrix = if fields.word(MODE) == 2 {
        physical(fields, aspect, near, far)
    } else if fields.flag(ORTHOGRAPHIC).map_err(invalid)? {
        orthographic(fields.float(ORTHOGRAPHIC_SIZE), aspect, near, far)
    } else if DEVICE_VIEW.contains(&fields.word(STEREO)) {
        let message = "the projection matrix is outdated, and Unity can make it from the field of \
                       view of a stereo device";
        let mut error = CAMERA.unsupported(STATE, native + STEREO, message);
        error["value"] = json!(fields.word(STEREO));
        return Err(error);
    } else {
        perspective(fields.float(FIELD_OF_VIEW), aspect, near, far)
    };
    let message = "Unity would make a matrix with a number that is not finite";
    finite(matrix, PROJECTION, message).map_err(invalid)
}

/// `Matrix4x4f::SetPerspective`, with the vertical field of view in degrees.
fn perspective(field_of_view: f32, aspect: f32, near: f32, far: f32) -> Matrix {
    let half = field_of_view * 0.5 / 360.0;
    let half = f64::from((half + half) * PI);
    let cotangent = half.cos() as f32 / half.sin() as f32;
    let mut matrix = [0.0; 16];
    matrix[0] = cotangent / aspect;
    matrix[5] = cotangent;
    matrix[10] = (near + far) / (near - far);
    matrix[11] = -1.0;
    matrix[14] = (near + near) * far / (near - far);
    matrix
}

/// `Matrix4x4f::SetOrtho`, with half the height of the view.
fn orthographic(size: f32, aspect: f32, near: f32, far: f32) -> Matrix {
    let (left, right) = (-size * aspect, size * aspect);
    let (bottom, top) = (-size, size);
    let mut matrix = [0.0; 16];
    matrix[0] = 2.0 / (right - left);
    matrix[5] = 2.0 / (top - bottom);
    matrix[10] = -2.0 / (far - near);
    matrix[12] = -(left + right) / (right - left);
    matrix[13] = -(bottom + top) / (top - bottom);
    matrix[14] = -(near + far) / (far - near);
    matrix[15] = 1.0;
    matrix
}

/// The matrix of a sensor behind a lens. The gate fit says which side of the sensor is kept if it has
/// another aspect than the Camera: 1 is the vertical, 2 the horizontal, 3 the one that fills the view
/// and 4 the one that shows all of the sensor. Otherwise the view has the aspect of the sensor.
fn physical(fields: &State, aspect: f32, near: f32, far: f32) -> Matrix {
    let pair = |offset| [offset, offset + 4].map(|offset| fields.float(offset));
    let [width, height] = pair(SENSOR);
    let [mut shift_x, mut shift_y] = pair(LENS_SHIFT);
    let ratio = aspect * height / width;
    let fit = match fields.word(GATE_FIT) {
        3 if ratio < 1.0 => 1,
        3 if ratio > 1.0 => 2,
        4 if ratio > 1.0 => 1,
        4 if ratio < 1.0 => 2,
        fit => fit,
    };
    let (aspect, height) = match fit {
        1 if ratio != 1.0 => {
            shift_x *= 1.0 / ratio;
            (aspect, height)
        }
        2 if ratio != 1.0 => {
            shift_y *= ratio;
            (aspect, width / aspect)
        }
        _ => (width / height, height),
    };
    /// Twice the degrees of a radian, as Unity has it.
    const DEGREES: f32 = f32::from_bits(0x42e5_2ee1);
    let half = f64::from(height * 0.5 / fields.float(FOCAL_LENGTH)).atan() as f32;
    let mut matrix = perspective(half * DEGREES, aspect, near, far);
    matrix[8] = 2.0 * shift_x;
    matrix[9] = 2.0 * shift_y;
    matrix
}

fn view(root: &dyn MemoryAccess, fields: &State, native: u64) -> Result<Matrix, Value> {
    let invalid = |invalid: Invalid| invalid.error(native, STATE);
    if !fields.flag(IMPLICIT_VIEW).map_err(invalid)? {
        return stored(fields, VIEW).map_err(invalid);
    }
    let place = transform(root, &CAMERA, TRANSFORM, native)?;
    let (position, rotation) = global_place(root, &CAMERA, TRANSFORM, &place)?;
    let message = "the Transform gives a matrix with a number that is not finite";
    finite(look(position, rotation), VIEW, message).map_err(invalid)
}

/// The Transform of the GameObject of the component at `native`, which is its first component.
pub(in crate::unity) fn transform(
    root: &dyn MemoryAccess,
    subject: &Subject,
    stage: &'static str,
    native: u64,
) -> Result<HierarchyPlace, Value> {
    let pointer = |address: u64, offset: u64| {
        let found = unity_pointer(root, address, offset, stage)?;
        if plausible_pointer(found) {
            return Ok(found);
        }
        let message = "the pointer is not an aligned user-space address";
        Err(subject.invalid(stage, address + offset, message))
    };
    let object = pointer(native, 0x20)?;
    if unity_bytes(root, object, 0x30, 4, stage)? == [0; 4] {
        let message = "the GameObject has no component";
        return Err(subject.invalid(stage, object + 0x30, message));
    }
    hierarchy_place(root, pointer(pointer(object, 0x20)?, 8)?)
}

/// Where a Transform is in its parent. The rotation is x, y, z and w.
pub(in crate::unity) struct Trs {
    pub(in crate::unity) position: [f32; 3],
    pub(in crate::unity) rotation: [f32; 4],
    pub(in crate::unity) scale: [f32; 3],
}

/// The position and the rotation (x, y, z, w) of a Transform in the world.
fn global_place(
    root: &dyn MemoryAccess,
    subject: &Subject,
    stage: &'static str,
    place: &HierarchyPlace,
) -> Result<([f32; 3], [f32; 4]), Value> {
    Ok(compose(
        &transform_chain(root, subject, stage, place)?,
        None,
    ))
}

/// A Transform and all its ancestors, up to the root.
pub(in crate::unity) fn transform_chain(
    root: &dyn MemoryAccess,
    subject: &Subject,
    stage: &'static str,
    place: &HierarchyPlace,
) -> Result<Vec<Trs>, Value> {
    let local = |index: i32| {
        let at = index as u64 * TRS_SIZE as u64;
        let bytes = unity_bytes(root, place.transforms, at, TRS_SIZE, stage)?;
        let float = |at: usize| f32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        Ok::<_, Value>(Trs {
            position: [0x0, 0x4, 0x8].map(float),
            rotation: [0x10, 0x14, 0x18, 0x1c].map(float),
            scale: [0x20, 0x24, 0x28].map(float),
        })
    };
    let mut chain = vec![local(place.index)?];
    let mut index = place.index;
    for _ in 0..MAX_TRANSFORM_DEPTH {
        let at = index as u64 * 4;
        let parent = unity_bytes(root, place.parents, at, 4, stage)?;
        index = i32::from_le_bytes(parent.try_into().unwrap());
        if index == -1 {
            return Ok(chain);
        }
        if !(0..place.count).contains(&index) {
            let message = "the hierarchy has no Transform with the index of the parent";
            let mut error = subject.invalid(stage, place.parents + at, message);
            error["value"] = json!(index);
            return Err(error);
        }
        chain.push(local(index)?);
    }
    let message = "the Transform has too many ancestors";
    Err(subject.invalid(stage, place.native, message))
}

/// The position and the rotation in the world of the first of the chain, as
/// `CalculateGlobalPositionAndRotation` has them, or the position of this point of it, as
/// `TransformPoint` does. A mirrored ancestor also mirrors the rotation, but no other scale changes it.
pub(in crate::unity) fn compose(chain: &[Trs], point: Option<[f32; 3]>) -> ([f32; 3], [f32; 4]) {
    let moved = |place: &Trs, point: [f32; 3]| {
        let scaled = std::array::from_fn(|axis| place.scale[axis] * point[axis]);
        let turned = rotate(place.rotation, scaled);
        std::array::from_fn(|axis| turned[axis] + place.position[axis])
    };
    let first = &chain[0];
    let mut position = point.map_or(first.position, |point| moved(first, point));
    let mut rotation = first.rotation;
    for place in &chain[1..] {
        position = moved(place, position);
        let [x, y, z] = place.scale.map(f32::is_sign_negative);
        for (axis, mirrored) in [y != z, x != z, x != y].into_iter().enumerate() {
            if mirrored {
                rotation[axis] = -rotation[axis];
            }
        }
        rotation = multiply(place.rotation, rotation);
    }
    (position, rotation)
}

/// The columns of the matrix of a rotation, less that of none.
pub(in crate::unity) fn columns([x, y, z, w]: [f32; 4]) -> [[f32; 3]; 3] {
    let (x2, y2, z2) = (x + x, y + y, z + z);
    [
        [-y2 * y - z2 * z, y2 * x + z2 * w, z2 * x - y2 * w],
        [x2 * y - z2 * w, -z2 * z - x2 * x, z2 * y + x2 * w],
        [y2 * w + x2 * z, y2 * z - x2 * w, -y2 * y - x2 * x],
    ]
}

/// The order of the sums here and in [`multiply`] is that of Unity, as it changes the last bits.
fn rotate(rotation: [f32; 4], [x, y, z]: [f32; 3]) -> [f32; 3] {
    let [a, b, c] = columns(rotation);
    let point = [x, y, z];
    std::array::from_fn(|row| (a[row] * x + point[row]) + (b[row] * y + c[row] * z))
}

/// The rotation `b` in one that is turned by `a`.
pub(in crate::unity) fn multiply(
    [ax, ay, az, aw]: [f32; 4],
    [bx, by, bz, bw]: [f32; 4],
) -> [f32; 4] {
    [
        -(((by * az - bz * ay) - aw * bx) - ax * bw),
        -(((bz * ax - bx * az) - aw * by) - ay * bw),
        -(((bx * ay - bz * aw) - az * bw) - ax * by),
        ((bw * aw - bx * ax) - az * bz) - ay * by,
    ]
}

/// The inverse of a place without scale, with the z axis turned around: a Camera looks along -z.
fn look([a, b, c]: [f32; 3], [x, y, z, w]: [f32; 4]) -> Matrix {
    let (x2, y2, z2) = (x * 2.0, y * 2.0, z * 2.0);
    let rows = [
        [1.0 - y2 * y - z2 * z, x2 * y + w * z2, x2 * z - w * y2],
        [x2 * y - w * z2, 1.0 - x2 * x - z2 * z, y2 * z + w * x2],
        [x2 * z + w * y2, y2 * z - w * x2, 1.0 - x2 * x - y2 * y],
    ];
    let mut matrix = [0.0; 16];
    for (at, (row, sign)) in rows.iter().zip([1.0, 1.0, -1.0]).enumerate() {
        for axis in 0..3 {
            matrix[axis * 4 + at] = sign * row[axis];
        }
        matrix[12 + at] = -sign * (row[0] * a + row[1] * b + row[2] * c);
    }
    matrix[15] = 1.0;
    matrix
}
