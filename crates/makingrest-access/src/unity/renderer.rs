//! Whether a native Renderer is enabled and visible, as `Renderer.enabled` and `Renderer.isVisible`
//! say, its world `Renderer.bounds`, and the bones and `updateWhenOffscreen` of a
//! SkinnedMeshRenderer.
//!
//! Neither follows from the state of its GameObject, and a Renderer is no Behaviour. Where it keeps
//! the two depends on the version of Unity. Its own code tells which one that is: the getter of the
//! enabled state is virtual, and has the offset of that state in its one instruction. The bounds and
//! the bones also need globals of UnityPlayer.dll. Those are found through other virtual methods,
//! whose code has to be exactly that of the same version.

use super::behaviour::find_base;
use super::managed::cached_pointer_offset;
use super::{
    INSTANCE_ID, USER_SPACE, active_error, check_native_transform, component_array, component_at,
    component_count, hierarchy_place, managed_handle, managed_object, plausible_pointer,
    staged_error, unity_bytes, unity_floats, unity_pointer,
};
use crate::roots::MemoryAccess;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// Where the virtual table of a Renderer has `Renderer::GetEnabled`. No native class overrides it.
const GET_ENABLED: u64 = 0xc8;
/// Where a Renderer has its state bits (u32), and the one that `Renderer::RendererBecameVisible`
/// sets and `Renderer::RendererBecameInvisible` clears.
const STATE: u64 = 0x118;
const BECAME_VISIBLE: u32 = 1 << 12;
/// Where it has the bits (u8) some of which make it visible whatever that bit is.
const MODE: u64 = 0x11c;
/// Where it has the center and the extents (6 floats) that `Renderer::GetWorldAABB` returns, after
/// `RendererUpdateManager::UpdateSingleRenderer` has brought them up to date.
const WORLD_BOUNDS: u64 = 0xb0;

/// Where the virtual table has `Renderer::ResetWorldAABB`, which no native class overrides. It uses
/// the global `gRendererUpdateManager`.
const RESET_BOUNDS: u64 = 0x128;
/// The manager starts with an entry for each type of Renderer, which the low state bits tell.
const TYPE: u32 = 0x3f;
const TYPE_ENTRY: u64 = 0x48;

/// Where the virtual table has `SkinnedMeshRenderer::AwakeFromLoad`, and where that calls
/// `HandleOldSkinnedFilter`, which uses the global `Object::ms_IDToPointer`.
const AWAKE: u64 = 0x10;
const AWAKE_CALL: u64 = 0xf;
/// Where it has `GetRayTracingMesh`, whose code only a SkinnedMeshRenderer has with this offset.
const GET_MESH: u64 = 0x130;
/// Where it has `SkinnedMeshRenderer::RendererBecameVisible`, and how that starts up to the distance
/// of its call: push rbx; sub rsp, 0x20; mov rbx, rcx; call. It then compares what
/// `SkinnedMeshRenderer_Get_Custom_PropUpdateWhenOffscreen` returns. That getter is not virtual, so
/// that nothing in the native object leads to it.
const BECOME_VISIBLE: u64 = 0xd8;
const BECOME_VISIBLE_CODE: [u8; 10] = [0x40, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8b, 0xd9, 0xe8];
/// Where a SkinnedMeshRenderer has the instance ID of its root bone, after the start of its vector
/// of those of its bones.
const ROOT_BONE: usize = 0x20;
/// The most bones that are reported.
const MAX_BONES: usize = 512;
/// The most bones that a renderer can be taken to have.
const MAX_BONE_COUNT: u64 = 1 << 20;
/// The most buckets that are looked at for one instance ID.
const MAX_PROBES: u32 = 128;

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
    /// Where `ResetWorldAABB` compares `node` and then loads the update manager.
    reset_bounds: u64,
    /// How many types of Renderer the update manager has.
    types: u32,
    /// What `GetRayTracingMesh` of a SkinnedMeshRenderer reads.
    mesh: u32,
    /// The vector of bones, as `SkinnedMeshRenderer_Get_Custom_PropBones` reads it.
    bones: u64,
    /// Whether it is updated when offscreen (u8), from the one instruction of
    /// `SkinnedMeshRenderer_Get_Custom_PropUpdateWhenOffscreen`.
    offscreen: u32,
    /// Where `HandleOldSkinnedFilter` loads the map of instance IDs, and its code before and after
    /// the distance to that.
    objects: u64,
    objects_code: (&'static [u8], &'static [u8]),
}

