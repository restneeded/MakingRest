//! Reads the managed objects and native transforms of a Unity IL2CPP target. Nothing here knows a
//! particular game: adapters pass the objects to start from and the bone names to look for.

use crate::roots::MemoryAccess;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};

mod animator;
mod behaviour;
mod camera;
pub use camera::{CameraQuery, MAX_CAMERAS, inspect_cameras};
mod collider;
mod lifetime;
mod managed;
pub use lifetime::{Lifetime, LifetimeReader, NativeIdentity, Presence, SceneToken};
pub use managed::inspect_managed_object;
pub(crate) use managed::{ManagedClasses, StaticClasses};
mod mesh;
pub use mesh::{
    DEFAULT_MESH_BYTES, MAX_MESH_BYTES, MeshAt, MeshPart, MeshQuery, VERTEX_STREAMS, inspect_mesh,
};
mod native;
mod renderer;
mod rigidbody;
mod scene;
mod texture;
pub use texture::{
    DEFAULT_TEXTURE_BYTES, MAX_TEXTURE_BYTES, TextureAt, TextureQuery, inspect_texture,
};

const POINTER_SIZE: usize = 8;
/// How many references away from the first object [`find_reference`] looks.
const MAX_REFERENCE_DEPTH: usize = 3;
/// The most objects that [`find_reference`] queues.
const MAX_REFERENCE_NODES: usize = 64;
/// The most transforms of one native hierarchy.
const MAX_TRANSFORMS: usize = 2048;
/// The most transforms that one native hierarchy can have room for. Unity grows the room ahead of
/// the transforms, so this is far more than are read.
const MAX_TRANSFORM_CAPACITY: i32 = 1 << 20;
/// The most parents that are followed from one transform.
const MAX_TRANSFORM_DEPTH: usize = 128;
/// How many transforms, from the given one up, are tried as the root of the bones.
const MAX_ROOT_CANDIDATES: usize = 10;
/// A bone name is compared within its first bytes only.
const BONE_NAME_SIZE: usize = 32;
/// A local transform is a translation, a rotation and a scale, padded to this size.
const TRS_SIZE: usize = 48;

pub(crate) fn read_u64(root: &dyn MemoryAccess, address: u64) -> WbResult<u64> {
    let mut bytes = [0; POINTER_SIZE];
    bytes.copy_from_slice(&root.read_exact(address, POINTER_SIZE)?);
    Ok(u64::from_le_bytes(bytes))
}

pub(crate) fn read_i32(root: &dyn MemoryAccess, address: u64) -> WbResult<i32> {
    Ok(i32::from_le_bytes(
        root.read_exact(address, 4)?.try_into().unwrap(),
    ))
}

/// The addresses that a process can use for its own memory.
const USER_SPACE: std::ops::Range<u64> = 0x1_0000..0x7fff_ffff_0000;

/// Whether a value can be the address of an object: aligned, and in user space.
pub fn plausible_pointer(pointer: u64) -> bool {
    USER_SPACE.contains(&pointer) && pointer.is_multiple_of(8)
}

/// Reads a pointer, or `None` if it cannot be read or is not plausible.
pub fn read_plausible_pointer(root: &dyn MemoryAccess, address: u64) -> Option<u64> {
    read_u64(root, address)
        .ok()
        .filter(|pointer| plausible_pointer(*pointer))
}

/// How much of a managed class's name or namespace is read, with its terminating zero.
const CLASS_TEXT_SIZE: usize = 64;

/// The name of the IL2CPP class at `class`, which is never empty.
fn class_name(root: &dyn MemoryAccess, class: u64) -> Result<String, Value> {
    const STAGE: &str = "managed_type_name";
    let (name, address) = class_text(root, class, 0x10, STAGE)?;
    if name.is_empty() {
        return Err(invalid_class(STAGE, address, "the class name is empty"));
    }
    Ok(name)
}

/// The namespace of the IL2CPP class at `class`, which is empty for the global one.
fn class_namespace(root: &dyn MemoryAccess, class: u64) -> Result<String, Value> {
    Ok(class_text(root, class, 0x18, "managed_type_namespace")?.0)
}

/// The string that a class points to at `offset`, and its address. Such strings are not aligned.
fn class_text(
    root: &dyn MemoryAccess,
    class: u64,
    offset: u64,
    stage: &'static str,
) -> Result<(String, u64), Value> {
    let address = unity_pointer(root, class, offset, stage)?;
    Ok((
        managed_text(root, address, CLASS_TEXT_SIZE, stage)?,
        address,
    ))
}

/// Reads up to `size` bytes at a user-space `address`, and the failure that ended that early.
///
/// Memory ends at a page, and some providers fail a read that goes past its end instead of
/// returning the part before it. So each page is read on its own.
fn read_pages(
    root: &dyn MemoryAccess,
    address: u64,
    size: usize,
) -> (Vec<u8>, Option<TypedFailure>) {
    const PAGE_SIZE: u64 = 0x1000;
    let mut bytes = Vec::with_capacity(size);
    while bytes.len() < size {
        let at = address + bytes.len() as u64;
        let len = (size - bytes.len()).min((PAGE_SIZE - at % PAGE_SIZE) as usize);
        match root.read(at, len) {
            Ok(page) => {
                let got = page.len();
                bytes.extend(page);
                if got < len {
                    return (bytes, Some(TypedFailure::partial_read(len, got, at)));
                }
            }
            Err(error) => return (bytes, Some(error)),
        }
    }
    (bytes, None)
}

/// The string at `address`, which ends within `size` bytes.
fn managed_text(
    root: &dyn MemoryAccess,
    address: u64,
    size: usize,
    stage: &'static str,
) -> Result<String, Value> {
    let invalid = |message: &str| invalid_class(stage, address, message);
    if !USER_SPACE.contains(&address) {
        return Err(invalid("the string pointer is not a user-space address"));
    }
    // The string can be closer to the end of its region than the limit.
    let bytes = match read_pages(root, address, size) {
        (bytes, Some(error)) if bytes.is_empty() => {
            return Err(staged_error(stage, address, error));
        }
        (bytes, _) => bytes,
    };
    let length = bytes
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| invalid(&format!("the string has no end in {} bytes", bytes.len())))?;
    let text = std::str::from_utf8(&bytes[..length])
        .map_err(|_| invalid("the string is not valid UTF-8"))?;
    if text.chars().any(char::is_control) {
        return Err(invalid("the string has control characters"));
    }
    Ok(text.to_owned())
}

fn invalid_class(stage: &'static str, address: u64, message: &str) -> Value {
    json!({
        "stage": stage,
        "address": format!("0x{address:x}"),
        "error": {"code": "InvalidManagedClass", "message": message},
    })
}

/// The address of the concrete class of the managed object at `object`.
fn managed_class(root: &dyn MemoryAccess, object: u64) -> Result<u64, Value> {
    const STAGE: &str = "managed_class";
    let class = unity_pointer(root, object, 0, STAGE)?;
    if !plausible_pointer(class) {
        return Err(invalid_class(
            STAGE,
            class,
            "the class pointer is not an aligned user-space address",
        ));
    }
    Ok(class)
}

/// The name of the IL2CPP class at `class`, and its namespace unless that is the global one. An
/// error about the namespace has the `name` that was read before it.
fn class_identity(root: &dyn MemoryAccess, class: u64) -> Result<Value, Value> {
    let name = class_name(root, class)?;
    let namespace = class_namespace(root, class).map_err(|mut error| {
        error["name"] = json!(name);
        error
    })?;
    let mut out = json!({"name": name});
    if !namespace.is_empty() {
        out["namespace"] = json!(namespace);
    }
    Ok(out)
}

/// The pointer-aligned offsets of the fields that a managed class and its parents declare, sorted.
///
/// `None` when `class` is not a readable IL2CPP class, or is a system or engine type.
pub fn declared_field_offsets(root: &dyn MemoryAccess, class: u64) -> Option<Vec<u64>> {
    const MAX_PARENTS: usize = 8;
    const MAX_FIELDS: u16 = 512;
    const FIELD_SIZE: usize = 0x28;
    const MAX_OFFSET: u64 = 0x2000;

    let name = class_name(root, class).ok()?;
    if name == "String" || name.ends_with("[]") {
        return None;
    }
    let namespace = class_namespace(root, class);
    if namespace.is_ok_and(|name| name.starts_with("System") || name.starts_with("UnityEngine")) {
        return None;
    }

    let mut offsets = Vec::new();
    let mut declaring = class;
    for _ in 0..MAX_PARENTS {
        let count = root.read_exact(declaring + 0x11a, 2).ok()?;
        let count = u16::from_le_bytes(count.try_into().unwrap());
        if count > MAX_FIELDS {
            return None;
        }
        if count > 0 {
            let fields = read_plausible_pointer(root, declaring + 0x80)?;
            let fields = root.read_exact(fields, count as usize * FIELD_SIZE).ok()?;
            for field in fields.as_chunks::<FIELD_SIZE>().0 {
                if u64::from_le_bytes(field[0x10..0x18].try_into().unwrap()) != declaring {
                    return None;
                }
                let offset = u32::from_le_bytes(field[0x18..0x1c].try_into().unwrap()) as u64;
                if (0x10..MAX_OFFSET).contains(&offset) && offset.is_multiple_of(8) {
                    offsets.push(offset);
                }
            }
        }
        let Some(parent) = read_plausible_pointer(root, declaring + 0x58) else {
            break;
        };
        declaring = parent;
    }
    offsets.sort_unstable();
    offsets.dedup();
    (!offsets.is_empty()).then_some(offsets)
}

/// Searches the managed objects that `start` references through declared fields, nearest first,
/// and returns the first result of `terminal`.
///
/// `terminal` gets the address of an object and the offsets of its declared fields. It is not
/// called for `start`. The objects in `excluded` are never followed, and neither is another object
/// of the class of `start`.
pub fn find_reference<T>(
    root: &dyn MemoryAccess,
    start: u64,
    excluded: impl IntoIterator<Item = u64>,
    mut terminal: impl FnMut(u64, &[u64]) -> Option<T>,
) -> Option<T> {
    let mut objects: HashSet<u64> = excluded.into_iter().collect();
    objects.insert(start);
    let start_class = read_plausible_pointer(root, start)?;
    let mut classes = HashMap::new();
    let mut queue = VecDeque::from([(start, 0)]);
    let mut nodes = 0;
    while let Some((object, depth)) = queue.pop_front() {
        let Some(class) = read_plausible_pointer(root, object) else {
            continue;
        };
        if depth > 0 && class == start_class {
            continue;
        }
        let Some(offsets) = classes
            .entry(class)
            .or_insert_with(|| declared_field_offsets(root, class))
        else {
            continue;
        };
        if depth > 0
            && let Some(found) = terminal(object, offsets)
        {
            return Some(found);
        }
        if depth == MAX_REFERENCE_DEPTH {
            continue;
        }
        // One read normally covers the object. A static field's offset can reach past its end.
        let body = root
            .read_exact(object, *offsets.last()? as usize + POINTER_SIZE)
            .ok();
        for &mut offset in offsets {
            if nodes == MAX_REFERENCE_NODES {
                break;
            }
            let child = match &body {
                Some(body) => {
                    let at = offset as usize;
                    u64::from_le_bytes(body[at..at + POINTER_SIZE].try_into().unwrap())
                }
                None => read_u64(root, object + offset).unwrap_or(0),
            };
            if plausible_pointer(child) && objects.insert(child) {
                nodes += 1;
                queue.push_back((child, depth + 1));
            }
        }
    }
    None
}

/// Where the named bones are in a native Transform hierarchy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoneHierarchy {
    /// The address of the native hierarchy.
    pub address: u64,
    /// The address of its array of local transforms.
    pub transforms: u64,
    /// The address of its array of parent indexes.
    pub parents: u64,
    /// The lowest index among the bones and their ancestors.
    pub first: usize,
    /// The index of each bone in the order of the names, or -1 for an optional one that is
    /// missing.
    pub bones: Vec<i32>,
}

impl BoneHierarchy {
    /// The address of the local transform at `index`.
    pub fn transform_address(&self, index: usize) -> u64 {
        self.transforms + (index * TRS_SIZE) as u64
    }
}

/// One native Transform in a candidate-inspection subtree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CandidateJoint {
    /// Stable within this process, unlike the hierarchy index.
    pub id: u64,
    pub index: u32,
    pub parent: Option<u64>,
    pub name: Option<String>,
}

/// The native Transform nodes below one candidate-inspection root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CandidateHierarchy {
    pub address: u64,
    pub transforms: u64,
    pub parents: u64,
    pub pointers: u64,
    pub first: usize,
    pub joints: Vec<CandidateJoint>,
}

impl CandidateHierarchy {
    /// The address of the local transform at `index`.
    pub fn transform_address(&self, index: usize) -> u64 {
        self.transforms + (index * TRS_SIZE) as u64
    }
}

/// Lists every native Transform in the subtree rooted at `native`.
///
/// Names are optional and need not be unique; the native Transform address is the candidate's
/// identity. Other rigs that share the same hierarchy storage are excluded by the parent array.
pub(crate) fn candidate_hierarchy(
    root: &dyn MemoryAccess,
    native: u64,
) -> Option<CandidateHierarchy> {
    let (hierarchy, root_index) = transform_place(root, native)?;
    let header = HierarchyHeader::read(root, hierarchy).ok()?;
    let count = header.live_count(root).ok()?;
    if root_index >= count {
        return None;
    }
    let (transforms, parents_address) = (header.transforms, header.parents);
    let pointers_address = header.pointers;
    let parents = read_parents(root, parents_address, count as usize)?;
    let bytes = root
        .read_exact(pointers_address, count as usize * POINTER_SIZE)
        .ok()?;
    let pointers: Vec<u64> = bytes
        .as_chunks::<POINTER_SIZE>()
        .0
        .iter()
        .map(|bytes| u64::from_le_bytes(*bytes))
        .collect();
    let mut joints = Vec::new();
    for index in 0..count {
        if !is_descendant(&parents, index, root_index) {
            continue;
        }
        let id = pointers[index as usize];
        if id == 0 {
            continue;
        }
        let parent = (index != root_index && parents[index as usize] >= 0)
            .then(|| pointers[parents[index as usize] as usize])
            .filter(|parent| *parent != 0);
        let name = unity_pointer(root, id, 0x20, "transform_gameobject")
            .and_then(|object| game_object_name(root, object))
            .ok();
        joints.push(CandidateJoint {
            id,
            index: index as u32,
            parent,
            name,
        });
    }
    Some(CandidateHierarchy {
        address: hierarchy,
        transforms,
        parents: parents_address,
        pointers: pointers_address,
        first: root_index as usize,
        joints,
    })
}

