//! Every native Camera that there is, also those that no list of GameObjects has, as an inactive one.
//!
//! They are in the map `Object::ms_IDToPointer` of all native objects. Any GameObject leads to it: its
//! virtual `VirtualRedirectTransfer` calls `TransferComponents`, that reads each `ImmediatePtr` to a
//! component, and this looks up the instance ID. All of it has to be exactly what is known of the
//! Windows x64 players of Unity 6000.0.85f2 and 6000.3.31f1.

use super::super::native::{BUCKET, DELETED, identity};
use super::super::{
    GAME_OBJECT_LISTS, GameObjectManager, GameObjectNodes, INSTANCE_ID, MAX_NODE_ERRORS,
    active_error, add_active_in_hierarchy, add_instance_id, add_managed, add_properties, behaviour,
    component_array, component_at, game_object_name, hierarchy_place, plausible_pointer, scene,
    staged_error, unity_bytes,
};
use super::target::{looked_up_in, owner};
use super::{CAMERA, Code, TYPE, add_native_state, check_code, main};
use crate::roots::MemoryAccess;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::collections::HashMap;

/// The most Cameras one inspection reports.
pub const MAX_CAMERAS: usize = 256;

const LAYOUT: &str = "camera_objects_layout";
const OBJECTS: &str = "camera_objects";
const OBJECT: &str = "camera_object";
/// The most buckets of the map of all objects, which are 96 MiB.
const MAX_BUCKETS: u32 = 1 << 22;
/// How many buckets or objects one read has.
const CHUNK: usize = 4096;
/// How often the map is read if Unity replaces it meanwhile.
const ATTEMPTS: usize = 3;
/// The most GameObjects of each list that are tried as the one that leads to the map.
const MAX_TRIED: usize = 16;

/// Where the virtual table of a GameObject has the `VirtualRedirectTransfer` of a
/// `StreamedBinaryRead`, and its code.
const TRANSFER: u64 = 0x90;
const TRANSFER_CODE: Code = &[(
    0x0,
    b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\x48\x8b\xda\x48\x8b\xf9\xe8",
)];
const CALLS_COMPONENTS: u64 = 0x10;
/// `TransferComponents` of each player, and where it has each component read.
#[rustfmt::skip]
const COMPONENTS_CODE: [Code; 2] = [
    &[
        (0x0, b"\x4c\x8b\xdc\x55\x56\x41\x56\x49\x8d\x6b\xa1\x48\x81\xec\xe0\x00\x00\x00\x8b\x02\
              \x48\x8b\xf2\x48\xc1\xe8\x0e\x4c\x8b\xf1\xf6\xd0\xa8\x01\x0f\x84"),
        (0xa0, b"\x48\x8d\x4b\x08\x48\x8b\xd6\xe8"),
        (0xac, b"\x4c\x39\x63\x08\x74\x14\x48\x8b\x43\x08\x8b\x40\x0c\x48\xc1\xe8\x15"),
    ],
    &[
        (0x0, b"\x4c\x8b\xdc\x55\x56\x48\x81\xec\xe8\x00\x00\x00\x8b\x02\x48\x8b\xf2\x48\xc1\xe8\
              \x0e\x48\x8b\xe9\xf6\xd0\xa8\x01\x0f\x84"),
        (0xa0, b"\x48\x8d\x4b\x08\x48\x8b\xd6\xe8"),
        (0xac, b"\x4c\x39\x63\x08\x74\x14\x48\x8b\x43\x08\x8b\x40\x0c\x48\xc1\xe8\x15"),
    ],
];
const CALLS_POINTER: u64 = 0xa7;
/// How that reads the pointer to one, and where it looks up the instance ID.
#[rustfmt::skip]
const POINTER_CODE: [Code; 2] = [
    &[
        (0x0, b"\x48\x89\x4c\x24\x08\x55\x53\x56\x57\x48\x8d\x6c\x24\xc1\x48\x81\xec\xa8\x00\x00\
              \x00\x33\xff\x48\x8b\xda\xf6\x02\x01\x48\x8b\xf1"),
        (0x370, b"\x8b\x45\xb7\x48\x8d\x4d\x6f\x89\x45\x6f\xe8"),
        (0x37f, b"\x48\x85\xc0\x74\x14\x8b\x48\x0c\xc1\xe9\x15\x2b\x0d"),
    ],
    &[
        (0x0, b"\x40\x53\x57\x41\x54\x48\x83\xec\x40\x48\x8b\x42\x38\x33\xff\x48\x83\xc0\x04\x48\
              \x89\x7c\x24\x28\xf6\x02\x01\x48\x8b\xda\x4c\x8b\xe1"),
        (0x2f1, b"\x8b\x44\x24\x20\x48\x8d\x4c\x24\x68\x89\x44\x24\x68\xe8"),
        (0x303, b"\x48\x85\xc0\x74\x14\x8b\x48\x0c\xc1\xe9\x15\x2b\x0d"),
    ],
];
const CALLS_LOOKUP: [u64; 2] = [0x37a, 0x2fe];