const LAYOUTS: [Layout; 2] = [
    // 6000.0.85f2
    Layout {
        enabled: 0x1a8,
        node: 0x188,
        always_visible: 3,
        reset_bounds: 0x69,
        types: 19,
        mesh: 0x1d8,
        bones: 0x1e8,
        offscreen: 0x27c,
        objects: 0xf1,
        // mov rbp, [rip + distance]; mov [rsp + 0x20], r14; mov [rsp + 0x40], ebx; test rbp, rbp; je
        objects_code: (
            &[0x48, 0x8b, 0x2d],
            &[
                0x4c, 0x89, 0x74, 0x24, 0x20, 0x89, 0x5c, 0x24, 0x40, 0x48, 0x85, 0xed, 0x74,
            ],
        ),
    },
    // 6000.3.31f1
    Layout {
        enabled: 0x1bc,
        node: 0x198,
        always_visible: 6,
        reset_bounds: 0x70,
        types: 20,
        mesh: 0x1e8,
        bones: 0x1f8,
        offscreen: 0x28c,
        objects: 0x2c0,
        // mov r14, [rip + distance]; mov [rsp + 0x40], ebx; test r14, r14; je
        objects_code: (
            &[0x4c, 0x8b, 0x35],
            &[0x89, 0x5c, 0x24, 0x40, 0x4d, 0x85, 0xf6, 0x74],
        ),
    },
];

/// Whether the IL2CPP class at `class` is or inherits from `UnityEngine.Renderer`.
pub(super) fn is_renderer(root: &dyn MemoryAccess, class: u64) -> Result<bool, Value> {
    Ok(find_base(root, class, "Renderer", "renderer_class")?.is_some())
}