/// Maps explicitly chosen joint names in one already owned candidate subtree.
pub(crate) fn map_candidate_bones(
    root: &dyn MemoryAccess,
    native: u64,
    names: &[&str],
    optional: &[&str],
) -> Option<BoneHierarchy> {
    let hierarchy = candidate_hierarchy(root, native)?;
    let bones = names
        .iter()
        .map(|wanted| {
            hierarchy
                .joints
                .iter()
                .find(|joint| joint.name.as_deref() == Some(*wanted))
                .map(|joint| joint.index as i32)
                .or_else(|| optional.contains(wanted).then_some(-1))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(BoneHierarchy {
        address: hierarchy.address,
        transforms: hierarchy.transforms,
        parents: hierarchy.parents,
        first: hierarchy.first,
        bones,
    })
}

/// Maps explicitly chosen joint names through a managed Component's native GameObject.
pub(crate) fn map_component_candidate_bones(
    root: &dyn MemoryAccess,
    component: u64,
    names: &[&str],
    optional: &[&str],
) -> Option<BoneHierarchy> {
    let native = read_plausible_pointer(root, component + 0x10)?;
    let object = read_plausible_pointer(root, native + 0x20)?;
    let transform = first_component(root, object)?;
    map_candidate_bones(root, transform, names, optional)
}

/// Samples candidate joints in one hierarchy block. A bad joint does not discard its siblings.
pub(crate) fn sample_candidate_joints(
    root: &dyn MemoryAccess,
    hierarchy: &CandidateHierarchy,
) -> Option<Vec<Option<[f32; 3]>>> {
    let last = hierarchy
        .joints
        .iter()
        .map(|joint| joint.index as usize)
        .max()?;
    let count = last.checked_sub(hierarchy.first)? + 1;
    let bytes = root
        .read_exact(
            hierarchy.transform_address(hierarchy.first),
            count * TRS_SIZE,
        )
        .ok()?;
    let parents = read_parents(root, hierarchy.parents, last + 1)?;
    let points = hierarchy
        .joints
        .iter()
        .map(|joint| world_position(&bytes, &parents, hierarchy.first, joint.index as usize))
        .collect();
    // Do not mix a new hierarchy topology with positions sampled from the old one.
    let header = root.read_exact(hierarchy.address + 0x10, 0x28).ok()?;
    let current_parents = read_parents(root, hierarchy.parents, last + 1)?;
    let pointers = root
        .read_exact(hierarchy.pointers, (last + 1) * POINTER_SIZE)
        .ok()?;
    let same_pointers = hierarchy.joints.iter().all(|joint| {
        let at = joint.index as usize * POINTER_SIZE;
        pointers[at..at + POINTER_SIZE] == joint.id.to_le_bytes()
    });
    (header[8..16] == hierarchy.transforms.to_le_bytes()
        && header[16..24] == hierarchy.parents.to_le_bytes()
        && header[32..40] == hierarchy.pointers.to_le_bytes()
        && current_parents == parents
        && same_pointers)
        .then_some(points)
}

/// Finds the bones called `names` below the native Transform at `native`, or below the nearest of
/// its ancestors that has them all.
///
/// A name that is also in `optional` can be missing, and the last one counts if there are several.
/// Any other name must be there exactly once. `debug` gets a line for each step of the search.
pub fn map_bones(
    root: &dyn MemoryAccess,
    native: u64,
    names: &[&str],
    optional: &[&str],
    debug: impl Fn(&str),
) -> Option<BoneHierarchy> {
    let hierarchy = read_plausible_pointer(root, native + 0x28)?;
    let root_index = read_i32(root, native + 0x30).ok()?;
    let header = HierarchyHeader::read(root, hierarchy).ok()?;
    let live = header.live_count(root);
    let (transforms, parents_address) = (header.transforms, header.parents);
    let (capacity, pointers) = (header.capacity, header.pointers);
    debug(&format!(
        "native={native:x} hierarchy={hierarchy:x} root={root_index} count={live:?} capacity={capacity} transforms={transforms:x} parents={parents_address:x} pointers={pointers:x}"
    ));
    let count = live.ok()?;
    if root_index < 0 || root_index >= count {
        return None;
    }
    let parents = read_parents(root, parents_address, count as usize)?;
    let pointer_bytes = root
        .read_exact(pointers, count as usize * POINTER_SIZE)
        .ok()?;
    let pointers: Vec<u64> = pointer_bytes
        .as_chunks::<POINTER_SIZE>()
        .0
        .iter()
        .map(|bytes| u64::from_le_bytes(*bytes))
        .collect();
    if pointers[root_index as usize] != native {
        return None;
    }
    let is_optional = |bone: usize| optional.contains(&names[bone]);
    let mut candidate = root_index;
    for _ in 0..MAX_ROOT_CANDIDATES {
        let mut bones = vec![-1i32; names.len()];
        let mut ambiguous = false;
        for index in 0..count {
            if !is_descendant(&parents, index, candidate) {
                continue;
            }
            let native = pointers[index as usize];
            if native == 0 {
                continue;
            }
            let Ok(object) = read_u64(root, native + 0x20) else {
                continue;
            };
            let Ok(name) = read_u64(root, object + 0x50) else {
                continue;
            };
            let Ok(bytes) = root.read_exact(name, BONE_NAME_SIZE) else {
                continue;
            };
            let length = bytes
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(bytes.len());
            let Ok(name) = std::str::from_utf8(&bytes[..length]) else {
                continue;
            };
            if let Some(bone) = names.iter().position(|wanted| *wanted == name) {
                if bones[bone] >= 0 && !is_optional(bone) {
                    ambiguous = true;
                    break;
                }
                bones[bone] = index;
            }
        }
        debug(&format!(
            "hierarchy={hierarchy:x} candidate={candidate} ambiguous={ambiguous} joints={bones:?}"
        ));
        if !ambiguous
            && bones
                .iter()
                .enumerate()
                .all(|(bone, index)| *index >= 0 || is_optional(bone))
        {
            let mut first = count;
            for &index in &bones {
                let mut index = index;
                for _ in 0..MAX_TRANSFORM_DEPTH {
                    if index < 0 {
                        break;
                    }
                    if index >= count {
                        return None;
                    }
                    first = first.min(index);
                    index = parents[index as usize];
                }
            }
            return Some(BoneHierarchy {
                address: hierarchy,
                transforms,
                parents: parents_address,
                first: first as usize,
                bones,
            });
        }
        candidate = parents[candidate as usize];
        if candidate < 0 || candidate >= count {
            break;
        }
    }
    None
}

/// Finds the bones owned by a managed Unity Component through its native GameObject.
///
/// This is Unity's ordinary `component.gameObject.transform` ownership route. It works for
/// game-specific MonoBehaviours without knowing their class, fields, or screen/view registry.
pub fn map_component_bones(
    root: &dyn MemoryAccess,
    component: u64,
    names: &[&str],
    optional: &[&str],
    debug: impl Fn(&str),
) -> Option<BoneHierarchy> {
    let native = read_plausible_pointer(root, component + 0x10)?;
    let object = read_plausible_pointer(root, native + 0x20)?;
    let transform = first_component(root, object)?;
    map_bones(root, transform, names, optional, debug)
}

pub fn sample_bones(
    root: &dyn MemoryAccess,
    hierarchy: &BoneHierarchy,
) -> Option<Vec<Option<[f32; 3]>>> {
    let first = hierarchy.first;
    let last = usize::try_from(hierarchy.bones.iter().copied().max()?).ok()?;
    let count = last.checked_sub(first)? + 1;
    if count > MAX_TRANSFORMS {
        return None;
    }
    let transforms = root
        .read_exact(hierarchy.transform_address(first), count * TRS_SIZE)
        .ok()?;
    let parents = read_parents(root, hierarchy.parents + first as u64 * 4, count)?;
    hierarchy
        .bones
        .iter()
        .map(|&index| match usize::try_from(index) {
            Ok(index) => world_position(&transforms, &parents, first, index).map(Some),
            Err(_) => Some(None),
        })
        .collect()
}

fn read_parents(root: &dyn MemoryAccess, address: u64, count: usize) -> Option<Vec<i32>> {
    let bytes = root.read_exact(address, count * 4).ok()?;
    Some(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| i32::from_le_bytes(*bytes))
            .collect(),
    )
}

fn is_descendant(parents: &[i32], mut index: i32, ancestor: i32) -> bool {
    for _ in 0..MAX_TRANSFORM_DEPTH {
        if index == ancestor {
            return true;
        }
        if index < 0 || index as usize >= parents.len() {
            return false;
        }
        index = parents[index as usize];
    }
    false
}

/// Applies the local transforms from the one at `index` up to its root. `transforms` and `parents`
/// start at the transform `first`.
fn world_position(
    transforms: &[u8],
    parents: &[i32],
    first: usize,
    index: usize,
) -> Option<[f32; 3]> {
    let local = index.checked_sub(first)?;
    let float = |index: usize, offset: usize| {
        let at = index * TRS_SIZE + offset;
        f32::from_le_bytes(transforms[at..at + 4].try_into().unwrap())
    };
    let mut value = [float(local, 0), float(local, 4), float(local, 8)];
    let mut parent = parents[local];
    for _ in 0..MAX_TRANSFORM_DEPTH {
        if parent == -1 {
            return value.iter().all(|value| value.is_finite()).then_some(value);
        }
        if parent < 0 || (parent as usize) < first || parent as usize >= first + parents.len() {
            return None;
        }
        let index = parent as usize - first;
        let x = value[0] * float(index, 32);
        let y = value[1] * float(index, 36);
        let z = value[2] * float(index, 40);
        let q = [
            float(index, 16),
            float(index, 20),
            float(index, 24),
            float(index, 28),
        ];
        let t = [
            2.0 * (q[1] * z - q[2] * y),
            2.0 * (q[2] * x - q[0] * z),
            2.0 * (q[0] * y - q[1] * x),
        ];
        value = [
            float(index, 0) + x + q[3] * t[0] + q[1] * t[2] - q[2] * t[1],
            float(index, 4) + y + q[3] * t[1] + q[2] * t[0] - q[0] * t[2],
            float(index, 8) + z + q[3] * t[2] + q[0] * t[1] - q[1] * t[0],
        ];
        parent = parents[index];
    }
    None
}

/// Reads the pointer at `address` + `offset`. A failure names its stage and address.
pub(crate) fn unity_pointer(
    root: &dyn MemoryAccess,
    address: u64,
    offset: u64,
    stage: &'static str,
) -> Result<u64, Value> {
    let bytes = unity_bytes(root, address, offset, POINTER_SIZE, stage)?;
    Ok(u64::from_le_bytes(bytes.try_into().unwrap()))
}

/// Reads `len` bytes at `address` + `offset`. A failure names its stage and address.
pub(crate) fn unity_bytes(
    root: &dyn MemoryAccess,
    address: u64,
    offset: u64,
    len: usize,
    stage: &'static str,
) -> Result<Vec<u8>, Value> {
    let target = address.checked_add(offset).ok_or_else(|| {
        json!({
            "stage": stage,
            "address": format!("0x{address:x}"),
            "error": {"code": "InvalidArgument", "message": "Unity address overflows"},
        })
    })?;
    root.read_exact(target, len)
        .map_err(|error| staged_error(stage, target, error))
}

fn staged_error(stage: &'static str, address: u64, error: TypedFailure) -> Value {
    json!({
        "stage": stage,
        "address": format!("0x{address:x}"),
        "error": ErrorValue::from(error),
    })
}

#[derive(Serialize)]
pub(crate) struct ErrorValue {
    code: String,
    message: String,
}

impl From<TypedFailure> for ErrorValue {
    fn from(error: TypedFailure) -> Self {
        Self {
            code: error.code,
            message: error.message,
        }
    }
}

fn unity_floats(bytes: &[u8], offsets: &[usize]) -> Vec<f32> {
    offsets
        .iter()
        .map(|offset| f32::from_le_bytes(bytes[*offset..*offset + 4].try_into().unwrap()))
        .collect()
}

/// Reports the hierarchy of the native Transform at `native`: the name, parent and local TRS of up to
/// `limit` nodes. With a limit of 1 the node is the Transform itself. A failure keeps the hops before
/// it and names its stage.
pub fn inspect_native_transform(root: &dyn MemoryAccess, native: u64, limit: usize) -> Value {
    let mut out = json!({"ok": false, "native_transform": format!("0x{native:x}")});
    let hierarchy = match unity_pointer(root, native, 0x28, "transform_hierarchy") {
        Ok(value) => value,
        Err(error) => {
            out["error"] = error;
            return out;
        }
    };
    let Some(root_index_address) = native.checked_add(0x30) else {
        out["error"] = json!({
            "stage": "transform_root_index",
            "error": {"code": "InvalidArgument", "message": "Transform address overflows"},
        });
        return out;
    };
    let root_index = match read_i32(root, root_index_address) {
        Ok(value) => value,
        Err(error) => {
            out["error"] = json!({
                "stage": "transform_root_index",
                "address": format!("0x{root_index_address:x}"),
                "error": ErrorValue::from(error),
            });
            return out;
        }
    };
    out["hierarchy_address"] = json!(format!("0x{hierarchy:x}"));
    out["root_index"] = json!(root_index);
    let header = match HierarchyHeader::read(root, hierarchy) {
        Ok(header) => header,
        Err(error) => {
            out["error"] = error;
            return out;
        }
    };
    let (transforms, parents_address) = (header.transforms, header.parents);
    let pointers = header.pointers;
    out["capacity"] = json!(header.capacity);
    out["transforms"] = json!(format!("0x{transforms:x}"));
    out["parents"] = json!(format!("0x{parents_address:x}"));
    out["pointers"] = json!(format!("0x{pointers:x}"));
    let count = match header.live_count(root) {
        Ok(count) => count,
        Err(error) => {
            out["error"] = error;
            return out;
        }
    };
    out["count"] = json!(count);
    if root_index < 0 || root_index >= count {
        out["error"] = invalid_hierarchy(count, root_index);
        return out;
    }
    let parent_bytes = match root.read_exact(parents_address, count as usize * 4) {
        Ok(value) => value,
        Err(error) => {
            out["error"] = json!({
                "stage": "hierarchy_parents",
                "address": format!("0x{parents_address:x}"),
                "error": ErrorValue::from(error),
            });
            return out;
        }
    };
    let pointer_bytes = match root.read_exact(pointers, count as usize * 8) {
        Ok(value) => value,
        Err(error) => {
            out["error"] = json!({
                "stage": "hierarchy_pointers",
                "address": format!("0x{pointers:x}"),
                "error": ErrorValue::from(error),
            });
            return out;
        }
    };
    if u64::from_le_bytes(
        pointer_bytes[root_index as usize * 8..root_index as usize * 8 + 8]
            .try_into()
            .unwrap(),
    ) != native
    {
        out["error"] = mismatched_transform();
        return out;
    }
    out["ok"] = json!(true);
    let mut nodes = Vec::new();
    let first = if limit == 1 { root_index as usize } else { 0 };
    for index in first..count as usize {
        if nodes.len() == limit {
            break;
        }
        let node_native =
            u64::from_le_bytes(pointer_bytes[index * 8..index * 8 + 8].try_into().unwrap());
        let parent = i32::from_le_bytes(parent_bytes[index * 4..index * 4 + 4].try_into().unwrap());
        let mut node = json!({
            "index": index,
            "parent": parent,
            "native_transform": format!("0x{node_native:x}"),
        });
        if node_native != 0 {
            let name = unity_pointer(root, node_native, 0x20, "transform_gameobject")
                .and_then(|object| game_object_name(root, object));
            match name {
                Ok(name) => node["name"] = json!(name),
                Err(error) => node["name_error"] = error,
            }
        }
        match unity_bytes(root, transforms, index as u64 * 48, 48, "local_trs") {
            Ok(bytes) => {
                node["translation"] = json!(unity_floats(&bytes, &[0, 4, 8]));
                node["rotation"] = json!(unity_floats(&bytes, &[12, 16, 20, 24]));
                node["scale"] = json!(unity_floats(&bytes, &[28, 32, 36]));
            }
            Err(error) => node["trs_error"] = error,
        }
        nodes.push(node);
    }
    if limit != 0 {
        out["nodes"] = json!(nodes);
    }
    out
}

fn invalid_hierarchy(count: i32, root_index: i32) -> Value {
    json!({
        "stage": "hierarchy_header",
        "error": {"code": "InvalidUnityHierarchy", "message": format!("count {count}, root index {root_index}")},
    })
}

/// What a native transform hierarchy has at 0x10.
struct HierarchyHeader {
    /// How many Transforms it has room for.
    capacity: i32,
    transforms: u64,
    parents: u64,
    /// The address of how many Transforms it has now.
    live: u64,
    pointers: u64,
}

impl HierarchyHeader {
    fn read(root: &dyn MemoryAccess, hierarchy: u64) -> Result<Self, Value> {
        let bytes = unity_bytes(root, hierarchy, 0x10, 0x28, "hierarchy_header")?;
        let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        Ok(Self {
            capacity: i32::from_le_bytes(bytes[..4].try_into().unwrap()),
            transforms: word(8),
            parents: word(16),
            live: word(24),
            pointers: word(32),
        })
    }

    /// How many Transforms the hierarchy has, which is from 1 to [`MAX_TRANSFORMS`] and not more
    /// than it has room for.
    fn live_count(&self, root: &dyn MemoryAccess) -> Result<i32, Value> {
        let capacity = self.capacity;
        let invalid = |stage: &str, message: String| {
            json!({
                "stage": stage,
                "error": {"code": "InvalidUnityHierarchy", "message": message},
            })
        };
        if !(1..=MAX_TRANSFORM_CAPACITY).contains(&capacity) {
            return Err(invalid("hierarchy_header", format!("capacity {capacity}")));
        }
        const STAGE: &str = "hierarchy_count";
        let count = unity_bytes(root, self.live, 0, 4, STAGE)?;
        let count = i32::from_le_bytes(count.try_into().unwrap());
        if count <= 0 || count > MAX_TRANSFORMS as i32 || count > capacity {
            let mut error = invalid(STAGE, format!("count {count}, capacity {capacity}"));
            error["address"] = json!(format!("0x{:x}", self.live));
            return Err(error);
        }
        Ok(count)
    }
}

fn mismatched_transform() -> Value {
    json!({
        "stage": "hierarchy_root_identity",
        "error": {"code": "UnityTransformMismatch", "message": "the hierarchy root pointer does not match the native transform"},
    })
}

/// A native Transform's place in its hierarchy, and where that keeps its parents and Transforms.
struct HierarchyPlace {
    native: u64,
    hierarchy: u64,
    index: i32,
    count: i32,
    /// The translation, rotation and scale of each Transform.
    transforms: u64,
    /// The index of each Transform's parent, an `i32` that is -1 for a root.
    parents: u64,
    /// The address of each Transform.
    pointers: u64,
}

/// Whether the native component at `native` is a Transform: the hierarchy it points to has it at the
/// index it says. The error is the first step that did not hold.
pub fn check_native_transform(root: &dyn MemoryAccess, native: u64) -> Result<(), Value> {
    hierarchy_place(root, native).map(|_| ())
}

fn hierarchy_place(root: &dyn MemoryAccess, native: u64) -> Result<HierarchyPlace, Value> {
    let hierarchy = unity_pointer(root, native, 0x28, "transform_hierarchy")?;
    let index = unity_bytes(root, native, 0x30, 4, "transform_root_index")?;
    let index = i32::from_le_bytes(index.try_into().unwrap());
    let header = HierarchyHeader::read(root, hierarchy)?;
    let count = header.live_count(root)?;
    let (parents, pointers) = (header.parents, header.pointers);
    if index < 0 || index >= count {
        return Err(invalid_hierarchy(count, index));
    }
    if unity_pointer(root, pointers, index as u64 * 8, "hierarchy_pointers")? != native {
        return Err(mismatched_transform());
    }
    Ok(HierarchyPlace {
        native,
        hierarchy,
        index,
        count,
        transforms: header.transforms,
        parents,
        pointers,
    })
}

/// The object lists of a native GameObjectManager that are walked unless others are asked for: the
/// offsets of the pointers to their first nodes. The pointer to a list's end is right before that.
pub const GAME_OBJECT_LISTS: [u64; 5] = [0x18, 0x28, 0x08, 0x20, 0x30];
/// The most GameObjects one inspection reports.
pub const MAX_GAME_OBJECTS: usize = 256;
/// The most nodes that can be asked for of each list.
pub const MAX_LIST_NODES: usize = 65536;
/// The most lists of one inspection.
const MAX_LISTS: usize = 16;
/// The most components that are read of one GameObject.
const MAX_COMPONENTS: u32 = 256;
/// The most failed nodes that a list describes. All of them are counted.
const MAX_NODE_ERRORS: usize = 16;
/// How much of a GameObject's name is read.
const NAME_SIZE: usize = 64;

/// The name of the native GameObject at `object`, cut to its first 64 bytes.
fn game_object_name(root: &dyn MemoryAccess, object: u64) -> Result<String, Value> {
    let name = unity_pointer(root, object, 0x50, "gameobject_name")?;
    let bytes = unity_bytes(root, name, 0, NAME_SIZE, "gameobject_name")?;
    let length = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    Ok(String::from_utf8_lossy(&bytes[..length]).into_owned())
}

/// The highest layer that Unity lets a GameObject have.
const MAX_LAYER: u32 = 31;
/// Where a native GameObject has its layer (u32), its tag ID (u16) and its own active state (u8).
/// They are the same in the Windows x64 players of Unity 6000.0 and 6000.3.
const LAYER: u64 = 0x40;
const TAG: u64 = 0x44;
const ACTIVE_SELF: u64 = 0x46;

/// Adds the `layer`, `tag` and `active_self` of the native GameObject at `object`, or for each the
/// staged error of its own. A value that Unity does not allow is the `value` of its error.
fn add_properties(root: &dyn MemoryAccess, object: u64, out: &mut Value) {
    // Together they are one small read. Only if that fails does each need its own.
    let all = unity_bytes(root, object, LAYER, 7, "gameobject_properties").ok();
    let bytes = |offset: u64, len: usize, stage| match &all {
        Some(all) => Ok(all[(offset - LAYER) as usize..][..len].to_vec()),
        None => unity_bytes(root, object, offset, len, stage),
    };
    let invalid = |offset: u64, stage: &str, value: u32, message: &str| {
        json!({
            "stage": stage,
            "address": format!("0x{:x}", object + offset),
            "value": value,
            "error": {"code": "InvalidGameObject", "message": message},
        })
    };

    let stage = "gameobject_layer";
    let layer = bytes(LAYER, 4, stage).and_then(|bytes| {
        let layer = u32::from_le_bytes(bytes.try_into().unwrap());
        if layer > MAX_LAYER {
            return Err(invalid(LAYER, stage, layer, "a layer is from 0 to 31"));
        }
        Ok(layer)
    });
    match layer {
        Ok(layer) => out["layer"] = json!(layer),
        Err(error) => out["layer_error"] = error,
    }

    match bytes(TAG, 2, "gameobject_tag") {
        Ok(tag) => out["tag"] = json!(u16::from_le_bytes(tag.try_into().unwrap())),
        Err(error) => out["tag_error"] = error,
    }

    let stage = "gameobject_active_self";
    let active = bytes(ACTIVE_SELF, 1, stage).and_then(|bytes| match bytes[0] {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(invalid(
            ACTIVE_SELF,
            stage,
            other.into(),
            "an active state is 0 or 1",
        )),
    });
    match active {
        Ok(active) => out["active_self"] = json!(active),
        Err(error) => out["active_error"] = error,
    }
}

/// Where a native GameObject or component has its instance ID (i32), as every Unity object. The
/// Windows x64 players of Unity 6000.0 and 6000.3 both say so themselves, in
/// `Object.GetOffsetOfInstanceIDInCPlusPlusObject`. 6000.3 calls it an `EntityId`.
const INSTANCE_ID: u64 = 0x8;

/// Adds the `instance_id` of the native Unity object at `object`, or an `instance_id_error`.
fn add_instance_id(root: &dyn MemoryAccess, object: u64, out: &mut Value) {
    match unity_bytes(root, object, INSTANCE_ID, 4, "instance_id") {
        Ok(id) => out["instance_id"] = json!(i32::from_le_bytes(id.try_into().unwrap())),
        Err(error) => out["instance_id_error"] = error,
    }
}

/// Where a native GameObject has the flags (u32) of every Unity object. They are the same in the
/// Windows x64 players of Unity 6000.0 and 6000.3, as are the two below.
const OBJECT_FLAGS: u64 = 0xc;
/// The flag of an object that belongs to an asset, such as a prefab. `GameObject::IsActive` takes
/// such a GameObject for inactive, whatever its own active state is.
const PERSISTENT: u32 = 1 << 20;
/// Where a native GameObject caches whether it is active in its hierarchy: 0, 1, or 0xff while that
/// is not computed.
const ACTIVE_CACHE: u64 = 0x47;
/// The most ancestors whose active state is read for one GameObject.
const MAX_ACTIVE_ANCESTORS: usize = 256;

/// The stages of an `active_hierarchy_error`: the GameObject's own Transform, the parent indices of
/// its hierarchy, the Transform or GameObject of an ancestor, an active state, and Unity's cache.
const ACTIVE_TRANSFORM: &str = "active_transform";
const ACTIVE_HIERARCHY: &str = "active_hierarchy";
const ACTIVE_ANCESTOR: &str = "active_ancestor";
const ACTIVE_STATE: &str = "active_state";
const ACTIVE_CACHED: &str = "active_cache";

fn active_error(stage: &str, address: u64, code: &str, message: String) -> Value {
    json!({
        "stage": stage,
        "address": format!("0x{address:x}"),
        "error": {"code": code, "message": message},
    })
}

/// The error of something in a hierarchy that does not fit the rest of it.
fn invalid_hierarchy_link(stage: &str, address: u64, message: String) -> Value {
    active_error(stage, address, "InvalidUnityHierarchy", message)
}

/// Adds whether the native GameObject at `object` is `active_in_hierarchy`, or the
/// `active_hierarchy_error` that keeps this unknown. The rest of its report is already in `out`, and
/// `transform` is the first of its components that is a native Transform.
fn add_active_in_hierarchy(
    root: &dyn MemoryAccess,
    object: u64,
    transform: Option<&HierarchyPlace>,
    out: &mut Value,
) {
    let active = active_in_hierarchy(root, object, transform, out).and_then(|active| {
        // The cache can only contradict the states. It is no answer where they give none.
        let cached = unity_bytes(root, object, ACTIVE_CACHE, 1, ACTIVE_CACHED);
        match cached.as_deref() {
            Ok([cached @ (0 | 1)]) if (*cached == 1) != active => {
                let mut error = active_error(
                    ACTIVE_CACHED,
                    object + ACTIVE_CACHE,
                    "UnityActiveStateMismatch",
                    "the cached state of the GameObject is not the one of its hierarchy".into(),
                );
                error["computed"] = json!(active);
                error["cached"] = json!(*cached == 1);
                Err(error)
            }
            _ => Ok(active),
        }
    });
    match active {
        Ok(active) => out["active_in_hierarchy"] = json!(active),
        Err(mut error) => {
            if let Some(active) = out.get("active_self") {
                error["active_self"] = active.clone();
            }
            out["active_hierarchy_error"] = error;
        }
    }
}

/// Computes what `GameObject::IsActive` does without its cache: the GameObject and all of its
/// ancestors are active themselves, and none is persistent. The first that is not decides it.
fn active_in_hierarchy(
    root: &dyn MemoryAccess,
    object: u64,
    transform: Option<&HierarchyPlace>,
    report: &Value,
) -> Result<bool, Value> {
    // What the report says of the GameObject itself is not read again, so the two always agree.
    match report["active_self"].as_bool() {
        Some(true) => {}
        Some(false) => return Ok(false),
        None => {
            let mut error = report["active_error"].clone();
            error["stage"] = json!(ACTIVE_STATE);
            return Err(error);
        }
    }
    let flags = unity_bytes(root, object, OBJECT_FLAGS, 4, ACTIVE_STATE)?;
    if u32::from_le_bytes(flags.try_into().unwrap()) & PERSISTENT != 0 {
        return Ok(false);
    }

    let place = owned_transform(root, object, transform, report, ACTIVE_TRANSFORM)?;
    let mut index = place.index;
    let mut visited = HashSet::from([index]);
    loop {
        // The ancestor that is looked for now: 1 is the parent.
        let ancestor = visited.len();
        let at = |mut error: Value| {
            error["ancestor"] = json!(ancestor);
            error
        };
        let offset = index as u64 * 4;
        let parent = unity_bytes(root, place.parents, offset, 4, ACTIVE_HIERARCHY).map_err(at)?;
        let parent = i32::from_le_bytes(parent.try_into().unwrap());
        if parent == -1 {
            return Ok(true);
        }
        let problem = if !(0..place.count).contains(&parent) {
            Some(format!(
                "parent index {parent} of {} Transforms",
                place.count
            ))
        } else if visited.contains(&parent) {
            Some(format!("parent index {parent} is a cycle"))
        } else if ancestor > MAX_ACTIVE_ANCESTORS {
            Some(format!("more than {MAX_ACTIVE_ANCESTORS} ancestors"))
        } else {
            None
        };
        if let Some(problem) = problem {
            return Err(at(active_error(
                ACTIVE_HIERARCHY,
                place.parents + offset,
                "InvalidUnityHierarchy",
                problem,
            )));
        }
        if !ancestor_is_active(root, place, parent).map_err(at)? {
            return Ok(false);
        }
        visited.insert(parent);
        index = parent;
    }
}

/// The Transform of the native GameObject at `object`, or an error of `stage`. `report` has the
/// components already, and `transform` is the first of them that is a native Transform.
fn owned_transform<'a>(
    root: &dyn MemoryAccess,
    object: u64,
    transform: Option<&'a HierarchyPlace>,
    report: &Value,
    stage: &'static str,
) -> Result<&'a HierarchyPlace, Value> {
    let Some(place) = transform else {
        let mut error = active_error(
            stage,
            object,
            "MissingUnityTransform",
            "no component that was read is a native Transform".into(),
        );
        let first = &report["components"][0]["transform_error"];
        for cause in [&report["components_error"], first] {
            if !cause.is_null() {
                error["cause"] = cause.clone();
                break;
            }
        }
        return Err(error);
    };
    let owner = unity_pointer(root, place.native, 0x20, stage)?;
    if owner != object {
        return Err(active_error(
            stage,
            place.native + 0x20,
            "UnityTransformMismatch",
            format!("the Transform belongs to the GameObject 0x{owner:x}"),
        ));
    }
    Ok(place)
}