/// Which Cameras [`inspect_cameras`] reports.
#[derive(Debug, Clone)]
pub struct CameraQuery {
    pub manager: GameObjectManager,
    /// The most Cameras in the report, from 1 to [`MAX_CAMERAS`].
    pub limit: usize,
}

impl CameraQuery {
    /// Fails if the limit is out of range. Reads nothing.
    pub fn check(&self) -> WbResult<()> {
        if (1..=MAX_CAMERAS).contains(&self.limit) {
            return Ok(());
        }
        Err(TypedFailure::invalid_argument(
            format!("Camera limit {} is outside 1..={MAX_CAMERAS}", self.limit),
            format!("use a limit from 1 to {MAX_CAMERAS}"),
        ))
    }
}

/// Reports every native Camera of the Windows x64 players of Unity 6000.0.85f2 and 6000.3.31f1, also
/// one that is disabled, inactive, part of a prefab, or not used by any script yet.
///
/// The `cameras` are in the `order` of their `instance_id`, which none changes while it exists. This is
/// not the order in which Unity renders them. `camera_count` is how many there are, and `truncated`
/// says whether the limit leaves out some. `main` is the one that `Camera.main` returns, also if it is
/// left out, as its `address` and `instance_id`, or null if there is none. It is a `main_error` if that
/// is not certain. All `main` in the report are from the same look at Unity's list.
///
/// Each Camera has its `native` address and its `instance_id`, its `managed` object with its
/// `managed_type` if it has one, its own state `enabled`, and the `camera` with the errors beside it
/// that [`super::super::inspect_game_object`] describes. Its `game_object` has what that has of the
/// GameObject without its components, or is a `game_object_error`. No error of a Camera changes the
/// others. They are read one after the other, so each is from a slightly different time.
///
/// `ok` is false if the objects of Unity cannot be found, and `error` is why. An object of which it is
/// not certain whether it is a Camera, as one that is destroyed meanwhile, is one of the
/// `object_errors`. At most 16 of these are described, and `object_error_count` has all.
pub fn inspect_cameras(root: &dyn MemoryAccess, query: &CameraQuery) -> WbResult<Value> {
    query.check()?;
    let mut out = json!({"ok": false, "cameras": []});
    let Some(gom) = query.manager.find(root, &mut out) else {
        return Ok(out);
    };
    let found = find_objects(root, gom)
        .and_then(|objects| all_objects(root, objects))
        .map(|objects| cameras_of(root, &objects));
    let Found {
        mut cameras,
        errors,
        failed,
    } = match found {
        Ok(found) => found,
        Err(error) => {
            out["error"] = error;
            return Ok(out);
        }
    };
    cameras.sort_unstable();
    cameras.dedup();
    out["ok"] = json!(true);
    out["order"] = json!("instance_id");
    out["camera_count"] = json!(cameras.len());
    out["truncated"] = json!(cameras.len() > query.limit);
    if failed > 0 {
        out["object_error_count"] = json!(failed);
        out["object_errors"] = json!(errors);
    }
    let main = find_main(root, &cameras);
    match main.clone().and_then(|main| main_identity(root, main)) {
        Ok(main) => out["main"] = main,
        Err(error) => out["main_error"] = error,
    }
    let reports = cameras.iter().take(query.limit);
    out["cameras"] = reports
        .map(|(id, native)| report(root, *native, *id, &main))
        .collect();
    Ok(out)
}

