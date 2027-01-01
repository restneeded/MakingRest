//! Finds the scene of a native GameObject: the one that the root Transform of its hierarchy is in.
//!
//! Only the root has the pointer, and it leads to scenes that Unity's SceneManager does not list
//! too, such as the one of `DontDestroyOnLoad`. So neither that list nor its address is needed.

use super::{
    HierarchyPlace, USER_SPACE, invalid_hierarchy_link, owned_transform, plausible_pointer,
    read_pages, staged_error, unity_bytes, unity_pointer,
};
use crate::roots::MemoryAccess;
use serde_json::{Value, json};

/// Where a root Transform has the pointer to its scene, in the Windows x64 players of Unity 6000.3
/// and of 6000.0. Nothing read here tells the two apart, so both are tried.
const SCENE_OFFSETS: [u64; 2] = [0x88, 0xa0];

/// Where a `UnityScene` has its handle (i32), path, name, build index (i32) and loading state (i32).
const HANDLE: u64 = 0x8;
const PATH: u64 = 0x10;
const NAME: u64 = 0x38;
const BUILD_INDEX: u64 = 0x98;
const LOADING_STATE: u64 = 0x9c;
const SCENE_SIZE: usize = 0xa0;
/// The loading state of a loaded scene. That of an unloaded one is 0.
const LOADED: i32 = 2;
/// The highest build index that is taken for one. A scene outside the build settings has -1.
const MAX_BUILD_INDEX: i32 = 0xffff;

/// A native Unity string is this large. Its last byte is its tag: with `HEAP` set the string starts
/// with a pointer to its text and has the length at 0x10. Otherwise the text is inside, and the tag
/// is how much of the space is unused.
const STRING_SIZE: usize = 0x20;
const HEAP: u8 = 0x40;
const MAX_INLINE: u8 = 0x1f;
/// The most bytes of a scene's name or path.
const MAX_STRING: u64 = 4096;

/// The stages of a `scene_error` before the fields of a scene, which are `scene_` and the name of
/// the field: the GameObject's own Transform, the root of its hierarchy, and the scene pointers.
const SCENE_TRANSFORM: &str = "scene_transform";
const SCENE_ROOT: &str = "scene_root";
const SCENE_POINTER: &str = "scene_pointer";

/// How many fields of a candidate must hold for its error to be about a scene with bad fields
/// rather than about something that is no scene.
const MIN_FIELDS: usize = 2;

/// Adds the `scene` of the native GameObject at `object`, or the `scene_error` that keeps it
/// unknown, which has the fields that were read. The components of the report are already in `out`,
/// and `transform` is the first of them that is a native Transform.
pub(super) fn add_scene(
    root: &dyn MemoryAccess,
    object: u64,
    transform: Option<&HierarchyPlace>,
    out: &mut Value,
) {
    let scene = owned_transform(root, object, transform, out, SCENE_TRANSFORM)
        .and_then(|place| root_transform(root, place))
        .and_then(|native| root_scene(root, native));
    match scene {
        Ok(scene) => out["scene"] = scene,
        Err(error) => out["scene_error"] = error,
    }
}

/// The root Transform of a hierarchy, which is the first one there.
fn root_transform(root: &dyn MemoryAccess, place: &HierarchyPlace) -> Result<u64, Value> {
    let native = unity_pointer(root, place.pointers, 0, SCENE_ROOT)?;
    if !plausible_pointer(native) {
        let message = "the first Transform of the hierarchy is no address".into();
        return Err(invalid_hierarchy_link(SCENE_ROOT, place.pointers, message));
    }
    let links = unity_bytes(root, native, 0x28, 12, SCENE_ROOT)?;
    let hierarchy = u64::from_le_bytes(links[..8].try_into().unwrap());
    let index = i32::from_le_bytes(links[8..].try_into().unwrap());
    if (hierarchy, index) != (place.hierarchy, 0) {
        let message = format!("the first Transform has index {index} or is of another hierarchy");
        return Err(invalid_hierarchy_link(SCENE_ROOT, native + 0x28, message));
    }
    Ok(native)
}