/// Whether the GameObject of the Transform at `index` is active itself and not persistent.
fn ancestor_is_active(
    root: &dyn MemoryAccess,
    place: &HierarchyPlace,
    index: i32,
) -> Result<bool, Value> {
    let invalid =
        |address, message: String| invalid_hierarchy_link(ACTIVE_ANCESTOR, address, message);
    let slot = index as u64 * 8;
    let native = unity_pointer(root, place.pointers, slot, ACTIVE_ANCESTOR)?;
    if !plausible_pointer(native) {
        let message = format!("0x{native:x} is no Transform");
        return Err(invalid(place.pointers + slot, message));
    }
    // Its GameObject, its hierarchy, and its index there.
    let links = unity_bytes(root, native, 0x20, 0x14, ACTIVE_ANCESTOR)?;
    let word = |at: usize| u64::from_le_bytes(links[at..at + 8].try_into().unwrap());
    let (object, hierarchy) = (word(0), word(8));
    let own_index = i32::from_le_bytes(links[16..].try_into().unwrap());
    if (hierarchy, own_index) != (place.hierarchy, index) {
        let message =
            format!("the Transform has index {own_index} of the hierarchy 0x{hierarchy:x}");
        return Err(invalid(native + 0x28, message));
    }
    if !plausible_pointer(object) {
        let message = format!("0x{object:x} is no GameObject");
        return Err(invalid(native + 0x20, message));
    }

    // One small read has both the flags and the active state.
    let len = (ACTIVE_SELF + 1 - OBJECT_FLAGS) as usize;
    let state = unity_bytes(root, object, OBJECT_FLAGS, len, ACTIVE_STATE)?;
    let flags = u32::from_le_bytes(state[..4].try_into().unwrap());
    match state[len - 1] {
        0 => Ok(false),
        1 => Ok(flags & PERSISTENT == 0),
        other => {
            let mut error = active_error(
                ACTIVE_STATE,
                object + ACTIVE_SELF,
                "InvalidGameObject",
                "an active state is 0 or 1".into(),
            );
            error["value"] = json!(other);
            Err(error)
        }
    }
}

/// The address of a native GameObject's component array.
pub(crate) fn component_array(root: &dyn MemoryAccess, object: u64) -> Result<u64, Value> {
    unity_pointer(root, object, 0x20, "component_array")
}

/// How many components a native GameObject says it has.
pub(crate) fn component_count(root: &dyn MemoryAccess, object: u64) -> Result<u32, Value> {
    let bytes = unity_bytes(root, object, 0x30, 4, "component_count")?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

/// The native component at `index` of the component array at `array`.
pub(crate) fn component_at(root: &dyn MemoryAccess, array: u64, index: u32) -> Result<u64, Value> {
    unity_pointer(root, array, u64::from(index) * 0x10 + 8, "component_native")
}

/// The managed handle of a native component without its tag bits, 0 if it has none.
pub(crate) fn managed_handle(root: &dyn MemoryAccess, native: u64) -> Result<u64, Value> {
    Ok(unity_pointer(root, native, 0x18, "component_handle")? & !7)
}

/// The managed object that a handle holds, or `None` for no handle.
pub(crate) fn managed_object(root: &dyn MemoryAccess, handle: u64) -> Result<Option<u64>, Value> {
    if handle == 0 {
        return Ok(None);
    }
    unity_pointer(root, handle, 0, "component_managed").map(Some)
}

/// One node of a GameObjectManager's list.
#[derive(Debug, Clone, PartialEq)]
pub struct GameObjectNode {
    pub address: u64,
    /// The native GameObject, or the staged failure to read it. Later nodes can still follow.
    pub object: Result<u64, Value>,
}

/// Walks one list of a native GameObjectManager. It ends at a null node, at the list's end pointer,
/// at a node it has already been to, at the node limit, or at a next pointer it cannot read.
///
/// The node at the end pointer is not visited. Where that is the last node and not a sentinel, its
/// object is found only through another list offset.
pub struct GameObjectNodes<'a> {
    root: &'a dyn MemoryAccess,
    first: u64,
    end: u64,
    max_nodes: usize,
    last: Option<u64>,
    visited: HashSet<u64>,
    stopped: Option<&'static str>,
    error: Option<Value>,
}

impl<'a> GameObjectNodes<'a> {
    /// Starts at the list whose first pointer is at `gom` + `list_offset`.
    pub fn new(
        root: &'a dyn MemoryAccess,
        gom: u64,
        list_offset: u64,
        max_nodes: usize,
    ) -> Result<Self, Value> {
        let first = unity_pointer(root, gom, list_offset, "list_first")?;
        let end = list_offset.checked_sub(8).ok_or_else(|| {
            json!({
                "stage": "list_end",
                "error": {"code": "InvalidArgument", "message": "a list offset is at least 8"},
            })
        })?;
        let end = unity_pointer(root, gom, end, "list_end")?;
        Ok(Self {
            root,
            first,
            end,
            max_nodes,
            last: None,
            visited: HashSet::new(),
            stopped: None,
            error: None,
        })
    }

    /// Why the walk ended: `null`, `end`, `cycle`, `node_limit` or `error`. `None` while it goes on.
    pub fn stopped(&self) -> Option<&'static str> {
        self.stopped
    }

    /// The staged failure that ended the walk.
    pub fn error(&self) -> Option<&Value> {
        self.error.as_ref()
    }
}

