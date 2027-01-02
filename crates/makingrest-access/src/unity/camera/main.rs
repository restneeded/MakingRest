//! Which Camera is `Camera.main`.
//!
//! `FindMainCamera` of the Windows x64 players of Unity 6000.0.85f2 and 6000.3.31f1 takes the list that
//! `GameObjectManager::GetTaggedNodes` has for the tag ID 5. Of each GameObject in it, in this order, it
//! looks only at the first component that is a Camera, and returns the first of these that is enabled.
//! Only active GameObjects are in such a list, and one that becomes active or gets the tag is put last.
//!
//! Neither function is virtual. But the virtual `GameObject::AwakeFromLoad` calls `UpdateActiveGONode`,
//! which puts the GameObject in its list and so has the global `GameObjectManager::s_Instance`. Both are
//! the same in the two players, and have to be exactly that.

use super::super::behaviour;
use super::super::{
    ACTIVE_CACHE, ACTIVE_SELF, MAX_COMPONENTS, TAG, active_error, plausible_pointer, unity_bytes,
};
use super::target::{MAIN_CAMERA, owner};
use super::{CAMERA, Code, check_code};
use crate::roots::MemoryAccess;
use serde_json::{Value, json};

const ERROR: &str = "camera_main_error";
const LAYOUT: &str = "camera_main_layout";
const MANAGER: &str = "camera_main_manager";
const TAGS: &str = "camera_main_tags";
const LIST: &str = "camera_main_list";
const OBJECT: &str = "camera_main_object";
const COMPONENT: &str = "camera_main_component";
/// How often the list is read if it changes meanwhile.
const ATTEMPTS: usize = 3;
/// The most GameObjects with the tag that are looked at.
const MAX_TAGGED: usize = 1024;

/// Where the virtual table of a GameObject has `AwakeFromLoad`, and its code up to its second call of
/// `UpdateActiveGONode`.
const AWAKE: u64 = 0x10;
const AWAKE_CODE: Code = &[
    (
        0x0,
        b"\x40\x53\x48\x83\xec\x20\x48\x8b\xd9\x83\xfa\x03\x75\x16\xc6\x41\x47\xff\xe8",
    ),
    (0x17, b"\x48\x8b\xcb\x48\x83\xc4\x20\x5b\xe9"),
    (0x24, b"\xe8"),
    (0x29, b"\x48\x8b\xcb\xe8"),
];
const CALLS_UPDATE: u64 = 0x2c;
/// `UpdateActiveGONode`, up to where it looks for the list of the tag in the manager. It takes the node
/// at 0x58 of the GameObject out of its list, and then needs it to be active and to have a tag.
#[rustfmt::skip]
const UPDATE_CODE: Code = &[
    (0x0, b"\x40\x56\x48\x83\xec\x60\x33\xf6\x4c\x8b\xd9\x48\x39\x71\x58\x74\x1f\x48\x8b\x51\
          \x58\x48\x8b\x41\x60\x48\x89\x42\x08\x48\x8b\x51\x60\x48\x8b\x41\x58\x48\x89\x02\
          \x48\x89\x71\x58\x48\x89\x71\x60\xe8"),
    (0x35, b"\x84\xc0\x0f\x84"),
    (0x3d, b"\x48\x89\x9c\x24\x80\x00\x00\x00\x49\x8d\x5b\x58\x66\x41\x39\x73\x44\x0f\x84"),
    (0x54, b"\x41\x0f\xb7\x43\x44\x4c\x8d\x4c\x24\x78\x48\x8b\x0d"),
    (0x65, b"\x4c\x8d\x44\x24\x70\x48\x8d\x54\x24\x40\x89\x44\x24\x70\x48\x89\xbc\x24\x88\x00\
           \x00\x00\x48\x89\x74\x24\x78\xe8"),
];
const LOADS_MANAGER: u64 = 0x5e;

