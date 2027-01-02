//! Describes the class of a managed IL2CPP object and the fields that it declares and inherits,
//! with the values of the instance and static fields that [`value`] supports. Nothing in the target
//! is called.

use super::{
    animator, camera, class_identity, collider, invalid_class, managed_class, managed_text,
    plausible_pointer, read_pages, renderer, rigidbody, staged_error, unity_bytes, unity_pointer,
};
use crate::roots::MemoryAccess;
use class_index::ClassIndex;
use inline_struct::Reader;
use serde_json::{Value, json};
use value::FieldValue;

mod array;
mod class_index;
mod collection;
mod dictionary;
mod element_size;
mod inline_struct;
mod list;
mod static_storage;
mod value;
mod value_type;

/// The most parents that are followed from the class of the object.
const MAX_PARENTS: usize = 8;
/// The most fields of one class, and of one report.
const MAX_FIELDS: usize = 512;
/// The size of an IL2CPP `FieldInfo`.
const FIELD_SIZE: usize = 0x28;
/// How much of a field name is read, with its terminating zero. Obfuscated names can be long.
const FIELD_NAME_SIZE: usize = 256;
/// The header of a managed object, which comes before its fields.
const OBJECT_HEADER_SIZE: i32 = 0x10;
/// The offset that IL2CPP gives every `[ThreadStatic]` field.
const THREAD_STATIC_OFFSET: i32 = -1;

const FIELD_ATTRIBUTE_STATIC: u32 = 0x10;
const FIELD_ATTRIBUTE_LITERAL: u32 = 0x40;

const TYPE_PTR: u8 = 0x0f;
const TYPE_GENERIC_INSTANCE: u8 = 0x15;
/// An `IntPtr`.
const TYPE_I: u8 = 0x18;
const TYPE_SZARRAY: u8 = 0x1d;