impl Iterator for GameObjectNodes<'_> {
    type Item = GameObjectNode;

    fn next(&mut self) -> Option<GameObjectNode> {
        if self.stopped.is_some() {
            return None;
        }
        let address = match self.last {
            None => self.first,
            Some(last) => match unity_pointer(self.root, last, 8, "node_next") {
                Ok(next) => next,
                Err(error) => {
                    self.error = Some(error);
                    self.stopped = Some("error");
                    return None;
                }
            },
        };
        self.stopped = if address == 0 {
            Some("null")
        } else if address == self.end {
            Some("end")
        } else if self.visited.contains(&address) {
            Some("cycle")
        } else if self.visited.len() >= self.max_nodes {
            Some("node_limit")
        } else {
            None
        };
        if self.stopped.is_some() {
            return None;
        }
        self.visited.insert(address);
        self.last = Some(address);
        Some(GameObjectNode {
            address,
            object: unity_pointer(self.root, address, 0x10, "node_object"),
        })
    }
}

/// Where a native GameObjectManager is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameObjectManager {
    /// At this address.
    At(u64),
    /// Where the pointer at this address points, such as a global of UnityPlayer.dll.
    PointedToBy(u64),
}

impl GameObjectManager {
    /// Where it is, which is added as `gom`. Adds the `error` instead if its pointer cannot be read.
    fn find(self, root: &dyn MemoryAccess, out: &mut Value) -> Option<u64> {
        let gom = match self {
            Self::At(gom) => gom,
            Self::PointedToBy(slot) => {
                out["gom_pointer"] = json!(format!("0x{slot:x}"));
                match unity_pointer(root, slot, 0, "gom_pointer") {
                    Ok(gom) => gom,
                    Err(error) => {
                        out["error"] = error;
                        return None;
                    }
                }
            }
        };
        out["gom"] = json!(format!("0x{gom:x}"));
        Some(gom)
    }
}

/// Which GameObjects [`inspect_game_objects`] reports.
#[derive(Debug, Clone)]
pub struct GameObjectQuery<'a> {
    pub manager: GameObjectManager,
    /// The offsets of the lists' first pointers, normally [`GAME_OBJECT_LISTS`].
    pub lists: &'a [u64],
    /// Only GameObjects whose name contains this.
    pub name: Option<&'a str>,
    /// The most GameObjects in the report, from 1 to [`MAX_GAME_OBJECTS`].
    pub limit: usize,
    /// The most nodes that are followed in each list, from 1 to [`MAX_LIST_NODES`].
    pub max_nodes: usize,
}

impl GameObjectQuery<'_> {
    /// Fails if a limit or a list offset is out of range. Reads nothing.
    pub fn check(&self) -> WbResult<()> {
        if !(1..=MAX_GAME_OBJECTS).contains(&self.limit) {
            return Err(TypedFailure::invalid_argument(
                format!(
                    "GameObject limit {} is outside 1..={MAX_GAME_OBJECTS}",
                    self.limit
                ),
                format!("use a limit from 1 to {MAX_GAME_OBJECTS}"),
            ));
        }
        if !(1..=MAX_LIST_NODES).contains(&self.max_nodes) {
            return Err(TypedFailure::invalid_argument(
                format!(
                    "node limit {} is outside 1..={MAX_LIST_NODES}",
                    self.max_nodes
                ),
                format!("use a node limit from 1 to {MAX_LIST_NODES}"),
            ));
        }
        if !(1..=MAX_LISTS).contains(&self.lists.len()) {
            return Err(TypedFailure::invalid_argument(
                format!("{} GameObject lists were given", self.lists.len()),
                format!("use 1 to {MAX_LISTS} list offsets"),
            ));
        }
        if let Some(list) = self
            .lists
            .iter()
            .find(|list| !(8..=0x1000).contains(*list) || !list.is_multiple_of(8))
        {
            return Err(TypedFailure::invalid_argument(
                format!("0x{list:x} is not the offset of a GameObject list"),
                "use multiples of 8 from 0x8 to 0x1000, such as 0x18",
            ));
        }
        Ok(())
    }
}

/// The first native component of a native GameObject, if it has any.
fn first_component(root: &dyn MemoryAccess, object: u64) -> Option<u64> {
    if read_i32(root, object + 0x30).ok()? == 0 {
        return None;
    }
    let array = read_plausible_pointer(root, object + 0x20)?;
    read_plausible_pointer(root, array + 8)
}

/// The hierarchy of a native Transform and its index there, or `None` if `native` is no Transform.
/// This is the check of [`check_native_transform`] without a report.
fn transform_place(root: &dyn MemoryAccess, native: u64) -> Option<(u64, i32)> {
    let hierarchy = read_plausible_pointer(root, native + 0x28)?;
    let index = read_i32(root, native + 0x30).ok()?;
    let header = HierarchyHeader::read(root, hierarchy).ok()?;
    if index < 0 || index >= header.live_count(root).ok()? {
        return None;
    }
    let pointers = Some(header.pointers).filter(|at| plausible_pointer(*at))?;
    (read_u64(root, pointers + index as u64 * 8).ok()? == native).then_some((hierarchy, index))
}

/// Reports the GameObjects in the lists of a native GameObjectManager, each once, with their
/// components as in [`inspect_game_object`].
///
/// `ok` says that at least one list was walked without a failure. Each list says why its walk
/// `stopped`. A node that cannot be read is among the `node_errors` of its list, and so is a
/// GameObject whose name cannot be read while a name is looked for.
pub fn inspect_game_objects(
    root: &dyn MemoryAccess,
    query: &GameObjectQuery<'_>,
) -> WbResult<Value> {
    query.check()?;
    let mut out = json!({"ok": false, "lists": [], "objects": []});
    let Some(gom) = query.manager.find(root, &mut out) else {
        return Ok(out);
    };
    let mut seen = HashSet::new();
    let mut objects = Vec::new();
    let mut lists = Vec::new();
    for &offset in query.lists {
        lists.push(inspect_list(
            root,
            query,
            gom,
            offset,
            &mut seen,
            &mut objects,
        ));
    }
    out["ok"] = json!(lists.iter().any(|list| list.get("error").is_none()));
    out["truncated"] = json!(
        lists
            .iter()
            .any(|list| list["stopped"] == "object_limit" || list["stopped"] == "node_limit")
    );
    out["lists"] = json!(lists);
    out["objects"] = json!(objects);
    Ok(out)
}

/// Adds the wanted objects of one list that are not in `seen`, and reports on the walk.
fn inspect_list(
    root: &dyn MemoryAccess,
    query: &GameObjectQuery<'_>,
    gom: u64,
    offset: u64,
    seen: &mut HashSet<u64>,
    objects: &mut Vec<Value>,
) -> Value {
    let mut out = json!({"offset": format!("0x{offset:x}"), "nodes": 0});
    if objects.len() >= query.limit {
        out["stopped"] = json!("object_limit");
        return out;
    }
    let mut nodes = match GameObjectNodes::new(root, gom, offset, query.max_nodes) {
        Ok(nodes) => nodes,
        Err(error) => {
            out["stopped"] = json!("error");
            out["error"] = error;
            return out;
        }
    };
    out["first"] = json!(format!("0x{:x}", nodes.first));
    out["end"] = json!(format!("0x{:x}", nodes.end));
    let mut errors = Vec::new();
    let mut failed = 0;
    while objects.len() < query.limit
        && let Some(node) = nodes.next()
    {
        let mut fail = |mut error: Value| {
            failed += 1;
            if errors.len() < MAX_NODE_ERRORS {
                error["node"] = json!(format!("0x{:x}", node.address));
                errors.push(error);
            }
        };
        let object = match node.object {
            Ok(object) => object,
            Err(error) => {
                fail(error);
                continue;
            }
        };
        if !seen.insert(object) {
            continue;
        }
        let name = game_object_name(root, object);
        if let Some(wanted) = query.name {
            match name {
                Ok(ref name) if name.contains(wanted) => {}
                Ok(_) => continue,
                Err(error) => {
                    fail(error);
                    continue;
                }
            }
        }
        let mut report = game_object_report(root, object, name);
        report["node"] = json!(format!("0x{:x}", node.address));
        report["list"] = out["offset"].clone();
        objects.push(report);
    }
    out["nodes"] = json!(nodes.visited.len());
    out["stopped"] = json!(nodes.stopped().unwrap_or("object_limit"));
    if let Some(error) = nodes.error() {
        out["error"] = error.clone();
    }
    if failed > 0 {
        out["node_error_count"] = json!(failed);
        out["node_errors"] = json!(errors);
    }
    out
}

/// Reports the native GameObject at `object`: its name, and the native and managed address of each
/// component with whether it is a native Transform. A managed object has its `managed_type`, or a
/// `managed_type_error` that leaves the rest of the report as it is. `ok` is false if the name or
/// the component array could not be read; what was read before that is kept.
///
/// The GameObject and each component have the `instance_id` of the native object as Unity keeps it:
/// signed, and 0 for one that is not registered, or an `instance_id_error`.
///
/// A component whose managed class is or inherits from `UnityEngine.Behaviour`, as every script
/// does, also has its own state `enabled`, whatever that of its GameObject is. It is an
/// `enabled_error` if the class, one of its parents or the state cannot be read or is invalid. Other
/// components have neither, also those with an enabled state of another kind, and so has one without
/// a managed object, of which this is not known. No error of a component changes `ok`.
///
/// A component whose managed class is or inherits from `UnityEngine.Renderer` has a `renderer`
/// instead, with its own `enabled` and with `visible`, which is what Unity's `isVisible` is. It is a
/// `renderer_error` if its native object, the version of Unity or one of the two is not certain.
/// It also has `bounds`, the `center` and `extents` in the world that Unity's `bounds` has. They are
/// a `renderer_bounds_error` beside it if they are invalid or Unity has yet to compute them, as
/// after its Transform has moved. Its `materials` are the native Materials of Unity's
/// `sharedMaterials`, each with its `address` and `instance_id`, in the order of the slots and with
/// null for one that is not set. There are at most 256, and `materials_truncated` says whether it has
/// more. If one of them is not certain, there is a `renderer_materials_error` instead of both. One
/// that is or inherits from `SkinnedMeshRenderer` has a `skin`:
/// the native Transforms `root_bone` and `bones`, where the order is that of Unity and null is a
/// bone that is not set. There are at most 512, and `bones_truncated` says whether it has more. If
/// one of them is not certain, there is a `renderer_skin_error` instead. It also has
/// `update_when_offscreen`, or a `renderer_offscreen_error`. That one and one that is or inherits
/// from `MeshRenderer` have a `mesh`: the `address` and `instance_id` of the native Mesh that is
/// Unity's `sharedMesh` of it, or of the MeshFilter of the same GameObject, and null if none is set.
/// It is a `renderer_mesh_error` if it is not certain, or if a MeshRenderer without a MeshFilter has
/// a mesh, as that of a TextMesh does. None of these errors changes the rest.
///
/// A component whose managed class is or inherits from `UnityEngine.Collider` has a `collider`
/// instead: the `kind` of the native object (`box`, `sphere`, `capsule`, `mesh`, `terrain`, `wheel`
/// or `character_controller`), its `enabled` and `is_trigger`, and its `contact_offset`. One of the
/// last three that is not certain is left out, and a `collider_state_error` has the name of the first
/// as `property`. There is only that if the native object is not certain.
///
/// The first three kinds and a `character_controller` have a `shape`, as the fields of Unity: the
/// `center`, and the `size` of a box, or the `radius`, and also the `height` of a capsule and a
/// CharacterController, and the `direction` (`x`, `y` or `z`) of a capsule. These are in the space of
/// the Transform. If one is not certain, there is a `collider_shape_error` instead.
///
/// The `bounds` are `center` and `extents` in the world. Without a shape in PhysX, as when the
/// Collider is inactive, they are the position of its Transform, without a size, as Unity returns.
/// Unity does not keep others. Those of the kinds with a `shape` are computed from that and the
/// current Transform in the way of Unity and PhysX. PhysX itself can have an older place until Unity
/// synchronizes the Transforms, and the last bits can differ for a Collider of a Rigidbody. The other
/// kinds have a `collider_bounds_error` that is `UncachedUnityColliderBounds`. None of these errors
/// changes the rest.
///
/// A component whose managed class is or inherits from `UnityEngine.Rigidbody` has a `rigidbody` with
/// its `mass`, `linear_damping` and `angular_damping` (once `drag` and `angularDrag`), `use_gravity`,
/// `is_kinematic`, `constraints`, `interpolation` and `collision_detection_mode`. The last two have a
/// `name` and a `value`, and the `constraints` the `names` of all flags that are set and their `value`.
/// A `rigidbody_config_error` has the name of the first of these that is not certain as `property`, and
/// each of those is left out. The `linear_velocity` and the `angular_velocity` in radians are those
/// that PhysX has now, in the world and per second, and zero without a body in PhysX, as Unity
/// returns. A `rigidbody_motion_error` is the same for these two. Neither changes the rest, but both
/// are there instead of a `rigidbody` if the native object is not certain.
///
/// A component whose managed class is or inherits from `UnityEngine.Animator` has an `animator`
/// beside its `enabled`: the `address` and `instance_id` of the native `controller` and `avatar` that
/// are Unity's `runtimeAnimatorController`, which can be an AnimatorOverrideController, and `avatar`,
/// each null if it is not set. One that is not certain is an `animator_controller_error` or an
/// `animator_avatar_error` instead. Both are if the native object or the version of Unity is not.
/// Beside an `avatar` are `avatar_valid` and `avatar_human`, Unity's `Avatar.isValid` and
/// `Avatar.isHuman`, null if no avatar is set. An `animator_avatar_state_error` instead of these two
/// leaves the rest. Neither they nor that are there with an `animator_avatar_error`.
///
/// `human_bones` is what Unity's `GetBoneTransform` finds for each of the 55 human bones, and null
/// if the avatar is not human or not set. They are in the order of Unity's internal slots, each with
/// its `name` in `HumanBodyBones`, its number there as `human_body_bone`, and its native `transform`,
/// null if the avatar or the GameObjects have none for it. An `animator_human_bones_error` instead
/// leaves the rest. It is `UninitializedUnityAnimator` if Unity has yet to bind the avatar to the
/// Transforms, as for an Animator that was never active. A Transform that is not bound to this
/// Animator is an error too, and so are more than 4096 bindings that would have to be searched. There
/// is neither with one of the two errors of the avatar.
///
/// `layers` is what each layer of the controller that plays is in now, whether the Animator is
/// enabled or not, and null if none plays. There are at most 32, and `layers_truncated` says whether
/// it has more. Each has its `index`, its `weight`, which is 1 for the first as in Unity, and the
/// `current` state with its `name_hash`, `full_path_hash`, `normalized_time` and whether it has
/// `loop`, null if the layer has no states. If it is `in_transition`, it also has the `next` state and
/// the `transition` with its `normalized_time`, `duration` and `has_fixed_duration`. Both are null
/// otherwise. All layers play at once, and none is the active one. An `animator_layers_error` instead
/// of them leaves the rest. It is `UninitializedUnityAnimator` if the controller has no state yet, and
/// `UnityAnimatorChanged` if the states changed each time while they were read. There is neither if
/// the native object or the version of Unity is not certain.
///
/// `parameters` are those of the same controller in its order, and null if none plays. There are at
/// most 256, and `parameters_truncated` says whether it has more. Each has its `index`, its
/// `name_hash` as `Animator.StringToHash` has it, its `type`, which is `float`, `int`, `bool` or
/// `trigger`, and its `value` now, a bool for a trigger. Its `name` is always null, as only the hash
/// is with the parameter. They all had these values at once. An `animator_parameters_error` instead
/// of them leaves the rest. It is `UnityAnimatorChanged` if one of them changed each time while they
/// were read, as one that an animation drives can.
///
/// `clips` are the AnimationClips that the same layers play, as Unity's `GetCurrentAnimatorClipInfo`
/// and `GetNextAnimatorClipInfo` have them, and null if no controller plays. They are in the order of
/// the layers, those of the `current` state before those of the `next`, and then in that of Unity, and
/// one can be there more than once. Each has its `layer`, its `state`, which is `current` or `next`,
/// the `address` and `instance_id` of the native `clip`, which is the one that an
/// AnimatorOverrideController has put there, its `weight` in the layer, and the `leaf`, the native
/// playable of it. Those without a weight are left out, as in Unity. There are at most 64 of each
/// state, and `clips_truncated` says whether one has more. While a transition is interrupted, the
/// current state has none. An `animator_clips_error` instead of them leaves the rest. It has the
/// `layer` and the `state` where they are known, and is `UnityAnimatorChanged` if what plays changed
/// each time while they were read.
///
/// `playable_inputs` are what is connected to the playable of the same controller, as Unity's
/// `Playable.GetInput` and `GetInputWeight` have it, and null if no controller plays. It is an empty
/// list if nothing can be connected. They are in the order of the inputs, null where nothing is
/// connected, and a playable can be there more than once. Each has its `index`, the address of the
/// native `playable`, its `weight`, and its `kind`, which is `animation_clip`, `animator_controller` or
/// `mixer` (one of animations) if its virtual table proves that, and else `custom`, as for those of a
/// Timeline or a script. There are at most 256, and `playable_inputs_truncated` says whether it has
/// more. `playable_inputs_recursive` is always false: what is connected to these is not looked at, nor
/// what the controller itself is connected to. An `animator_playables_error` instead of them leaves the
/// rest. It has the `input` where that is known. More than 4096 inputs are one too, and it is
/// `UnityAnimatorChanged` if they or the controller changed each time while they were read.
///
/// `root_motion` is whether the Animator is set to `apply` it (Unity's `applyRootMotion`), and whether
/// it `has` any (`hasRootMotion`), which is only so of a valid avatar that is not human and has a root
/// motion node. It has nothing to do with the root of the Transforms. An `animator_motion_error` is why
/// one of the two is missing. With an error of the avatar or its state, `has` is.
///
/// `update_mode` and `culling_mode` are Unity's `updateMode` and `cullingMode`, each with the `name` in
/// the enum (`Normal`, `AnimatePhysics` or `UnscaledTime`, and `AlwaysAnimate`, `CullUpdateTransforms`
/// or `CullCompletely`) and its `value`. `AnimatePhysics` is evaluated with each step of the physics,
/// the others once a frame. `initialized` is Unity's `isInitialized`: if it is false, Unity has to
/// bind the Animator again before it evaluates it. An `animator_schedule_error` is why one of the three
/// is missing. Both of these errors have the name of the first that is as `property`, and leave the
/// rest. There is none of this if the native object or the version of Unity is not certain.
///
/// A component whose managed class is or inherits from `UnityEngine.Camera` has a `camera` beside its
/// `enabled`, with what Unity's properties of the same Camera are: `near` (`nearClipPlane`), `far`
/// (`farClipPlane`), `field_of_view` (`fieldOfView`, vertical and in degrees), `aspect`,
/// `culling_mask` (`cullingMask`, -1 for all layers), `orthographic`, `orthographic_size`
/// (`orthographicSize`) and `viewport` (`rect`, with its `x`, `y`, `width` and `height` as parts of
/// the target). `implicit_aspect` is whether Unity derives the aspect itself and no one set it.
/// `projection_mode` is how Unity makes the projection matrix, with its `name` and `value`: `custom`
/// if one was set, which none of these values then has to match, `implicit` if it is from these
/// values, and `physical` if it is from the sensor and the lens. `field_of_view_effective` is false if
/// the stereo state lets Unity take the field of view of a device instead, whether there is one or
/// not. A value that is not finite, no flag or no mode is left out, and a `camera_error` has the name
/// of the first as `property`. Without a `property`, the native object or the version of Unity is not
/// certain, and there is no `camera`.
///
/// The `camera` also has where it renders to. `target_texture` is its `targetTexture`, as the
/// `address` and the `instance_id` of the native RenderTexture or CustomRenderTexture, or null if it
/// has none. `target_display` is its `targetDisplay`, a number from 0 on that Unity does not check, so
/// it can be any (i32), and it has no effect if there is a texture. `main_camera_tag` is whether its
/// GameObject has the tag `MainCamera`, which several can have. What is not certain is left out, and a
/// `camera_target_error` has the name of the first as `property`, such as for a texture that is
/// destroyed. Without a `property`, neither the texture nor the display is certain. It changes none of
/// the other values, and there is none if there is no `camera`.
///
/// `main` is whether the `camera` is the one that Unity's `Camera.main` returns now: the first enabled
/// one in Unity's own list of the active GameObjects with the tag `MainCamera`. If that list or the
/// version of Unity is not certain, there is a `camera_main_error` instead, which leaves the rest. It is
/// `UnityCameraChanged` if the list changed each time while it was read.
///
/// The `camera` also has the matrices that Unity's properties would return now: `world_to_camera`
/// (`worldToCameraMatrix`), `projection` (`projectionMatrix`) and `non_jittered_projection`
/// (`nonJitteredProjectionMatrix`). Each is 16 numbers, and `matrix_order` is `column_major`: row r of
/// column c is number c * 4 + r, for column vectors, so `projection` * `world_to_camera` takes a point
/// of the world to the clip space of OpenGL, which Unity uses for all graphics APIs here. One that
/// Unity has stored but would make again is made in the same way from the Transform or the values
/// above. A matrix that has a number that is not finite, or for which the field of view of a stereo
/// device may be needed, is left out, and a `camera_matrix_error` has the name of the first as
/// `property`. Without a `property`, no matrix is certain. It changes none of the other values, and
/// there is none if there is no `camera`.
///
/// `layer` is a number from 0 to 31 and `tag` the numeric ID of the tag, whose text only Unity's
/// TagManager has. `active_self` is the GameObject's own state. Each can be a `layer_error`,
/// `tag_error` or `active_error` instead, which does not change `ok`.
///
/// `active_in_hierarchy` is what Unity's `activeInHierarchy` is: false if the GameObject or one of
/// its ancestors is inactive or belongs to an asset. If a step to an ancestor does not hold, or
/// Unity's own cached state contradicts the result, there is an `active_hierarchy_error` instead. It
/// has the `stage` that failed, the `ancestor` where there is one (1 is the parent), and the
/// `active_self` that is known. It does not change `ok` either.
///
/// `scene` is the one that the root of the GameObject's hierarchy is in, also if Unity does not list
/// it, as that of `DontDestroyOnLoad`: its `handle`, `name`, `path`, `build_index` (-1 if it has
/// none), the `loading_state` as Unity's number (0 is unloaded, 2 loaded), and whether it is
/// `loaded`. If the root is in no scene, or which one is not clear, or a field is bad, there is a
/// `scene_error` instead, with its `stage` and those of these fields that were read. It does not
/// change `ok`.
pub fn inspect_game_object(root: &dyn MemoryAccess, object: u64) -> Value {
    let mut out = game_object_report(root, object, game_object_name(root, object));
    out["ok"] = json!(out.get("name_error").is_none() && out.get("components_error").is_none());
    out
}