/// Where the `RTTI` of a class has the index of its type (u32) and, after that, how many types from
/// there on are it or inherit from it. A component has the index of its type too.
const TYPE_INDEX: u64 = 0x30;
/// Where a GameObject has the node of its list: that before it, that after it, and the GameObject.
const NODE: u64 = 0x58;
/// What is read of a GameObject, from its components to the end of its node.
const FIELDS: std::ops::Range<u64> = 0x20..NODE + 0x18;

/// The native Camera that `Camera.main` is, or `None` if there is none, or why that is not certain.
pub(super) type Main = Result<Option<u64>, Value>;

/// Adds whether the Camera at `native` is the `main` one to its `camera`, or else a
/// `camera_main_error`. `known` is which one is, if that was read already.
pub(super) fn add(root: &dyn MemoryAccess, native: u64, known: Option<&Main>, out: &mut Value) {
    let main = known.cloned().unwrap_or_else(|| find(root, native));
    match main {
        Ok(main) => out["camera"]["main"] = json!(main == Some(native)),
        Err(error) => out[ERROR] = error,
    }
}

/// Which Camera is the main one. `native` is any that is certain.
pub(super) fn find(root: &dyn MemoryAccess, native: u64) -> Main {
    let object = owner(root, native)?;
    let awake = CAMERA.virtual_method(root, object, AWAKE, LAYOUT)?;
    check_code(root, awake, &[AWAKE_CODE], LAYOUT)?;
    let update = CAMERA.relative(root, awake + CALLS_UPDATE, b"\xe8", &[], LAYOUT)?;
    check_code(root, update, &[UPDATE_CODE], LAYOUT)?;
    let global = update + LOADS_MANAGER;
    let global = CAMERA.relative(root, global, b"\x48\x8b\x0d", &[], LAYOUT)?;
    let class = CAMERA.type_info(root, native, LAYOUT)?;
    let types = unity_bytes(root, class, TYPE_INDEX, 8, LAYOUT)?;
    let camera = CameraType {
        table: unity_bytes(root, native, 0, 8, LAYOUT)?,
        first: word(&types, 0),
        count: word(&types, 4),
    };
    // Unity changes the list while it is read. What two walks have alike was so at once, and only an
    // error that stays is one.
    for _ in 0..ATTEMPTS {
        let [first, second] = [(); 2].map(|()| {
            let manager = CAMERA.global(root, global, MANAGER)?;
            walk(root, manager, &camera)
        });
        if first == second {
            return first.map(|walk| walk.main);
        }
    }
    let message = "the Cameras with the tag changed each time while they were read";
    Err(active_error(
        LIST,
        global,
        "UnityCameraChanged",
        message.into(),
    ))
}

/// What tells that a component is a Camera.
struct CameraType {
    table: Vec<u8>,
    first: u32,
    count: u32,
}

/// The nodes of the list up to that of the main Camera.
#[derive(PartialEq)]
struct Walk {
    nodes: Vec<u64>,
    main: Option<u64>,
}

