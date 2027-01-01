//! Finds where a class has the values of its static fields.

use super::value::invalid;
use super::{plausible_pointer, unity_pointer};
use crate::roots::MemoryAccess;
use crate::unity::USER_SPACE;
use serde_json::Value;

/// Where an `Il2CppClass` has the pointer to its static fields, as in the static
/// paths that the IL2CPP dumper gives for 64-bit targets.
pub(super) const STATIC_FIELDS: u64 = 0xb8;

const STAGE: &str = "managed_static_fields";
const CODE: &str = "InvalidManagedStatic";

/// The static storage of `class` itself, or `None` if the runtime has not made it.
pub(super) fn static_storage(root: &dyn MemoryAccess, class: u64) -> Result<Option<u64>, Value> {
    let storage = unity_pointer(root, class, STATIC_FIELDS, STAGE)?;
    if storage == 0 {
        return Ok(None);
    }
    if !plausible_pointer(storage) {
        let message = "the static storage is not at an aligned user-space address";
        return Err(invalid(STAGE, storage, CODE, message));
    }
    Ok(Some(storage))
}

/// Where the static field with this offset is. Static offsets count no object header.
pub(super) fn static_address(storage: u64, offset: i32) -> Result<u64, Value> {
    u64::try_from(offset)
        .ok()
        .and_then(|offset| storage.checked_add(offset))
        .filter(|address| USER_SPACE.contains(address))
        .ok_or_else(|| {
            let message =
                format!("the static offset {offset} does not lead to a user-space address");
            invalid("managed_static_address", storage, CODE, &message)
        })
}