fn game_object_report(root: &dyn MemoryAccess, object: u64, name: Result<String, Value>) -> Value {
    let mut out = json!({"object": format!("0x{object:x}"), "components": []});
    match name {
        Ok(name) => out["name"] = json!(name),
        Err(error) => out["name_error"] = error,
    }
    add_instance_id(root, object, &mut out);
    add_properties(root, object, &mut out);
    let mut components = Vec::new();
    let mut transform = None;
    if let Err(error) = add_components(root, object, &mut out, &mut components, &mut transform) {
        out["components_error"] = error;
    }
    out["components"] = json!(components);
    add_active_in_hierarchy(root, object, transform.as_ref(), &mut out);
    scene::add_scene(root, object, transform.as_ref(), &mut out);
    out
}

fn add_components(
    root: &dyn MemoryAccess,
    object: u64,
    out: &mut Value,
    components: &mut Vec<Value>,
    transform: &mut Option<HierarchyPlace>,
) -> Result<(), Value> {
    let array = component_array(root, object)?;
    out["component_array"] = json!(format!("0x{array:x}"));
    let count = component_count(root, object)?;
    out["component_count"] = json!(count);
    if count > MAX_COMPONENTS {
        out["components_truncated"] = json!(true);
    }
    for index in 0..count.min(MAX_COMPONENTS) {
        let native = component_at(root, array, index)?;
        let (component, place) = component_report(root, index, native);
        components.push(component);
        *transform = transform.take().or(place);
    }
    Ok(())
}

/// Adds the managed object of the native component at `native` and its type, and returns it and its
/// class. Without one, adds and returns neither.
fn add_managed(
    root: &dyn MemoryAccess,
    native: u64,
    out: &mut Value,
) -> Option<(u64, Result<u64, Value>)> {
    let managed = managed_handle(root, native).and_then(|handle| {
        out["managed_handle"] = json!(format!("0x{handle:x}"));
        managed_object(root, handle)
    });
    let managed = match managed {
        Ok(managed) => managed?,
        Err(error) => {
            out["managed_error"] = error;
            return None;
        }
    };
    out["managed"] = json!(format!("0x{managed:x}"));
    let class = managed_class(root, managed);
    match class.clone().and_then(|class| class_identity(root, class)) {
        Ok(found) => out["managed_type"] = found,
        Err(error) => out["managed_type_error"] = error,
    }
    Some((managed, class))
}