/// Reports the concrete class of the managed object at `object`, and the fields of that class and
/// of up to 8 parents, in declaration order from the base down.
///
/// `ok` is false when the class, a parent or a field array could not be read or is not valid.
/// What was read before that is kept. A name or type that fails is an error of its field only,
/// counted in `field_errors`.
///
/// Each field has one of `value`, `value_error`, or `value_state`, the reason that only its metadata
/// is reported. A `value` of null is a null reference. `values` counts the three, and has a
/// reference whose class could not be read under `errors`.
///
/// The `value` of an enum is its `enum_type` and the integer `value`. A value type whose class is
/// not known for certain has the state `value_type_unresolved`.
///
/// The `value` of a struct is its `struct_type` and its `fields`, which are like those of the
/// object and can be structs again. Their `offset` is that of the metadata, which counts the 0x10
/// bytes of an object header that an inline struct does not have. `fields_truncated` says that the
/// limit of 512 members below one field of the object left some out, and `fields_errors` has the
/// classes whose fields could not all be read, which makes the struct one of the `errors`. A struct
/// below 4 others has the state `struct_depth_limit` and its `struct_type`. The counts of the
/// report are of the fields of the object only, so an error of a member is only in that member.
///
/// The `value` of a one-dimensional array has its `address`, class, `length`, `element_type` and
/// the first `items`, each with its `index` and either a `value` like that of a field or an
/// `error`. `returned` counts the items, of which `item_errors` could not be read completely, and
/// `truncated` says that there are more. An array has at most 64 items. All arrays of the report
/// share a limit of 1024 items and 128 KiB of JSON, and `budget_exhausted` says that it left some
/// out. Items that are references, also to arrays, are identified and not followed.
///
/// Items that are structs are `element_size` bytes apart. Each has its own limit of 512 members,
/// which the arrays in it share, and counts as one of the 4 structs that members are read below. An
/// item that is deeper has the `value_state` and `struct_type` of such a field. The structs of all
/// arrays together have at most 4096 members, also those of items that were then too large to be
/// reported. An array inside an item gets at most half of the JSON that is left.
///
/// If the elements cannot be read, the field has what is known about the `array` and the state
/// `struct_array` (the size of the structs is not known for certain, and `element_size_error` says
/// why), `element_type_unknown` (the type could not be read), `element_type_unresolved` (its class
/// is not known for certain) or `element_type_unsupported`.
///
/// A field whose type is a `List<T>` of the core library, or a generic class that inherits one, has
/// a `value` like that of an array. Its `address` and class are those of the list, its `length` is
/// the size of the list, and its `capacity` the length of the `backing_array`, whose elements past
/// the size are not reported. The states of the elements are those of an array, with what is known
/// under `list`. A list whose class, storage fields, size or array is not valid is a `value_error`,
/// which has the address, class, `count` and `capacity` under `list` as far as they were read.
/// Lists that are items are references.
///
/// A field whose type is a `Dictionary<TKey, TValue>` of the core library, or a generic class that
/// inherits one, is read likewise. Its `length` is the `count` of entries that have been used less
/// the `free_count` of those that were removed again, and its `capacity` the length of the
/// `backing_array`, which is null before the first entry is added. Each of the up to 64 `items` is an
/// entry in use, with its `index` in that array, and a `key` and a `value` like those of an array
/// item. A side that has none has a `key_error` or `value_error`, or a `key_state` or `value_state`.
/// `key_type` and `value_type` are those of all entries, and if one is not supported, its state is
/// beside it instead of in the items. Items share the limits of those of arrays.
///
/// The entries in use are found by their `hashCode`, in the first 4096 of a dictionary and 16384 of
/// a report. `scanned` counts those looked at, and `scan_truncated` says that there are more. They,
/// the counts and the free list have to agree, or the field is a `value_error` with what is known
/// under `dictionary`, as it is if the class, its fields, those of an entry or the array are not
/// valid. The states are `entry_type_unknown`, `entry_type_unresolved`, `entry_size_unknown` (with
/// an `entry_size_error`) and `entry_types_unresolved` (neither keys nor values are supported).
/// Dictionaries that are items are references.
///
/// A static field is read like the others, at its `offset` in the static storage of the class that
/// declares it, which has no object header. If that class has no storage, as before the runtime
/// initializes it, the state is `static_unavailable`. Storage does not show that the static
/// constructor has run, so a value can still be the default one. The static members of a struct are
/// read too, and count towards its limits. Those of an array item have the state `static`, as they
/// are the same for every item. A struct that is reached through a static member of its own class,
/// like `Vector3.zero`, has the state `static_struct_recursion` and its `struct_type`. Constants and
/// thread-static fields have the states `literal` and `thread_static`.
///
/// The type of most fields, and of every static one, is not the one that its class embeds. The class
/// of such a value type is looked up by the metadata handle of the type in the runtime's table of
/// loaded classes, which GameAssembly.dll has a pointer to. `class_index` is only there if a type
/// needed that. It has the address of the `table` and of the `metadata`, whose `metadata_version`
/// has to be 27 to 31, the number of `slots`, how many `loaded` classes were read of at most 8192,
/// and how many handles were `ambiguous`. Its `error` says why there is no table to use, and its
/// `errors` why single types were not found. Either leaves the types `value_type_unresolved`, as
/// does a class that is not loaded, and changes nothing else.
///
/// An object whose class is or inherits from `UnityEngine.Renderer` has a `renderer` with whether its
/// native object is `enabled` and `visible`, its `bounds` and shared `materials`, the `skin` and
/// `update_when_offscreen` of a SkinnedMeshRenderer, and the shared `mesh` of that or a MeshRenderer,
/// or a `renderer_error`, `renderer_bounds_error`, `renderer_materials_error`, `renderer_skin_error`,
/// `renderer_offscreen_error` or `renderer_mesh_error`, like a component in the report of
/// [`inspect_game_object`](super::inspect_game_object). One that is or inherits from
/// `UnityEngine.Animator` likewise has an `animator` with its `controller` and `avatar`, and the
/// `avatar_valid`, `avatar_human` and `human_bones` of the latter, the `layers` that it plays with
/// `layers_truncated`, the `parameters` with `parameters_truncated`, the `clips` with
/// `clips_truncated`, the `playable_inputs` with `playable_inputs_truncated` and
/// `playable_inputs_recursive`, the `root_motion`, `update_mode`, `culling_mode` and `initialized`, or an
/// `animator_controller_error`, `animator_avatar_error`, `animator_avatar_state_error`,
/// `animator_human_bones_error`, `animator_layers_error`, `animator_parameters_error`,
/// `animator_clips_error`, `animator_playables_error`, `animator_motion_error` or `animator_schedule_error`.
/// One that is or inherits from `UnityEngine.Camera` has a `camera`, a `camera_error`, a
/// `camera_target_error`, a `camera_main_error` or a `camera_matrix_error` in the same way, and one that
/// is or inherits from `UnityEngine.Collider` a `collider`, a `collider_state_error`, a
/// `collider_shape_error` or a `collider_bounds_error`. One that is or inherits from
/// `UnityEngine.Rigidbody` has a `rigidbody`, a `rigidbody_config_error` or a
/// `rigidbody_motion_error`. None changes `ok`.
pub fn inspect_managed_object(root: &dyn MemoryAccess, object: u64) -> Value {
    inspect_object(root, object, true, &mut ClassIndex::default())
}

