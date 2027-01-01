//! Whether a native Renderer is enabled and visible, as `Renderer.enabled` and `Renderer.isVisible`
//! say.
//!
//! Neither follows from the state of its GameObject, and a Renderer is no Behaviour. Where it keeps
//! the two depends on the version of Unity. Its own code tells which one that is: the getter of the
//! enabled state is virtual, and has the offset of that state in its one instruction.

use super::behaviour::find_base;
use super::managed::cached_pointer_offset;
use super::{
    USER_SPACE, active_error, managed_handle, managed_object, plausible_pointer, unity_bytes,
    unity_pointer,
};
use crate::roots::MemoryAccess;
use serde_json::{Value, json};

/// Where the virtual table of a Renderer has `Renderer::GetEnabled`. No native class overrides it.
const GET_ENABLED: u64 = 0xc8;
/// Where a Renderer has its state bits (u32), and the one that `Renderer::RendererBecameVisible`
/// sets and `Renderer::RendererBecameInvisible` clears.
const STATE: u64 = 0x118;
const BECAME_VISIBLE: u32 = 1 << 12;
/// Where it has the bits (u8) some of which make it visible whatever that bit is.
const MODE: u64 = 0x11c;

/// Where the rest is in one version, from the code of the Windows x64 players that are named, with
/// the symbols of the same build. `GetEnabled` reads `enabled`, and
/// `Renderer_Get_Custom_PropIsVisible` the others.
struct Layout {
    /// Whether it is enabled (u8).
    enabled: u32,
    /// The index (i32) of its node in the renderer scene, -1 if it is not in there.
    node: u64,
    /// The bits of `MODE` that are enough to be visible.
    always_visible: u8,
}

const LAYOUTS: [Layout; 2] = [
    // 6000.0.85f2
    Layout {
        enabled: 0x1a8,
        node: 0x188,
        always_visible: 3,
    },
    // 6000.3.31f1
    Layout {
        enabled: 0x1bc,
        node: 0x198,
        always_visible: 6,
    },
];

/// Whether the IL2CPP class at `class` is or inherits from `UnityEngine.Renderer`.
pub(super) fn is_renderer(root: &dyn MemoryAccess, class: u64) -> Result<bool, Value> {
    Ok(find_base(root, class, "Renderer", "renderer_class")?.is_some())
}

/// Adds the `renderer` state of the managed Renderer at `object`, whose class is at `class`, or the
/// `renderer_error` that keeps it unknown. `listed` is the native component that led to the object,
/// if one did.
pub(super) fn add_flags(
    root: &dyn MemoryAccess,
    object: u64,
    class: u64,
    listed: Option<u64>,
    out: &mut Value,
) {
    match native_renderer(root, object, class, listed).and_then(|native| flags(root, native)) {
        Ok(flags) => out["renderer"] = flags,
        Err(error) => out["renderer_error"] = error,
    }
}

/// The native object of a managed Renderer. Both have to lead to each other, as what is at the
/// address of a destroyed one can be another by now.
fn native_renderer(
    root: &dyn MemoryAccess,
    object: u64,
    class: u64,
    listed: Option<u64>,
) -> Result<u64, Value> {
    const STAGE: &str = "renderer_native";
    let Some(base) = find_base(root, class, "Object", "renderer_class")? else {
        let message = "the class does not inherit UnityEngine.Object";
        return Err(invalid("renderer_class", class, message));
    };
    let at = object.saturating_add(cached_pointer_offset(root, base)?);
    let native = unity_pointer(root, at, 0, STAGE)?;
    if native == 0 {
        let message = "the native Renderer is destroyed or not made yet".into();
        return Err(active_error(STAGE, at, "NullUnityRenderer", message));
    }
    if !plausible_pointer(native) {
        let message = "the native pointer is not an aligned user-space address";
        return Err(invalid(STAGE, at, message));
    }
    let linked = match listed {
        Some(listed) => listed == native,
        None => managed_object(root, managed_handle(root, native)?)? == Some(object),
    };
    if !linked {
        let message = "the native object belongs to another managed object";
        return Err(invalid(STAGE, native, message));
    }
    Ok(native)
}

fn flags(root: &dyn MemoryAccess, native: u64) -> Result<Value, Value> {
    const ENABLED_STAGE: &str = "renderer_enabled";
    const VISIBLE_STAGE: &str = "renderer_visible";
    let layout = layout(root, native)?;
    let enabled = u64::from(layout.enabled);
    let state = unity_bytes(root, native, enabled, 1, ENABLED_STAGE)?[0];
    if state > 1 {
        let message = "an enabled state is 0 or 1";
        let mut error = invalid(ENABLED_STAGE, native + enabled, message);
        error["value"] = json!(state);
        return Err(error);
    }
    let bits = unity_bytes(root, native, STATE, 4, VISIBLE_STAGE)?;
    let bits = u32::from_le_bytes(bits.try_into().unwrap());
    let mode = unity_bytes(root, native, MODE, 1, VISIBLE_STAGE)?[0];
    let node = unity_bytes(root, native, layout.node, 4, VISIBLE_STAGE)?;
    let node = i32::from_le_bytes(node.try_into().unwrap());
    if node < -1 {
        let message = "the index of a renderer node is -1 or more";
        let mut error = invalid(VISIBLE_STAGE, native + layout.node, message);
        error["value"] = json!(node);
        return Err(error);
    }
    let shown = mode & layout.always_visible != 0 || bits & BECAME_VISIBLE != 0;
    Ok(json!({"enabled": state == 1, "visible": node != -1 && shown}))
}

/// The layout whose enabled state the `GetEnabled` of the native object reads.
fn layout(root: &dyn MemoryAccess, native: u64) -> Result<&'static Layout, Value> {
    const STAGE: &str = "renderer_layout";
    let table = unity_pointer(root, native, 0, STAGE)?;
    if !plausible_pointer(table) {
        let message = "the virtual table is not at an aligned user-space address";
        return Err(invalid(STAGE, native, message));
    }
    let getter = unity_pointer(root, table, GET_ENABLED, STAGE)?;
    if !USER_SPACE.contains(&getter) {
        let message = "the getter of the enabled state is not at a user-space address";
        return Err(invalid(STAGE, table + GET_ENABLED, message));
    }
    let code = unity_bytes(root, getter, 0, 8, STAGE)?;
    // movzx eax, byte ptr [rcx + offset]; ret
    let known = LAYOUTS.iter().find(|layout| {
        let [a, b, c, d] = layout.enabled.to_le_bytes();
        code == [0x0f, 0xb6, 0x81, a, b, c, d, 0xc3]
    });
    known.ok_or_else(|| {
        let message = "the native object is no Renderer of a known version of Unity".into();
        active_error(STAGE, getter, "UnsupportedUnityRenderer", message)
    })
}

fn invalid(stage: &str, address: u64, message: &str) -> Value {
    active_error(stage, address, "InvalidUnityRenderer", message.into())
}