/// What one of the scene pointers of a root Transform leads to.
struct Candidate {
    offset: u64,
    address: u64,
    /// The fields that hold, as in a report.
    fields: Value,
    /// The errors of the others.
    errors: Vec<Value>,
    /// How many of the fields that can be checked hold.
    valid: usize,
}

/// The one scene that the root Transform at `native` points to.
fn root_scene(root: &dyn MemoryAccess, native: u64) -> Result<Value, Value> {
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut rejected = Vec::new();
    let mut nulls = 0;
    for offset in SCENE_OFFSETS {
        let mut reject = |mut error: Value| {
            error["offset"] = json!(format!("0x{offset:x}"));
            rejected.push(error);
        };
        match unity_pointer(root, native, offset, SCENE_POINTER) {
            Ok(0) => {
                nulls += 1;
                reject(scene_error(
                    SCENE_POINTER,
                    native + offset,
                    "NullUnityScene",
                    "the scene pointer is null".into(),
                ));
            }
            Ok(address) if !plausible_pointer(address) => reject(scene_error(
                SCENE_POINTER,
                native + offset,
                "InvalidUnityScene",
                "the scene pointer is not an aligned user-space address".into(),
            )),
            // Both can only lead to one scene then.
            Ok(address) if candidates.iter().any(|other| other.address == address) => {}
            Ok(address) => candidates.push(candidate(root, offset, address)),
            Err(error) => reject(error),
        }
    }

    // A scene with a bad field can only be meant if no other is complete.
    let most = candidates.iter().map(|found| found.valid).max();
    let complete = candidates.iter().any(|found| found.errors.is_empty());
    let (mut best, others): (Vec<_>, Vec<_>) = candidates.into_iter().partition(|found| {
        if complete {
            found.errors.is_empty()
        } else {
            Some(found.valid) == most && found.valid >= MIN_FIELDS
        }
    });
    if best.len() > 1 {
        let mut error = scene_error(
            SCENE_POINTER,
            native,
            "AmbiguousUnityScene",
            "more than one pointer of the root Transform leads to a scene".into(),
        );
        error["candidates"] = best.into_iter().map(Candidate::describe).collect();
        return Err(error);
    }
    if let Some(found) = best.pop() {
        return if found.errors.is_empty() {
            Ok(found.fields)
        } else {
            Err(found.describe())
        };
    }

    let (code, message) = if nulls == SCENE_OFFSETS.len() {
        ("NullUnityScene", "the root Transform is in no scene")
    } else {
        (
            "InvalidUnityScene",
            "no pointer of the root Transform leads to a scene",
        )
    };
    let mut error = scene_error(SCENE_POINTER, native, code, message.into());
    rejected.extend(others.into_iter().map(|found| {
        // What it seems to have means nothing if it is no scene.
        let mut error = found.errors[0].clone();
        error["offset"] = json!(format!("0x{:x}", found.offset));
        error
    }));
    error["candidates"] = json!(rejected);
    Err(error)
}

impl Candidate {
    /// Its first error, if it has any, with where it is, the fields that hold and the
    /// `more_errors` of the others.
    fn describe(self) -> Value {
        let mut errors = self.errors.into_iter();
        let mut out = errors.next().unwrap_or_else(|| json!({}));
        out["offset"] = json!(format!("0x{:x}", self.offset));
        out["scene"] = json!(format!("0x{:x}", self.address));
        if let Value::Object(fields) = self.fields {
            for (name, value) in fields {
                out[name] = value;
            }
        }
        let more: Vec<_> = errors.collect();
        if !more.is_empty() {
            out["more_errors"] = json!(more);
        }
        out
    }
}