/// The report of [`inspect_managed_object`], without the fields that are in no object unless
/// `statics` is set.
fn inspect_object(
    root: &dyn MemoryAccess,
    object: u64,
    statics: bool,
    index: &mut ClassIndex,
) -> Value {
    let mut out = json!({
        "ok": false,
        "object": format!("0x{object:x}"),
        "classes": [],
        "fields": [],
        "field_count": 0,
        "field_errors": 0,
        "values": {"decoded": 0, "metadata_only": 0, "errors": 0},
    });
    let identity = managed_class(root, object).and_then(|class| {
        out["class"] = json!(format!("0x{class:x}"));
        Ok((class, class_identity(root, class)?))
    });
    let (class, identity) = match identity {
        Ok(found) => found,
        Err(error) => {
            out["type_error"] = error;
            // A class whose name is no text can still be one of Unity by its parents.
            if statics && let Ok(class) = managed_class(root, object) {
                add_native_state(root, object, class, &[], &mut out);
            }
            return out;
        }
    };
    out["type"] = identity.clone();

    let mut ok = true;
    let mut chain = vec![(class, identity)];
    match add_parents(root, &mut chain) {
        Ok(false) => {}
        Ok(true) => out["parents_truncated"] = json!(true),
        Err(error) => {
            ok = false;
            out["parents_error"] = error;
        }
    }
    // Nothing that follows references through many objects needs this.
    if statics {
        add_native_state(root, object, class, &chain, &mut out);
    }

    let mut classes = Vec::new();
    let mut fields = Vec::new();
    let mut reader = Reader::new(root, class, std::mem::take(index));
    for (class, mut identity) in chain.into_iter().rev() {
        identity["class"] = json!(format!("0x{class:x}"));
        let mut report = identity.clone();
        let before = fields.len();
        let found = class_fields(root, class, MAX_FIELDS - before);
        if let Some(declared) = found.declared {
            report["declared"] = json!(declared);
        }
        for field in &found.fields {
            let placement = reader.info(field, &identity).placement;
            if !statics && matches!(placement, Some("static" | "thread_static" | "literal")) {
                continue;
            }
            fields.push(reader.object_field(object, field, &identity));
        }
        if found.truncated {
            out["fields_truncated"] = json!(true);
        }
        if let Some(error) = found.error {
            ok = false;
            report["fields_error"] = error;
        }
        report["returned"] = json!(fields.len() - before);
        classes.push(report);
    }
    let failed = |field: &&Value| {
        field.get("name_error").is_some()
            || field.get("type_error").is_some()
            || field["type"].get("class_error").is_some()
            || field["type"].get("element_error").is_some()
    };
    out["ok"] = json!(ok);
    out["field_count"] = json!(fields.len());
    out["field_errors"] = json!(fields.iter().filter(failed).count());
    let skipped = |field: &&Value| field.get("value_state").is_some();
    let unread = |field: &&Value| {
        field.get("value_error").is_some()
            || field["value"].get("managed_type_error").is_some()
            || field["value"].get("fields_errors").is_some()
    };
    let skipped = fields.iter().filter(skipped).count();
    let unread = fields.iter().filter(unread).count();
    out["values"] = json!({
        "decoded": fields.len() - skipped - unread,
        "metadata_only": skipped,
        "errors": unread,
    });
    if let Some(index) = reader.index_report() {
        out["class_index"] = index;
    }
    *index = reader.into_index();
    out["classes"] = json!(classes);
    out["fields"] = json!(fields);
    out
}