/// Adds the `renderer` state of the managed Renderer at `object`, whose class is at `class`, or the
/// `renderer_error` that keeps it unknown. `listed` is the native component that led to the object,
/// if one did. Bounds, a skin or an `update_when_offscreen` that are not certain are each an error of
/// their own beside the state.
pub(super) fn add_state(
    root: &dyn MemoryAccess,
    object: u64,
    class: u64,
    listed: Option<u64>,
    out: &mut Value,
) {
    let found = native_renderer(root, object, class, listed).and_then(|native| {
        let layout = layout(root, native)?;
        Ok((native, layout, flags(root, native, layout)?))
    });
    let (native, layout, mut state) = match found {
        Ok(found) => found,
        Err(error) => {
            out["renderer_error"] = error;
            return;
        }
    };
    match bounds(root, native, layout) {
        Ok(bounds) => state["bounds"] = bounds,
        Err(error) => out["renderer_bounds_error"] = error,
    }
    match find_base(root, class, "SkinnedMeshRenderer", "renderer_skin_class") {
        Ok(Some(_)) => {
            match skin(root, native, layout) {
                Ok(skin) => state["skin"] = skin,
                Err(error) => out["renderer_skin_error"] = error,
            }
            match update_when_offscreen(root, native, layout) {
                Ok(update) => state["update_when_offscreen"] = json!(update),
                Err(error) => out["renderer_offscreen_error"] = error,
            }
        }
        Ok(None) => {}
        Err(error) => {
            out["renderer_skin_error"] = error.clone();
            out["renderer_offscreen_error"] = error;
        }
    }
    out["renderer"] = state;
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

fn flags(root: &dyn MemoryAccess, native: u64, layout: &Layout) -> Result<Value, Value> {
    const ENABLED_STAGE: &str = "renderer_enabled";
    const VISIBLE_STAGE: &str = "renderer_visible";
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
    let getter = virtual_method(root, native, GET_ENABLED, STAGE)?;
    let code = unity_bytes(root, getter, 0, 8, STAGE)?;
    // movzx eax, byte ptr [rcx + offset]; ret
    let known = LAYOUTS.iter().find(|layout| {
        let [a, b, c, d] = layout.enabled.to_le_bytes();
        code == [0x0f, 0xb6, 0x81, a, b, c, d, 0xc3]
    });
    let message = "the native object is no Renderer of a known version of Unity";
    known.ok_or_else(|| unsupported(STAGE, getter, message))
}

/// The address of the code that the virtual table of `native` has at `slot`.
fn virtual_method(
    root: &dyn MemoryAccess,
    native: u64,
    slot: u64,
    stage: &'static str,
) -> Result<u64, Value> {
    let table = unity_pointer(root, native, 0, stage)?;
    if !plausible_pointer(table) {
        let message = "the virtual table is not at an aligned user-space address";
        return Err(invalid(stage, native, message));
    }
    let method = unity_pointer(root, table, slot, stage)?;
    if !USER_SPACE.contains(&method) {
        let message = "the virtual method is not at a user-space address";
        return Err(invalid(stage, table + slot, message));
    }
    Ok(method)
}

/// Where the instruction at `code` leads that has its distance (i32) to that after `before`. It and
/// what follows it have to be exactly this.
fn relative(
    root: &dyn MemoryAccess,
    code: u64,
    before: &[u8],
    after: &[u8],
    stage: &'static str,
) -> Result<u64, Value> {
    let end = before.len() + 4;
    let bytes = unity_bytes(root, code, 0, end + after.len(), stage)?;
    if !bytes.starts_with(before) || bytes[end..] != *after {
        let message = "the code is not that of a known version of Unity";
        return Err(unsupported(stage, code, message));
    }
    let distance = i32::from_le_bytes(bytes[before.len()..end].try_into().unwrap());
    let target = (code + end as u64).wrapping_add_signed(distance.into());
    if !USER_SPACE.contains(&target) {
        let message = "the code does not lead to a user-space address";
        return Err(invalid(stage, code, message));
    }
    Ok(target)
}

/// The object that the global pointer at `address` has.
fn global(root: &dyn MemoryAccess, address: u64, stage: &'static str) -> Result<u64, Value> {
    let object = unity_pointer(root, address, 0, stage)?;
    if !plausible_pointer(object) {
        let message = "the global pointer is not an aligned user-space address";
        return Err(invalid(stage, address, message));
    }
    Ok(object)
}

/// The world bounds of the Renderer. Unity computes them when they are asked for if its Transform
/// has changed since, so that the ones it has are only right while nothing is pending.
fn bounds(root: &dyn MemoryAccess, native: u64, layout: &Layout) -> Result<Value, Value> {
    const STAGE: &str = "renderer_bounds";
    check_bounds_current(root, native, layout)?;
    let bytes = unity_bytes(root, native, WORLD_BOUNDS, 24, STAGE)?;
    let floats = unity_floats(&bytes, &[0, 4, 8, 12, 16, 20]);
    let (center, extents) = floats.split_at(3);
    let finite = floats.iter().all(|value| value.is_finite());
    if !finite || extents.iter().any(|extent| *extent < 0.0) {
        let message = "the bounds are not finite or have a negative extent";
        let mut error = invalid(STAGE, native + WORLD_BOUNDS, message);
        // JSON has no number for those that are not finite.
        error["value"] = json!(floats.iter().map(f32::to_string).collect::<Vec<_>>());
        return Err(error);
    }
    Ok(json!({"center": center, "extents": extents}))
}

/// Fails if `UpdateSingleRenderer` would compute the bounds anew, or could after the job that it
/// waits for.
fn check_bounds_current(
    root: &dyn MemoryAccess,
    native: u64,
    layout: &Layout,
) -> Result<(), Value> {
    const LAYOUT: &str = "renderer_bounds_layout";
    const UPDATE: &str = "renderer_bounds_update";
    let reset = virtual_method(root, native, RESET_BOUNDS, LAYOUT)?;
    // cmp dword ptr [rdi + node], -1; je; mov rcx, [rip + distance]; mov rdx, rdi
    let node = (layout.node as u32).to_le_bytes();
    let before = [
        &[0x83, 0xbf][..],
        &node,
        &[0xff, 0x74, 0x14, 0x48, 0x8b, 0x0d],
    ]
    .concat();
    let code = reset + layout.reset_bounds;
    let manager = relative(root, code, &before, &[0x48, 0x8b, 0xd7], LAYOUT)?;
    let manager = global(root, manager, LAYOUT)?;

    let bits = unity_bytes(root, native, STATE, 4, UPDATE)?;
    let kind = u32::from_le_bytes(bits.try_into().unwrap()) & TYPE;
    if kind >= layout.types {
        let mut error = invalid(UPDATE, native + STATE, "the type of Renderer is not known");
        error["value"] = json!(kind);
        return Err(error);
    }
    let entry = unity_bytes(root, manager, u64::from(kind) * TYPE_ENTRY, 0x30, UPDATE)?;
    let word = |at: usize| u64::from_le_bytes(entry[at..at + 8].try_into().unwrap());
    // Without a function to compute them, the ones that are there are always returned.
    if word(0x28) == 0 {
        return Ok(());
    }
    let pending = |address, message: &str| {
        active_error(
            UPDATE,
            address,
            "PendingUnityRendererBounds",
            message.into(),
        )
    };
    if entry[0] == 0 {
        let message = "Unity computes the bounds of this type each time they are asked for";
        return Err(pending(native + WORLD_BOUNDS, message));
    }
    // What its own system listens to is a bit, and what has changed for it is a mask.
    let (system, changes) = (word(0x10) as u32 % 64, word(0x18));

    let (hierarchy, index) = own_transform(root, native)?;
    if unity_pointer(root, hierarchy, 0, UPDATE)? != 0 {
        let message = "a job that can move the Transform is not known to be done";
        return Err(pending(hierarchy, message));
    }
    let changed = unity_pointer(root, hierarchy, 0x48, UPDATE)?;
    let listening = unity_pointer(root, hierarchy, 0x50, UPDATE)?;
    for (offset, array) in [(0x48, changed), (0x50, listening)] {
        if !plausible_pointer(array) {
            let message = "the changes of the hierarchy are not at an aligned user-space address";
            return Err(invalid(UPDATE, hierarchy + offset, message));
        }
    }
    let slot = index as u64 * 8;
    if (unity_pointer(root, listening, slot, UPDATE)? >> system) & 1 == 0 {
        let message = "the Transform does not tell Unity when it changes";
        return Err(pending(listening + slot, message));
    }
    if unity_pointer(root, changed, slot, UPDATE)? & changes != 0 {
        let message = "the Transform has changed since the bounds were computed";
        return Err(pending(changed + slot, message));
    }
    Ok(())
}

/// The hierarchy of the Transform of the component at `native`, and its index there.
fn own_transform(root: &dyn MemoryAccess, native: u64) -> Result<(u64, i32), Value> {
    const STAGE: &str = "renderer_bounds_transform";
    let object = unity_pointer(root, native, 0x20, STAGE)?;
    if !plausible_pointer(object) {
        let message = "the GameObject is not at an aligned user-space address";
        return Err(invalid(STAGE, native + 0x20, message));
    }
    let failed = |address, cause: Value| {
        let message = "the first component of the GameObject is no Transform";
        let mut error = active_error(STAGE, address, "MissingUnityTransform", message.into());
        error["cause"] = cause;
        error
    };
    if component_count(root, object).map_err(|error| failed(object, error))? == 0 {
        return Err(failed(object, Value::Null));
    }
    // Unity keeps the Transform first.
    let transform = component_array(root, object)
        .and_then(|array| component_at(root, array, 0))
        .map_err(|error| failed(object, error))?;
    let place = hierarchy_place(root, transform).map_err(|error| failed(transform, error))?;
    let owner = unity_pointer(root, transform, 0x20, STAGE)?;
    if owner != object {
        let message = format!("the Transform belongs to the GameObject 0x{owner:x}");
        let code = "UnityTransformMismatch";
        return Err(active_error(STAGE, transform + 0x20, code, message));
    }
    Ok((place.hierarchy, place.index))
}

/// Whether the SkinnedMeshRenderer at `native` is updated when offscreen.
fn update_when_offscreen(
    root: &dyn MemoryAccess,
    native: u64,
    layout: &Layout,
) -> Result<bool, Value> {
    const LAYOUT: &str = "renderer_offscreen_layout";
    const STAGE: &str = "renderer_offscreen";
    let method = virtual_method(root, native, BECOME_VISIBLE, LAYOUT)?;
    // cmp byte ptr [rbx + offscreen], 0
    let [a, b, c, d] = layout.offscreen.to_le_bytes();
    let compare = [0x80, 0xbb, a, b, c, d, 0];
    relative(root, method, &BECOME_VISIBLE_CODE, &compare, LAYOUT)?;

    let offset = u64::from(layout.offscreen);
    let state = unity_bytes(root, native, offset, 1, STAGE)?[0];
    if state > 1 {
        let message = "an update when offscreen state is 0 or 1";
        let mut error = invalid(STAGE, native + offset, message);
        error["value"] = json!(state);
        return Err(error);
    }
    Ok(state == 1)
}

/// The root bone and the bones of the SkinnedMeshRenderer at `native`, in their order and with null
/// where it has none. It keeps them as instance IDs.
fn skin(root: &dyn MemoryAccess, native: u64, layout: &Layout) -> Result<Value, Value> {
    const LAYOUT: &str = "renderer_skin_layout";
    const STAGE: &str = "renderer_skin_bones";
    let getter = virtual_method(root, native, GET_MESH, LAYOUT)?;
    let [a, b, c, d] = layout.mesh.to_le_bytes();
    // mov rax, [rcx + mesh]; ret
    if unity_bytes(root, getter, 0, 8, LAYOUT)? != [0x48, 0x8b, 0x81, a, b, c, d, 0xc3] {
        let message = "the native object is no SkinnedMeshRenderer of a known version of Unity";
        return Err(unsupported(LAYOUT, getter, message));
    }

    let fields = unity_bytes(root, native, layout.bones, ROOT_BONE + 4, STAGE)?;
    let word = |at: usize| u64::from_le_bytes(fields[at..at + 8].try_into().unwrap());
    let (data, count) = (word(0), word(0x10));
    if count > MAX_BONE_COUNT || count != 0 && (data % 4 != 0 || !USER_SPACE.contains(&data)) {
        let message = "the vector of bones is invalid";
        let mut error = invalid(STAGE, native + layout.bones, message);
        error["value"] = json!(count);
        return Err(error);
    }
    let shown = (count as usize).min(MAX_BONES);
    // The first is the root bone.
    let root_bone = fields[ROOT_BONE..].try_into().unwrap();
    let mut ids = vec![i32::from_le_bytes(root_bone)];
    if shown != 0 {
        let bones = unity_bytes(root, data, 0, shown * 4, STAGE)?;
        ids.extend(
            bones
                .as_chunks::<4>()
                .0
                .iter()
                .map(|id| i32::from_le_bytes(*id)),
        );
    }

    let mut seen = HashSet::from([0]);
    let wanted: Vec<_> = ids
        .iter()
        .enumerate()
        .filter(|(_, id)| seen.insert(**id))
        .map(|(slot, id)| (slot, *id))
        .collect();
    let mut found = HashMap::new();
    if !wanted.is_empty() {
        let awake = virtual_method(root, native, AWAKE, LAYOUT)?;
        // test dl, 4; je; call distance
        let call = [0xf6, 0xc2, 4, 0x74, 5, 0xe8];
        let filter = relative(root, awake + AWAKE_CALL, &call, &[], LAYOUT)?;
        let (before, after) = layout.objects_code;
        let objects = relative(root, filter + layout.objects, before, after, LAYOUT)?;
        let map = global(root, objects, LAYOUT)?;
        found = find_objects(root, map, wanted.iter().map(|(_, id)| *id))?;
    }
    for (slot, id) in wanted {
        check_bone(root, id, found.get(&id).copied()).map_err(|mut error| {
            error["instance_id"] = json!(id);
            match slot {
                0 => error["root_bone"] = json!(true),
                _ => error["bone"] = json!(slot - 1),
            }
            error
        })?;
    }
    let bones: Vec<_> = ids
        .iter()
        .map(|id| found.get(id).map(|native| format!("0x{native:x}")))
        .collect();
    Ok(json!({
        "root_bone": bones[0],
        "bones": bones[1..],
        "bones_truncated": count as usize > shown,
    }))
}

/// Fails unless the object that Unity has for an instance ID is a Transform that has it.
fn check_bone(root: &dyn MemoryAccess, id: i32, native: Option<u64>) -> Result<(), Value> {
    const STAGE: &str = "renderer_skin_bone";
    let failed = |address, code, message: &str| active_error(STAGE, address, code, message.into());
    let Some(native) = native else {
        // Unity would look for it in its files, which also finds nothing for a destroyed one.
        let message = "the bone is destroyed or not loaded";
        return Err(failed(0, "MissingUnityBone", message));
    };
    if !plausible_pointer(native) {
        let message = "the bone is not at an aligned user-space address";
        return Err(invalid(STAGE, native, message));
    }
    let own = unity_bytes(root, native, INSTANCE_ID, 4, STAGE)?;
    if own != id.to_le_bytes() {
        let message = "the object has another instance ID than the bone";
        return Err(failed(native, "UnityTransformMismatch", message));
    }
    check_native_transform(root, native).map_err(|cause| {
        let message = "the bone is no Transform of its hierarchy";
        let mut error = failed(native, "UnityTransformMismatch", message);
        error["cause"] = cause;
        error
    })
}

/// The objects that the `core::hash_map` at `map` has for these instance IDs. Those that it does not
/// have are left out.
fn find_objects(
    root: &dyn MemoryAccess,
    map: u64,
    ids: impl Iterator<Item = i32>,
) -> Result<HashMap<i32, u64>, Value> {
    const STAGE: &str = "renderer_skin_objects";
    const BUCKET: usize = 0x18;
    const EMPTY: u32 = u32::MAX;
    struct Probe {
        id: i32,
        hash: u32,
        /// 8 for each bucket, as is the mask.
        at: u32,
    }
    let header = unity_bytes(root, map, 0, 12, STAGE)?;
    let buckets = u64::from_le_bytes(header[..8].try_into().unwrap());
    let mask = u32::from_le_bytes(header[8..].try_into().unwrap());
    if !plausible_pointer(buckets) || mask % 8 != 0 || !(mask / 8 + 1).is_power_of_two() {
        let message = "the map of instance IDs is invalid";
        return Err(invalid(STAGE, map, message));
    }
    let mut probes: Vec<_> = ids
        .map(|id| {
            let hash = (id as u32).wrapping_mul(0x9e37_79b1);
            Probe {
                id,
                hash: hash & !3,
                at: hash & mask,
            }
        })
        .collect();
    let mut found = HashMap::new();
    for step in 1..=MAX_PROBES {
        let reads: Vec<_> = probes
            .iter()
            .map(|probe| (buckets + u64::from(probe.at) * 3, BUCKET))
            .collect();
        let read = root
            .read_batch(&reads)
            .map_err(|error| staged_error(STAGE, buckets, error))?;
        let mut rest = Vec::new();
        for (mut probe, bucket) in probes.into_iter().zip(read) {
            let hash = u32::from_le_bytes(bucket[..4].try_into().unwrap());
            if hash == probe.hash && bucket[8..12] == probe.id.to_le_bytes() {
                let object = u64::from_le_bytes(bucket[16..].try_into().unwrap());
                found.insert(probe.id, object);
            } else if hash != EMPTY {
                probe.at = probe.at.wrapping_add(step * 8) & mask;
                rest.push(probe);
            }
        }
        if rest.is_empty() {
            return Ok(found);
        }
        probes = rest;
    }
    let message = "the map of instance IDs has no end to a search";
    Err(invalid(STAGE, map, message))
}

fn unsupported(stage: &'static str, address: u64, message: &str) -> Value {
    active_error(stage, address, "UnsupportedUnityRenderer", message.into())
}

fn invalid(stage: &str, address: u64, message: &str) -> Value {
    active_error(stage, address, "InvalidUnityRenderer", message.into())
}
