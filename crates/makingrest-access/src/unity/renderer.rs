//! Whether a native Renderer is enabled and visible, as `Renderer.enabled` and `Renderer.isVisible`
//! say, its world `Renderer.bounds`, which native Materials its `Renderer.sharedMaterials` are, the
//! bones and `updateWhenOffscreen` of a SkinnedMeshRenderer, and which native Mesh is the
//! `sharedMesh` of that or of the MeshFilter beside a MeshRenderer.
//!
//! Neither follows from the state of its GameObject, and a Renderer is no Behaviour. Where it keeps
//! the two depends on the version of Unity. Its own code tells which one that is: the getter of the
//! enabled state is virtual, and has the offset of that state in its one instruction. The bounds, the
//! materials, the bones and the mesh also need globals of UnityPlayer.dll. Those are found through other
//! virtual methods, whose code has to be exactly that of the same version.

use super::behaviour::find_base;
use super::managed::cached_pointer_offset;
use super::{
    INSTANCE_ID, MAX_COMPONENTS, USER_SPACE, active_error, check_native_transform, component_array,
    component_at, component_count, hierarchy_place, managed_handle, managed_object,
    plausible_pointer, staged_error, unity_bytes, unity_floats, unity_pointer,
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

/// Where a Renderer has its `BaseRenderer`, and where the virtual table of that has
/// `Renderer::GetMaterialCount` and `Renderer::GetMaterial`.
const BASE_RENDERER: u64 = 0x28;
const MATERIAL_COUNT: u64 = 0x20;
const GET_MATERIAL: u64 = 0x28;
/// Where the virtual table of a Renderer has `Renderer::SetWorldAABB`, which no native class
/// overrides, and how that starts around the distance of its call of `Renderer::GetTransform`:
/// mov [rsp + 8], rbx; push rdi; sub rsp, 0x90; mov rbx, rdx; mov rdi, rcx; call;
/// cmp qword ptr [rax + 0x28], 0; jne
const SET_BOUNDS: u64 = 0x118;
const SET_BOUNDS_CODE: (&[u8], &[u8]) = (
    &[
        0x48, 0x89, 0x5c, 0x24, 8, 0x57, 0x48, 0x81, 0xec, 0x90, 0, 0, 0, 0x48, 0x8b, 0xda, 0x48,
        0x8b, 0xf9, 0xe8,
    ],
    &[0x48, 0x83, 0x78, 0x28, 0, 0x0f, 0x85],
);
/// Where `GetTransform` calls `PPtrToObjectDontLoadThreadSafe`, and where that loads the global
/// `Object::ms_IDToPointer`: mov rdi, [rip + distance]; mov [rsp + 0x30], ebx; test rdi, rdi; je
const TRANSFORM_CALL: u64 = 0x58;
const LOOKUP: u64 = 0x21;
const LOOKUP_CODE: (&[u8], &[u8]) = (
    &[0x48, 0x8b, 0x3d],
    &[0x89, 0x5c, 0x24, 0x30, 0x48, 0x85, 0xff, 0x74],
);
/// Where the virtual table of any native object has `GetTypeVirtualInternal`, which returns the
/// `RTTI` of its class, and where that has the persistent type ID that
/// `TypeManager::RegisterType` gives it.
const GET_TYPE: u64 = 0x40;
const TYPE_ID: u64 = 0x28;
/// What an object that Unity has for an instance ID has to be, and how the errors call it.
struct Kind {
    name: &'static str,
    class: &'static str,
    /// The persistent type IDs of the native class and of those that inherit from it.
    types: &'static [u32],
    stage: &'static str,
    type_stage: &'static str,
    missing: &'static str,
    mismatch: &'static str,
}

/// A Material, or the ProceduralMaterial that inherits from it.
const MATERIAL: Kind = Kind {
    name: "material",
    class: "Material",
    types: &[21, 185],
    stage: "renderer_material",
    type_stage: "renderer_material_type",
    missing: "MissingUnityMaterial",
    mismatch: "UnityMaterialMismatch",
};
/// A Mesh, which no native class inherits from.
const MESH: Kind = Kind {
    name: "mesh",
    class: "Mesh",
    types: &[43],
    stage: "renderer_mesh",
    type_stage: "renderer_mesh_type",
    missing: "MissingUnityMesh",
    mismatch: "UnityMeshMismatch",
};
/// The persistent type ID of MeshFilter, which no native class inherits from.
const MESH_FILTER: u32 = 33;
/// Where a MeshFilter has the instance ID of its mesh, as `MeshFilter_Get_Custom_PropSharedMesh`
/// reads it. `MeshFilter.mesh` starts with the same one, but can make a copy of that Mesh.
const FILTER_MESH: u64 = 0x28;
/// How `MeshFilter::AssignMeshToRenderer` starts, and where it copies that instance ID to the
/// MeshRenderer: cmp qword ptr [rcx + 0x20], 0; mov r9, rcx; je
const ASSIGN_CODE: [u8; 10] = [0x48, 0x83, 0x79, 0x20, 0, 0x4c, 0x8b, 0xc9, 0x74, 0x5d];
const ASSIGN_COPY: u64 = 0x4c;
/// The most materials that are reported.
const MAX_MATERIALS: usize = 256;

/// Where the virtual table has `SkinnedMeshRenderer::AwakeFromLoad`, and where that calls
/// `HandleOldSkinnedFilter`, which uses the global `Object::ms_IDToPointer`.
const AWAKE: u64 = 0x10;
const AWAKE_CALL: u64 = 0xf;
/// Where it has `GetRayTracingMesh`, whose code only a SkinnedMeshRenderer has with the offset
/// `Layout::mesh`, and only a MeshRenderer with `Layout::filtered_mesh`.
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
/// The most bones or materials that a renderer can be taken to have.
const MAX_ID_COUNT: u64 = 1 << 20;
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
    /// The vector of materials, as `Renderer_CUSTOM_GetSharedMaterialArray` reads it.
    materials: u32,
    /// What `GetTransform` adds to the Renderer for its call, which is no more than part of its code
    /// here.
    transform: u32,
    /// What `GetRayTracingMesh` of a SkinnedMeshRenderer reads: the Mesh that `UpdateCachedMesh`
    /// found for the instance ID (i32) 8 bytes before it, which is what
    /// `SkinnedMeshRenderer_Get_Custom_PropSharedMesh` reads.
    mesh: u32,
    /// What that of a MeshRenderer reads, and where that has the instance ID of the same Mesh.
    filtered_mesh: u32,
    filtered_mesh_id: u32,
    /// How `MeshFilter::AwakeFromLoad` starts, and where it ends with a jump to
    /// `AssignMeshToRenderer` and the code of that up to the distance.
    filter_awake: &'static [u8],
    filter_assign: (u64, &'static [u8]),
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
        materials: 0x138,
        transform: 0x178,
        mesh: 0x1d8,
        filtered_mesh: 0x1b0,
        filtered_mesh_id: 0x210,
        filter_awake: &[],
        // jmp distance
        filter_assign: (0, &[0xe9]),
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
        materials: 0x140,
        transform: 0x188,
        mesh: 0x1e8,
        filtered_mesh: 0x1c0,
        filtered_mesh_id: 0x220,
        // push rdi; sub rsp, 0x20; shr edx, 3; mov rdi, rcx; test dl, 1; je to the code below
        filter_awake: &[
            0x40, 0x57, 0x48, 0x83, 0xec, 0x20, 0xc1, 0xea, 3, 0x48, 0x8b, 0xf9, 0xf6, 0xc2, 1,
            0x74, 0x51,
        ],
        // mov rcx, rdi; add rsp, 0x20; pop rdi; jmp distance
        filter_assign: (
            0x62,
            &[0x48, 0x8b, 0xcf, 0x48, 0x83, 0xc4, 0x20, 0x5f, 0xe9],
        ),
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
/// if one did. Bounds, materials, a skin, an `update_when_offscreen` or a mesh that are not certain
/// are each an error of their own beside the state.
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
    match materials(root, native, layout) {
        Ok((materials, truncated)) => {
            state["materials"] = materials;
            state["materials_truncated"] = json!(truncated);
        }
        Err(error) => out["renderer_materials_error"] = error,
    }
    match mesh(root, native, class, layout) {
        Ok(Some(mesh)) => state["mesh"] = mesh,
        Ok(None) => {}
        Err(error) => out["renderer_mesh_error"] = error,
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

/// The shared materials of the Renderer at `native`, in the order of its slots and with null where
/// it has none, and whether there are more. It keeps them as instance IDs. Nothing of a Material is
/// read but what tells that it is that one.
fn materials(
    root: &dyn MemoryAccess,
    native: u64,
    layout: &Layout,
) -> Result<(Value, bool), Value> {
    const LAYOUT: &str = "renderer_materials_layout";
    const STAGE: &str = "renderer_materials";
    let base = native + BASE_RENDERER;
    let data = layout.materials - BASE_RENDERER as u32;
    // mov eax, [rcx + count]; ret
    let count = [&[0x8b, 0x81][..], &(data + 0x10).to_le_bytes(), &[0xc3]].concat();
    // mov rax, [rcx + data]; movsxd rcx, r8d; mov ecx, [rax + rcx * 4]; mov rax, rdx;
    // mov [rdx], ecx; ret
    let get = [
        &[0x48, 0x8b, 0x81][..],
        &data.to_le_bytes(),
        &[
            0x49, 0x63, 0xc8, 0x8b, 0x0c, 0x88, 0x48, 0x8b, 0xc2, 0x89, 0x0a, 0xc3,
        ],
    ]
    .concat();
    for (slot, code) in [(MATERIAL_COUNT, count), (GET_MATERIAL, get)] {
        let getter = virtual_method(root, base, slot, LAYOUT)?;
        if unity_bytes(root, getter, 0, code.len(), LAYOUT)? != code {
            let message =
                "the Renderer does not have its materials as a known version of Unity does";
            return Err(unsupported(LAYOUT, getter, message));
        }
    }

    let at = u64::from(layout.materials);
    let fields = unity_bytes(root, native, at, 0x18, STAGE)?;
    let (ids, truncated) = instance_ids(root, native + at, &fields, MAX_MATERIALS, STAGE)?;
    let wanted = distinct(&ids);
    let mut found = HashMap::new();
    if !wanted.is_empty() {
        let map = object_map(root, native, layout, LAYOUT)?;
        let ids = wanted.iter().map(|(_, id)| *id);
        found = find_objects(root, map, ids, "renderer_materials_objects")?;
    }
    // The virtual tables that are known to be those of a Material.
    let mut tables = HashSet::new();
    for (slot, id) in wanted {
        let object = found.get(&id).copied();
        check_object(root, id, object, &MATERIAL, &mut tables).map_err(|mut error| {
            error["material"] = json!(slot);
            error
        })?;
    }
    let materials = ids
        .iter()
        .map(|id| found.get(id).map(|native| identity(*native, *id)));
    Ok((json!(materials.collect::<Vec<_>>()), truncated))
}

/// How a native object that is known by its instance ID is reported.
fn identity(native: u64, id: i32) -> Value {
    json!({"address": format!("0x{native:x}"), "instance_id": id})
}

/// Unity's map of its objects by their instance IDs, which the code of any Renderer leads to.
fn object_map(
    root: &dyn MemoryAccess,
    native: u64,
    layout: &Layout,
    stage: &'static str,
) -> Result<u64, Value> {
    let set_bounds = virtual_method(root, native, SET_BOUNDS, stage)?;
    let (before, after) = SET_BOUNDS_CODE;
    let transform = relative(root, set_bounds, before, after, stage)?;
    // add rcx, transform; call distance; mov rcx, [rip + ...]
    let call = [
        &[0x48, 0x81, 0xc1][..],
        &layout.transform.to_le_bytes(),
        &[0xe8],
    ]
    .concat();
    let code = transform + TRANSFORM_CALL;
    let lookup = relative(root, code, &call, &[0x48, 0x8b, 0x0d], stage)?;
    let (before, after) = LOOKUP_CODE;
    let objects = relative(root, lookup + LOOKUP, before, after, stage)?;
    global(root, objects, stage)
}

/// Returns the object that Unity has for an instance ID if it has that ID itself and is of this
/// kind. `tables` are the virtual tables that are known to be those of one.
fn check_object(
    root: &dyn MemoryAccess,
    id: i32,
    native: Option<u64>,
    kind: &Kind,
    tables: &mut HashSet<u64>,
) -> Result<u64, Value> {
    let name = kind.name;
    let failed = |address, code, message: String| {
        let mut error = active_error(kind.stage, address, code, message);
        error["instance_id"] = json!(id);
        error
    };
    let with_id = |mut error: Value| {
        error["instance_id"] = json!(id);
        error
    };
    let Some(native) = native else {
        // Unity would look for it in its files, which also finds nothing for a destroyed one.
        let message = format!("the {name} is destroyed or not loaded");
        return Err(failed(0, kind.missing, message));
    };
    if !plausible_pointer(native) {
        let message = format!("the {name} is not at an aligned user-space address");
        return Err(with_id(invalid(kind.stage, native, &message)));
    }
    let own = unity_bytes(root, native, INSTANCE_ID, 4, kind.stage).map_err(with_id)?;
    if own != id.to_le_bytes() {
        let message = format!("the object has another instance ID than the {name}");
        return Err(failed(native, kind.mismatch, message));
    }
    let table = unity_pointer(root, native, 0, kind.type_stage).map_err(with_id)?;
    if tables.contains(&table) {
        return Ok(native);
    }
    let found = type_id(root, native, kind.type_stage).map_err(with_id)?;
    if !kind.types.contains(&found) {
        let message = format!("the object is no {}", kind.class);
        let mut error = failed(native, kind.mismatch, message);
        error["type_id"] = json!(found);
        return Err(error);
    }
    tables.insert(table);
    Ok(native)
}

/// The persistent type ID of the class of a native object.
fn type_id(root: &dyn MemoryAccess, native: u64, stage: &'static str) -> Result<u32, Value> {
    let getter = virtual_method(root, native, GET_TYPE, stage)?;
    // lea rax, [rip + distance]; ret
    let class = relative(root, getter, &[0x48, 0x8d, 0x05], &[0xc3], stage)?;
    let id = unity_bytes(root, class, TYPE_ID, 4, stage)?;
    Ok(u32::from_le_bytes(id.try_into().unwrap()))
}

/// The native Mesh that is the `sharedMesh` of a SkinnedMeshRenderer, or of the MeshFilter of a
/// MeshRenderer, and null if that is not set. Other Renderers have `None`. Nothing of a Mesh is read
/// but what tells that it is that one.
fn mesh(
    root: &dyn MemoryAccess,
    native: u64,
    class: u64,
    layout: &Layout,
) -> Result<Option<Value>, Value> {
    const CLASS: &str = "renderer_mesh_class";
    const LAYOUT: &str = "renderer_mesh_layout";
    const STAGE: &str = MESH.stage;
    let skinned = find_base(root, class, "SkinnedMeshRenderer", CLASS)?.is_some();
    if !skinned && find_base(root, class, "MeshRenderer", CLASS)?.is_none() {
        return Ok(None);
    }
    let offset = if skinned {
        layout.mesh
    } else {
        layout.filtered_mesh
    };
    check_mesh_getter(root, native, offset, LAYOUT)?;
    let cached_at = u64::from(offset);
    let cached = unity_pointer(root, native, cached_at, STAGE)?;
    let id_at = if skinned {
        native + cached_at - 8
    } else {
        match mesh_filter(root, native, layout)? {
            Some(filter) => filter + FILTER_MESH,
            None if cached == 0 => return Ok(Some(Value::Null)),
            None => {
                // Such as that of a TextMesh, which makes its own.
                let message = "the MeshRenderer has a mesh that is not that of a MeshFilter";
                let code = "MissingUnityMeshFilter";
                return Err(active_error(
                    STAGE,
                    native + cached_at,
                    code,
                    message.into(),
                ));
            }
        }
    };
    let id = unity_bytes(root, id_at, 0, 4, STAGE)?;
    let id = i32::from_le_bytes(id.try_into().unwrap());
    let mut found = None;
    if id != 0 {
        let map = object_map(root, native, layout, LAYOUT)?;
        let objects = find_objects(root, map, [id].into_iter(), "renderer_mesh_objects")?;
        let object = objects.get(&id).copied();
        found = Some(check_object(root, id, object, &MESH, &mut HashSet::new())?);
    }
    // Unity changes the two together. That of a MeshRenderer can come from something else.
    if skinned && found.unwrap_or(0) != cached {
        let message = format!("the SkinnedMeshRenderer uses the mesh 0x{cached:x} instead");
        let mut error = active_error(STAGE, native + cached_at, MESH.mismatch, message);
        error["instance_id"] = json!(id);
        return Err(error);
    }
    Ok(Some(
        found.map_or(Value::Null, |native| identity(native, id)),
    ))
}

/// Fails unless `GetRayTracingMesh` of the Renderer at `native` reads what is at `offset`.
fn check_mesh_getter(
    root: &dyn MemoryAccess,
    native: u64,
    offset: u32,
    stage: &'static str,
) -> Result<(), Value> {
    let getter = virtual_method(root, native, GET_MESH, stage)?;
    let [a, b, c, d] = offset.to_le_bytes();
    // mov rax, [rcx + offset]; ret
    if unity_bytes(root, getter, 0, 8, stage)? != [0x48, 0x8b, 0x81, a, b, c, d, 0xc3] {
        let message = "the native object does not have its mesh as a known version of Unity does";
        return Err(unsupported(stage, getter, message));
    }
    Ok(())
}

/// The native MeshFilter of the GameObject of the MeshRenderer at `native`, if it has one. Both have
/// to belong to that GameObject, and the code of the MeshFilter has to be that of this version.
fn mesh_filter(
    root: &dyn MemoryAccess,
    native: u64,
    layout: &Layout,
) -> Result<Option<u64>, Value> {
    const STAGE: &str = "renderer_mesh_filter";
    const LAYOUT: &str = "renderer_mesh_filter_layout";
    let object = unity_pointer(root, native, 0x20, STAGE)?;
    if !plausible_pointer(object) {
        let message = "the GameObject is not at an aligned user-space address";
        return Err(invalid(STAGE, native + 0x20, message));
    }
    let count = component_count(root, object)?;
    let array = component_array(root, object)?;
    if count > MAX_COMPONENTS || !plausible_pointer(array) {
        let message = "the components of the GameObject are invalid or too many";
        return Err(invalid(STAGE, object, message));
    }
    let components = (0..count)
        .map(|index| component_at(root, array, index))
        .collect::<Result<Vec<_>, _>>()?;
    if !components.contains(&native) {
        let message = "the GameObject does not have the Renderer";
        return Err(invalid(STAGE, object, message));
    }
    // Unity keeps the Transform first.
    for component in components.into_iter().skip(1) {
        if component == native {
            continue;
        }
        if !plausible_pointer(component) {
            let message = "a component is not at an aligned user-space address";
            return Err(invalid(STAGE, component, message));
        }
        if type_id(root, component, "renderer_mesh_filter_type")? != MESH_FILTER {
            continue;
        }
        let owner = unity_pointer(root, component, 0x20, STAGE)?;
        if owner != object {
            let message = format!("the MeshFilter belongs to the GameObject 0x{owner:x}");
            let code = "UnityMeshFilterMismatch";
            return Err(active_error(STAGE, component + 0x20, code, message));
        }
        check_mesh_filter(root, component, layout, LAYOUT)?;
        return Ok(Some(component));
    }
    Ok(None)
}

/// Fails unless the code of the MeshFilter at `filter` has the instance ID of its mesh at
/// `FILTER_MESH`. The getter of that is not virtual, but `AwakeFromLoad` copies the same one.
fn check_mesh_filter(
    root: &dyn MemoryAccess,
    filter: u64,
    layout: &Layout,
    stage: &'static str,
) -> Result<(), Value> {
    let check = |address, code: &[u8]| {
        if unity_bytes(root, address, 0, code.len(), stage)? == code {
            return Ok(());
        }
        let message = "the code of the MeshFilter is not that of the same version of Unity";
        Err(unsupported(stage, address, message))
    };
    let awake = virtual_method(root, filter, AWAKE, stage)?;
    if !layout.filter_awake.is_empty() {
        check(awake, layout.filter_awake)?;
    }
    let (at, before) = layout.filter_assign;
    let assign = relative(root, awake + at, before, &[], stage)?;
    check(assign, &ASSIGN_CODE)?;
    // mov eax, [rcx + id]; cmp eax, [r9 + 0x28]; je; mov eax, [r9 + 0x28]; mov [rcx + id], eax; jmp
    let own = FILTER_MESH as u8;
    let id = layout.filtered_mesh_id.to_le_bytes();
    let copy = [
        &[0x8b, 0x81][..],
        &id,
        &[0x41, 0x3b, 0x41, own, 0x74, 0x0f, 0x41, 0x8b, 0x41, own],
        &[0x89, 0x81],
        &id,
        &[0xe9],
    ]
    .concat();
    check(assign + ASSIGN_COPY, &copy)
}

/// The first `most` instance IDs of the `core::vector` at `address`, which starts with `fields`, and
/// whether it has more.
fn instance_ids(
    root: &dyn MemoryAccess,
    address: u64,
    fields: &[u8],
    most: usize,
    stage: &'static str,
) -> Result<(Vec<i32>, bool), Value> {
    let word = |at: usize| u64::from_le_bytes(fields[at..at + 8].try_into().unwrap());
    let (data, count) = (word(0), word(0x10));
    if count > MAX_ID_COUNT || count != 0 && (data % 4 != 0 || !USER_SPACE.contains(&data)) {
        let mut error = invalid(stage, address, "the vector of instance IDs is invalid");
        error["value"] = json!(count);
        return Err(error);
    }
    let shown = (count as usize).min(most);
    if shown == 0 {
        return Ok((vec![], false));
    }
    let bytes = unity_bytes(root, data, 0, shown * 4, stage)?;
    let ids = bytes.as_chunks::<4>().0.iter();
    let ids = ids.map(|id| i32::from_le_bytes(*id)).collect();
    Ok((ids, count as usize > shown))
}

/// Each instance ID but 0 once, with the first slot that has it.
fn distinct(ids: &[i32]) -> Vec<(usize, i32)> {
    let mut seen = HashSet::from([0]);
    let slots = ids.iter().copied().enumerate();
    slots.filter(|(_, id)| seen.insert(*id)).collect()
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
    check_mesh_getter(root, native, layout.mesh, LAYOUT)?;

    let fields = unity_bytes(root, native, layout.bones, ROOT_BONE + 4, STAGE)?;
    let (bones, truncated) = instance_ids(root, native + layout.bones, &fields, MAX_BONES, STAGE)?;
    // The first is the root bone.
    let root_bone = fields[ROOT_BONE..].try_into().unwrap();
    let mut ids = vec![i32::from_le_bytes(root_bone)];
    ids.extend(bones);

    let wanted = distinct(&ids);
    let mut found = HashMap::new();
    if !wanted.is_empty() {
        let awake = virtual_method(root, native, AWAKE, LAYOUT)?;
        // test dl, 4; je; call distance
        let call = [0xf6, 0xc2, 4, 0x74, 5, 0xe8];
        let filter = relative(root, awake + AWAKE_CALL, &call, &[], LAYOUT)?;
        let (before, after) = layout.objects_code;
        let objects = relative(root, filter + layout.objects, before, after, LAYOUT)?;
        let map = global(root, objects, LAYOUT)?;
        let ids = wanted.iter().map(|(_, id)| *id);
        found = find_objects(root, map, ids, "renderer_skin_objects")?;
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
        "bones_truncated": truncated,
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
    stage: &'static str,
) -> Result<HashMap<i32, u64>, Value> {
    const BUCKET: usize = 0x18;
    const EMPTY: u32 = u32::MAX;
    struct Probe {
        id: i32,
        hash: u32,
        /// 8 for each bucket, as is the mask.
        at: u32,
    }
    let header = unity_bytes(root, map, 0, 12, stage)?;
    let buckets = u64::from_le_bytes(header[..8].try_into().unwrap());
    let mask = u32::from_le_bytes(header[8..].try_into().unwrap());
    if !plausible_pointer(buckets) || mask % 8 != 0 || !(mask / 8 + 1).is_power_of_two() {
        let message = "the map of instance IDs is invalid";
        return Err(invalid(stage, map, message));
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
            .map_err(|error| staged_error(stage, buckets, error))?;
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
    Err(invalid(stage, map, message))
}

fn unsupported(stage: &'static str, address: u64, message: &str) -> Value {
    active_error(stage, address, "UnsupportedUnityRenderer", message.into())
}

fn invalid(stage: &str, address: u64, message: &str) -> Value {
    active_error(stage, address, "InvalidUnityRenderer", message.into())
}