/// Adds the state of the object if it is a Renderer, an Animator, a Camera, a Collider or a
/// Rigidbody. `chain` has its class and the parents that are in the report.
fn add_native_state(
    root: &dyn MemoryAccess,
    object: u64,
    class: u64,
    chain: &[(u64, Value)],
    out: &mut Value,
) {
    let failed = out.get("type_error").is_some() || out.get("parents_error").is_some();
    let whole = !failed && out.get("parents_truncated").is_none();
    let inherits = |name: &str, look: fn(&dyn MemoryAccess, u64) -> Result<bool, Value>| {
        let listed = chain.iter().any(|(_, identity)| {
            identity["name"] == name && identity["namespace"] == "UnityEngine"
        });
        if listed || whole {
            Ok(listed)
        } else {
            look(root, class)
        }
    };
    match inherits("Renderer", renderer::is_renderer) {
        Ok(true) => renderer::add_state(root, object, class, None, out),
        Ok(false) => {}
        // The report has the error of the class already.
        Err(_) if failed => {}
        Err(error) => out["renderer_error"] = error,
    }
    match inherits("Animator", animator::is_animator) {
        Ok(true) => animator::add_state(root, object, class, None, out),
        Ok(false) => {}
        Err(_) if failed => {}
        Err(error) => animator::add_error(error, out),
    }
    match inherits("Camera", camera::is_camera) {
        Ok(true) => camera::add_state(root, object, class, None, out),
        Ok(false) => {}
        Err(_) if failed => {}
        Err(error) => out[camera::ERROR] = error,
    }
    match inherits("Collider", collider::is_collider) {
        Ok(true) => collider::add_state(root, object, class, None, out),
        Ok(false) => {}
        Err(_) if failed => {}
        Err(error) => out[collider::ERROR] = error,
    }
    match inherits("Rigidbody", rigidbody::is_rigidbody) {
        Ok(true) => rigidbody::add_state(root, object, class, None, out),
        Ok(false) => {}
        Err(_) if failed => {}
        Err(error) => rigidbody::add_error(error, out),
    }
}

/// The loaded classes that have static storage.
pub(crate) struct StaticClasses {
    /// Those in the image of the first object's class come first. Otherwise they are in the order
    /// of their definitions in the metadata.
    pub(crate) classes: Vec<u64>,
    /// How many classes were found, also without storage.
    pub(crate) loaded: usize,
    /// Why some classes are missing.
    pub(crate) errors: Vec<Value>,
    /// Whether the limit of loaded classes left some out.
    pub(crate) truncated: bool,
}

/// The runtime's table of loaded classes, which is located once for any number of reports.
pub(crate) struct ManagedClasses<'a> {
    root: &'a dyn MemoryAccess,
    /// The class that the table was located with.
    class: u64,
    index: ClassIndex,
}

impl<'a> ManagedClasses<'a> {
    /// Fails if no table has `class` and its parents.
    pub(crate) fn locate(root: &'a dyn MemoryAccess, class: u64) -> Result<Self, Value> {
        let index = ClassIndex::locate(root, class)?;
        Ok(Self { root, class, index })
    }

    /// The name and namespace of a class.
    pub(crate) fn identity(&self, class: u64) -> Result<Value, Value> {
        class_identity(self.root, class)
    }

