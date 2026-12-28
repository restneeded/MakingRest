//! Reads the bytes of a visual role that is at one address and has a fixed size.

use crate::roots::{MemoryAccess, resolve_address, resolve_pointer_path};
use makingrest_bindb::visual::{Location, ReadyRole};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::Serialize;

const POINTER_SIZE: usize = 8;

/// The bytes a role had when it was read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvaluatedRole {
    pub role: &'static str,
    /// The virtual address the bytes were read from.
    pub address: u64,
    pub ty: String,
    /// As many bytes as `ty` has, undecoded.
    pub bytes: Vec<u8>,
}

/// Resolves a role that is an address or a pointer path, and reads exactly the bytes of its
/// type. Any other location or type is refused before the target is read, and so is a read
/// that is larger than the root allows.
pub fn evaluate_role(root: &dyn MemoryAccess, ready: &ReadyRole) -> WbResult<EvaluatedRole> {
    let hops = match &ready.location {
        Location::Address { .. } => false,
        Location::PointerPath { path } => !path.offsets.is_empty(),
        _ => {
            return Err(unsupported_location(
                ready,
                "at one address",
                "evaluate only roles located by an address or a pointer path",
            ));
        }
    };
    read_fixed(root, ready, hops, || match &ready.location {
        Location::PointerPath { path } => resolve_pointer_path(root, path),
        Location::Address { address } => resolve_address(root, address),
        _ => unreachable!("other locations are refused above"),
    })
}

/// Reads exactly the bytes of a role that is at an offset in the entity at `entity_base`. Any
/// other location or type is refused before the target is read, and so is a read that is larger
/// than the root allows.
pub fn evaluate_entity_role(
    root: &dyn MemoryAccess,
    entity_base: u64,
    role: &ReadyRole,
) -> WbResult<EvaluatedRole> {
    if entity_base == 0 {
        return Err(TypedFailure::invalid_argument(
            "the entity base is null",
            "pass the address of a live entity",
        ));
    }
    let Location::Offset { offset } = &role.location else {
        return Err(unsupported_location(
            role,
            "at an offset in an entity",
            "evaluate only roles located by an offset",
        ));
    };
    let address = entity_base.checked_add(*offset).ok_or_else(|| {
        TypedFailure::invalid_argument(
            format!(
                "role {} is past the end of the address space: 0x{entity_base:x} + 0x{offset:x}",
                role.role
            ),
            "check the entity base and the offset of the role",
        )
    })?;
    read_fixed(root, role, false, || Ok(address))
}

fn unsupported_location(ready: &ReadyRole, wanted: &str, hint: &str) -> TypedFailure {
    TypedFailure::unsupported(
        format!("role {} is not {wanted}: {}", ready.role, ready.location),
        hint,
    )
}

/// Reads the bytes of a role's type at `address`, which is resolved only after the type and
/// the size of the read are accepted. `hops` says that resolving it reads pointers.
fn read_fixed(
    root: &dyn MemoryAccess,
    ready: &ReadyRole,
    hops: bool,
    address: impl FnOnce() -> WbResult<u64>,
) -> WbResult<EvaluatedRole> {
    let ty = ready.ty.as_deref().unwrap_or("none");
    let len = fixed_len(ty).ok_or_else(|| {
        TypedFailure::unsupported(
            format!("role {} has no fixed size: its type is {ty}", ready.role),
            "use a number, bool, ptr, or an f32 or f64 array of 2, 3 or 16",
        )
    })?;
    // Following a path reads pointers, which can be larger than the value.
    let largest = if hops { len.max(POINTER_SIZE) } else { len };
    let limit = root.max_read();
    if largest > limit {
        return Err(TypedFailure::invalid_argument(
            format!(
                "role {} needs a read of {largest} bytes, but this root reads at most {limit}",
                ready.role
            ),
            "use a root that allows larger reads",
        ));
    }
    let address = address()?;
    Ok(EvaluatedRole {
        role: ready.role,
        address,
        ty: ty.into(),
        bytes: root.read_exact(address, len)?,
    })
}

/// The size of a type that always has the same one.
fn fixed_len(ty: &str) -> Option<usize> {
    Some(match ty {
        "bool" | "u8" | "i8" => 1,
        "u16" | "i16" => 2,
        "u32" | "i32" | "f32" => 4,
        "u64" | "i64" | "f64" => 8,
        "ptr" => POINTER_SIZE,
        "f32[2]" => 8,
        "f32[3]" => 12,
        "f32[16]" => 64,
        "f64[2]" => 16,
        "f64[3]" => 24,
        "f64[16]" => 128,
        _ => return None,
    })
}