/// Reports one component, and where it is in its hierarchy if it is a Transform.
fn component_report(
    root: &dyn MemoryAccess,
    index: u32,
    native: u64,
) -> (Value, Option<HierarchyPlace>) {
    let mut out = json!({
        "index": index,
        "native": format!("0x{native:x}"),
        "transform": false,
    });
    add_instance_id(root, native, &mut out);
    let (object, class) = add_managed(root, native, &mut out).unzip();
    let place = hierarchy_place(root, native);
    match &place {
        Ok(_) => out["transform"] = json!(true),
        // Unity keeps the Transform first, so only there is it a surprise that this is none.
        Err(error) if index == 0 => out["transform_error"] = error.clone(),
        Err(_) => {}
    }
    // A native Transform has something else where a Behaviour has its state.
    if place.is_err()
        && let Some(class) = class
    {
        behaviour::add_enabled(root, native, class.clone(), &mut out);
        if let (Some(object), Ok(class)) = (object, class.clone()) {
            match animator::is_animator(root, class) {
                Ok(true) => animator::add_state(root, object, class, Some(native), &mut out),
                Ok(false) => {}
                // A class that could not be followed is an error already.
                Err(_) if out.get("enabled_error").is_some() => {}
                Err(error) => animator::add_error(error, &mut out),
            }
            match camera::is_camera(root, class) {
                Ok(true) => camera::add_state(root, object, class, Some(native), &mut out),
                Ok(false) => {}
                Err(_) if out.get("enabled_error").is_some() => {}
                Err(error) => out[camera::ERROR] = error,
            }
        }
        // A Behaviour is no Renderer, Collider or Rigidbody, and a class that could not be followed
        // is an error already.
        if out.get("enabled").is_none()
            && out.get("enabled_error").is_none()
            && let (Some(object), Ok(class)) = (object, class)
        {
            match renderer::is_renderer(root, class) {
                Ok(true) => renderer::add_state(root, object, class, Some(native), &mut out),
                Ok(false) => {}
                Err(error) => out["renderer_error"] = error,
            }
            match collider::is_collider(root, class) {
                Ok(true) => collider::add_state(root, object, class, Some(native), &mut out),
                Ok(false) => {}
                Err(error) => out[collider::ERROR] = error,
            }
            match rigidbody::is_rigidbody(root, class) {
                Ok(true) => rigidbody::add_state(root, object, class, Some(native), &mut out),
                Ok(false) => {}
                Err(error) => rigidbody::add_error(error, &mut out),
            }
        }
    }
    (out, place.ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roots::{ModuleInfo, Region, RootInfo};

    const BASE: u64 = 0x1000_0000;
    const HIERARCHY: u64 = BASE + 0x100;
    const TRANSFORMS: u64 = BASE + 0x200;
    const PARENTS: u64 = BASE + 0x800;
    const POINTERS: u64 = BASE + 0x900;
    const CLASSES: u64 = BASE + 0x4000;
    const OBJECTS: u64 = BASE + 0x8000;

    struct Memory(Vec<u8>);

    impl Memory {
        fn new() -> Self {
            Self(vec![0; 0x10000])
        }

        fn put(&mut self, address: u64, bytes: &[u8]) {
            let at = (address - BASE) as usize;
            self.0[at..at + bytes.len()].copy_from_slice(bytes);
        }

        fn pointer(&mut self, address: u64, value: u64) {
            self.put(address, &value.to_le_bytes());
        }

        fn floats(&mut self, address: u64, values: &[f32]) {
            for (index, value) in values.iter().enumerate() {
                self.put(address + index as u64 * 4, &value.to_le_bytes());
            }
        }

        /// Gives a hierarchy `count` transforms and room for more.
        fn counts(&mut self, hierarchy: u64, count: usize) {
            self.put(hierarchy + 0x10, &(count as i32 + 5).to_le_bytes());
            self.pointer(hierarchy + 0x28, hierarchy + 0x38);
            self.put(hierarchy + 0x38, &(count as i32).to_le_bytes());
        }

        fn native(index: usize) -> u64 {
            BASE + 0x1000 + index as u64 * 0x100
        }

        /// A hierarchy of transforms with these names and parents, each moved by 1 along x.
        fn hierarchy(nodes: &[(&str, i32)]) -> Self {
            let mut memory = Self::new();
            memory.counts(HIERARCHY, nodes.len());
            memory.pointer(HIERARCHY + 0x18, TRANSFORMS);
            memory.pointer(HIERARCHY + 0x20, PARENTS);
            memory.pointer(HIERARCHY + 0x30, POINTERS);
            for (index, (name, parent)) in nodes.iter().enumerate() {
                let native = Self::native(index);
                let at = index as u64;
                memory.pointer(POINTERS + at * 8, native);
                memory.put(PARENTS + at * 4, &parent.to_le_bytes());
                memory.pointer(native + 0x20, native + 0x40);
                memory.pointer(native + 0x28, HIERARCHY);
                memory.put(native + 0x30, &(index as i32).to_le_bytes());
                memory.pointer(native + 0x90, native + 0xa0);
                memory.put(native + 0xa0, name.as_bytes());
                memory.floats(
                    TRANSFORMS + at * 48,
                    &[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
                );
            }
            memory
        }

        /// Makes `object` an instance of the class in `slot`, with these fields.
        fn declare(&mut self, slot: u64, object: u64, name: &str, fields: &[u32]) {
            let class = CLASSES + slot * 0x400;
            self.pointer(object, class);
            self.pointer(class + 0x10, class + 0x200);
            self.put(class + 0x200, name.as_bytes());
            self.pointer(class + 0x80, class + 0x240);
            self.put(class + 0x11a, &(fields.len() as u16).to_le_bytes());
            for (index, offset) in fields.iter().enumerate() {
                let field = class + 0x240 + index as u64 * 0x28;
                self.pointer(field + 0x10, class);
                self.put(field + 0x18, &offset.to_le_bytes());
            }
        }
    }

    impl MemoryAccess for Memory {
        fn info(&self) -> RootInfo {
            RootInfo {
                kind: "fake".into(),
                pid: None,
                writable: false,
                detail: None,
            }
        }

        fn regions(&self) -> WbResult<Vec<Region>> {
            Ok(vec![])
        }

        fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
            Ok(vec![])
        }

        fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
            let bytes = address
                .checked_sub(BASE)
                .and_then(|at| self.0.get(at as usize..))
                .ok_or_else(|| TypedFailure::read_failed(address, len, "out of range"))?;
            Ok(bytes[..len.min(bytes.len())].to_vec())
        }

        fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
            Err(TypedFailure::write_failed(address, "read only"))
        }
    }

    fn map(memory: &Memory, index: usize) -> Option<BoneHierarchy> {
        map_bones(
            memory,
            Memory::native(index),
            &["hip", "tip", "head"],
            &["tip"],
            |_| {},
        )
    }

    #[test]
    fn plausible_pointers_are_aligned_user_addresses() {
        assert!(plausible_pointer(0x1_0000));
        for pointer in [0, 0xfff8, 0x1_0004, 0x7fff_ffff_0000, u64::MAX] {
            assert!(!plausible_pointer(pointer), "{pointer:x}");
        }
    }

    #[test]
    fn field_offsets_are_sorted_and_include_those_of_parents() {
        let mut memory = Memory::new();
        memory.declare(0, OBJECTS, "child", &[0x30, 0x8, 0x24, 0x2000]);
        memory.declare(1, OBJECTS + 0x100, "parent", &[0x18, 0x30]);
        memory.pointer(CLASSES + 0x58, CLASSES + 0x400);
        assert_eq!(
            declared_field_offsets(&memory, CLASSES),
            Some(vec![0x18, 0x30])
        );
    }

    #[test]
    fn the_terminal_gets_references_nearest_first_without_the_excluded() {
        let mut memory = Memory::new();
        let object = |index: u64| OBJECTS + index * 0x100;
        memory.declare(0, object(0), "start", &[0x18, 0x20, 0x28]);
        memory.declare(1, object(1), "node", &[0x18]);
        for index in 2..5 {
            memory.pointer(object(index), CLASSES + 0x400);
        }
        memory.pointer(object(0) + 0x18, object(1));
        memory.pointer(object(0) + 0x20, object(2));
        memory.pointer(object(0) + 0x28, object(3));
        memory.pointer(object(1) + 0x18, object(4));

        let mut seen = Vec::new();
        let found = find_reference(&memory, object(0), [object(2)], |object, offsets| {
            assert_eq!(offsets, [0x18]);
            seen.push(object);
            None::<()>
        });
        assert!(found.is_none());
        assert_eq!(seen, [object(1), object(3), object(4)]);
        let found = find_reference(&memory, object(0), [], |object, _| Some(object));
        assert_eq!(found, Some(object(1)));
    }

    #[test]
    fn candidate_joints_include_arbitrary_duplicate_and_unnamed_nodes() {
        let mut nodes = vec![("root", -1)];
        nodes.extend((1..24).map(|index| if index % 2 == 0 { ("same", 0) } else { ("", 0) }));
        let memory = Memory::hierarchy(&nodes);
        let found = candidate_hierarchy(&memory, Memory::native(0)).unwrap();
        assert_eq!(found.joints.len(), 24);
        assert_eq!(found.joints[0].id, Memory::native(0));
        assert_eq!(found.joints[0].name.as_deref(), Some("root"));
        assert_eq!(found.joints[0].parent, None);
        assert_eq!(found.joints[1].name.as_deref(), Some(""));
        assert!(
            found.joints[1..]
                .iter()
                .all(|joint| joint.parent == Some(Memory::native(0)))
        );
        let mapped = map_candidate_bones(&memory, Memory::native(0), &["root"], &[]).unwrap();
        assert_eq!(mapped.bones, [0]);
        let mapped = map_candidate_bones(&memory, Memory::native(0), &["same"], &[]).unwrap();
        assert_eq!(mapped.bones, [2]);
        assert!(map_candidate_bones(&memory, Memory::native(0), &["missing"], &[]).is_none());
        let optional =
            map_candidate_bones(&memory, Memory::native(0), &["missing"], &["missing"]).unwrap();
        assert_eq!(optional.bones, [-1]);
    }

    #[test]
    fn candidate_joints_are_limited_to_the_seeded_subtree() {
        let memory = Memory::hierarchy(&[
            ("first", -1),
            ("first-child", 0),
            ("second", -1),
            ("second-child", 2),
        ]);
        let found = candidate_hierarchy(&memory, Memory::native(2)).unwrap();
        assert_eq!(
            found
                .joints
                .iter()
                .map(|joint| joint.id)
                .collect::<Vec<_>>(),
            [Memory::native(2), Memory::native(3)]
        );
        assert!(candidate_hierarchy(&memory, Memory::native(24)).is_none());
    }

    #[test]
    fn candidate_positions_compose_parents_and_keep_bad_joints_separate() {
        let mut memory = Memory::hierarchy(&[("hip", -1), ("head", 0), ("hand", 0)]);
        let half = std::f32::consts::FRAC_1_SQRT_2;
        memory.floats(
            TRANSFORMS,
            &[10.0, 20.0, 30.0, 0.0, 0.0, 0.0, half, half, 2.0, 2.0, 2.0],
        );
        let hierarchy = candidate_hierarchy(&memory, Memory::native(0)).unwrap();
        let points = sample_candidate_joints(&memory, &hierarchy).unwrap();
        assert_eq!(points[0], Some([10.0, 20.0, 30.0]));
        for (value, wanted) in points[1].unwrap().into_iter().zip([10.0, 22.0, 30.0]) {
            assert!((value - wanted).abs() < 1e-4, "{value} {wanted}");
        }

        memory.floats(TRANSFORMS + TRS_SIZE as u64, &[f32::NAN]);
        let points = sample_candidate_joints(&memory, &hierarchy).unwrap();
        assert_eq!(points[1], None);
        assert!(points[2].is_some());
    }

    #[test]
    fn bones_are_in_the_order_of_their_names() {
        let memory = Memory::hierarchy(&[("root", -1), ("head", 0), ("hip", 0), ("tip", 1)]);
        let found = map(&memory, 0).unwrap();
        assert_eq!((found.first, found.bones), (0, vec![2, 3, 1]));
    }

    #[test]
    fn bones_are_looked_for_below_ancestors_too() {
        let memory = Memory::hierarchy(&[("root", -1), ("hip", 0), ("head", 0), ("mesh", 0)]);
        assert_eq!(map(&memory, 3).unwrap().bones, [1, -1, 2]);
    }

    #[test]
    fn only_optional_bones_can_be_missing_or_repeated() {
        let memory = Memory::hierarchy(&[("hip", -1), ("tip", 0), ("tip", 0), ("head", 0)]);
        assert_eq!(map(&memory, 0).unwrap().bones, [0, 2, 3]);
        let memory = Memory::hierarchy(&[("hip", -1), ("head", 0), ("head", 0)]);
        assert!(map(&memory, 0).is_none());
        let memory = Memory::hierarchy(&[("hip", -1), ("tip", 0)]);
        assert!(map(&memory, 0).is_none());
    }

    #[test]
    fn world_positions_apply_the_scale_rotation_and_translation_of_parents() {
        let mut memory = Memory::hierarchy(&[("hip", -1), ("head", 0)]);
        // Twice the size, and turned by 90 degrees around z.
        let half = std::f32::consts::FRAC_1_SQRT_2;
        memory.floats(
            TRANSFORMS,
            &[10.0, 20.0, 30.0, 0.0, 0.0, 0.0, half, half, 2.0, 2.0, 2.0],
        );
        let hierarchy = map(&memory, 0).unwrap();
        let points = sample_bones(&memory, &hierarchy).unwrap();
        assert_eq!(points[0], Some([10.0, 20.0, 30.0]));
        assert_eq!(points[1], None);
        for (value, wanted) in points[2].unwrap().into_iter().zip([10.0, 22.0, 30.0]) {
            assert!((value - wanted).abs() < 1e-4, "{value} {wanted}");
        }

        memory.floats(TRANSFORMS, &[f32::NAN]);
        assert!(sample_bones(&memory, &hierarchy).is_none());
    }

    const GOM: u64 = BASE + 0x5000;
    const UNREADABLE: u64 = 0x10;

    fn hex(address: u64) -> String {
        format!("0x{address:x}")
    }

    /// The parts of the GameObject in `slot`: its node, itself, its component array, its second
    /// component, and the managed objects of its two components.
    fn parts(slot: usize) -> [u64; 6] {
        let base = OBJECTS + slot as u64 * 0x400;
        [
            base,
            Memory::native(slot) + 0x40,
            base + 0x40,
            base + 0x100,
            base + 0x200,
            base + 0x240,
        ]
    }

    /// GameObjects with these names, all in the list at 0x18. Each has a Transform and another
    /// component, both with a managed object.
    fn game_objects(names: &[&str]) -> Memory {
        let nodes: Vec<_> = names.iter().map(|name| (*name, -1)).collect();
        let mut memory = Memory::hierarchy(&nodes);
        memory.pointer(GOM + 0x18, parts(0)[0]);
        for slot in 0..names.len() {
            let [node, object, array, component, first, second] = parts(slot);
            memory.pointer(node + 0x10, object);
            if slot + 1 < names.len() {
                memory.pointer(node + 8, parts(slot + 1)[0]);
            }
            memory.pointer(object + 0x20, array);
            memory.put(object + 0x30, &2u32.to_le_bytes());
            memory.pointer(array + 0x8, Memory::native(slot));
            memory.pointer(array + 0x18, component);
            for (native, handle, managed) in [
                (Memory::native(slot), component + 0x80, first),
                (component, component + 0x88, second),
            ] {
                // The low bits of a handle are its kind.
                memory.pointer(native + 0x18, handle | 1);
                memory.pointer(handle, managed);
            }
        }
        memory
    }

    fn query<'a>(lists: &'a [u64], name: Option<&'a str>) -> GameObjectQuery<'a> {
        GameObjectQuery {
            manager: GameObjectManager::At(GOM),
            lists,
            name,
            limit: 16,
            max_nodes: 64,
        }
    }

    fn names(report: &Value) -> Vec<&str> {
        let objects = report["objects"].as_array().unwrap();
        objects.iter().filter_map(|o| o["name"].as_str()).collect()
    }

    #[test]
    fn game_objects_have_their_native_and_managed_components() {
        let mut memory = game_objects(&["Main Camera", "Player"]);
        let slot = BASE + 0x6000;
        memory.pointer(slot, GOM);
        let query = GameObjectQuery {
            manager: GameObjectManager::PointedToBy(slot),
            ..query(&[0x18], None)
        };
        let report = inspect_game_objects(&memory, &query).unwrap();
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["truncated"], false);
        assert_eq!(report["gom"], hex(GOM));
        assert_eq!(names(&report), ["Main Camera", "Player"]);
        assert_eq!(report["lists"][0]["stopped"], "null");
        assert_eq!(report["lists"][0]["nodes"], 2);
        for slot in 0..2 {
            let [node, object, array, component, first, second] = parts(slot);
            let found = &report["objects"][slot];
            assert_eq!(found["node"], hex(node));
            assert_eq!(found["object"], hex(object));
            assert_eq!(found["component_array"], hex(array));
            assert_eq!(found["component_count"], 2);
            let components = &found["components"];
            assert_eq!(components[0]["native"], hex(Memory::native(slot)));
            assert_eq!(components[0]["managed"], hex(first));
            assert_eq!(components[0]["transform"], true);
            assert_eq!(components[1]["native"], hex(component));
            assert_eq!(components[1]["managed"], hex(second));
            assert_eq!(components[1]["transform"], false);
        }
    }

    #[test]
    fn a_name_picks_objects_and_limits_bound_the_walk() {
        let memory = game_objects(&["Player A", "Tree", "Player B", "Player C"]);
        let lists = [0x18];
        let player = query(&lists, Some("Player"));
        let report = inspect_game_objects(&memory, &player).unwrap();
        assert_eq!(names(&report), ["Player A", "Player B", "Player C"]);

        let two = GameObjectQuery {
            limit: 2,
            ..player.clone()
        };
        let report = inspect_game_objects(&memory, &two).unwrap();
        assert_eq!(names(&report), ["Player A", "Player B"]);
        assert_eq!(report["lists"][0]["stopped"], "object_limit");
        assert_eq!(report["lists"][0]["nodes"], 3);
        assert_eq!(report["truncated"], true);

        let near = GameObjectQuery {
            max_nodes: 2,
            ..player
        };
        let report = inspect_game_objects(&memory, &near).unwrap();
        assert_eq!(names(&report), ["Player A"]);
        assert_eq!(report["lists"][0]["stopped"], "node_limit");
        assert_eq!(report["truncated"], true);
    }

    #[test]
    fn a_list_ends_at_its_end_pointer_or_where_it_repeats() {
        let mut memory = game_objects(&["a", "b", "c"]);
        memory.pointer(parts(2)[0] + 8, parts(1)[0]);
        let report = inspect_game_objects(&memory, &query(&[0x18], None)).unwrap();
        assert_eq!(names(&report), ["a", "b", "c"]);
        assert_eq!(report["lists"][0]["stopped"], "cycle");

        memory.pointer(GOM + 0x10, parts(2)[0]);
        let report = inspect_game_objects(&memory, &query(&[0x18], None)).unwrap();
        assert_eq!(names(&report), ["a", "b"]);
        assert_eq!(report["lists"][0]["stopped"], "end");
        assert_eq!(report["lists"][0]["end"], hex(parts(2)[0]));
    }

    #[test]
    fn an_object_in_several_lists_is_reported_once() {
        let mut memory = game_objects(&["a", "b"]);
        memory.pointer(GOM + 0x30, parts(1)[0]);
        let report = inspect_game_objects(&memory, &query(&[0x30, 0x18], None)).unwrap();
        assert_eq!(names(&report), ["b", "a"]);
        assert_eq!(report["objects"][0]["list"], "0x30");
        assert_eq!(report["lists"][1]["nodes"], 2);
    }

    #[test]
    fn a_malformed_node_keeps_its_error_and_the_objects_around_it() {
        let mut memory = game_objects(&["a", "b", "c", "d"]);
        // The second name is unreadable, and the third node leads nowhere.
        memory.pointer(parts(1)[1] + 0x50, UNREADABLE);
        memory.pointer(parts(2)[0] + 8, UNREADABLE);
        let report = inspect_game_objects(&memory, &query(&[0x18], None)).unwrap();
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(names(&report), ["a", "c"]);
        assert_eq!(report["objects"].as_array().unwrap().len(), 3);
        let unnamed = &report["objects"][1];
        assert_eq!(unnamed["name_error"]["stage"], "gameobject_name");
        assert_eq!(unnamed["components"][0]["transform"], true);
        let list = &report["lists"][0];
        assert_eq!(list["stopped"], "error");
        assert_eq!(list["nodes"], 4);
        assert_eq!(list["error"]["stage"], "node_next");
        assert_eq!(list["error"]["address"], hex(UNREADABLE + 8));
        assert_eq!(list["node_errors"][0]["stage"], "node_object");
        assert_eq!(list["node_errors"][0]["node"], hex(UNREADABLE));

        // With a name, an object that may be the wanted one is an error of its node.
        let report = inspect_game_objects(&memory, &query(&[0x18], Some("c"))).unwrap();
        assert_eq!(names(&report), ["c"]);
        let list = &report["lists"][0];
        assert_eq!(list["node_error_count"], 2);
        assert_eq!(list["node_errors"][0]["stage"], "gameobject_name");
        assert_eq!(list["node_errors"][0]["node"], hex(parts(1)[0]));
    }

    #[test]
    fn an_unreadable_manager_or_list_reports_its_stage() {
        let mut memory = game_objects(&["a"]);
        let pointed = GameObjectQuery {
            manager: GameObjectManager::PointedToBy(UNREADABLE),
            ..query(&[0x18], None)
        };
        let report = inspect_game_objects(&memory, &pointed).unwrap();
        assert_eq!(report["ok"], false);
        assert_eq!(report["error"]["stage"], "gom_pointer");

        memory.pointer(GOM + 0x28, u64::MAX);
        let report = inspect_game_objects(&memory, &query(&[0x28, 0x18], None)).unwrap();
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["lists"][0]["error"]["stage"], "node_next");
        assert_eq!(names(&report), ["a"]);

        let extreme = GameObjectQuery {
            manager: GameObjectManager::At(u64::MAX),
            ..query(&[0x18], None)
        };
        let report = inspect_game_objects(&memory, &extreme).unwrap();
        assert_eq!(report["ok"], false);
        assert_eq!(report["lists"][0]["error"]["stage"], "list_first");
    }

    #[test]
    fn a_query_out_of_range_is_refused() {
        let memory = game_objects(&["a"]);
        let good = query(&[0x18], None);
        for bad in [
            GameObjectQuery {
                limit: 0,
                ..good.clone()
            },
            GameObjectQuery {
                limit: MAX_GAME_OBJECTS + 1,
                ..good.clone()
            },
            GameObjectQuery {
                max_nodes: 0,
                ..good.clone()
            },
            GameObjectQuery {
                max_nodes: MAX_LIST_NODES + 1,
                ..good.clone()
            },
            GameObjectQuery {
                lists: &[],
                ..good.clone()
            },
            GameObjectQuery {
                lists: &[0],
                ..good.clone()
            },
            GameObjectQuery {
                lists: &[0x18, 0x1c],
                ..good.clone()
            },
        ] {
            let failure = inspect_game_objects(&memory, &bad).unwrap_err();
            assert_eq!(failure.code, "InvalidArgument", "{bad:?}");
        }
    }

    #[test]
    fn one_object_is_inspected_without_a_list() {
        let mut memory = game_objects(&["Player"]);
        let [_, object, array, component, first, _] = parts(0);
        let report = inspect_game_object(&memory, object);
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["name"], "Player");
        assert_eq!(report["components"][0]["managed"], hex(first));

        // A component without a managed object, then one whose handle leads nowhere.
        memory.pointer(Memory::native(0) + 0x18, 1);
        memory.pointer(component + 0x18, UNREADABLE);
        let report = inspect_game_object(&memory, object);
        assert_eq!(report["ok"], true, "{report}");
        let components = &report["components"];
        assert!(components[0].get("managed").is_none(), "{report}");
        assert!(components[0].get("managed_error").is_none(), "{report}");
        assert_eq!(components[1]["managed_handle"], hex(UNREADABLE));
        assert_eq!(components[1]["managed_error"]["stage"], "component_managed");

        // The components before the end of a bad array are kept.
        let end = BASE + 0x10000 - 0x10;
        memory.pointer(end + 8, component);
        memory.pointer(object + 0x20, end);
        memory.put(object + 0x30, &u32::MAX.to_le_bytes());
        let report = inspect_game_object(&memory, object);
        assert_eq!(report["ok"], false);
        assert_eq!(report["components"].as_array().unwrap().len(), 1);
        assert_eq!(report["components_truncated"], true);
        assert_eq!(report["components_error"]["stage"], "component_native");

        memory.pointer(object + 0x20, array);
        let report = inspect_game_object(&memory, object);
        let count = report["components"].as_array().unwrap().len();
        assert_eq!(count, MAX_COMPONENTS as usize);

        for address in [UNREADABLE, u64::MAX] {
            let report = inspect_game_object(&memory, address);
            assert_eq!(report["ok"], false);
            assert_eq!(report["name_error"]["stage"], "gameobject_name");
            assert_eq!(report["components_error"]["stage"], "component_array");
        }
    }

    /// Memory of which the bytes from `start` to `end` cannot be read.
    struct Hole {
        memory: Memory,
        start: u64,
        end: u64,
    }

    impl MemoryAccess for Hole {
        fn info(&self) -> RootInfo {
            self.memory.info()
        }

        fn regions(&self) -> WbResult<Vec<Region>> {
            self.memory.regions()
        }

        fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
            self.memory.modules()
        }

        fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
            if address < self.end && self.start < address.saturating_add(len as u64) {
                return Err(TypedFailure::read_failed(address, len, "a hole"));
            }
            self.memory.read(address, len)
        }

        fn write(&self, address: u64, bytes: &[u8]) -> WbResult<()> {
            self.memory.write(address, bytes)
        }
    }

    /// Sets the layer, the tag and the active state of a GameObject, with nothing in the cache.
    fn set_properties(memory: &mut Memory, object: u64, layer: u32, tag: u16, active: u8) {
        memory.put(object + 0x40, &layer.to_le_bytes());
        memory.put(object + 0x44, &tag.to_le_bytes());
        memory.put(object + 0x46, &[active, 0xff]);
    }

    /// Asserts that `report` is `good` but for these properties, each replaced by its error.
    fn assert_only_failed(report: &Value, good: &Value, failed: &[(&str, &str)]) {
        let mut wanted = good.clone();
        for (name, error) in failed {
            wanted.as_object_mut().unwrap().remove(*name);
            assert!(report[*error].is_object(), "{error}: {report}");
            wanted[*error] = report[*error].clone();
        }
        assert_eq!(report, &wanted);
    }

    #[test]
    fn a_game_object_has_its_layer_tag_and_own_active_state() {
        let cases = [
            (0, 0, 0, false),
            (5, 5, 1, true),
            (31, 20000, 1, true),
            (30, u16::MAX, 0, false),
        ];
        let mut memory = game_objects(&["a", "", "\u{5f0a}\u{e001}", "ALIJAHKIDKB"]);
        for (slot, (layer, tag, byte, _)) in cases.into_iter().enumerate() {
            let object = parts(slot)[1];
            set_properties(&mut memory, object, layer, tag, byte);
        }
        let listed = inspect_game_objects(&memory, &query(&[0x18], None)).unwrap();
        for (slot, (layer, tag, _, active)) in cases.into_iter().enumerate() {
            let [node, object, ..] = parts(slot);
            let mut report = inspect_game_object(&memory, object);
            assert_eq!(report["ok"], true, "{report}");
            assert_eq!(report["layer"], layer);
            assert_eq!(report["tag"], tag);
            assert_eq!(report["active_self"], active);
            assert_eq!(report["active_in_hierarchy"], active);
            for error in [
                "layer_error",
                "tag_error",
                "active_error",
                "active_hierarchy_error",
            ] {
                assert!(report.get(error).is_none(), "{report}");
            }
            report.as_object_mut().unwrap().remove("ok");
            report["node"] = json!(hex(node));
            report["list"] = json!("0x18");
            assert_eq!(listed["objects"][slot], report);
        }
    }

    const IN_HIERARCHY: (&str, &str) = ("active_in_hierarchy", "active_hierarchy_error");

    #[test]
    fn a_property_that_unity_does_not_allow_is_an_error_with_its_value() {
        let mut memory = game_objects(&["Player"]);
        let object = parts(0)[1];
        set_properties(&mut memory, object, 31, 6, 1);
        let good = inspect_game_object(&memory, object);
        for layer in [32, 0x100, u32::MAX] {
            set_properties(&mut memory, object, layer, 6, 1);
            let report = inspect_game_object(&memory, object);
            assert_only_failed(&report, &good, &[("layer", "layer_error")]);
            let error = &report["layer_error"];
            assert_eq!(error["stage"], "gameobject_layer");
            assert_eq!(error["address"], hex(object + 0x40));
            assert_eq!(error["value"], layer);
            assert_eq!(error["error"]["code"], "InvalidGameObject");
        }
        for active in [2, 0xff] {
            set_properties(&mut memory, object, 31, 6, active);
            let report = inspect_game_object(&memory, object);
            let failed = [("active_self", "active_error"), IN_HIERARCHY];
            assert_only_failed(&report, &good, &failed);
            let error = &report["active_error"];
            assert_eq!(error["stage"], "gameobject_active_self");
            assert_eq!(error["address"], hex(object + 0x46));
            assert_eq!(error["value"], active);
            assert_eq!(error["error"]["code"], "InvalidGameObject");
        }
    }

    #[test]
    fn an_unreadable_property_leaves_the_rest_of_its_object() {
        const LAYER: (&str, &str) = ("layer", "layer_error");
        const TAG: (&str, &str) = ("tag", "tag_error");
        const ACTIVE: (&str, &str) = ("active_self", "active_error");
        let object = parts(0)[1];
        let scene = || {
            let mut memory = game_objects(&["Player"]);
            set_properties(&mut memory, object, 8, 20001, 1);
            memory
        };
        // The GameObject lies over the scene pointers of its Transform here, so a hole in it also
        // changes this error. tests/unity_game_object_scene.rs has them apart.
        let without_scene = |mut report: Value| {
            assert!(report["scene_error"].is_object(), "{report}");
            report.as_object_mut().unwrap().remove("scene_error");
            report
        };
        let good = without_scene(inspect_game_object(&scene(), object));
        for (start, end, failed) in [
            (0x40, 0x44, &[LAYER][..]),
            (0x44, 0x46, &[TAG]),
            (0x46, 0x47, &[ACTIVE, IN_HIERARCHY]),
            // A field that is only partly readable, as at the end of a page.
            (0x42, 0x47, &[LAYER, TAG, ACTIVE, IN_HIERARCHY]),
            (0x45, 0x47, &[TAG, ACTIVE, IN_HIERARCHY]),
            (0x38, 0x41, &[LAYER]),
            (0x47, 0x50, &[]),
            (0xc, 0x10, &[IN_HIERARCHY]),
        ] {
            let hole = Hole {
                memory: scene(),
                start: object + start,
                end: object + end,
            };
            let report = without_scene(inspect_game_object(&hole, object));
            assert_only_failed(&report, &good, failed);
            for (name, error) in failed {
                let stage = match *name {
                    "active_in_hierarchy" => ACTIVE_STATE.into(),
                    name => format!("gameobject_{name}"),
                };
                assert_eq!(report[*error]["stage"], stage);
                assert_eq!(report[*error]["error"]["code"], "ReadFailed");
            }
        }

        // The properties do not depend on the name or the components either.
        let mut memory = scene();
        memory.pointer(object + 0x50, UNREADABLE);
        memory.pointer(object + 0x20, UNREADABLE);
        let report = inspect_game_object(&memory, object);
        assert_eq!(report["ok"], false);
        for (name, _) in [LAYER, TAG, ACTIVE] {
            assert_eq!(report[name], good[name]);
        }
        for address in [UNREADABLE, u64::MAX] {
            let report = inspect_game_object(&memory, address);
            for (name, error) in [LAYER, TAG, ACTIVE] {
                assert!(report.get(name).is_none(), "{report}");
                assert_eq!(report[error]["stage"], format!("gameobject_{name}"));
            }
        }
    }

    /// The hierarchy of [`family`], the parent indices and Transforms of it, and the Transform and
    /// the GameObject at an index. There is room for 300.
    const FAMILY: u64 = BASE + 0x1_0000;
    const FAMILY_PARENTS: u64 = FAMILY + 0x100;
    const FAMILY_POINTERS: u64 = FAMILY + 0x800;
    fn member(index: usize) -> (u64, u64) {
        let native = FAMILY + 0x2000 + index as u64 * 0x100;
        (native, native + 0x40)
    }

    /// One hierarchy of GameObjects with these parents, all active, and with nothing cached. They
    /// are in the list at 0x18, and each has only its Transform.
    fn family(parents: &[i32]) -> Memory {
        let mut memory = Memory(vec![0; 0x1_2000 + 0x100 * parents.len()]);
        memory.counts(FAMILY, parents.len());
        memory.pointer(FAMILY + 0x20, FAMILY_PARENTS);
        memory.pointer(FAMILY + 0x30, FAMILY_POINTERS);
        let mut link = GOM + 0x18;
        for (index, parent) in parents.iter().enumerate() {
            let (native, object) = member(index);
            let at = index as u64;
            memory.put(FAMILY_PARENTS + at * 4, &parent.to_le_bytes());
            memory.put(native + 0x30, &(index as i32).to_le_bytes());
            memory.put(object + 0x30, &1u32.to_le_bytes());
            memory.put(object + 0x46, &[1, 0xff]);
            memory.put(native + 0xa0, b"member");
            for (address, value) in [
                (FAMILY_POINTERS + at * 8, native),
                (native + 0x20, object),
                (native + 0x28, FAMILY),
                (object + 0x20, native + 0xb0),
                (object + 0x50, native + 0xa0),
                (native + 0xb8, native),
                (link, native + 0xc0),
                (native + 0xd0, object),
            ] {
                memory.pointer(address, value);
            }
            link = native + 0xc8;
        }
        memory
    }

    /// The report of one of a [`family`], after asserting that it has either the state or an error.
    fn of_member(memory: &dyn MemoryAccess, index: usize) -> Value {
        let report = inspect_game_object(memory, member(index).1);
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["name"], "member");
        let (state, error) = IN_HIERARCHY;
        assert!(
            report[state].is_boolean() != report[error].is_object(),
            "{report}"
        );
        report
    }

    fn states(memory: &Memory, count: usize) -> Vec<Option<bool>> {
        let state = |index| of_member(memory, index)["active_in_hierarchy"].as_bool();
        (0..count).map(state).collect()
    }

    /// Asserts that only the hierarchy state of a member of `memory` is unknown, and why.
    fn assert_unknown(
        memory: &Memory,
        index: usize,
        stage: &str,
        code: &str,
        address: u64,
    ) -> Value {
        let report = of_member(memory, index);
        let error = report["active_hierarchy_error"].clone();
        assert_eq!(error["stage"], stage, "{report}");
        assert_eq!(error["error"]["code"], code, "{report}");
        assert_eq!(error["address"], hex(address), "{report}");
        assert_eq!(error["active_self"], report["active_self"], "{report}");
        assert_eq!(report["active_self"], true, "{report}");
        assert_eq!(report["components"][0]["native"], hex(member(index).0));
        error
    }

    #[test]
    fn an_object_is_active_if_it_and_its_ancestors_are() {
        // A parent can have a higher index than its child, and the last is another root.
        let parents = [-1, 2, 0, 1, -1];
        let (yes, no) = (Some(true), Some(false));
        assert_eq!(states(&family(&parents), 5), [yes; 5]);
        for (inactive, wanted) in [
            (0, [no, no, no, no, yes]),
            (2, [yes, no, no, no, yes]),
            (1, [yes, no, yes, no, yes]),
            (3, [yes, yes, yes, no, yes]),
            (4, [yes, yes, yes, yes, no]),
        ] {
            let object = member(inactive).1;
            let mut memory = family(&parents);
            memory.put(object + 0x46, &[0]);
            assert_eq!(states(&memory, 5), wanted, "{inactive}");

            // An object of an asset counts as inactive, but still has its own state.
            let mut memory = family(&parents);
            memory.put(object + 0xc, &(!PERSISTENT).to_le_bytes());
            assert_eq!(states(&memory, 5), [yes; 5], "{inactive}");
            memory.put(object + 0xc, &PERSISTENT.to_le_bytes());
            assert_eq!(states(&memory, 5), wanted, "{inactive}");
            assert_eq!(of_member(&memory, inactive)["active_self"], true);
        }

        let listed = inspect_game_objects(&family(&parents), &query(&[0x18], None)).unwrap();
        let listed = listed["objects"].as_array().unwrap();
        assert_eq!(listed.len(), 5);
        for (index, object) in listed.iter().enumerate() {
            let mut single = of_member(&family(&parents), index);
            single.as_object_mut().unwrap().remove("ok");
            single["node"] = object["node"].clone();
            single["list"] = object["list"].clone();
            assert_eq!(object, &single);
        }
    }

    #[test]
    fn an_inactive_object_needs_no_more_ancestors() {
        let mut memory = family(&[-1, 0, 1]);
        memory.put(member(1).1 + 0x46, &[0]);
        memory.put(FAMILY_PARENTS + 4, &99i32.to_le_bytes());
        assert_eq!(states(&memory, 3), [Some(true), Some(false), Some(false)]);
        // Nor does it need a Transform for itself.
        memory.pointer(member(1).0 + 0x28, FAMILY + 0x40);
        let report = of_member(&memory, 1);
        assert_eq!(report["components"][0]["transform"], false);
        assert_eq!(report["active_in_hierarchy"], false);
    }

    #[test]
    fn at_most_256_ancestors_are_followed_and_none_twice() {
        let chain: Vec<i32> = (-1..257).collect();
        let memory = family(&chain);
        assert_eq!(of_member(&memory, 256)["active_in_hierarchy"], true);
        let at = FAMILY_PARENTS + 4;
        let error = assert_unknown(&memory, 257, ACTIVE_HIERARCHY, "InvalidUnityHierarchy", at);
        assert_eq!(error["ancestor"], 257);

        for (parents, at, ancestor) in [(&[0][..], 0, 1), (&[2, 0, 1], 0, 3), (&[1, 1, 0], 1, 3)] {
            let index = parents.len() - 1;
            let memory = family(parents);
            let at = FAMILY_PARENTS + at * 4;
            let error = assert_unknown(
                &memory,
                index,
                ACTIVE_HIERARCHY,
                "InvalidUnityHierarchy",
                at,
            );
            assert_eq!(error["ancestor"], ancestor);
        }
    }

    #[test]
    fn a_broken_link_leaves_the_hierarchy_state_unknown() {
        const INVALID: &str = "InvalidUnityHierarchy";
        let gone = BASE + 0x100_0000;
        let pointer = |value: u64| value.to_le_bytes().to_vec();
        let number = |value: i32| value.to_le_bytes().to_vec();
        let (native, object) = member(2);
        let (parent, parent_object) = member(1);
        let (root, root_object) = member(0);
        let parent_slot = FAMILY_PARENTS + 8;
        let pointer_slot = FAMILY_POINTERS + 8;
        for (at, bytes, stage, code, address, ancestor) in [
            // The Transform is that of another GameObject.
            (
                native + 0x20,
                pointer(parent_object),
                ACTIVE_TRANSFORM,
                "UnityTransformMismatch",
                native + 0x20,
                None,
            ),
            (
                FAMILY + 0x20,
                pointer(gone),
                ACTIVE_HIERARCHY,
                "ReadFailed",
                gone + 8,
                Some(1),
            ),
            (
                parent_slot,
                number(3),
                ACTIVE_HIERARCHY,
                INVALID,
                parent_slot,
                Some(1),
            ),
            (
                parent_slot,
                number(-2),
                ACTIVE_HIERARCHY,
                INVALID,
                parent_slot,
                Some(1),
            ),
            (
                FAMILY_PARENTS + 4,
                number(7),
                ACTIVE_HIERARCHY,
                INVALID,
                FAMILY_PARENTS + 4,
                Some(2),
            ),
            (
                pointer_slot,
                pointer(0),
                ACTIVE_ANCESTOR,
                INVALID,
                pointer_slot,
                Some(1),
            ),
            (
                pointer_slot,
                pointer(gone),
                ACTIVE_ANCESTOR,
                "ReadFailed",
                gone + 0x20,
                Some(1),
            ),
            (
                pointer_slot,
                pointer(root),
                ACTIVE_ANCESTOR,
                INVALID,
                root + 0x28,
                Some(1),
            ),
            (
                parent + 0x28,
                pointer(gone),
                ACTIVE_ANCESTOR,
                INVALID,
                parent + 0x28,
                Some(1),
            ),
            (
                root + 0x30,
                number(1),
                ACTIVE_ANCESTOR,
                INVALID,
                root + 0x28,
                Some(2),
            ),
            (
                parent + 0x20,
                pointer(0),
                ACTIVE_ANCESTOR,
                INVALID,
                parent + 0x20,
                Some(1),
            ),
            (
                parent + 0x20,
                pointer(gone),
                ACTIVE_STATE,
                "ReadFailed",
                gone + 0xc,
                Some(1),
            ),
            (
                root_object + 0x46,
                vec![2],
                ACTIVE_STATE,
                "InvalidGameObject",
                root_object + 0x46,
                Some(2),
            ),
        ] {
            let mut memory = family(&[-1, 0, 1]);
            memory.put(at, &bytes);
            // What Unity has cached does not stand in for the broken step.
            for cached in [0xff, 0, 1] {
                memory.put(object + 0x47, &[cached]);
                let error = assert_unknown(&memory, 2, stage, code, address);
                assert_eq!(error.get("ancestor"), ancestor.map(|n| json!(n)).as_ref());
            }
        }

        // No component is the Transform, for which the first one has a reason.
        for (at, bytes, cause) in [
            (native + 0x28, pointer(gone), "hierarchy_header"),
            (native + 0x30, number(3), "hierarchy_header"),
            (FAMILY + 0x10, number(0), "hierarchy_header"),
            (FAMILY + 0x10, number(-1), "hierarchy_header"),
            (FAMILY + 0x10, number(i32::MAX), "hierarchy_header"),
            (FAMILY + 0x10, number(2), "hierarchy_count"),
            (FAMILY + 0x28, pointer(0), "hierarchy_count"),
            (FAMILY + 0x28, pointer(gone), "hierarchy_count"),
            (FAMILY + 0x38, number(0), "hierarchy_count"),
            (FAMILY + 0x38, number(-1), "hierarchy_count"),
            (FAMILY + 0x38, number(9), "hierarchy_count"),
            // There is room for its index, but no Transform.
            (FAMILY + 0x38, number(2), "hierarchy_header"),
            (native + 0x30, number(1), "hierarchy_root_identity"),
        ] {
            let mut memory = family(&[-1, 0, 1]);
            memory.put(at, &bytes);
            let code = "MissingUnityTransform";
            let error = assert_unknown(&memory, 2, ACTIVE_TRANSFORM, code, object);
            assert_eq!(error["cause"]["stage"], cause);
        }
        let mut memory = family(&[-1]);
        let object = member(0).1;
        memory.put(object + 0x30, &0u32.to_le_bytes());
        let error = &of_member(&memory, 0)["active_hierarchy_error"];
        assert_eq!(error["stage"], ACTIVE_TRANSFORM);
        assert!(error.get("cause").is_none(), "{error}");
        memory.pointer(object + 0x20, UNREADABLE);
        memory.put(object + 0x30, &1u32.to_le_bytes());
        let report = inspect_game_object(&memory, object);
        let error = &report["active_hierarchy_error"];
        assert_eq!(error["cause"], report["components_error"]);

        // The own state is not known either, so there is none to report.
        memory.put(object + 0x46, &[7]);
        let error = &inspect_game_object(&memory, object)["active_hierarchy_error"];
        assert_eq!(error["stage"], ACTIVE_STATE);
        assert_eq!(error["value"], 7);
        assert!(error.get("active_self").is_none(), "{error}");
    }

    #[test]
    fn the_cached_state_can_only_contradict_the_computed_one() {
        for active in [false, true] {
            let mut memory = family(&[-1, 0]);
            memory.put(member(0).1 + 0x46, &[active.into()]);
            let cache = member(1).1 + 0x47;
            // Only 0 and 1 are states. 0xff says that Unity has not computed it.
            for cached in [active.into(), 0xff, 2] {
                memory.put(cache, &[cached]);
                assert_eq!(of_member(&memory, 1)["active_in_hierarchy"], active);
            }
            memory.put(cache, &[(!active).into()]);
            let code = "UnityActiveStateMismatch";
            let error = assert_unknown(&memory, 1, ACTIVE_CACHED, code, cache);
            assert_eq!(error["computed"], active);
            assert_eq!(error["cached"], !active);
        }
    }

    /// The parts of component `index` of [`typed_components`]: its managed object, its class, and
    /// the name and namespace of that.
    fn typed(index: usize) -> [u64; 4] {
        let class = BASE + 0xc400 + index as u64 * 0x400;
        [class + 0x380, class, class + 0x201, class + 0x283]
    }

    /// One GameObject whose components are of these classes, each a namespace and a name, and its
    /// address.
    fn typed_components(types: &[(&str, &str)]) -> (Memory, u64) {
        let mut memory = game_objects(&["Player"]);
        let object = parts(0)[1];
        let array = BASE + 0xc000;
        memory.pointer(object + 0x20, array);
        memory.put(object + 0x30, &(types.len() as u32).to_le_bytes());
        for (index, (namespace, name)) in types.iter().enumerate() {
            let [managed, class, name_at, namespace_at] = typed(index);
            let (native, handle) = (class + 0x300, class + 0x340);
            memory.pointer(array + index as u64 * 0x10 + 8, native);
            memory.pointer(native + 0x18, handle | 1);
            memory.pointer(handle, managed);
            memory.pointer(managed, class);
            memory.pointer(class + 0x10, name_at);
            memory.pointer(class + 0x18, namespace_at);
            memory.put(name_at, name.as_bytes());
            memory.put(namespace_at, namespace.as_bytes());
        }
        (memory, object)
    }

    #[test]
    fn components_have_the_concrete_class_of_their_managed_object() {
        let (mut memory, object) = typed_components(&[
            ("UnityEngine", "Transform"),
            ("Game.Units", "PlayerView"),
            ("", "ALIJAHKIDKB"),
            ("\u{5f0a}", "\u{e001}\u{e002}"),
            ("System", "String"),
            ("System.Collections.Generic", "List`1"),
        ]);
        // The parent of a class is not what its object is.
        memory.pointer(typed(1)[1] + 0x58, typed(0)[1]);
        memory.pointer(typed(2)[1] + 0x58, typed(1)[1]);
        let report = inspect_game_object(&memory, object);
        assert_eq!(report["ok"], true, "{report}");
        let components = report["components"].as_array().unwrap();
        let types: Vec<_> = components
            .iter()
            .map(|component| component["managed_type"].clone())
            .collect();
        assert_eq!(
            json!(types),
            json!([
                {"name": "Transform", "namespace": "UnityEngine"},
                {"name": "PlayerView", "namespace": "Game.Units"},
                {"name": "ALIJAHKIDKB"},
                {"name": "\u{e001}\u{e002}", "namespace": "\u{5f0a}"},
                {"name": "String", "namespace": "System"},
                {"name": "List`1", "namespace": "System.Collections.Generic"},
            ])
        );
        for (index, component) in components.iter().enumerate() {
            assert_eq!(component["managed"], hex(typed(index)[0]));
            assert!(component.get("managed_type_error").is_none(), "{component}");
        }

        let listed = inspect_game_objects(&memory, &query(&[0x18], None)).unwrap();
        assert_eq!(listed["objects"][0]["components"], report["components"]);
    }

    #[test]
    fn a_bad_managed_class_is_an_error_of_its_component_only() {
        const CLASS: &str = "managed_class";
        const NAME: &str = "managed_type_name";
        const NAMESPACE: &str = "managed_type_namespace";
        const INVALID: &str = "InvalidManagedClass";
        let [managed, class, name, namespace] = typed(1);
        let (name_slot, namespace_slot) = (class + 0x10, class + 0x18);
        let end = BASE + 0x10000 - 4;
        let gone = BASE + 0x20000;
        let pointer = |value: u64| value.to_le_bytes().to_vec();
        let endless = vec![b'x'; CLASS_TEXT_SIZE];
        for (at, bytes, stage, code, address) in [
            (managed, pointer(0), CLASS, INVALID, 0),
            (managed, pointer(class + 4), CLASS, INVALID, class + 4),
            (managed, pointer(u64::MAX), CLASS, INVALID, u64::MAX),
            (managed, pointer(gone), NAME, "ReadFailed", gone + 0x10),
            (name_slot, pointer(0), NAME, INVALID, 0),
            (name_slot, pointer(gone), NAME, "ReadFailed", gone),
            (name_slot, pointer(end), NAME, INVALID, end),
            (name, endless.clone(), NAME, INVALID, name),
            (name, vec![0xff, 0], NAME, INVALID, name),
            (name, vec![b'a', 7, 0], NAME, INVALID, name),
            (name, vec![0], NAME, INVALID, name),
            (namespace_slot, pointer(0), NAMESPACE, INVALID, 0),
            (namespace_slot, pointer(gone), NAMESPACE, "ReadFailed", gone),
            (namespace_slot, pointer(end), NAMESPACE, INVALID, end),
            (namespace, endless, NAMESPACE, INVALID, namespace),
        ] {
            let (mut memory, object) =
                typed_components(&[("UnityEngine", "Transform"), ("Game", "Bad"), ("", "Last")]);
            memory.put(end, b"tail");
            memory.put(at, &bytes);
            let report = inspect_game_object(&memory, object);
            assert_eq!(report["ok"], true, "{report}");
            let components = report["components"].as_array().unwrap();
            assert_eq!(components.len(), 3, "{report}");
            assert_eq!(components[0]["managed_type"]["name"], "Transform");
            assert_eq!(components[2]["managed_type"], json!({"name": "Last"}));
            let bad = &components[1];
            assert_eq!(bad["managed"], hex(managed));
            assert!(bad.get("managed_type").is_none(), "{bad}");
            let error = &bad["managed_type_error"];
            assert_eq!(error["stage"], stage, "{bad}");
            assert_eq!(error["error"]["code"], code, "{bad}");
            assert_eq!(error["address"], hex(address), "{bad}");
            let name = (stage == NAMESPACE).then_some("Bad");
            assert_eq!(error.get("name").and_then(Value::as_str), name, "{bad}");
        }
    }

    #[test]
    fn a_class_text_can_fill_the_limit_or_end_its_region() {
        let (mut memory, object) = typed_components(&[("", "a")]);
        let longest = "x".repeat(CLASS_TEXT_SIZE - 1);
        memory.put(typed(0)[2], longest.as_bytes());
        let end = BASE + 0x10000 - 4;
        memory.put(end, b"End\0");
        memory.pointer(typed(0)[1] + 0x18, end);
        let report = inspect_game_object(&memory, object);
        assert_eq!(
            report["components"][0]["managed_type"],
            json!({"name": longest, "namespace": "End"})
        );
    }

    #[test]
    fn only_a_readable_engine_namespace_hides_declared_fields() {
        let mut memory = Memory::new();
        memory.declare(0, OBJECTS, "View", &[0x18]);
        let namespace = CLASSES + 0x1c1;
        // `declare` leaves the namespace pointer null.
        assert_eq!(declared_field_offsets(&memory, CLASSES), Some(vec![0x18]));
        memory.pointer(CLASSES + 0x18, namespace);
        for (text, found) in [
            ("Game\0", Some(vec![0x18])),
            ("System.IO\0", None),
            ("UnityEngine.UI\0", None),
        ] {
            memory.put(namespace, text.as_bytes());
            assert_eq!(declared_field_offsets(&memory, CLASSES), found, "{text}");
        }
    }

    #[test]
    fn a_transform_is_the_one_its_hierarchy_has_at_its_index() {
        let mut memory = game_objects(&["root", "child"]);
        assert_eq!(check_native_transform(&memory, Memory::native(1)), Ok(()));
        let report = inspect_native_transform(&memory, Memory::native(1), 1);
        assert_eq!(report["nodes"][0]["name"], "child");

        let stage = |memory: &Memory| {
            let report = inspect_game_object(memory, parts(1)[1]);
            assert_eq!(report["components"][0]["transform"], false);
            report["components"][0]["transform_error"]["stage"].clone()
        };
        memory.put(Memory::native(1) + 0x30, &0i32.to_le_bytes());
        assert_eq!(stage(&memory), "hierarchy_root_identity");
        memory.put(Memory::native(1) + 0x30, &2i32.to_le_bytes());
        assert_eq!(stage(&memory), "hierarchy_header");
        memory.pointer(Memory::native(1) + 0x28, 0);
        assert_eq!(stage(&memory), "hierarchy_header");
    }

    #[test]
    fn only_the_live_transforms_of_a_hierarchy_are_read() {
        let mut memory = Memory::hierarchy(&[("root", -1), ("hip", 0), ("head", 1)]);
        // What is in the rest of the room is from Transforms that are gone.
        for index in 3..8 {
            memory.pointer(POINTERS + index * 8, Memory::native(2));
            memory.put(PARENTS + index * 4, &0i32.to_le_bytes());
        }
        let native = Memory::native(0);
        let bones = Some(vec![1, -1, 2]);
        for capacity in [3, 8, MAX_TRANSFORMS as i32 + 1, MAX_TRANSFORM_CAPACITY] {
            memory.put(HIERARCHY + 0x10, &capacity.to_le_bytes());
            let report = inspect_native_transform(&memory, native, 16);
            assert_eq!(report["ok"], true, "{report}");
            assert_eq!(report["count"], 3);
            assert_eq!(report["capacity"], capacity);
            assert_eq!(report["nodes"].as_array().unwrap().len(), 3);
            let joints = candidate_hierarchy(&memory, native).unwrap().joints;
            assert_eq!(joints.len(), 3);
            assert_eq!(map(&memory, 0).map(|found| found.bones), bones);
            assert_eq!(check_native_transform(&memory, native), Ok(()));
        }
        for capacity in [2, 0, MAX_TRANSFORM_CAPACITY + 1] {
            memory.put(HIERARCHY + 0x10, &capacity.to_le_bytes());
            let report = inspect_native_transform(&memory, native, 16);
            assert_eq!(report["ok"], false, "{report}");
            assert_eq!(report["capacity"], capacity);
            assert_eq!(report["error"]["error"]["code"], "InvalidUnityHierarchy");
            assert!(candidate_hierarchy(&memory, native).is_none());
            assert!(map(&memory, 0).is_none());
            assert!(check_native_transform(&memory, native).is_err());
        }
    }

    /// The address of the hierarchy in slot `rig` of [`rigs`].
    fn rig(rig: usize) -> u64 {
        BASE + 0x10000 + rig as u64 * 0x1000
    }

    /// The address of a transform of [`rigs`]. Its GameObject is at 0x40 from there, its list node
    /// at 0xd0 and its component array at 0xe8.
    fn joint(slot: usize, index: usize) -> u64 {
        rig(slot) + 0x200 + index as u64 * 0x100
    }

    /// Separate hierarchies of these names and parents, all of their GameObjects in the list at
    /// 0x18.
    fn rigs(rigs: &[&[(&str, i32)]]) -> Memory {
        let mut memory = Memory(vec![0; 0x10000 + rigs.len() * 0x1000]);
        let mut link = GOM + 0x18;
        for (slot, nodes) in rigs.iter().enumerate() {
            let hierarchy = rig(slot);
            memory.counts(hierarchy, nodes.len());
            memory.pointer(hierarchy + 0x18, TRANSFORMS);
            memory.pointer(hierarchy + 0x20, hierarchy + 0x80);
            memory.pointer(hierarchy + 0x30, hierarchy + 0x100);
            for (index, (name, parent)) in nodes.iter().enumerate() {
                let native = joint(slot, index);
                let at = index as u64;
                memory.put(hierarchy + 0x80 + at * 4, &parent.to_le_bytes());
                memory.pointer(hierarchy + 0x100 + at * 8, native);
                memory.pointer(native + 0x18, 8);
                memory.pointer(native + 0x20, native + 0x40);
                memory.pointer(native + 0x28, hierarchy);
                memory.put(native + 0x30, &(index as i32).to_le_bytes());
                memory.pointer(native + 0x60, native + 0xe8);
                memory.put(native + 0x70, &1u32.to_le_bytes());
                memory.pointer(native + 0x90, native + 0xa0);
                memory.put(native + 0xa0, name.as_bytes());
                memory.pointer(link, native + 0xd0);
                link = native + 0xd8;
                memory.pointer(native + 0xe0, native + 0x40);
                memory.pointer(native + 0xf0, native);
            }
        }
        memory
    }

    const RIG: &[(&str, i32)] = &[("root", -1), ("hip", 0), ("head", 1)];

    #[test]
    fn a_managed_component_reaches_the_bones_of_its_owner() {
        let mut memory = rigs(&[RIG]);
        let component = BASE + 0x8000;
        memory.pointer(component + 0x10, joint(0, 1));
        let found = map_component_bones(
            &memory,
            component,
            &["hip", "tip", "head"],
            &["tip"],
            |_| {},
        )
        .unwrap();
        assert_eq!(found.address, rig(0));
        assert_eq!(found.bones, [1, -1, 2]);
    }

    #[test]
    fn several_rigs_of_one_hierarchy_are_separate() {
        let mut memory = rigs(&[&[
            ("root", -1),
            ("hip", 0),
            ("head", 1),
            ("hip", 0),
            ("head", 3),
        ]]);
        let component = BASE + 0x8000;
        // From a head, the nearest ancestor with both bones is its own hip.
        for (owner, bones) in [
            (1, [1, -1, 2]),
            (2, [1, -1, 2]),
            (3, [3, -1, 4]),
            (4, [3, -1, 4]),
        ] {
            memory.pointer(component + 0x10, joint(0, owner));
            let names = ["hip", "tip", "head"];
            let found = map_component_bones(&memory, component, &names, &["tip"], |_| {});
            assert_eq!(found.unwrap().bones, bones, "{owner}");
        }
    }
}