    pub(crate) fn with_statics(&mut self) -> StaticClasses {
        const BATCH: usize = 64;
        let found = self.index.loaded_classes(self.root);
        let loaded = found.classes.len();
        let mut classes = Vec::new();
        for batch in found.classes.chunks(BATCH) {
            let reads: Vec<_> = batch
                .iter()
                .map(|(class, _)| (class + static_storage::STATIC_FIELDS, 8))
                .collect();
            let read = self.root.read_batch(&reads).unwrap_or_default();
            // A class whose pointer could not be read stays, so that its own report says why.
            let none = |at: usize| read.get(at).is_some_and(|bytes| bytes[..] == [0; 8]);
            let with = batch.iter().enumerate().filter(|(at, _)| !none(*at));
            classes.extend(with.map(|(_, class)| *class));
        }
        let own = unity_pointer(self.root, self.class, 0, "managed_class_image").ok();
        classes.sort_by_key(|(_, image)| Some(*image) != own);
        StaticClasses {
            classes: classes.into_iter().map(|(class, _)| class).collect(),
            loaded,
            errors: found.errors,
            truncated: found.truncated,
        }
    }

    /// Reports the static and thread-static fields that `class` itself declares, in the form of
    /// [`inspect_managed_object`]. Fields whose place is not known are there too.
    pub(crate) fn inspect_statics(&mut self, class: u64) -> Value {
        let address = format!("0x{class:x}");
        let mut identity = match class_identity(self.root, class) {
            Ok(identity) => identity,
            Err(error) => return json!({"class": address, "type_error": error}),
        };
        let mut out = json!({"class": address, "type": identity});
        identity["class"] = json!(address);
        let mut reader = Reader::new(self.root, class, std::mem::take(&mut self.index));
        let found = class_fields(self.root, class, MAX_FIELDS);
        let mut fields = Vec::new();
        for field in &found.fields {
            let placement = reader.info(field, &identity).placement;
            if !matches!(placement, Some("instance" | "literal")) {
                // There is no object, and nothing reads one for these.
                fields.push(reader.object_field(0, field, &identity));
            }
        }
        self.index = reader.into_index();
        if found.truncated {
            out["fields_truncated"] = json!(true);
        }
        if let Some(error) = found.error {
            identity["fields_error"] = error;
        }
        out["classes"] = json!([identity]);
        out["fields"] = json!(fields);
        out
    }

    /// The report of [`inspect_managed_object`], without static fields and constants.
    pub(crate) fn inspect_instance(&mut self, object: u64) -> Value {
        inspect_object(self.root, object, false, &mut self.index)
    }
}

/// Adds the parents of the one class in `chain`, nearest first. True if there are more of them.
fn add_parents(root: &dyn MemoryAccess, chain: &mut Vec<(u64, Value)>) -> Result<bool, Value> {
    const STAGE: &str = "managed_parent";
    loop {
        let class = chain[chain.len() - 1].0;
        let parent = unity_pointer(root, class, 0x58, STAGE)?;
        if parent == 0 {
            return Ok(false);
        }
        if !plausible_pointer(parent) {
            let message = "the parent pointer is not an aligned user-space address";
            return Err(invalid_class(STAGE, parent, message));
        }
        if chain.iter().any(|(class, _)| *class == parent) {
            return Err(invalid_class(STAGE, parent, "the parents form a cycle"));
        }
        if chain.len() > MAX_PARENTS {
            return Ok(true);
        }
        let identity = class_identity(root, parent)?;
        chain.push((parent, identity));
    }
}

/// The `FieldInfo` at `address`, which is the one at `index` of its class.
struct RawField {
    index: usize,
    address: u64,
    bytes: [u8; FIELD_SIZE],
}

/// The fields that a class declares, up to the `error`.
#[derive(Default)]
struct ClassFields {
    declared: Option<usize>,
    fields: Vec<RawField>,
    /// Whether the limit left some of them out.
    truncated: bool,
    error: Option<Value>,
}

/// Reads up to `limit` of the fields that `class` declares.
fn class_fields(root: &dyn MemoryAccess, class: u64, limit: usize) -> ClassFields {
    let mut out = ClassFields::default();
    match add_fields(root, class, limit, &mut out) {
        Ok(truncated) => out.truncated = truncated,
        Err(error) => out.error = Some(error),
    }
    out
}

