//! Whether a component is a Behaviour, and its own enabled state if it is.
//!
//! Only a Behaviour has the state where it is read here: a Transform has its hierarchy pointer
//! there, and a Renderer or a Collider keeps its state elsewhere. Nothing that is known of a native
//! component alone says what it is in every build, but the class of its managed object does.

use super::{
    USER_SPACE, invalid_class, plausible_pointer, read_pages, staged_error, unity_bytes,
    unity_pointer,
};
use crate::roots::MemoryAccess;
use serde_json::{Value, json};
use std::collections::HashSet;

/// Where a native Behaviour has whether it is enabled (u8). It is what `Behaviour::GetEnabled` reads
/// in the Windows x64 players of Unity 6000.0 and 6000.3. The byte after it is another state.
pub(super) const ENABLED: u64 = 0x28;
/// The most classes that are looked at, from that of the object up.
const MAX_CLASSES: usize = 64;

const PARENT_STAGE: &str = "behaviour_class";

/// Adds whether the native component at `native` is `enabled` if `class`, that of its managed
/// object, is a Behaviour. If that or the state cannot be told, adds an `enabled_error`.
pub(super) fn add_enabled(
    root: &dyn MemoryAccess,
    native: u64,
    class: Result<u64, Value>,
    out: &mut Value,
) {
    let state = class.and_then(|class| {
        if find_base(root, class, "Behaviour", PARENT_STAGE)?.is_none() {
            return Ok(None);
        }
        // The one Behaviour with a `GetEnabled` of its own, which is always true. It is sealed.
        if class_is(root, class, "CompositeCollider2D", PARENT_STAGE)? {
            return Ok(Some(true));
        }
        enabled(root, native).map(Some)
    });
    match state {
        Ok(Some(enabled)) => out["enabled"] = json!(enabled),
        Ok(None) => {}
        Err(error) => out["enabled_error"] = error,
    }
}

/// Whether the native Behaviour at `native` is enabled.
pub(super) fn enabled(root: &dyn MemoryAccess, native: u64) -> Result<bool, Value> {
    const STAGE: &str = "behaviour_enabled";
    match unity_bytes(root, native, ENABLED, 1, STAGE)?[0] {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(json!({
            "stage": STAGE,
            "address": format!("0x{:x}", native + ENABLED),
            "value": other,
            "error": {"code": "InvalidUnityBehaviour", "message": "an enabled state is 0 or 1"},
        })),
    }
}

/// The class called `name` in `UnityEngine` that the IL2CPP class at `class` is or inherits from.
pub(super) fn find_base(
    root: &dyn MemoryAccess,
    class: u64,
    name: &str,
    stage: &'static str,
) -> Result<Option<u64>, Value> {
    Ok(first_base(root, class, &[name], stage)?.map(|(_, class)| class))
}

/// The first class that has one of these names in `UnityEngine`, from the IL2CPP class at `class`
/// up, and that name.
pub(super) fn first_base<'a>(
    root: &dyn MemoryAccess,
    mut class: u64,
    names: &[&'a str],
    stage: &'static str,
) -> Result<Option<(&'a str, u64)>, Value> {
    let mut visited = HashSet::new();
    while class != 0 {
        let problem = if !plausible_pointer(class) {
            "the parent class pointer is not an aligned user-space address"
        } else if visited.contains(&class) {
            "the parent classes are a cycle"
        } else if visited.len() == MAX_CLASSES {
            "the class has too many parents"
        } else {
            ""
        };
        if !problem.is_empty() {
            return Err(invalid_class(stage, class, problem));
        }
        visited.insert(class);
        for name in names {
            if class_is(root, class, name, stage)? {
                return Ok(Some((name, class)));
            }
        }
        class = unity_pointer(root, class, 0x58, stage)?;
    }
    Ok(None)
}

/// Whether the IL2CPP class at `class` is the one of this name in `UnityEngine`.
fn class_is(
    root: &dyn MemoryAccess,
    class: u64,
    name: &str,
    stage: &'static str,
) -> Result<bool, Value> {
    Ok(text_is(root, class, 0x10, name, stage)?
        && text_is(root, class, 0x18, "UnityEngine", stage)?)
}

/// Whether the string that a class points to at `offset` is `wanted`. Any other bytes are only
/// different, as the name of an obfuscated class can be long or no valid text.
fn text_is(
    root: &dyn MemoryAccess,
    class: u64,
    offset: u64,
    wanted: &str,
    stage: &'static str,
) -> Result<bool, Value> {
    let address = unity_pointer(root, class, offset, stage)?;
    if !USER_SPACE.contains(&address) {
        let message = "the string pointer is not a user-space address";
        return Err(invalid_class(stage, address, message));
    }
    let wanted = [wanted.as_bytes(), &[0]].concat();
    let (bytes, error) = read_pages(root, address, wanted.len());
    match error {
        // What was read before the failure can already be different.
        Some(error) if wanted.starts_with(&bytes) => Err(staged_error(stage, address, error)),
        _ => Ok(bytes == wanted),
    }
}