fn walk(root: &dyn MemoryAccess, manager: u64, camera: &CameraType) -> Result<Walk, Value> {
    let tag = i32::from(MAIN_CAMERA);
    let key = [(tag, tag_hash(tag as u32))].into_iter();
    let lists = CAMERA.find_keys(root, manager, key, "map of tags", TAGS)?;
    let mut nodes = Vec::new();
    // The list of a tag that no GameObject has had yet does not exist.
    let list = match lists.get(&tag) {
        None | Some(0) => return Ok(Walk { nodes, main: None }),
        Some(list) => *list,
    };
    let invalid = |address: u64, message: &str| Err(CAMERA.invalid(LIST, address, message));
    if !plausible_pointer(list) {
        return invalid(list, "the list is not at an aligned user-space address");
    }
    // The list itself is the node before the first and after the last.
    let ends = unity_bytes(root, list, 0, 0x10, LIST)?;
    let (mut before, mut node) = (list, pointer(&ends, 8));
    while node != list {
        if nodes.len() == MAX_TAGGED {
            return invalid(node, "the list has too many GameObjects");
        }
        if !plausible_pointer(node) {
            return invalid(before + 8, "the next node is not at an aligned address");
        }
        let object = node - NODE;
        let size = (FIELDS.end - FIELDS.start) as usize;
        let fields = unity_bytes(root, object, FIELDS.start, size, OBJECT)?;
        let at = |offset: u64| (offset - FIELDS.start) as usize;
        // A cycle that does not have the list itself fails here too.
        if pointer(&fields, at(NODE)) != before {
            return invalid(node, "the node does not lead back to the one before it");
        }
        if pointer(&fields, at(NODE + 0x10)) != object {
            return invalid(node + 0x10, "the node is not that of its GameObject");
        }
        if fields[at(TAG)..][..2] != MAIN_CAMERA.to_le_bytes() {
            return invalid(object + TAG, "a GameObject in the list has another tag");
        }
        nodes.push(node);
        // One that is just made inactive is still in the list, and the next moment it is not.
        let active = fields[at(ACTIVE_SELF)] != 0 && fields[at(ACTIVE_CACHE)] != 0;
        let array = pointer(&fields, at(0x20));
        let count = word(&fields, at(0x30));
        if active && let Some(main) = enabled_camera(root, object, array, count, camera)? {
            let main = Some(main);
            return Ok(Walk { nodes, main });
        }
        before = node;
        node = pointer(&fields, at(NODE + 8));
    }
    if pointer(&ends, 0) != before {
        return invalid(list, "the list does not end with its last node");
    }
    Ok(Walk { nodes, main: None })
}

/// The first Camera of the GameObject at `object` if it is enabled. Another one of it does not count.
fn enabled_camera(
    root: &dyn MemoryAccess,
    object: u64,
    array: u64,
    count: u32,
    camera: &CameraType,
) -> Result<Option<u64>, Value> {
    let invalid = |address: u64, message: &str| Err(CAMERA.invalid(COMPONENT, address, message));
    if count == 0 {
        return Ok(None);
    }
    if count > MAX_COMPONENTS {
        return invalid(object + 0x30, "the GameObject has too many components");
    }
    if !plausible_pointer(array) {
        return invalid(
            object + 0x20,
            "the components are not at an aligned address",
        );
    }
    let entries = unity_bytes(root, array, 0, count as usize * 0x10, COMPONENT)?;
    let mut entries = entries.as_chunks::<0x10>().0.iter();
    let is_camera = |entry: &[u8; 0x10]| word(entry, 0).wrapping_sub(camera.first) < camera.count;
    let Some(index) = entries.position(is_camera) else {
        return Ok(None);
    };
    let at = array + index as u64 * 0x10 + 8;
    let native = unity_bytes(root, at, 0, 8, COMPONENT)?;
    let native = pointer(&native, 0);
    if native == 0 {
        return Ok(None);
    }
    if !plausible_pointer(native) {
        return invalid(at, "the Camera is not at an aligned user-space address");
    }
    // No class inherits from Camera, so each has the same virtual table. A destroyed one has not.
    if unity_bytes(root, native, 0, 8, COMPONENT)? != camera.table {
        return invalid(native, "the component is no Camera");
    }
    if unity_bytes(root, native, 0x20, 8, COMPONENT)? != object.to_le_bytes() {
        return invalid(native + 0x20, "the Camera belongs to another GameObject");
    }
    Ok(behaviour::enabled(root, native)?.then_some(native))
}

/// The hash that `GetTaggedNodes` uses for a tag.
fn tag_hash(tag: u32) -> u32 {
    let a = tag.wrapping_mul(0x1001).wrapping_add(0x7ed5_5d16);
    let a = a ^ (a >> 19) ^ 0xc761_c23c;
    let b = a.wrapping_mul(0x21).wrapping_add(0x1656_67b1);
    let a = b.wrapping_sub(0x2c5d_9b94) ^ (b << 9);
    let a = a.wrapping_mul(9).wrapping_add(0xfd70_46c5);
    a ^ (a >> 16) ^ 0xb55a_4f09
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn pointer(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}