/// Adds the fields that `class` declares. True if `limit` left some of them out.
///
/// A field that another class declares shows that the array or its count is wrong, so the fields
/// from there on are refused.
fn add_fields(
    root: &dyn MemoryAccess,
    class: u64,
    limit: usize,
    out: &mut ClassFields,
) -> Result<bool, Value> {
    const COUNT_STAGE: &str = "managed_field_count";
    const ARRAY_STAGE: &str = "managed_fields";
    let count = unity_bytes(root, class, 0x11a, 2, COUNT_STAGE)?;
    let count = usize::from(u16::from_le_bytes(count.try_into().unwrap()));
    out.declared = Some(count);
    if count > MAX_FIELDS {
        let message = format!("the class has {count} fields, more than {MAX_FIELDS}");
        return Err(invalid_class(COUNT_STAGE, class + 0x11a, &message));
    }
    if count == 0 {
        return Ok(false);
    }
    let array = unity_pointer(root, class, 0x80, ARRAY_STAGE)?;
    if !plausible_pointer(array) {
        let message = "the field array is not at an aligned user-space address";
        return Err(invalid_class(ARRAY_STAGE, array, message));
    }
    let wanted = count.min(limit);
    if wanted == 0 {
        return Ok(true);
    }
    let size = wanted * FIELD_SIZE;
    let (bytes, failure) = read_pages(root, array, size);
    for (index, bytes) in bytes.as_chunks::<FIELD_SIZE>().0.iter().enumerate() {
        let address = array + (index * FIELD_SIZE) as u64;
        let declaring = word(bytes, 0x10);
        if declaring != class {
            let message = format!("field {index} has the declaring class 0x{declaring:x}");
            let mut error = invalid_class("managed_field_class", address + 0x10, &message);
            error["index"] = json!(index);
            return Err(error);
        }
        out.fields.push(RawField {
            index,
            address,
            bytes: *bytes,
        });
    }
    if let Some(error) = failure {
        return Err(staged_error(ARRAY_STAGE, array, error));
    }
    Ok(wanted < count)
}

/// Where a managed object has the address of its native one. `class` is `UnityEngine.Object`, which
/// declares the field.
pub(super) fn cached_pointer_offset(root: &dyn MemoryAccess, class: u64) -> Result<u64, Value> {
    const STAGE: &str = "cached_pointer_field";
    let found = class_fields(root, class, MAX_FIELDS);
    // A field whose name cannot be read may be the one.
    let mut unnamed = None;
    for field in &found.fields {
        match managed_text(root, word(&field.bytes, 0), FIELD_NAME_SIZE, STAGE) {
            Ok(name) if name == "m_CachedPtr" => {}
            Ok(_) => continue,
            Err(error) => {
                unnamed.get_or_insert(error);
                continue;
            }
        }
        let offset = i32::from_le_bytes(field.bytes[0x18..0x1c].try_into().unwrap());
        let ty = TypeInfo::read(root, word(&field.bytes, 8), STAGE)?;
        if placement(offset, Some(&ty)) != Some("instance") || ty.code() != TYPE_I {
            let message = "m_CachedPtr is not an IntPtr in the object";
            return Err(invalid_class(STAGE, field.address, message));
        }
        return Ok(offset as u64);
    }
    Err(found
        .error
        .or(unnamed)
        .unwrap_or_else(|| invalid_class(STAGE, class, "UnityEngine.Object has no m_CachedPtr")))
}

fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// What the metadata says about a field, which is the same for every value that has the field.
struct FieldInfo {
    report: Value,
    /// The class that declares the field.
    class: u64,
    offset: i32,
    placement: Option<&'static str>,
    ty: Option<TypeInfo>,
}