/// Reads each field of what may be a scene at `address`.
fn candidate(root: &dyn MemoryAccess, offset: u64, address: u64) -> Candidate {
    // Together they are one small read. Only if that fails does each need its own.
    let all = root.read_exact(address, SCENE_SIZE).ok();
    let bytes = |at: u64, len: usize, stage| match &all {
        Some(all) => Ok(all[at as usize..][..len].to_vec()),
        None => unity_bytes(root, address, at, len, stage),
    };
    let number = |at: u64, stage| {
        bytes(at, 4, stage).map(|bytes| i32::from_le_bytes(bytes.try_into().unwrap()))
    };
    let invalid = |at: u64, stage, value: i32, message: &str| {
        let mut error = scene_error(stage, address + at, "InvalidUnityScene", message.into());
        error["value"] = json!(value);
        error
    };
    let text = |at: u64, stage| {
        let bytes = bytes(at, STRING_SIZE, stage)?;
        unity_string(root, address + at, &bytes, stage)
    };

    let stage = "scene_handle";
    let handle = number(HANDLE, stage).and_then(|handle| match handle {
        0 => Err(invalid(HANDLE, stage, 0, "a scene handle is not 0")),
        _ => Ok(json!(handle)),
    });
    let name = text(NAME, "scene_name").map(Value::from);
    let path = text(PATH, "scene_path").map(Value::from);
    let stage = "scene_build_index";
    let build_index = number(BUILD_INDEX, stage).and_then(|index| {
        if !(-1..=MAX_BUILD_INDEX).contains(&index) {
            let message = "a build index is from -1 to 65535";
            return Err(invalid(BUILD_INDEX, stage, index, message));
        }
        Ok(json!(index))
    });
    let fields = [
        ("handle", handle),
        ("name", name),
        ("path", path),
        ("build_index", build_index),
    ];

    let mut out = Candidate {
        offset,
        address,
        fields: json!({}),
        errors: Vec::new(),
        valid: 0,
    };
    for (name, value) in fields {
        match value {
            Ok(value) => {
                out.valid += 1;
                out.fields[name] = value;
            }
            Err(error) => out.errors.push(error),
        }
    }
    // Any number can be a state, so this says nothing about whether it is a scene.
    match number(LOADING_STATE, "scene_loading_state") {
        Ok(state) => {
            out.fields["loading_state"] = json!(state);
            out.fields["loaded"] = json!(state == LOADED);
        }
        Err(error) => out.errors.push(error),
    }
    out
}

/// The text of the native string at `address`, which has these `bytes`.
fn unity_string(
    root: &dyn MemoryAccess,
    address: u64,
    bytes: &[u8],
    stage: &'static str,
) -> Result<String, Value> {
    let invalid = |message: String| scene_error(stage, address, "InvalidUnityString", message);
    let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    let tag = bytes[STRING_SIZE - 1];
    let text = if tag < HEAP {
        let length = MAX_INLINE
            .checked_sub(tag)
            .ok_or_else(|| invalid(format!("the string has the tag 0x{tag:x}")))?;
        bytes[..usize::from(length)].to_vec()
    } else {
        let (text, length) = (word(0), word(0x10));
        if length > MAX_STRING {
            return Err(invalid(format!(
                "the string has {length} bytes, more than {MAX_STRING}"
            )));
        }
        if length > 0 && !USER_SPACE.contains(&text) {
            return Err(invalid("the text is not at a user-space address".into()));
        }
        match read_pages(root, text, length as usize) {
            (_, Some(error)) => return Err(staged_error(stage, text, error)),
            (text, None) => text,
        }
    };
    let text =
        String::from_utf8(text).map_err(|_| invalid("the string is not valid UTF-8".into()))?;
    if text.chars().any(char::is_control) {
        return Err(invalid("the string has control characters".into()));
    }
    Ok(text)
}

fn scene_error(stage: &str, address: u64, code: &str, message: String) -> Value {
    json!({
        "stage": stage,
        "address": format!("0x{address:x}"),
        "error": {"code": code, "message": message},
    })
}