/// Where the global `Object::ms_IDToPointer` is, from the first GameObject of the manager at `gom` that
/// leads to it. What is no GameObject, as the end of a list, does not.
fn find_objects(root: &dyn MemoryAccess, gom: u64) -> Result<u64, Value> {
    let mut first_error = None;
    for list in GAME_OBJECT_LISTS {
        let nodes = match GameObjectNodes::new(root, gom, list, MAX_TRIED) {
            Ok(nodes) => nodes,
            Err(error) => {
                first_error.get_or_insert(error);
                continue;
            }
        };
        for node in nodes {
            let found = node.object.and_then(|object| {
                if !plausible_pointer(object) {
                    let message = "the GameObject is not at an aligned user-space address";
                    return Err(CAMERA.invalid(LAYOUT, node.address + 0x10, message));
                }
                objects_of(root, object)
            });
            match found {
                Ok(objects) => return Ok(objects),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
    }
    Err(first_error.unwrap_or_else(|| {
        let message = "no list of the manager has a GameObject";
        active_error(LAYOUT, gom, "MissingUnityGameObject", message.into())
    }))
}

/// Where the code of the GameObject at `object` has the global.
fn objects_of(root: &dyn MemoryAccess, object: u64) -> Result<u64, Value> {
    let call = |at: u64| CAMERA.relative(root, at, b"\xe8", &[], LAYOUT);
    let transfer = CAMERA.virtual_method(root, object, TRANSFER, LAYOUT)?;
    check_code(root, transfer, &[TRANSFER_CODE], LAYOUT)?;
    let components = call(transfer + CALLS_COMPONENTS)?;
    let version = check_code(root, components, &COMPONENTS_CODE, LAYOUT)?;
    let pointer = call(components + CALLS_POINTER)?;
    check_code(root, pointer, &[POINTER_CODE[version]], LAYOUT)?;
    looked_up_in(root, call(pointer + CALLS_LOOKUP[version])?, LAYOUT)
}

/// The instance ID and the address of every native object. Unity makes a new map when this one is full,
/// so what was read only counts if it is still the same.
fn all_objects(root: &dyn MemoryAccess, global: u64) -> Result<Vec<(i32, u64)>, Value> {
    let place = || -> Result<(u64, (u64, u32)), Value> {
        let map = CAMERA.global(root, global, OBJECTS)?;
        let buckets = CAMERA.map_buckets(root, map, "map of instance IDs", OBJECTS)?;
        Ok((map, buckets))
    };
    for _ in 0..ATTEMPTS {
        let before = place()?;
        let (map, (buckets, mask)) = before;
        let count = mask / 8 + 1;
        if count > MAX_BUCKETS {
            let mut error = CAMERA.invalid(OBJECTS, map, "the map of instance IDs is too large");
            error["value"] = json!(count);
            return Err(error);
        }
        let objects = read_buckets(root, buckets, count as usize);
        if place()? == before {
            return objects;
        }
    }
    let message = "the map of instance IDs was replaced each time while it was read";
    Err(active_error(
        OBJECTS,
        global,
        "UnityCameraChanged",
        message.into(),
    ))
}

fn read_buckets(
    root: &dyn MemoryAccess,
    buckets: u64,
    count: usize,
) -> Result<Vec<(i32, u64)>, Value> {
    let mut objects = Vec::new();
    for start in (0..count).step_by(CHUNK) {
        let size = CHUNK.min(count - start) * BUCKET;
        let bytes = unity_bytes(root, buckets, (start * BUCKET) as u64, size, OBJECTS)?;
        for bucket in bytes.as_chunks::<BUCKET>().0 {
            let hash = u32::from_le_bytes(bucket[..4].try_into().unwrap());
            let id = i32::from_le_bytes(bucket[8..12].try_into().unwrap());
            let object = u64::from_le_bytes(bucket[16..].try_into().unwrap());
            // An empty one is above a deleted one.
            if hash < DELETED && object != 0 {
                objects.push((id, object));
            }
        }
    }
    Ok(objects)
}

/// The Cameras among some objects, and those of which this is not certain.
#[derive(Default)]
struct Found {
    cameras: Vec<(i32, u64)>,
    errors: Vec<Value>,
    failed: usize,
}

impl Found {
    fn fail(&mut self, id: i32, mut error: Value) {
        self.failed += 1;
        if self.errors.len() < MAX_NODE_ERRORS {
            error["instance_id"] = json!(id);
            self.errors.push(error);
        }
    }
}

fn cameras_of(root: &dyn MemoryAccess, objects: &[(i32, u64)]) -> Found {
    /// The virtual table and the instance ID.
    const SIZE: usize = INSTANCE_ID as usize + 4;
    let mut found = Found::default();
    // Whether the class with each virtual table is Camera, so that few objects need more reads.
    let mut classes: HashMap<[u8; 8], Result<bool, Value>> = HashMap::new();
    for objects in objects.chunks(CHUNK) {
        let (valid, invalid): (Vec<_>, Vec<_>) =
            objects.iter().partition(|(_, at)| plausible_pointer(*at));
        for (id, at) in invalid {
            let message = "the object is not at an aligned user-space address";
            found.fail(id, CAMERA.invalid(OBJECT, at, message));
        }
        let reads: Vec<_> = valid.iter().map(|(_, at)| (*at, SIZE)).collect();
        // One that is destroyed meanwhile can fail all of them, and then each is read on its own.
        let all: Vec<_> = match root.read_batch(&reads) {
            Ok(all) => all.into_iter().map(Ok).collect(),
            Err(_) => reads
                .iter()
                .map(|(at, size)| {
                    root.read_exact(*at, *size)
                        .map_err(|error| staged_error(OBJECT, *at, error))
                })
                .collect(),
        };
        for ((id, native), bytes) in valid.into_iter().zip(all) {
            let bytes = match bytes {
                Ok(bytes) => bytes,
                Err(error) => {
                    found.fail(id, error);
                    continue;
                }
            };
            if bytes[INSTANCE_ID as usize..] != id.to_le_bytes() {
                let message = "the object has another instance ID than the map";
                found.fail(id, CAMERA.invalid(OBJECT, native, message));
                continue;
            }
            let class = classes
                .entry(bytes[..8].try_into().unwrap())
                .or_insert_with(|| Ok(CAMERA.type_id(root, native, OBJECT)? == TYPE));
            match class {
                Ok(true) => found.cameras.push((id, native)),
                Ok(false) => {}
                Err(error) => found.fail(id, error.clone()),
            }
        }
    }
    found
}

/// Which Camera is the main one, from the first of these that leads to that.
fn find_main(root: &dyn MemoryAccess, cameras: &[(i32, u64)]) -> main::Main {
    let mut first_error = None;
    for (_, native) in cameras {
        match main::find(root, *native) {
            Ok(main) => return Ok(main),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    first_error.map_or(Ok(None), Err)
}

fn main_identity(root: &dyn MemoryAccess, main: Option<u64>) -> Result<Value, Value> {
    let Some(native) = main else {
        return Ok(Value::Null);
    };
    let id = unity_bytes(root, native, INSTANCE_ID, 4, OBJECT)?;
    Ok(identity(native, i32::from_le_bytes(id.try_into().unwrap())))
}

fn report(root: &dyn MemoryAccess, native: u64, id: i32, main: &main::Main) -> Value {
    let mut out = json!({"native": format!("0x{native:x}"), "instance_id": id});
    add_managed(root, native, &mut out);
    match behaviour::enabled(root, native) {
        Ok(enabled) => out["enabled"] = json!(enabled),
        Err(error) => out["enabled_error"] = error,
    }
    add_native_state(root, native, Some(main), &mut out);
    match owner(root, native) {
        Ok(object) => out["game_object"] = game_object(root, object),
        Err(error) => out["game_object_error"] = error,
    }
    out
}

/// What there is of a GameObject without its components.
fn game_object(root: &dyn MemoryAccess, object: u64) -> Value {
    let mut out = json!({"object": format!("0x{object:x}")});
    match game_object_name(root, object) {
        Ok(name) => out["name"] = json!(name),
        Err(error) => out["name_error"] = error,
    }
    add_instance_id(root, object, &mut out);
    add_properties(root, object, &mut out);
    // Unity keeps the Transform first.
    let transform = component_array(root, object)
        .and_then(|array| component_at(root, array, 0))
        .and_then(|native| hierarchy_place(root, native))
        .ok();
    add_active_in_hierarchy(root, object, transform.as_ref(), &mut out);
    scene::add_scene(root, object, transform.as_ref(), &mut out);
    out
}