impl FieldInfo {
    fn read(root: &dyn MemoryAccess, field: &RawField, declaring: &Value) -> Self {
        const NAME_STAGE: &str = "managed_field_name";
        let bytes = &field.bytes;
        let offset = i32::from_le_bytes(bytes[0x18..0x1c].try_into().unwrap());
        let mut report = json!({
            "index": field.index,
            "field": format!("0x{:x}", field.address),
            "offset": offset,
            "declaring_class": declaring,
        });
        if offset < 0 {
            report["raw_offset"] = json!(format!("0x{offset:x}"));
        }
        let name = word(bytes, 0);
        match managed_text(root, name, FIELD_NAME_SIZE, NAME_STAGE) {
            Ok(text) if text.is_empty() => {
                report["name_error"] = invalid_class(NAME_STAGE, name, "the field name is empty");
            }
            Ok(text) => report["name"] = json!(text),
            Err(error) => report["name_error"] = error,
        }
        let pointer = word(bytes, 8);
        report["type_address"] = json!(format!("0x{pointer:x}"));
        let ty = TypeInfo::read(root, pointer, "managed_field_type");
        let placement = placement(offset, ty.as_ref().ok());
        if let Some(placement) = placement {
            report["placement"] = json!(placement);
        }
        match &ty {
            Ok(ty) => report["type"] = ty.report(root),
            Err(error) => report["type_error"] = error.clone(),
        }
        Self {
            report,
            class: word(bytes, 0x10),
            offset,
            placement,
            ty: ty.ok(),
        }
    }

    /// Whether the class of a generic instance was read and is valid.
    fn has_generic_class(&self) -> bool {
        self.report["type"].get("class").is_some()
    }

    /// The metadata, and the value that the field has in `object`, or in its class if it is static.
    fn report(&self, reader: &mut Reader, object: u64) -> Value {
        let mut out = self.report.clone();
        match value::read_field(reader, object, self) {
            Ok(FieldValue::Read(value)) => out["value"] = value,
            Ok(FieldValue::Skipped(reason)) => out["value_state"] = json!(reason),
            Ok(FieldValue::Deferred(reason, key, known)) => {
                out["value_state"] = json!(reason);
                out[key] = known;
            }
            Err(error) => out["value_error"] = error,
        }
        out
    }
}

/// Where a field is, or `None` if its offset and attributes do not settle that.
fn placement(offset: i32, ty: Option<&TypeInfo>) -> Option<&'static str> {
    if ty.is_some_and(|ty| ty.attributes() & FIELD_ATTRIBUTE_LITERAL != 0) {
        return Some("literal");
    }
    if offset == THREAD_STATIC_OFFSET {
        return Some("thread_static");
    }
    let is_static = ty?.attributes() & FIELD_ATTRIBUTE_STATIC != 0;
    match is_static {
        true if offset >= 0 => Some("static"),
        false if offset >= OBJECT_HEADER_SIZE => Some("instance"),
        _ => None,
    }
}

/// An `Il2CppType`: a word whose meaning depends on the type code, then a word of bits.
struct TypeInfo {
    address: u64,
    data: u64,
    bits: u32,
}

impl TypeInfo {
    fn read(root: &dyn MemoryAccess, address: u64, stage: &'static str) -> Result<Self, Value> {
        if !plausible_pointer(address) {
            let message = "the type pointer is not an aligned user-space address";
            return Err(invalid_class(stage, address, message));
        }
        let bytes = unity_bytes(root, address, 0, 12, stage)?;
        Ok(Self {
            address,
            data: word(&bytes, 0),
            bits: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
        })
    }

    fn attributes(&self) -> u32 {
        self.bits & 0xffff
    }

    fn code(&self) -> u8 {
        (self.bits >> 16) as u8
    }

    /// Whether this is a by-reference type and a value type, each `None` if not established.
    ///
    /// The last byte differs between IL2CPP versions. Older ones have 6 bits of modifiers, then
    /// `byref` and `pinned`. Newer ones have 5, then `byref`, `pinned` and `valuetype`. A field is
    /// never pinned, so the top bit is only set in the newer layout, which sets it for every value
    /// type. A value type without it is thus in the older layout.
    fn flags(&self) -> (Option<bool>, Option<bool>) {
        let bit = |at: u32| self.bits >> (24 + at) & 1 != 0;
        if bit(7) {
            return (Some(bit(5)), Some(true));
        }
        let value_type = match self.code() {
            // The primitives, VALUETYPE, TYPEDBYREF, I and U.
            0x02..=0x0d | 0x11 | 0x16 | 0x18 | 0x19 => return (Some(bit(6)), Some(true)),
            // STRING, PTR, CLASS, ARRAY, FNPTR, OBJECT and SZARRAY.
            0x0e | TYPE_PTR | 0x12 | 0x14 | 0x1b | 0x1c | TYPE_SZARRAY => Some(false),
            _ => None,
        };
        let by_ref = (!bit(5) && !bit(6)).then_some(false);
        (by_ref, value_type)
    }

    /// The raw metadata, and what it says for certain.
    fn summary(&self) -> Value {
        let mut out = json!({
            "code": format!("0x{:x}", self.code()),
            "data": format!("0x{:x}", self.data),
            "bits": format!("0x{:08x}", self.bits),
        });
        if let Some(kind) = kind(self.code()) {
            out["kind"] = json!(kind);
        }
        let (by_ref, value_type) = self.flags();
        if let Some(by_ref) = by_ref {
            out["byref"] = json!(by_ref);
        }
        if let Some(value_type) = value_type {
            out["value_type"] = json!(value_type);
        }
        out
    }

    /// The summary, with the class of a generic instance, or the element of an array or pointer.
    /// For the other types `data` is an index or handle into the metadata, which names no class.
    fn report(&self, root: &dyn MemoryAccess) -> Value {
        let mut out = self.summary();
        match self.code() {
            TYPE_GENERIC_INSTANCE => match self.generic_class(root) {
                Ok(Some(class)) => match class_identity(root, class) {
                    Ok(mut identity) => {
                        identity["class"] = json!(format!("0x{class:x}"));
                        out["class"] = identity;
                    }
                    Err(error) => out["class_error"] = error,
                },
                Ok(None) => {}
                Err(error) => out["class_error"] = error,
            },
            TYPE_PTR | TYPE_SZARRAY => {
                match Self::read(root, self.data, "managed_field_element_type") {
                    Ok(element) => {
                        out["element"] = element.summary();
                        out["element"]["address"] = json!(format!("0x{:x}", element.address));
                    }
                    Err(error) => out["element_error"] = error,
                }
            }
            _ => {}
        }
        out
    }

    /// The class that IL2CPP made for this generic instance, or `None` if it has not yet.
    fn generic_class(&self, root: &dyn MemoryAccess) -> Result<Option<u64>, Value> {
        const STAGE: &str = "managed_field_generic_class";
        if !plausible_pointer(self.data) {
            let message = "the generic class is not at an aligned user-space address";
            return Err(invalid_class(STAGE, self.data, message));
        }
        let class = unity_pointer(root, self.data, 0x18, STAGE)?;
        if class == 0 {
            return Ok(None);
        }
        // The class points back to the instance it was made for.
        if !plausible_pointer(class) || unity_pointer(root, class, 0x60, STAGE)? != self.data {
            let message = "the cached class is not one of this generic instance";
            return Err(invalid_class(STAGE, class, message));
        }
        Ok(Some(class))
    }
}

/// The ECMA-335 element type of a type code.
fn kind(code: u8) -> Option<&'static str> {
    Some(match code {
        0x01 => "void",
        0x02 => "boolean",
        0x03 => "char",
        0x04 => "i1",
        0x05 => "u1",
        0x06 => "i2",
        0x07 => "u2",
        0x08 => "i4",
        0x09 => "u4",
        0x0a => "i8",
        0x0b => "u8",
        0x0c => "r4",
        0x0d => "r8",
        0x0e => "string",
        TYPE_PTR => "ptr",
        0x11 => "valuetype",
        0x12 => "class",
        0x13 => "var",
        0x14 => "array",
        TYPE_GENERIC_INSTANCE => "genericinst",
        0x16 => "typedbyref",
        0x18 => "i",
        0x19 => "u",
        0x1b => "fnptr",
        0x1c => "object",
        TYPE_SZARRAY => "szarray",
        0x1e => "mvar",
        _ => return None,
    })
}
