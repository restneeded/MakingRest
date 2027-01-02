//! Discovers and reads the live objects of an Unreal target by an explicit layout: bounded object
//! listings, one object with its reflected properties, or what refers to it and what it refers to.
//!
//! Nothing about a game is built in. The layout says where everything is. Both flat and chunked
//! object arrays are known, and names can be inline or entries of an `FName` pool. Per-build
//! pointer/name decoding is supplied by a typed adapter, never recovered or hardcoded here.

use crate::roots::{MemoryAccess, find_module};
use crate::unity::plausible_pointer;
use makingrest_wbcore::ids::parse_u64_any;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

/// Schema of the layout files.
pub const UNREAL_LAYOUT_SCHEMA: u32 = 1;
/// Schema of the files that wrap a layout for one runtime session.
pub const UNREAL_SESSION_LAYOUT_SCHEMA: u32 = 2;
/// An `i32` length with the text right behind it. It counts bytes of UTF-8, or units of UTF-16 if
/// it is negative.
pub const UNREAL_NAME_ENCODING: &str = "inline_length_v1";
/// An `FName` comparison index into the engine's two-byte-aligned, chunked name-entry pool.
pub const UNREAL_NAME_POOL_ENCODING: &str = "fname_pool_v1";
/// The same pool with per-build encoded indices or block pointers. An adapter is required.
pub const UNREAL_NAME_POOL_ENCODED_ENCODING: &str = "fname_pool_encoded_v1";
/// A pointer is its plain little-endian value.
pub const UNREAL_POINTER_DIRECT: &str = "direct";
/// A pointer needs the current build/session's [`UnrealDecodeAdapter`].
pub const UNREAL_POINTER_ENCODED: &str = "encoded_v1";
/// The most objects a layout can allow.
pub const MAX_UNREAL_OBJECTS: u64 = 1 << 20;
/// The most elements or edges of one page.
pub const MAX_UNREAL_PAGE: usize = 1024;
/// The most elements of one inspected object, with those of nested containers.
pub const MAX_INSPECT_ELEMENTS: usize = 4096;
/// The most elements that one search for references looks at, in one container and in all.
pub const MAX_CONTAINER_SCAN: usize = 1 << 16;
pub const MAX_SCAN_ELEMENTS: usize = 1 << 18;
/// The most bytes of elements that it reads, in one container and in all.
const MAX_CONTAINER_BYTES: usize = 16 << 20;
const MAX_SCAN_BYTES: usize = 128 << 20;

const MAX_OFFSET: u64 = 0x10_0000;
const MAX_STRIDE: u64 = 0x1_0000;
const MAX_HEADER: u64 = 0x1000;
const MAX_NAME: u64 = 1024;
const MAX_POOL_BLOCKS: u64 = 1 << 16;
const MAX_POOL_BLOCK_ENTRIES: u64 = 1 << 16;
const POOL_ENTRY_STRIDE: u64 = 2;
const MAX_STATIC_ROOTS: usize = 64;
const MAX_PROPERTIES: usize = 1024;
/// The most containers in each other.
const MAX_NESTING: usize = 4;
/// More elements than this are taken for garbage.
const MAX_COUNT: i32 = 1 << 24;
const MAX_OUTERS: usize = 64;
const MAX_GAPS: usize = 32;
const MAX_BATCH_READS: usize = 512;
const MAX_BATCH_BYTES: usize = 1 << 20;
/// How many items of the object array one read has, so that an unreadable page costs few of them.
const ITEMS_PER_READ: u64 = 128;
/// The same for the pointers to the chunks of a chunked array.
const CHUNKS_PER_READ: u64 = 512;
/// How many objects are searched for references at the same time.
const WINDOW: usize = 1024;

/// A number of a layout, written as `24` or `"0x18"`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawOffset")]
pub struct Offset(pub u64);

#[derive(Deserialize)]
#[serde(untagged)]
enum RawOffset {
    Number(u64),
    Text(String),
}

impl TryFrom<RawOffset> for Offset {
    type Error = String;

    fn try_from(raw: RawOffset) -> Result<Self, String> {
        match raw {
            RawOffset::Number(number) => Ok(Self(number)),
            RawOffset::Text(text) => parse_u64_any(&text)
                .map(Self)
                .map_err(|_| format!("`{text}` is not a number")),
        }
    }
}

/// Where an Unreal target has its objects and their reflection. Made by [`UnrealLayout::parse`],
/// which checks it, so that a wrong one is refused before anything is read.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnrealLayout {
    schema: u32,
    /// The module of the RVAs.
    module: String,
    object_array: ArrayLayout,
    object: ObjectLayout,
    class: ClassLayout,
    property: PropertyLayout,
    container: ContainerLayout,
    name: NameLayout,
    /// Pointers to objects in the module, such as that to the world.
    #[serde(default)]
    static_roots: Vec<StaticRoot>,
    /// The name of the class of a world.
    #[serde(default = "world_class")]
    world_class: String,
}

fn world_class() -> String {
    "World".into()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArrayLayout {
    rva: Offset,
    /// Where a flat array has the pointer to its items.
    #[serde(default)]
    items: Option<Offset>,
    /// Where a chunked array has its `FUObjectItem**` blocks and `i32` block count.
    #[serde(default)]
    chunks: Option<Offset>,
    #[serde(default)]
    chunk_count: Option<Offset>,
    /// Capacity of every chunk, including the last one.
    #[serde(default)]
    items_per_chunk: Option<Offset>,
    /// The global `i32` object count.
    count: Offset,
    stride: Offset,
    /// Where an item has the pointer to its object.
    #[serde(default)]
    item_object: Offset,
    max_objects: Offset,
    #[serde(default = "direct_pointer")]
    pointer_encoding: String,
}

fn direct_pointer() -> String {
    UNREAL_POINTER_DIRECT.into()
}

/// Which of its two forms an object array has.
#[derive(Debug, Clone, Copy)]
enum ArrayForm {
    Flat {
        items: Offset,
    },
    Chunked {
        chunks: Offset,
        chunk_count: Offset,
        items_per_chunk: u64,
    },
}

impl ArrayLayout {
    fn form(&self) -> Result<ArrayForm, String> {
        match (
            self.items,
            self.chunks,
            self.chunk_count,
            self.items_per_chunk,
        ) {
            (Some(items), None, None, None) => Ok(ArrayForm::Flat { items }),
            (None, Some(chunks), Some(chunk_count), Some(items_per_chunk)) => {
                Ok(ArrayForm::Chunked {
                    chunks,
                    chunk_count,
                    items_per_chunk: items_per_chunk.0,
                })
            }
            _ => Err(
                "object_array needs either `items`, or all of `chunks`, `chunk_count` and `items_per_chunk`"
                    .into(),
            ),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ObjectLayout {
    class: Offset,
    name: Offset,
    outer: Offset,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassLayout {
    /// The first property of the list, which also has the inherited ones.
    properties: Offset,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct PropertyLayout {
    next: Offset,
    name: Offset,
    /// The name of the type, such as `IntProperty`, stored like any name.
    #[serde(rename = "type")]
    ty: Offset,
    /// Where the `u32` offset of the value in its object or element is.
    offset: Offset,
    /// A `u32`: 0 is no container, 1 an array, 2 a map and 3 a set.
    container_kind: Offset,
    /// The `u32` distance of two elements.
    container_stride: Offset,
    /// The property of the elements, or of the keys of a map.
    inner: Offset,
    /// The property of the values of a map.
    map_value: Offset,
}

/// Where the value of a container has what.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContainerLayout {
    data: Offset,
    /// The `i32` number of elements, or of slots of a map or set.
    count: Offset,
    /// The pointer to the bits that say which slots of a map or set are used.
    allocation: Offset,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct NameLayout {
    encoding: String,
    max_length: Offset,
    /// Where the pool is. Only [`UNREAL_NAME_POOL_ENCODING`] has one.
    #[serde(default)]
    pool: Option<NamePoolLayout>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct NamePoolLayout {
    rva: Offset,
    /// Where the pool has the pointer to the table of the pointers to its blocks.
    blocks: Offset,
    /// Where the pool has the `i32` number of its valid blocks, which is not the index of the last.
    block_count: Offset,
    max_blocks: Offset,
    entries_per_block: Offset,
    /// The distance in bytes that one step of an entry's index is.
    entry_stride: Offset,
}

impl NameLayout {
    fn check(&self) -> Result<(), String> {
        let pool = match (self.encoding.as_str(), &self.pool) {
            (UNREAL_NAME_ENCODING, None) => return Ok(()),
            (UNREAL_NAME_POOL_ENCODING, Some(pool)) => pool,
            (UNREAL_NAME_ENCODING, Some(_)) => {
                return Err(format!(
                    "the name encoding `{UNREAL_NAME_ENCODING}` cannot have a `pool`"
                ));
            }
            (UNREAL_NAME_POOL_ENCODING, None) => {
                return Err(format!(
                    "the name encoding `{UNREAL_NAME_POOL_ENCODING}` needs a `pool`"
                ));
            }
            (other, _) => {
                return Err(format!(
                    "the name encoding `{other}` is not `{UNREAL_NAME_ENCODING}` or `{UNREAL_NAME_POOL_ENCODING}`"
                ));
            }
        };
        between("name.pool.max_blocks", pool.max_blocks, 1, MAX_POOL_BLOCKS)?;
        between(
            "name.pool.entries_per_block",
            pool.entries_per_block,
            1,
            MAX_POOL_BLOCK_ENTRIES,
        )?;
        if pool.entry_stride.0 != POOL_ENTRY_STRIDE {
            return Err(format!(
                "name.pool.entry_stride is {}, not {POOL_ENTRY_STRIDE}",
                pool.entry_stride.0
            ));
        }
        fields(
            "name.pool",
            &[
                ("blocks", pool.blocks, 8),
                ("block_count", pool.block_count, 4),
            ],
        )
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct StaticRoot {
    name: String,
    rva: Offset,
}

impl UnrealLayout {
    pub fn parse(text: &str) -> WbResult<Self> {
        let layout: Self = serde_json::from_str(text)
            .map_err(|e| bad_layout(format!("it does not parse: {e}")))?;
        layout.check().map_err(bad_layout)?;
        Ok(layout)
    }

    fn check(&self) -> Result<(), String> {
        if self.schema != UNREAL_LAYOUT_SCHEMA {
            return Err(format!(
                "schema {} is not {UNREAL_LAYOUT_SCHEMA}",
                self.schema
            ));
        }
        self.name.check()?;
        if self.module.trim().is_empty() || self.world_class.is_empty() {
            return Err("`module` and `world_class` cannot be empty".into());
        }
        between("name.max_length", self.name.max_length, 1, MAX_NAME)?;
        let (array, object, property) = (&self.object_array, &self.object, &self.property);
        between(
            "object_array.max_objects",
            array.max_objects,
            1,
            MAX_UNREAL_OBJECTS,
        )?;
        between("object_array.stride", array.stride, 8, MAX_STRIDE)?;
        if !array.stride.0.is_multiple_of(8) {
            return Err("object_array.stride is not a multiple of 8".into());
        }
        if array.item_object.0 > array.stride.0 - 8 {
            return Err("object_array.item_object is not inside the stride".into());
        }
        let pool = self.name.pool.iter().map(|at| ("name.pool.rva", at.rva));
        let statics = self.static_roots.iter();
        let statics = statics.map(|at| (at.name.as_str(), at.rva));
        for (name, rva) in [("object_array.rva", array.rva)]
            .into_iter()
            .chain(pool)
            .chain(statics)
        {
            if rva.0 == 0 || rva.0 > u64::from(u32::MAX) || !rva.0.is_multiple_of(8) {
                return Err(format!("the RVA 0x{:x} of {name} is not valid", rva.0));
            }
        }
        if self.static_roots.len() > MAX_STATIC_ROOTS {
            return Err(format!(
                "there are more than {MAX_STATIC_ROOTS} static roots"
            ));
        }
        let names: HashSet<_> = self.static_roots.iter().map(|at| &at.name).collect();
        if names.len() != self.static_roots.len() || names.iter().any(|name| name.is_empty()) {
            return Err("the static roots need different names".into());
        }

        match array.pointer_encoding.as_str() {
            UNREAL_POINTER_DIRECT => {}
            UNREAL_POINTER_ENCODED => {
                return Err(format!(
                    "the pointer encoding `{UNREAL_POINTER_ENCODED}` of object_array is not supported yet"
                ));
            }
            other => {
                return Err(format!(
                    "the pointer encoding `{other}` of object_array is not `{UNREAL_POINTER_DIRECT}`"
                ));
            }
        }
        fields("object_array", &[("item_object", array.item_object, 8)])?;
        match array.form()? {
            ArrayForm::Flat { items } => fields(
                "object_array",
                &[("items", items, 8), ("count", array.count, 4)],
            )?,
            ArrayForm::Chunked {
                chunks,
                chunk_count,
                items_per_chunk,
            } => {
                between(
                    "object_array.items_per_chunk",
                    Offset(items_per_chunk),
                    1,
                    MAX_UNREAL_OBJECTS,
                )?;
                fields(
                    "object_array",
                    &[
                        ("chunks", chunks, 8),
                        ("chunk_count", chunk_count, 4),
                        ("count", array.count, 4),
                    ],
                )?;
            }
        }
        fields(
            "object",
            &[
                ("class", object.class, 8),
                ("name", object.name, 4),
                ("outer", object.outer, 8),
            ],
        )?;
        // A class is an object too.
        fields(
            "class",
            &[
                ("properties", self.class.properties, 8),
                ("object.class", object.class, 8),
                ("object.name", object.name, 4),
                ("object.outer", object.outer, 8),
            ],
        )?;
        fields(
            "property",
            &[
                ("next", property.next, 8),
                ("name", property.name, 4),
                ("type", property.ty, 4),
                ("offset", property.offset, 4),
                ("container_kind", property.container_kind, 4),
                ("container_stride", property.container_stride, 4),
                ("inner", property.inner, 8),
                ("map_value", property.map_value, 8),
            ],
        )?;
        let container = &self.container;
        fields(
            "container",
            &[
                ("data", container.data, 8),
                ("count", container.count, 4),
                ("allocation", container.allocation, 8),
            ],
        )?;
        for at in [container.data, container.count, container.allocation] {
            between("an offset of container", at, 0, MAX_HEADER)?;
        }
        Ok(())
    }

    /// How many bytes of a container are read.
    fn header_size(&self, kind: ContainerKind) -> usize {
        let at = &self.container;
        let end = (at.data.0 + 8).max(at.count.0 + 4);
        match kind {
            ContainerKind::Array => end as usize,
            _ => end.max(at.allocation.0 + 8) as usize,
        }
    }
}

/// A layout that is only good for one launch of one build, such as one with addresses that were
/// recovered from a running target. It wraps an [`UnrealLayout`] with the build and the runtime
/// session that it is from, so that it is not taken for a static layout and used again.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnrealSessionLayout {
    schema: u32,
    #[serde(rename = "binary_sha256")]
    _binary_sha256: String,
    #[serde(rename = "runtime_session")]
    _runtime_session: String,
    layout: UnrealLayout,
}

impl UnrealSessionLayout {
    /// The layout inside, if the file is for exactly this build and runtime session. They are
    /// compared with what the caller expects, not with a target, and before the layout is looked at.
    pub fn parse(
        text: &str,
        expected_binary_sha256: &str,
        expected_runtime_session: &str,
    ) -> WbResult<UnrealLayout> {
        let invalid = |e: serde_json::Error| bad_layout(format!("it does not parse: {e}"));
        let pins: SessionPins = serde_json::from_str(text).map_err(invalid)?;
        let hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        if expected_binary_sha256.len() != 64 || !expected_binary_sha256.bytes().all(hex) {
            return Err(build_mismatch(
                "the expected build is not a lowercase SHA-256".into(),
            ));
        }
        check_pin("binary_sha256", &pins.binary_sha256, expected_binary_sha256)
            .map_err(build_mismatch)?;
        if expected_runtime_session.trim().is_empty() {
            return Err(session_mismatch(
                "the expected runtime session is empty".into(),
            ));
        }
        check_pin(
            "runtime_session",
            &pins.runtime_session,
            expected_runtime_session,
        )
        .map_err(session_mismatch)?;

        let envelope: Self = serde_json::from_str(text).map_err(invalid)?;
        if envelope.schema != UNREAL_SESSION_LAYOUT_SCHEMA {
            return Err(bad_layout(format!(
                "schema {} of the session layout is not {UNREAL_SESSION_LAYOUT_SCHEMA}",
                envelope.schema
            )));
        }
        envelope.layout.check().map_err(bad_layout)?;
        Ok(envelope.layout)
    }
}

/// Every value that a session layout has for its pins, as a key can be there more than once.
#[derive(Default)]
struct SessionPins {
    binary_sha256: Vec<Value>,
    runtime_session: Vec<Value>,
}

impl<'de> Deserialize<'de> for SessionPins {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Pins;

        impl<'de> Visitor<'de> for Pins {
            type Value = SessionPins;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a session layout object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<SessionPins, A::Error> {
                let mut pins = SessionPins::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "binary_sha256" => pins.binary_sha256.push(map.next_value()?),
                        "runtime_session" => pins.runtime_session.push(map.next_value()?),
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(pins)
            }
        }

        deserializer.deserialize_map(Pins)
    }
}

fn check_pin(name: &str, found: &[Value], expected: &str) -> Result<(), String> {
    match found {
        [] => Err(format!("the layout has no `{name}`")),
        [Value::String(found)] if found == expected => Ok(()),
        [found] => Err(format!(
            "`{name}` of the layout is {found}, not \"{expected}\""
        )),
        _ => Err(format!("the layout has `{name}` more than once")),
    }
}

fn build_mismatch(message: String) -> TypedFailure {
    TypedFailure::new(
        "UnrealLayoutBuildMismatch",
        format!("the Unreal session layout is not for this build: {message}"),
        "recover the layout from the running build, and pass its lowercase SHA-256; nothing was read from the target",
    )
}

fn session_mismatch(message: String) -> TypedFailure {
    TypedFailure::new(
        "UnrealLayoutSessionMismatch",
        format!("the Unreal session layout is not for this runtime session: {message}"),
        "recover the layout again for this launch, and pass its runtime session; nothing was read from the target",
    )
}

fn between(name: &str, value: Offset, least: u64, most: u64) -> Result<(), String> {
    if (least..=most).contains(&value.0) {
        return Ok(());
    }
    Err(format!("{name} is {}, not {least} to {most}", value.0))
}

/// Checks that the fields of one structure are aligned and have their bytes to themselves.
fn fields(of: &str, fields: &[(&str, Offset, u64)]) -> Result<(), String> {
    for (index, &(name, Offset(at), size)) in fields.iter().enumerate() {
        if at > MAX_OFFSET || !at.is_multiple_of(size) {
            return Err(format!(
                "the offset 0x{at:x} of {of}.{name} is too large or not aligned to {size}"
            ));
        }
        for &(other, Offset(start), length) in &fields[..index] {
            if at < start + length && start < at + size {
                return Err(format!("{of}.{name} overlaps {other}"));
            }
        }
    }
    Ok(())
}

fn bad_layout(message: String) -> TypedFailure {
    TypedFailure::new(
        "UnrealLayoutInvalid",
        format!("the Unreal layout is not valid: {message}"),
        "correct the layout file; nothing was read from the target",
    )
}

/// The failure for a minidump, which these readers do not take.
pub fn unreal_minidump_unsupported() -> TypedFailure {
    TypedFailure::new(
        "UnrealMinidumpUnsupported",
        "Unreal objects are not read from a minidump",
        "read the running target with --root process or --root dma",
    )
}

/// An address, which reports have in hexadecimal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Address(pub u64);

impl Serialize for Address {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&format_args!("0x{:x}", self.0))
    }
}

/// Which elements or edges to report.
#[derive(Debug, Clone, Copy)]
pub struct UnrealPage {
    offset: usize,
    limit: usize,
}

impl UnrealPage {
    pub fn new(offset: usize, limit: usize) -> WbResult<Self> {
        if (1..=MAX_UNREAL_PAGE).contains(&limit) {
            return Ok(Self { offset, limit });
        }
        Err(TypedFailure::invalid_argument(
            format!("a limit of {limit} is not between 1 and {MAX_UNREAL_PAGE}"),
            format!("pass --limit 1 to {MAX_UNREAL_PAGE}, and --offset for what is after it"),
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UnrealClass {
    pub address: Address,
    pub name: Option<String>,
}

/// An object that something refers to.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UnrealRef {
    pub address: Address,
    /// Where it is in the object array. Without one it is no live object, and nothing of it is read.
    pub index: Option<u32>,
    pub name: Option<String>,
    pub class: Option<UnrealClass>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<TypedFailure>,
}

/// One object and its reflected properties.
#[derive(Debug, Clone, Serialize)]
pub struct UnrealObject {
    pub address: Address,
    pub index: u32,
    pub name: String,
    pub class: UnrealClass,
    pub outer: Option<UnrealRef>,
    pub properties: Vec<UnrealProperty>,
    /// Whether everything is here: nothing failed, is unsupported or is on another page.
    pub complete: bool,
    /// Why the list of properties ends early.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub properties_error: Option<TypedFailure>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnrealProperty {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub offset: u32,
    pub address: Address,
    pub value: UnrealValue,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UnrealValue {
    Bool {
        value: bool,
    },
    Int {
        value: i64,
    },
    Uint {
        value: u64,
    },
    Float {
        value: f64,
    },
    Name {
        value: String,
    },
    /// `target` is null for a null pointer.
    Object {
        target: Option<UnrealRef>,
    },
    Container(UnrealContainer),
    /// The type is not one of those that are read, such as a struct.
    Unsupported,
    Unreadable {
        error: TypedFailure,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerKind {
    Array,
    Map,
    Set,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnrealContainer {
    pub container: ContainerKind,
    pub data: Address,
    /// The number of elements, or of slots of a map or set, of which some can be free.
    pub count: u32,
    pub stride: u32,
    pub offset: u32,
    /// The offset of the next page, or null at the end.
    pub next_offset: Option<u32>,
    /// The free slots of this page.
    pub free_slots: u32,
    pub elements: Vec<UnrealElement>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnrealElement {
    /// Its index or slot in the container.
    pub ordinal: u32,
    pub address: Address,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<UnrealValue>,
    pub value: UnrealValue,
}

/// What an object refers to and what refers to it.
#[derive(Debug, Clone, Serialize)]
pub struct UnrealRefs {
    pub object: UnrealRef,
    pub ancestry: UnrealAncestry,
    pub outgoing: UnrealEdges,
    pub incoming: UnrealEdges,
    pub objects_scanned: usize,
    pub elements_scanned: usize,
    /// Whether a limit left out elements of containers.
    pub truncated: bool,
    /// Whether every object and property could be searched.
    pub complete: bool,
    /// What could not be searched. Up to 32 are listed.
    pub gaps: Vec<UnrealGap>,
    pub gap_count: usize,
}

/// The outers of an object, from its own one on.
#[derive(Debug, Clone, Serialize)]
pub struct UnrealAncestry {
    pub outers: Vec<UnrealRef>,
    pub end: OuterEnd,
    /// The first world among the object and its outers.
    pub world: Option<UnrealRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OuterEnd {
    /// The last one has no outer.
    Root,
    /// The next one was there before.
    Cycle,
    Limit,
    /// The last one is not in the object array.
    NotListed,
    Unreadable,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnrealEdges {
    pub total: usize,
    pub offset: usize,
    pub next_offset: Option<usize>,
    pub edges: Vec<UnrealEdge>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnrealEdgeKind {
    Class,
    Outer,
    Property,
    StaticRoot,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnrealEdge {
    pub kind: UnrealEdgeKind,
    pub source: UnrealSource,
    pub target: UnrealRef,
    /// The property and the elements that lead to the pointer. Empty for other kinds.
    pub path: Vec<UnrealStep>,
    /// The path as text, such as `Squads[2].value[0]`.
    pub label: String,
    /// Where the pointer is.
    pub slot: Address,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum UnrealSource {
    Object(UnrealRef),
    Static { static_root: String },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum UnrealStep {
    Property {
        property: String,
    },
    Element {
        container: ContainerKind,
        ordinal: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        side: Option<MapSide>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MapSide {
    Key,
    Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnrealGap {
    /// The object, class or part of the object array.
    pub at: Address,
    pub label: String,
    pub error: TypedFailure,
}

/// A listed object and its direct outer. Its properties are not read.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UnrealDiscoveredObject {
    /// What could not be read of it, or of the name of its class, is its `error`.
    #[serde(flatten)]
    pub object: UnrealRef,
    /// Null if it has none, or if the object has an `error` because its outer could not be read.
    pub outer: Option<UnrealRef>,
}

/// Which live objects to list. Every part that is given has to fit, and without any all do. Texts are
/// compared without regard to case.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnrealObjectFilter {
    /// A part of the name of the object.
    pub name: Option<String>,
    /// The whole name of its own class. Objects of derived classes do not fit.
    pub class: Option<String>,
    /// The address of its direct outer. 0 is for objects without one.
    pub outer: Option<u64>,
    /// The whole name of its last outer, which has none itself. An object without an outer is in no
    /// package, so a package is not in itself.
    pub package: Option<String>,
    /// The address of the object.
    pub address: Option<u64>,
    /// Its global index, which is the first one if it is in the array more than once.
    pub index: Option<u32>,
}

/// A page of the live objects of the object array, in the order of their indexes.
#[derive(Debug, Clone, Serialize)]
pub struct UnrealObjectList {
    /// The objects that fit the filter. What could not be read of one that is listed is an error of
    /// that one, and no gap.
    pub objects: Vec<UnrealDiscoveredObject>,
    /// The live objects that this page looked at, whether they fit or not.
    pub objects_scanned: usize,
    /// The global index where the next page starts, or null if no live object is after this one.
    pub next_offset: Option<usize>,
    /// Whether the whole object array could be read, and the filter could be decided for every
    /// object that this page looked at. Other pages do not count against it.
    pub complete: bool,
    /// What could not be read of the whole object array, not only of this page, and after it the
    /// objects of this page that may fit the filter, each with the part of the filter that could not
    /// be decided as its label. Up to 32 are listed.
    pub gaps: Vec<UnrealGap>,
    pub gap_count: usize,
}

/// Lists the live objects that fit `filter` by their global indexes. The offset of `page` is the
/// first index to look at, not a number of objects, and its limit is for the objects that fit. An
/// object that is in the array more than once has its first index. Every call reads the array again,
/// so pages of a target that runs are of different moments.
///
/// `cancelled` is asked before the array is read, after it, before each window of objects, and
/// before each step to the outers of a window. If it says so, the failure is
/// `UnrealDiscoveryCancelled` and there is no partial page.
pub fn list_unreal_objects(
    root: &dyn MemoryAccess,
    layout: &UnrealLayout,
    page: UnrealPage,
    filter: &UnrealObjectFilter,
    cancelled: &dyn Fn() -> bool,
) -> WbResult<UnrealObjectList> {
    check_cancelled(cancelled)?;
    let mut reader = Reader::open(root, layout)?;
    // A page without objects has no window that would ask.
    check_cancelled(cancelled)?;
    let array_gaps = std::mem::take(&mut reader.array_gaps);
    let mut gaps: Vec<_> = array_gaps
        .into_iter()
        .map(|(at, error)| UnrealGap {
            at: Address(at),
            label: "object_array".into(),
            error,
        })
        .collect();
    let mut gap_count = reader.array_gap_count;
    // Without a filter every object fits, and no more than the page are needed.
    let size = match *filter == UnrealObjectFilter::default() {
        true => page.limit,
        false => WINDOW,
    };
    let filter = filter.folded();
    // The objects are in the order of their indexes.
    let live = std::mem::take(&mut reader.objects);
    let first = live.partition_point(|&(index, _)| (index as usize) < page.offset);
    let mut at = first;
    let mut objects = Vec::new();
    while at < live.len() && objects.len() < page.limit {
        check_cancelled(cancelled)?;
        let window = &live[at..live.len().min(at + size)];
        let mut scanned = window.len();
        let mut fitting = Vec::new();
        for candidate in reader.sift(window, &filter, cancelled)? {
            if let Some((label, error)) = candidate.undecided {
                gap_count += 1;
                if gaps.len() < MAX_GAPS {
                    gaps.push(UnrealGap {
                        at: Address(candidate.object),
                        label: label.into(),
                        error,
                    });
                }
                continue;
            }
            fitting.push(candidate.object);
            if objects.len() + fitting.len() == page.limit {
                // What is after it is for the next page.
                scanned = candidate.position + 1;
                break;
            }
        }
        at += scanned;
        reader.describe(&fitting)?;
        let outers: Vec<_> = fitting.iter().filter_map(|at| reader.outer(*at)).collect();
        reader.describe(&outers)?;
        objects.extend(fitting.iter().map(|&object| UnrealDiscoveredObject {
            object: reader.discovered(object),
            outer: reader.outer(object).map(|outer| reader.discovered(outer)),
        }));
    }
    let next_offset = match at < live.len() {
        true if at > first => Some(live[at - 1].0 as usize + 1),
        _ => None,
    };
    Ok(UnrealObjectList {
        objects,
        objects_scanned: at - first,
        next_offset,
        complete: gap_count == 0,
        gaps,
        gap_count,
    })
}

impl UnrealObjectFilter {
    /// The same filter with its texts as [`fold`] has them.
    fn folded(&self) -> Self {
        let text = |text: &Option<String>| text.as_deref().map(fold);
        Self {
            name: text(&self.name),
            class: text(&self.class),
            package: text(&self.package),
            ..self.clone()
        }
    }
}

/// A text without its case. Each character is on its own, so that a part of a text stays one.
fn fold(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

/// An object that no part of a filter has excluded so far.
struct Candidate {
    /// Where it is in its window.
    position: usize,
    object: u64,
    /// The first part of the filter that could not be decided, and why.
    undecided: Option<(&'static str, TypedFailure)>,
}

/// Drops the candidates that one part of a filter excludes. One for which it cannot be decided
/// stays, as another part can still exclude it.
fn decide(
    candidates: &mut Vec<Candidate>,
    part: &'static str,
    fits: impl Fn(u64) -> WbResult<bool>,
) {
    candidates.retain_mut(|candidate| match fits(candidate.object) {
        Ok(fits) => fits,
        Err(error) => {
            candidate.undecided.get_or_insert((part, error));
            true
        }
    });
}

fn check_cancelled(cancelled: &dyn Fn() -> bool) -> WbResult<()> {
    if !cancelled() {
        return Ok(());
    }
    Err(TypedFailure::new(
        "UnrealDiscoveryCancelled",
        "the listing of Unreal objects was cancelled",
        "list them again from the same offset",
    ))
}

/// Inspects the object at `object`, which has to be in the object array. The offset of `page` is for
/// the containers of the object itself. Nested ones start at their first element.
pub fn inspect_unreal_object(
    root: &dyn MemoryAccess,
    layout: &UnrealLayout,
    object: u64,
    page: UnrealPage,
) -> WbResult<UnrealObject> {
    let mut reader = Reader::open(root, layout)?;
    let index = reader.find(object)?;
    reader.describe(&[object])?;
    let header = reader.headers[&object].clone()?;
    let name = reader.texts[&(object + layout.object.name.0)].clone()?;
    if header.outer != 0 {
        reader.describe(&[header.outer])?;
    }
    let class = reader.class(header.class)?;
    let mut inspection = Inspection {
        limit: page.limit,
        left: MAX_INSPECT_ELEMENTS,
        complete: class.error.is_none(),
    };

    let slots: Vec<_> = class
        .properties
        .iter()
        .map(|property| (object + u64::from(property.offset), property.size))
        .collect();
    let values = reader.fetch(&slots)?;
    let ready = class.properties.iter().zip(&slots).zip(&values);
    reader.prefetch(ready.filter_map(|((property, slot), bytes)| {
        Some((property.as_ref(), bytes.as_ref().ok()?.as_slice(), slot.0))
    }))?;
    let mut properties = Vec::new();
    for ((property, slot), bytes) in class.properties.iter().zip(&slots).zip(values) {
        let value = match bytes {
            Ok(bytes) => inspection.value(&mut reader, property, &bytes, slot.0, page.offset)?,
            Err(error) => inspection.unreadable(error),
        };
        properties.push(UnrealProperty {
            name: property.name.clone(),
            ty: property.ty.clone(),
            offset: property.offset,
            address: Address(slot.0),
            value,
        });
    }
    reader.check_same(object, index, header)?;
    Ok(UnrealObject {
        address: Address(object),
        index,
        name,
        class: reader.class_ref(header.class),
        outer: (header.outer != 0).then(|| reader.reference(header.outer)),
        properties,
        complete: inspection.complete,
        properties_error: class.error.clone(),
    })
}

/// Searches every object of the object array for references from and to the one at `object`. `page`
/// is for both lists of edges.
pub fn unreal_refs(
    root: &dyn MemoryAccess,
    layout: &UnrealLayout,
    object: u64,
    page: UnrealPage,
) -> WbResult<UnrealRefs> {
    let mut reader = Reader::open(root, layout)?;
    let index = reader.find(object)?;
    // The object is first, so that the limit of elements takes nothing from it.
    let mut sources = vec![object];
    let others = reader.objects.iter().map(|&(_, other)| other);
    sources.extend(others.filter(|&other| other != object));
    reader.read_headers(&sources)?;
    let header = reader.headers[&object].clone()?;

    let mut search = Search {
        object,
        edges: Vec::new(),
        elements: 0,
        bytes: 0,
        truncated: false,
        gaps: Vec::new(),
        gap_count: 0,
    };
    search.gap_count = reader.array_gap_count - reader.array_gaps.len();
    for (at, error) in std::mem::take(&mut reader.array_gaps) {
        search.gap(at, "object_array".into(), error);
    }
    let mut classes = HashSet::new();
    for window in sources.chunks(WINDOW) {
        let mut jobs = Vec::new();
        for &source in window {
            let Header { class, outer } = match reader.headers[&source].clone() {
                Ok(header) => header,
                Err(error) => {
                    search.gap(source, "object".into(), error);
                    continue;
                }
            };
            let at = &layout.object;
            search.edge(
                source,
                class,
                UnrealEdgeKind::Class,
                source + at.class.0,
                None,
            );
            search.edge(
                source,
                outer,
                UnrealEdgeKind::Outer,
                source + at.outer.0,
                None,
            );
            let properties = reader.class(class)?;
            if classes.insert(class) {
                search.class_gaps(class, &properties);
            }
            for property in properties.properties.iter().filter(|p| p.leads_on()) {
                jobs.push(Job {
                    source,
                    path: Rc::new(Path {
                        parent: None,
                        step: PathStep::Property(property.clone()),
                    }),
                    address: source + u64::from(property.offset),
                    len: property.size,
                    what: What::Property(property.clone()),
                });
            }
        }
        while !jobs.is_empty() {
            jobs = search.round(&reader, jobs)?;
        }
    }

    let static_reads: Vec<_> = layout
        .static_roots
        .iter()
        .map(|at| (reader.module.saturating_add(at.rva.0), 8))
        .collect();
    let mut statics = Vec::new();
    for (bytes, (at, slot)) in reader
        .fetch(&static_reads)?
        .into_iter()
        .zip(layout.static_roots.iter().zip(&static_reads))
    {
        match bytes {
            Ok(bytes) if word(&bytes, 0) == object => statics.push((at.name.clone(), slot.0)),
            Ok(_) => {}
            Err(error) => search.gap(slot.0, at.name.clone(), error),
        }
    }

    let ancestry = reader.ancestry(object)?;
    let indexes = &reader.indexes;
    search.edges.sort_by_key(|edge| indexes.get(&edge.source));
    let edges = std::mem::take(&mut search.edges);
    let outgoing = edges.iter().filter(|edge| edge.source == object).cloned();
    let incoming = edges.iter().filter(|edge| edge.target == object).cloned();
    let (outgoing, incoming): (Vec<_>, Vec<_>) = (outgoing.collect(), incoming.collect());
    let outgoing = reader.edges(&[], &outgoing, object, page)?;
    let incoming = reader.edges(&statics, &incoming, object, page)?;
    reader.check_same(object, index, header)?;
    Ok(UnrealRefs {
        object: reader.reference(object),
        ancestry,
        outgoing,
        incoming,
        objects_scanned: sources.len(),
        elements_scanned: search.elements,
        truncated: search.truncated,
        complete: !search.truncated && search.gap_count == 0,
        gaps: search.gaps,
        gap_count: search.gap_count,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    class: u64,
    outer: u64,
}

struct Class {
    properties: Vec<Rc<Property>>,
    /// Why there are no more.
    error: Option<TypedFailure>,
}

struct Property {
    name: String,
    ty: String,
    offset: u32,
    /// How many bytes of the value are read at first.
    size: usize,
    shape: Shape,
}

enum Shape {
    Bool,
    Int,
    Uint,
    Float,
    Name,
    Object,
    Container {
        kind: ContainerKind,
        stride: u32,
        /// The elements, or the keys of a map.
        inner: Rc<Property>,
        map_value: Option<Rc<Property>>,
    },
    Unsupported,
    Invalid(TypedFailure),
}

impl Property {
    /// Whether its value can have a pointer to an object.
    fn leads_on(&self) -> bool {
        match &self.shape {
            Shape::Object => true,
            Shape::Container {
                inner, map_value, ..
            } => inner.leads_on() || map_value.as_ref().is_some_and(|value| value.leads_on()),
            _ => false,
        }
    }

    /// Adds why references in its value can be missing.
    fn problems(&self, label: &str, found: &mut Vec<(String, TypedFailure)>) {
        match &self.shape {
            Shape::Unsupported => found.push((
                label.into(),
                TypedFailure::unsupported(
                    format!("values of the type {} are not read", self.ty),
                    "read them with `mem struct` if they matter",
                ),
            )),
            Shape::Invalid(error) => found.push((label.into(), error.clone())),
            Shape::Container {
                inner, map_value, ..
            } => {
                inner.problems(&format!("{label}[]"), found);
                if let Some(value) = map_value {
                    value.problems(&format!("{label}[].value"), found);
                }
            }
            _ => {}
        }
    }
}

/// A container that was found in the target.
#[derive(Clone)]
struct View {
    kind: ContainerKind,
    data: u64,
    count: usize,
    stride: usize,
    allocation: u64,
    inner: Rc<Property>,
    map_value: Option<Rc<Property>>,
}

impl View {
    /// Where the bits of the slots from `first` on are. They start at a whole word.
    fn bits(&self, first: usize, count: usize) -> Option<(u64, usize)> {
        if self.kind == ContainerKind::Array || count == 0 {
            return None;
        }
        let (start, end) = (first / 32, (first + count).div_ceil(32));
        Some((self.allocation + start as u64 * 4, (end - start) * 4))
    }

    fn block(&self, first: usize, count: usize) -> (u64, usize) {
        (self.element(first), count * self.stride)
    }

    fn element(&self, ordinal: usize) -> u64 {
        self.data + (ordinal * self.stride) as u64
    }

    fn sides(&self) -> impl Iterator<Item = (Option<MapSide>, &Rc<Property>)> {
        let map = self.map_value.as_ref();
        [(map.map(|_| MapSide::Key), &self.inner)]
            .into_iter()
            .chain(map.map(|value| (Some(MapSide::Value), value)))
    }

    /// The value of a property in the element that is `position` elements into the block.
    fn part<'b>(&self, block: &'b [u8], position: usize, property: &Property) -> &'b [u8] {
        let at = position * self.stride + property.offset as usize;
        &block[at..at + property.size]
    }
}

/// Whether a slot is used, by the bits that [`View::bits`] has from `first` on.
fn used(bits: Option<&[u8]>, first: usize, position: usize) -> bool {
    bits.is_none_or(|bits| {
        let bit = first % 32 + position;
        bits[bit / 8] & (1 << (bit % 8)) != 0
    })
}

fn word(bytes: &[u8], at: u64) -> u64 {
    let at = at as usize;
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn half(bytes: &[u8], at: u64) -> u32 {
    let at = at as usize;
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// Whether the provider itself is gone, which is no gap in what it reads.
fn is_fatal(error: &TypedFailure) -> bool {
    error.code.starts_with("Bridge")
}

fn mismatch(message: String) -> TypedFailure {
    TypedFailure::new(
        "UnrealLayoutMismatch",
        message,
        "check that the layout is of this build of the target",
    )
}

fn invalid(message: String) -> TypedFailure {
    TypedFailure::new(
        "UnrealDataInvalid",
        message,
        "check the layout, and try again in case the target changed it just now",
    )
}

fn checked_class(object: u64, class: u64) -> WbResult<u64> {
    if plausible_pointer(class) {
        return Ok(class);
    }
    Err(invalid(format!(
        "the object at 0x{object:x} has no class, but 0x{class:x}"
    )))
}

/// Whether `size` bytes at `address`, both multiples of 8, can be in user space.
fn holds(address: u64, size: u64) -> bool {
    let last = address.checked_add(size.saturating_sub(8));
    plausible_pointer(address) && last.is_some_and(plausible_pointer)
}

/// Items of the object array that are behind each other: all of a flat one, or those of a chunk.
struct Block {
    /// The index of the first item in the whole array.
    first: u64,
    count: u64,
    items: u64,
    /// Where the pointer to a chunk is.
    slot: Option<u64>,
}

/// The pool of the names, as it was when the reader was opened.
#[derive(Clone, Copy)]
struct NamePool {
    /// Where the pointers to the blocks are.
    table: u64,
    blocks: u64,
    entries_per_block: u64,
    entry_stride: u64,
}

impl NamePool {
    /// The block of an entry, and how many bytes into it the entry is.
    fn place(&self, index: u32) -> (u64, u64) {
        let index = u64::from(index);
        let entry = index % self.entries_per_block;
        (index / self.entries_per_block, entry * self.entry_stride)
    }

    fn block_size(&self) -> u64 {
        self.entries_per_block * self.entry_stride
    }
}

/// The text of a name in UTF-8, or in UTF-16 if it is wide.
fn name_text(bytes: Vec<u8>, wide: bool) -> Option<String> {
    let text = if wide {
        let units = bytes.chunks_exact(2);
        let units: Vec<_> = units.map(|u| u16::from_le_bytes([u[0], u[1]])).collect();
        String::from_utf16(&units).ok()
    } else {
        String::from_utf8(bytes).ok()
    };
    Some(text?.trim_end_matches('\0').to_string())
}

struct Reader<'a> {
    root: &'a dyn MemoryAccess,
    layout: &'a UnrealLayout,
    module: u64,
    /// Where the names are, if they are not inline.
    pool: Option<NamePool>,
    /// The blocks of the pool that were needed so far, by their index.
    pool_blocks: HashMap<u64, WbResult<u64>>,
    /// The names of the pool by their comparison index.
    pool_names: HashMap<u32, WbResult<String>>,
    /// Where the items are, by their first index. Chunks without a valid pointer are left out.
    blocks: Vec<Block>,
    /// Every object with its index in the array.
    objects: Vec<(u32, u64)>,
    indexes: HashMap<u64, u32>,
    /// The parts of the array that could not be read. Up to [`MAX_GAPS`] are kept.
    array_gaps: Vec<(u64, TypedFailure)>,
    array_gap_count: usize,
    headers: HashMap<u64, WbResult<Header>>,
    /// Pointers to classes and outers of one window that a filter needed before the headers, by
    /// where they are.
    slots: HashMap<u64, WbResult<u64>>,
    /// Names by the address of their length or comparison index.
    texts: HashMap<u64, WbResult<String>>,
    classes: HashMap<u64, Rc<Class>>,
}

impl<'a> Reader<'a> {
    /// Reads the object array.
    fn open(root: &'a dyn MemoryAccess, layout: &'a UnrealLayout) -> WbResult<Self> {
        if root.info().kind == "minidump" {
            return Err(unreal_minidump_unsupported());
        }
        let module = find_module(&root.modules()?, &layout.module)?;
        let array = &layout.object_array;
        // The end of the last thing that is read there.
        let inside = |rva: u64| rva.checked_add(8).is_some_and(|end| end <= module.size);
        let form = array.form().map_err(bad_layout)?;
        let last = match form {
            ArrayForm::Flat { items } => items.0,
            ArrayForm::Chunked {
                chunks,
                chunk_count,
                ..
            } => chunks.0.max(chunk_count.0),
        };
        let header = array.rva.0 + last.max(array.count.0);
        let pool = layout.name.pool.as_ref();
        let pool_header = pool.map(|at| at.rva.0 + at.blocks.0.max(at.block_count.0));
        if !inside(header)
            || !pool_header.is_none_or(inside)
            || !layout.static_roots.iter().all(|at| inside(at.rva.0))
        {
            return Err(mismatch(format!(
                "an RVA of the layout is not inside {}, which has 0x{:x} bytes",
                module.name, module.size
            )));
        }
        let mut reader = Self {
            root,
            layout,
            module: module.base,
            pool: None,
            pool_blocks: HashMap::new(),
            pool_names: HashMap::new(),
            blocks: Vec::new(),
            objects: Vec::new(),
            indexes: HashMap::new(),
            array_gaps: Vec::new(),
            array_gap_count: 0,
            headers: HashMap::new(),
            slots: HashMap::new(),
            texts: HashMap::new(),
            classes: HashMap::new(),
        };
        if let Some(pool) = pool {
            reader.pool = Some(reader.open_pool(pool)?);
        }
        let at = module.base + array.rva.0;
        match form {
            ArrayForm::Flat { items } => {
                let [items, count] =
                    reader.fetch_all([(at + items.0, 8), (at + array.count.0, 4)])?;
                let (items, count) = (word(&items, 0), half(&count, 0) as i32);
                let count = u64::try_from(count).unwrap_or(u64::MAX);
                if count > array.max_objects.0 || !plausible_pointer(items) {
                    return Err(mismatch(format!(
                        "the object array at 0x{at:x} has its items at 0x{items:x} and a count of {}, with {} allowed",
                        count as i64, array.max_objects.0
                    )));
                }
                reader.blocks.push(Block {
                    first: 0,
                    count,
                    items,
                    slot: None,
                });
            }
            ArrayForm::Chunked {
                chunks,
                chunk_count,
                items_per_chunk,
            } => {
                let [table, chunk_count, count] = reader.fetch_all([
                    (at + chunks.0, 8),
                    (at + chunk_count.0, 4),
                    (at + array.count.0, 4),
                ])?;
                let table = word(&table, 0);
                let (chunk_count, count) = (half(&chunk_count, 0) as i32, half(&count, 0) as i32);
                let objects = u64::try_from(count).ok();
                let objects = objects.filter(|count| *count <= array.max_objects.0);
                let Some(objects) = objects else {
                    return Err(mismatch(format!(
                        "the object array at 0x{at:x} has a count of {count}, with {} allowed",
                        array.max_objects.0
                    )));
                };
                // There can be more chunks than are used, as they can be allocated ahead.
                let needed = objects.div_ceil(items_per_chunk);
                let chunks = u64::try_from(chunk_count).ok();
                let chunks = chunks.filter(|count| (needed..=MAX_UNREAL_OBJECTS).contains(count));
                if !chunks.is_some_and(|chunks| holds(table, chunks * 8)) {
                    return Err(mismatch(format!(
                        "the object array at 0x{at:x} has {chunk_count} chunks at 0x{table:x}, but its {objects} objects need {needed} of {items_per_chunk}"
                    )));
                }
                reader.read_chunks(table, objects, items_per_chunk)?;
            }
        }
        reader.read_items()?;
        Ok(reader)
    }

    fn open_pool(&self, layout: &NamePoolLayout) -> WbResult<NamePool> {
        let at = self.module + layout.rva.0;
        let [table, count] =
            self.fetch_all([(at + layout.blocks.0, 8), (at + layout.block_count.0, 4)])?;
        let (table, count) = (word(&table, 0), half(&count, 0) as i32);
        let most = layout.max_blocks.0;
        let blocks = u64::try_from(count).ok();
        let blocks =
            blocks.filter(|blocks| (1..=most).contains(blocks) && holds(table, blocks * 8));
        let Some(blocks) = blocks else {
            return Err(mismatch(format!(
                "the name pool at 0x{at:x} has {count} blocks at 0x{table:x}, with 1 to {most} allowed"
            )));
        };
        Ok(NamePool {
            table,
            blocks,
            entries_per_block: layout.entries_per_block.0,
            entry_stride: layout.entry_stride.0,
        })
    }

    /// Finds the chunks that have the first `count` items. One without a valid pointer is a gap, and
    /// the items of the others keep their indexes.
    fn read_chunks(&mut self, table: u64, count: u64, items_per_chunk: u64) -> WbResult<()> {
        let size = items_per_chunk * self.layout.object_array.stride.0;
        let needed = count.div_ceil(items_per_chunk);
        let starts = (0..needed).step_by(CHUNKS_PER_READ as usize);
        let reads: Vec<_> = starts
            .clone()
            .map(|start| {
                let pointers = CHUNKS_PER_READ.min(needed - start);
                (table + start * 8, pointers as usize * 8)
            })
            .collect();
        let mut seen = HashMap::new();
        for ((start, read), bytes) in starts.zip(&reads).zip(self.fetch(&reads)?) {
            let bytes = match bytes {
                Ok(bytes) => bytes,
                Err(error) => {
                    self.array_gap(read.0, error);
                    continue;
                }
            };
            for (chunk, pointer) in (start..).zip(bytes.chunks_exact(8)) {
                let (slot, items) = (table + chunk * 8, word(pointer, 0));
                if !holds(items, size) {
                    let message = format!(
                        "chunk {chunk} of the object array cannot have 0x{size:x} bytes at 0x{items:x}"
                    );
                    self.array_gap(slot, invalid(message));
                    continue;
                }
                if let Some(other) = seen.insert(items, chunk) {
                    seen.insert(items, other);
                    let message = format!(
                        "chunk {chunk} of the object array is at 0x{items:x}, where chunk {other} is"
                    );
                    self.array_gap(slot, invalid(message));
                    continue;
                }
                let first = chunk * items_per_chunk;
                self.blocks.push(Block {
                    first,
                    count: items_per_chunk.min(count - first),
                    items,
                    slot: Some(slot),
                });
            }
        }
        Ok(())
    }

    /// Reads the items of all blocks, and keeps no more than one batch of them at a time. An object
    /// that is there more than once has its first index.
    fn read_items(&mut self) -> WbResult<()> {
        let array = &self.layout.object_array;
        let stride = array.stride.0;
        let mut parts = Vec::new();
        for block in &self.blocks {
            for start in (0..block.count).step_by(ITEMS_PER_READ as usize) {
                let size = ITEMS_PER_READ.min(block.count - start) * stride;
                let read = (block.items + start * stride, size as usize);
                parts.push((block.first + start, read));
            }
        }
        let mut rest = parts.as_slice();
        while !rest.is_empty() {
            let mut bytes = 0;
            let fitting = rest.iter().take(MAX_BATCH_READS).take_while(|(_, read)| {
                bytes += read.1;
                bytes <= MAX_BATCH_BYTES
            });
            let (batch, later) = rest.split_at(fitting.count().max(1));
            rest = later;
            let reads: Vec<_> = batch.iter().map(|(_, read)| *read).collect();
            for ((start, read), bytes) in batch.iter().zip(self.fetch(&reads)?) {
                let bytes = match bytes {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        self.array_gap(read.0, error);
                        continue;
                    }
                };
                for (index, item) in (*start as u32..).zip(bytes.chunks_exact(stride as usize)) {
                    let object = word(item, array.item_object.0);
                    if plausible_pointer(object) && !self.indexes.contains_key(&object) {
                        self.indexes.insert(object, index);
                        self.objects.push((index, object));
                    }
                }
            }
        }
        Ok(())
    }

    fn array_gap(&mut self, at: u64, error: TypedFailure) {
        self.array_gap_count += 1;
        if self.array_gaps.len() < MAX_GAPS {
            self.array_gaps.push((at, error));
        }
    }

    fn find(&self, object: u64) -> WbResult<u32> {
        if let Some(index) = self.indexes.get(&object) {
            return Ok(*index);
        }
        let parts = match self.array_gap_count {
            0 => String::new(),
            count => format!("; {count} parts of the array could not be read"),
        };
        Err(TypedFailure::new(
            "UnrealObjectNotFound",
            format!("0x{object:x} is not in the object array{parts}"),
            "pass the address of a live object, such as a `target` of `makingrest-wb mem unreal object`",
        ))
    }

    /// Makes as few round trips as the provider allows. The error of one read is no error of the
    /// others, and only a provider that is gone fails as a whole.
    fn fetch(&self, reads: &[(u64, usize)]) -> WbResult<Vec<WbResult<Vec<u8>>>> {
        let most = self.root.max_read().clamp(1, MAX_BATCH_BYTES);
        let mut out = Vec::with_capacity(reads.len());
        let mut pieces = Vec::new();
        for (index, &(address, len)) in reads.iter().enumerate() {
            if address.checked_add(len as u64).is_none() {
                out.push(Err(TypedFailure::read_failed(
                    address,
                    len,
                    "no such address",
                )));
                continue;
            }
            out.push(Ok(Vec::with_capacity(len)));
            for done in (0..len).step_by(most) {
                pieces.push((index, (address + done as u64, most.min(len - done))));
            }
        }
        let mut rest = pieces.as_slice();
        while !rest.is_empty() {
            let mut bytes = 0;
            let fitting = rest.iter().take(MAX_BATCH_READS).take_while(|(_, read)| {
                bytes += read.1;
                bytes <= most
            });
            let (batch, later) = rest.split_at(fitting.count().max(1));
            rest = later;
            let asked: Vec<_> = batch.iter().map(|(_, read)| *read).collect();
            let whole = match self.root.read_batch(&asked) {
                Err(error) if is_fatal(&error) => return Err(error),
                got => got.ok().filter(|got| {
                    got.len() == asked.len()
                        && got
                            .iter()
                            .zip(&asked)
                            .all(|(got, read)| got.len() == read.1)
                }),
            };
            let got: Vec<_> = match whole {
                Some(got) => got.into_iter().map(Ok).collect(),
                // One bad address fails a whole batch.
                None => asked
                    .iter()
                    .map(|&(address, len)| self.root.read_exact(address, len))
                    .collect(),
            };
            for ((index, _), got) in batch.iter().zip(got) {
                match got {
                    Err(error) if is_fatal(&error) => return Err(error),
                    Err(error) => out[*index] = Err(error),
                    Ok(got) => {
                        if let Ok(bytes) = &mut out[*index] {
                            bytes.extend(got);
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// Reads that are of no use without each other.
    fn fetch_all<const N: usize>(&self, reads: [(u64, usize); N]) -> WbResult<[Vec<u8>; N]> {
        let bytes = self
            .fetch(&reads)?
            .into_iter()
            .collect::<WbResult<Vec<_>>>()?;
        Ok(bytes.try_into().expect("each read has a result"))
    }

    fn read_headers(&mut self, objects: &[u64]) -> WbResult<()> {
        let at = &self.layout.object;
        let mut new: Vec<_> = objects.to_vec();
        new.retain(|object| !self.headers.contains_key(object));
        let reads: Vec<_> = new
            .iter()
            .flat_map(|object| [(object + at.class.0, 8), (object + at.outer.0, 8)])
            .filter(|(slot, _)| !self.slots.contains_key(slot))
            .collect();
        let mut read = self.fetch(&reads)?.into_iter();
        let mut pointer = |slot| match self.slots.get(&slot) {
            Some(known) => known.clone(),
            None => read.next().unwrap().map(|bytes| word(&bytes, 0)),
        };
        for object in new {
            let (class, outer) = (pointer(object + at.class.0), pointer(object + at.outer.0));
            let header = class.and_then(|class| {
                let outer = outer?;
                let class = checked_class(object, class)?;
                Ok(Header { class, outer })
            });
            self.headers.insert(object, header);
        }
        Ok(())
    }

    /// Reads one pointer of each candidate whose header is not known.
    fn read_slots(&mut self, candidates: &[Candidate], at: Offset) -> WbResult<()> {
        let unknown = candidates.iter().map(|candidate| candidate.object);
        let unknown = unknown.filter(|object| !matches!(self.headers.get(object), Some(Ok(_))));
        let reads: Vec<_> = unknown.map(|object| (object + at.0, 8)).collect();
        for (read, bytes) in reads.iter().zip(self.fetch(&reads)?) {
            self.slots
                .insert(read.0, bytes.map(|bytes| word(&bytes, 0)));
        }
        Ok(())
    }

    /// The candidates of a window that fit a folded filter, or for which that cannot be decided. What
    /// costs the least is decided first, and nothing more is read of an object that is excluded.
    fn sift(
        &mut self,
        window: &[(u32, u64)],
        filter: &UnrealObjectFilter,
        cancelled: &dyn Fn() -> bool,
    ) -> WbResult<Vec<Candidate>> {
        let layout = self.layout;
        let (at, name_at) = (&layout.object, layout.object.name.0);
        self.slots.clear();
        let mut left: Vec<_> = window
            .iter()
            .enumerate()
            .filter(|(_, (index, object))| {
                filter.index.is_none_or(|wanted| wanted == *index)
                    && filter.address.is_none_or(|wanted| wanted == *object)
            })
            .map(|(position, &(_, object))| Candidate {
                position,
                object,
                undecided: None,
            })
            .collect();
        if let Some(wanted) = filter.outer {
            self.read_slots(&left, at.outer)?;
            decide(&mut left, "outer", |object| {
                let outer = match self.headers.get(&object) {
                    Some(Ok(header)) => header.outer,
                    _ => self.slots[&(object + at.outer.0)].clone()?,
                };
                Ok(outer == wanted)
            });
        }
        if let Some(wanted) = &filter.class {
            self.read_slots(&left, at.class)?;
            let class = |reader: &Self, object| match reader.headers.get(&object) {
                Some(Ok(header)) => Ok(header.class),
                _ => checked_class(object, reader.slots[&(object + at.class.0)].clone()?),
            };
            let classes = left.iter().filter_map(|of| class(self, of.object).ok());
            let names: Vec<_> = classes.map(|class| class + name_at).collect();
            self.read_texts(names)?;
            decide(&mut left, "class", |object| {
                Ok(fold(self.known_name(class(self, object)?)?) == *wanted)
            });
        }
        if let Some(wanted) = &filter.name {
            self.read_texts(left.iter().map(|of| of.object + name_at))?;
            decide(&mut left, "name", |object| {
                Ok(fold(self.known_name(object)?).contains(wanted))
            });
        }
        if let Some(wanted) = &filter.package {
            self.read_outers(&left, cancelled)?;
            let mut roots = HashMap::new();
            let mut names = Vec::new();
            for &Candidate { object, .. } in &left {
                let root = self.last_outer(object)?;
                names.extend(root.iter().flatten().map(|root| root + name_at));
                roots.insert(object, root);
            }
            self.read_texts(names)?;
            decide(&mut left, "package", |object| {
                let Some(root) = roots[&object].clone()? else {
                    return Ok(false);
                };
                Ok(fold(self.known_name(root)?) == *wanted)
            });
        }
        Ok(left)
    }

    /// Reads the headers that [`Self::chain`] needs for all candidates, one step at a time.
    fn read_outers(
        &mut self,
        candidates: &[Candidate],
        cancelled: &dyn Fn() -> bool,
    ) -> WbResult<()> {
        let mut seen = HashSet::new();
        let mut step: Vec<_> = candidates.iter().map(|of| of.object).collect();
        for _ in 0..=MAX_OUTERS {
            step.retain(|object| self.indexes.contains_key(object) && seen.insert(*object));
            if step.is_empty() {
                break;
            }
            check_cancelled(cancelled)?;
            self.read_headers(&step)?;
            step = step.iter().filter_map(|at| self.outer(*at)).collect();
        }
        Ok(())
    }

    /// The outer of an object that has none itself, or why it is not known.
    fn last_outer(&mut self, object: u64) -> WbResult<WbResult<Option<u64>>> {
        let (chain, end) = self.chain(object)?;
        let last = chain[chain.len() - 1];
        Ok(match end {
            OuterEnd::Root => Ok((chain.len() > 1).then_some(last)),
            OuterEnd::Cycle => Err(invalid(format!(
                "the outers of the object at 0x{object:x} go round in a circle"
            ))),
            OuterEnd::Limit => Err(invalid(format!(
                "the object at 0x{object:x} has more than {MAX_OUTERS} outers"
            ))),
            OuterEnd::NotListed => Err(invalid(format!(
                "the outer 0x{last:x} of the object at 0x{object:x} is not in the object array"
            ))),
            OuterEnd::Unreadable => self.headers[&last].clone().map(|_| None),
        })
    }

    /// Reads the names whose lengths or comparison indexes are at these addresses.
    fn read_texts(&mut self, addresses: impl IntoIterator<Item = u64>) -> WbResult<()> {
        let mut seen = HashSet::new();
        let mut new: Vec<_> = addresses.into_iter().collect();
        new.retain(|at| !self.texts.contains_key(at) && seen.insert(*at));
        match self.pool {
            Some(pool) => self.read_pool_texts(pool, new),
            None => self.read_inline_texts(new),
        }
    }

    fn read_pool_texts(&mut self, pool: NamePool, new: Vec<u64>) -> WbResult<()> {
        let reads: Vec<_> = new.iter().map(|at| (*at, 4)).collect();
        let mut found = Vec::new();
        for (at, index) in new.into_iter().zip(self.fetch(&reads)?) {
            match index {
                Ok(index) => found.push((at, half(&index, 0))),
                Err(error) => {
                    self.texts.insert(at, Err(error));
                }
            }
        }
        self.read_pool_names(pool, found.iter().map(|(_, index)| *index).collect())?;
        for (at, index) in found {
            self.texts.insert(at, self.pool_names[&index].clone());
        }
        Ok(())
    }

    /// Reads the entries of the pool with these comparison indexes: first the pointers to their
    /// blocks, then their headers, then their texts.
    fn read_pool_names(&mut self, pool: NamePool, mut indexes: Vec<u32>) -> WbResult<()> {
        indexes.sort_unstable();
        indexes.dedup();
        indexes.retain(|index| !self.pool_names.contains_key(index));
        let entries = pool.blocks * pool.entries_per_block;
        let (indexes, outside): (Vec<_>, Vec<_>) = indexes
            .into_iter()
            .partition(|index| u64::from(*index) < entries);
        for index in outside {
            let message =
                format!("the name index {index} is not in the pool, which has room for {entries}");
            self.pool_names.insert(index, Err(invalid(message)));
        }

        let mut blocks: Vec<_> = indexes.iter().map(|index| pool.place(*index).0).collect();
        blocks.dedup();
        blocks.retain(|block| !self.pool_blocks.contains_key(block));
        let reads: Vec<_> = blocks.iter().map(|at| (pool.table + at * 8, 8)).collect();
        let size = pool.block_size();
        for (block, pointer) in blocks.into_iter().zip(self.fetch(&reads)?) {
            let start = pointer.and_then(|pointer| {
                let start = word(&pointer, 0);
                if holds(start, size.next_multiple_of(8)) {
                    return Ok(start);
                }
                Err(invalid(format!(
                    "block {block} of the name pool cannot have 0x{size:x} bytes at 0x{start:x}"
                )))
            });
            self.pool_blocks.insert(block, start);
        }

        let (mut headers, mut reads) = (Vec::new(), Vec::new());
        for index in indexes {
            let (block, offset) = pool.place(index);
            match &self.pool_blocks[&block] {
                Ok(start) => {
                    headers.push((index, offset));
                    reads.push((start + offset, 2));
                }
                Err(error) => {
                    self.pool_names.insert(index, Err(error.clone()));
                }
            }
        }
        let most = self.layout.name.max_length.0;
        let (mut texts, mut text_reads) = (Vec::new(), Vec::new());
        for (((index, offset), read), header) in
            headers.into_iter().zip(&reads).zip(self.fetch(&reads)?)
        {
            let at = read.0;
            // Bit 0 says that the text is wide, bits 1 to 5 are of a hash and the others the length.
            let text = header.and_then(|header| {
                let header = u16::from_le_bytes([header[0], header[1]]);
                let (wide, length) = (header & 1 != 0, u64::from(header >> 6));
                if length > most {
                    return Err(invalid(format!(
                        "the name {index} at 0x{at:x} has a length of {length}, with {most} allowed"
                    )));
                }
                let bytes = if wide { length * 2 } else { length };
                if offset + 2 + bytes > size {
                    return Err(invalid(format!(
                        "the name {index} at 0x{at:x} has {bytes} bytes, which go past the end of its block"
                    )));
                }
                Ok((wide, bytes as usize))
            });
            match text {
                Ok((wide, bytes)) => {
                    texts.push((index, at, wide));
                    text_reads.push((at + 2, bytes));
                }
                Err(error) => {
                    self.pool_names.insert(index, Err(error));
                }
            }
        }
        for ((index, at, wide), bytes) in texts.into_iter().zip(self.fetch(&text_reads)?) {
            let text = bytes.and_then(|bytes| {
                name_text(bytes, wide)
                    .ok_or_else(|| invalid(format!("the name {index} at 0x{at:x} is no text")))
            });
            self.pool_names.insert(index, text);
        }
        Ok(())
    }

    fn read_inline_texts(&mut self, new: Vec<u64>) -> WbResult<()> {
        let lengths: Vec<_> = new.iter().map(|at| (*at, 4)).collect();
        let most = self.layout.name.max_length.0;
        let (mut reads, mut wide) = (Vec::new(), Vec::new());
        for (at, length) in new.into_iter().zip(self.fetch(&lengths)?) {
            let length = length.map(|length| half(&length, 0) as i32);
            match length {
                Ok(length) if u64::from(length.unsigned_abs()) <= most => {
                    let units = length.unsigned_abs() as usize;
                    let size = if length < 0 { units * 2 } else { units };
                    reads.push((at + 4, size));
                    wide.push(length < 0);
                }
                Ok(length) => {
                    let message = format!(
                        "the name at 0x{at:x} has a length of {length}, with {most} allowed"
                    );
                    self.texts.insert(at, Err(invalid(message)));
                }
                Err(error) => {
                    self.texts.insert(at, Err(error));
                }
            }
        }
        let bytes = self.fetch(&reads)?;
        for ((read, wide), bytes) in reads.iter().zip(wide).zip(bytes) {
            let at = read.0 - 4;
            let text = bytes.and_then(|bytes| {
                name_text(bytes, wide)
                    .ok_or_else(|| invalid(format!("the name at 0x{at:x} is no text")))
            });
            self.texts.insert(at, text);
        }
        Ok(())
    }

    /// Reads what [`Self::reference`] tells about these. Those that are not in the object array are
    /// left alone.
    fn describe(&mut self, objects: &[u64]) -> WbResult<()> {
        let mut listed = objects.to_vec();
        listed.sort_unstable();
        listed.dedup();
        listed.retain(|object| self.indexes.contains_key(object));
        self.read_headers(&listed)?;
        let classes = listed
            .iter()
            .filter_map(|object| Some(self.headers[object].as_ref().ok()?.class));
        let named: Vec<_> = listed.iter().copied().chain(classes).collect();
        let name = self.layout.object.name.0;
        self.read_texts(named.into_iter().map(|object| object + name))
    }

    fn name(&self, object: u64) -> Option<&WbResult<String>> {
        self.texts.get(&(object + self.layout.object.name.0))
    }

    /// The name of an object that was read.
    fn known_name(&self, object: u64) -> WbResult<&str> {
        match &self.texts[&(object + self.layout.object.name.0)] {
            Ok(name) => Ok(name),
            Err(error) => Err(error.clone()),
        }
    }

    fn class_ref(&self, class: u64) -> UnrealClass {
        let name = self.name(class).and_then(|name| name.as_ref().ok());
        UnrealClass {
            address: Address(class),
            name: name.cloned(),
        }
    }

    fn reference(&self, object: u64) -> UnrealRef {
        let mut reference = UnrealRef {
            address: Address(object),
            index: self.indexes.get(&object).copied(),
            name: None,
            class: None,
            error: None,
        };
        if reference.index.is_none() {
            return reference;
        }
        match self.headers.get(&object) {
            Some(Ok(header)) => reference.class = Some(self.class_ref(header.class)),
            Some(Err(error)) => reference.error = Some(error.clone()),
            None => {}
        }
        match self.name(object) {
            Some(Ok(name)) => reference.name = Some(name.clone()),
            Some(Err(error)) => reference.error = Some(error.clone()),
            None => {}
        }
        reference
    }

    /// The direct outer of an object whose header was read.
    fn outer(&self, object: u64) -> Option<u64> {
        let header = self.headers.get(&object)?.as_ref().ok()?;
        (header.outer != 0).then_some(header.outer)
    }

    /// Like [`Self::reference`], but a bad name of the class is an error too, if there is no other.
    fn discovered(&self, object: u64) -> UnrealRef {
        let mut reference = self.reference(object);
        if reference.error.is_none()
            && let Some(class) = &reference.class
            && let Some(Err(error)) = self.name(class.address.0)
        {
            reference.error = Some(error.clone());
        }
        reference
    }

    /// Refuses a report on an object that another one replaced while it was made.
    fn check_same(&self, object: u64, index: u32, header: Header) -> WbResult<()> {
        let (array, at) = (&self.layout.object_array, &self.layout.object);
        let index = u64::from(index);
        let after = self.blocks.partition_point(|block| block.first <= index);
        let block = &self.blocks[after - 1];
        let item = block.items + (index - block.first) * array.stride.0 + array.item_object.0;
        let mut expected = vec![
            (item, object),
            (object + at.class.0, header.class),
            (object + at.outer.0, header.outer),
        ];
        expected.extend(block.slot.map(|slot| (slot, block.items)));
        let reads: Vec<_> = expected.iter().map(|(at, _)| (*at, 8)).collect();
        let now = self.fetch(&reads)?.into_iter();
        let now = now.collect::<WbResult<Vec<_>>>()?;
        if now
            .iter()
            .zip(&expected)
            .all(|(now, (_, value))| word(now, 0) == *value)
        {
            return Ok(());
        }
        Err(TypedFailure::new(
            "UnrealObjectChanged",
            format!("the object at 0x{object:x} was replaced or moved while it was read"),
            "find the live object again, then try again",
        ))
    }

    fn class(&mut self, class: u64) -> WbResult<Rc<Class>> {
        if let Some(known) = self.classes.get(&class) {
            return Ok(known.clone());
        }
        let mut found = Class {
            properties: Vec::new(),
            error: None,
        };
        if let Err(error) = self.walk_properties(class, &mut found.properties) {
            if is_fatal(&error) {
                return Err(error);
            }
            found.error = Some(error);
        }
        let found = Rc::new(found);
        self.classes.insert(class, found.clone());
        Ok(found)
    }

    fn walk_properties(&mut self, class: u64, found: &mut Vec<Rc<Property>>) -> WbResult<()> {
        let [first] = self.fetch_all([(class + self.layout.class.properties.0, 8)])?;
        let mut next = word(&first, 0);
        let mut seen = HashSet::new();
        while next != 0 {
            if !seen.insert(next) {
                return Err(invalid(format!(
                    "the properties of the class at 0x{class:x} go round in a circle"
                )));
            }
            if found.len() == MAX_PROPERTIES {
                return Err(invalid(format!(
                    "the class at 0x{class:x} has more than {MAX_PROPERTIES} properties"
                )));
            }
            let (property, after) = self.property(next, 0)?;
            found.push(Rc::new(property));
            next = after;
        }
        Ok(())
    }

    /// Reads a property, and the address of the one after it.
    fn property(&mut self, address: u64, nesting: usize) -> WbResult<(Property, u64)> {
        if !plausible_pointer(address) {
            return Err(invalid(format!("0x{address:x} is no property")));
        }
        let at = self.layout.property.clone();
        let [next, offset, kind, stride, inner, map_value] = self.fetch_all([
            (address + at.next.0, 8),
            (address + at.offset.0, 4),
            (address + at.container_kind.0, 4),
            (address + at.container_stride.0, 4),
            (address + at.inner.0, 8),
            (address + at.map_value.0, 8),
        ])?;
        let texts = [address + at.name.0, address + at.ty.0];
        self.read_texts(texts)?;
        let [name, ty] = texts.map(|text| self.texts[&text].clone());
        let (name, ty, offset) = (name?, ty?, half(&offset, 0));
        if u64::from(offset) > MAX_OFFSET {
            return Err(invalid(format!(
                "the property {name} has the offset 0x{offset:x}"
            )));
        }
        let kind = half(&kind, 0);
        let (shape, size) = match ty.as_str() {
            "BoolProperty" => (Shape::Bool, 1),
            "Int8Property" => (Shape::Int, 1),
            "Int16Property" => (Shape::Int, 2),
            "IntProperty" => (Shape::Int, 4),
            "Int64Property" => (Shape::Int, 8),
            "ByteProperty" => (Shape::Uint, 1),
            "UInt16Property" => (Shape::Uint, 2),
            "UInt32Property" => (Shape::Uint, 4),
            "UInt64Property" => (Shape::Uint, 8),
            "FloatProperty" => (Shape::Float, 4),
            "DoubleProperty" => (Shape::Float, 8),
            "NameProperty" => (Shape::Name, 4),
            "ObjectProperty" | "ClassProperty" => (Shape::Object, 8),
            "ArrayProperty" | "MapProperty" | "SetProperty" => {
                let (expected, container) = match ty.as_str() {
                    "ArrayProperty" => (1, ContainerKind::Array),
                    "MapProperty" => (2, ContainerKind::Map),
                    _ => (3, ContainerKind::Set),
                };
                let parts = (word(&inner, 0), word(&map_value, 0));
                let shape = if kind == expected {
                    self.container(container, half(&stride, 0), parts, nesting)
                } else {
                    Err(invalid(format!(
                        "the {ty} {name} has the container kind {kind}"
                    )))
                };
                match shape {
                    Ok(shape) => (shape, self.layout.header_size(container)),
                    Err(error) if is_fatal(&error) => return Err(error),
                    Err(error) => (Shape::Invalid(error), 0),
                }
            }
            _ => (Shape::Unsupported, 0),
        };
        let property = Property {
            name,
            ty,
            offset,
            size,
            shape,
        };
        Ok((property, word(&next, 0)))
    }

    fn container(
        &mut self,
        kind: ContainerKind,
        stride: u32,
        (inner, map_value): (u64, u64),
        nesting: usize,
    ) -> WbResult<Shape> {
        if nesting == MAX_NESTING {
            return Err(invalid(format!(
                "more than {MAX_NESTING} containers are in each other"
            )));
        }
        if stride == 0 || u64::from(stride) > MAX_STRIDE {
            return Err(invalid(format!("a container has a stride of {stride}")));
        }
        let mut part = |address| {
            let (property, _) = self.property(address, nesting + 1)?;
            if property.offset as usize + property.size > stride as usize {
                return Err(invalid(format!(
                    "the {} of a container is not inside its stride of {stride}",
                    property.ty
                )));
            }
            Ok(Rc::new(property))
        };
        Ok(Shape::Container {
            kind,
            stride,
            inner: part(inner)?,
            map_value: match kind {
                ContainerKind::Map => Some(part(map_value)?),
                _ => None,
            },
        })
    }

    /// The container that the value `bytes` of a property is.
    fn view(&self, shape: &Shape, bytes: &[u8]) -> WbResult<View> {
        let Shape::Container {
            kind,
            stride,
            inner,
            map_value,
        } = shape
        else {
            unreachable!("only containers have a view");
        };
        let at = &self.layout.container;
        let (data, count) = (word(bytes, at.data.0), half(bytes, at.count.0) as i32);
        let allocation = match kind {
            ContainerKind::Array => 0,
            _ => word(bytes, at.allocation.0),
        };
        if !(0..=MAX_COUNT).contains(&count) {
            return Err(invalid(format!("a container has a count of {count}")));
        }
        let end = data.checked_add(count as u64 * u64::from(*stride));
        // The data need not be aligned to a pointer, but the last byte has to exist too.
        let real = |address: u64| plausible_pointer(address & !7);
        let bits = *kind == ContainerKind::Array || real(allocation);
        if count > 0 && !(real(data) && end.is_some_and(real) && bits) {
            return Err(invalid(format!(
                "a container of {count} has its data at 0x{data:x} and its bits at 0x{allocation:x}"
            )));
        }
        Ok(View {
            kind: *kind,
            data,
            count: count as usize,
            stride: *stride as usize,
            allocation,
            inner: inner.clone(),
            map_value: map_value.clone(),
        })
    }

    /// Reads the names and objects that these values lead to together.
    fn prefetch<'v>(
        &mut self,
        values: impl Iterator<Item = (&'v Property, &'v [u8], u64)>,
    ) -> WbResult<()> {
        let (mut objects, mut texts) = (Vec::new(), Vec::new());
        for (property, bytes, address) in values {
            match property.shape {
                Shape::Object => objects.push(word(bytes, 0)),
                Shape::Name => texts.push(address),
                _ => {}
            }
        }
        self.describe(&objects)?;
        self.read_texts(texts)
    }

    /// An object and its outers, and why there are no more.
    fn chain(&mut self, object: u64) -> WbResult<(Vec<u64>, OuterEnd)> {
        let mut chain = vec![object];
        let end = loop {
            let last = chain[chain.len() - 1];
            if !self.indexes.contains_key(&last) {
                break OuterEnd::NotListed;
            }
            self.read_headers(&[last])?;
            let Ok(Header { outer, .. }) = self.headers[&last] else {
                break OuterEnd::Unreadable;
            };
            if outer == 0 {
                break OuterEnd::Root;
            }
            if chain.contains(&outer) {
                break OuterEnd::Cycle;
            }
            if chain.len() > MAX_OUTERS {
                break OuterEnd::Limit;
            }
            chain.push(outer);
        };
        Ok((chain, end))
    }

    fn ancestry(&mut self, object: u64) -> WbResult<UnrealAncestry> {
        let (chain, end) = self.chain(object)?;
        self.describe(&chain)?;
        let chain: Vec<_> = chain.iter().map(|at| self.reference(*at)).collect();
        let is_world = |at: &&UnrealRef| {
            let class = at.class.as_ref().and_then(|class| class.name.as_ref());
            class == Some(&self.layout.world_class)
        };
        Ok(UnrealAncestry {
            world: chain.iter().find(is_world).cloned(),
            outers: chain[1..].to_vec(),
            end,
        })
    }

    /// One page of the edges from static roots to `object` and, after them, `found`.
    fn edges(
        &mut self,
        statics: &[(String, u64)],
        found: &[FoundEdge],
        object: u64,
        page: UnrealPage,
    ) -> WbResult<UnrealEdges> {
        let total = statics.len() + found.len();
        let start = page.offset.min(total);
        let end = start.saturating_add(page.limit).min(total);
        let split = |at: usize| (at.min(statics.len()), at.saturating_sub(statics.len()));
        let ((first_static, first), (last_static, last)) = (split(start), split(end));
        let found = &found[first..last];
        let ends: Vec<_> = found.iter().flat_map(|e| [e.source, e.target]).collect();
        self.describe(&ends)?;
        self.describe(&[object])?;
        let statics = statics[first_static..last_static].iter();
        let mut edges: Vec<_> = statics
            .map(|(name, slot)| UnrealEdge {
                kind: UnrealEdgeKind::StaticRoot,
                source: UnrealSource::Static {
                    static_root: name.clone(),
                },
                target: self.reference(object),
                path: Vec::new(),
                label: name.clone(),
                slot: Address(*slot),
            })
            .collect();
        edges.extend(found.iter().map(|edge| {
            let path = edge.path.as_ref().map(|path| path.steps());
            let label = match edge.kind {
                UnrealEdgeKind::Class => "class".into(),
                UnrealEdgeKind::Outer => "outer".into(),
                _ => label(path.as_deref().unwrap_or_default()),
            };
            UnrealEdge {
                kind: edge.kind,
                source: UnrealSource::Object(self.reference(edge.source)),
                target: self.reference(edge.target),
                path: path.unwrap_or_default(),
                label,
                slot: Address(edge.slot),
            }
        }));
        Ok(UnrealEdges {
            total,
            offset: page.offset,
            next_offset: (end < total).then_some(end),
            edges,
        })
    }
}

/// What is known while one object is inspected.
struct Inspection {
    limit: usize,
    /// How many more elements there can be.
    left: usize,
    complete: bool,
}

impl Inspection {
    fn unreadable(&mut self, error: TypedFailure) -> UnrealValue {
        self.complete = false;
        UnrealValue::Unreadable { error }
    }

    /// The value `bytes` of a property at `address`. A container is shown from `first` on.
    fn value(
        &mut self,
        reader: &mut Reader,
        property: &Property,
        bytes: &[u8],
        address: u64,
        first: usize,
    ) -> WbResult<UnrealValue> {
        let raw = || {
            let mut raw = [0; 8];
            raw[..bytes.len()].copy_from_slice(bytes);
            u64::from_le_bytes(raw)
        };
        Ok(match &property.shape {
            Shape::Bool => UnrealValue::Bool {
                value: bytes[0] != 0,
            },
            Shape::Int => {
                let unused = 64 - bytes.len() as u32 * 8;
                let value = (raw() << unused) as i64 >> unused;
                UnrealValue::Int { value }
            }
            Shape::Uint => UnrealValue::Uint { value: raw() },
            Shape::Float => UnrealValue::Float {
                value: match bytes.len() {
                    4 => f64::from(f32::from_bits(raw() as u32)),
                    _ => f64::from_bits(raw()),
                },
            },
            Shape::Name => match reader.texts[&address].clone() {
                Ok(value) => UnrealValue::Name { value },
                Err(error) => self.unreadable(error),
            },
            Shape::Object => {
                let target = raw();
                let target = (target != 0).then(|| reader.reference(target));
                if target.as_ref().is_some_and(|target| target.error.is_some()) {
                    self.complete = false;
                }
                UnrealValue::Object { target }
            }
            Shape::Unsupported => {
                self.complete = false;
                UnrealValue::Unsupported
            }
            Shape::Invalid(error) => self.unreadable(error.clone()),
            Shape::Container { .. } => {
                let view = reader.view(&property.shape, bytes);
                match view.and_then(|view| self.container(reader, &view, first)) {
                    Ok(container) => UnrealValue::Container(container),
                    Err(error) if is_fatal(&error) => return Err(error),
                    Err(error) => self.unreadable(error),
                }
            }
        })
    }

    fn container(
        &mut self,
        reader: &mut Reader,
        view: &View,
        first: usize,
    ) -> WbResult<UnrealContainer> {
        let start = first.min(view.count);
        let size = self.limit.min(self.left).min(view.count - start);
        let bits = match view.bits(start, size) {
            Some(read) => {
                let [bits] = reader.fetch_all([read])?;
                Some(bits)
            }
            None => None,
        };
        let [block] = reader.fetch_all([view.block(start, size)])?;
        self.left -= size;
        let end = start + size;
        if start > 0 || end < view.count {
            self.complete = false;
        }
        let used: Vec<_> = (0..size)
            .filter(|position| used(bits.as_deref(), start, *position))
            .collect();
        let parts = used.iter().flat_map(|&position| {
            let (element, block) = (view.element(start + position), &block);
            view.sides().map(move |(_, property)| {
                let address = element + u64::from(property.offset);
                let bytes = view.part(block, position, property);
                (property.as_ref(), bytes, address)
            })
        });
        reader.prefetch(parts)?;

        let mut elements = Vec::with_capacity(used.len());
        for &position in &used {
            let address = view.element(start + position);
            let mut part = |property: &Property| {
                let bytes = view.part(&block, position, property);
                let at = address + u64::from(property.offset);
                self.value(reader, property, bytes, at, 0)
            };
            let inner = part(&view.inner)?;
            let (key, value) = match &view.map_value {
                Some(value) => (Some(inner), part(value)?),
                None => (None, inner),
            };
            elements.push(UnrealElement {
                ordinal: (start + position) as u32,
                address: Address(address),
                key,
                value,
            });
        }
        Ok(UnrealContainer {
            container: view.kind,
            data: Address(view.data),
            count: view.count as u32,
            stride: view.stride as u32,
            offset: start as u32,
            next_offset: (end < view.count).then_some(end as u32),
            free_slots: (size - used.len()) as u32,
            elements,
        })
    }
}

/// How a pointer was reached. Most of them are never reported, so they share their starts.
struct Path {
    parent: Option<Rc<Path>>,
    step: PathStep,
}

enum PathStep {
    Property(Rc<Property>),
    Element(ContainerKind, u32, Option<MapSide>),
}

impl Path {
    fn steps(&self) -> Vec<UnrealStep> {
        let mut steps = match &self.parent {
            Some(parent) => parent.steps(),
            None => Vec::new(),
        };
        steps.push(match &self.step {
            PathStep::Property(property) => UnrealStep::Property {
                property: property.name.clone(),
            },
            &PathStep::Element(container, ordinal, side) => UnrealStep::Element {
                container,
                ordinal,
                side,
            },
        });
        steps
    }
}

fn label(path: &[UnrealStep]) -> String {
    let mut label = String::new();
    for step in path {
        match step {
            UnrealStep::Property { property } => label.push_str(property),
            UnrealStep::Element { ordinal, side, .. } => {
                label.push_str(&format!("[{ordinal}]"));
                label.push_str(match side {
                    Some(MapSide::Key) => ".key",
                    Some(MapSide::Value) => ".value",
                    None => "",
                });
            }
        }
    }
    label
}

#[derive(Clone)]
struct FoundEdge {
    source: u64,
    target: u64,
    kind: UnrealEdgeKind,
    slot: u64,
    path: Option<Rc<Path>>,
}

/// Something to read on the way from `source` to its references.
struct Job {
    source: u64,
    path: Rc<Path>,
    address: u64,
    len: usize,
    what: What,
}

enum What {
    Property(Rc<Property>),
    /// Which of this many slots are used.
    Bits(View, usize),
    /// So many elements, with their bits.
    Block(View, usize, Option<Vec<u8>>),
}

struct Search {
    object: u64,
    edges: Vec<FoundEdge>,
    elements: usize,
    bytes: usize,
    truncated: bool,
    gaps: Vec<UnrealGap>,
    gap_count: usize,
}

impl Search {
    fn gap(&mut self, at: u64, label: String, error: TypedFailure) {
        self.gap_count += 1;
        if self.gaps.len() < MAX_GAPS {
            self.gaps.push(UnrealGap {
                at: Address(at),
                label,
                error,
            });
        }
    }

    /// What is missing for every object of a class.
    fn class_gaps(&mut self, at: u64, class: &Class) {
        let mut problems = Vec::new();
        for property in &class.properties {
            property.problems(&property.name, &mut problems);
        }
        if let Some(error) = &class.error {
            problems.push(("properties".into(), error.clone()));
        }
        for (label, error) in problems {
            self.gap(at, label, error);
        }
    }

    fn edge(
        &mut self,
        source: u64,
        target: u64,
        kind: UnrealEdgeKind,
        slot: u64,
        path: Option<Rc<Path>>,
    ) {
        if target != 0 && (source == self.object || target == self.object) {
            self.edges.push(FoundEdge {
                source,
                target,
                kind,
                slot,
                path,
            });
        }
    }

    /// Does all jobs together, and returns those that they lead to.
    fn round(&mut self, reader: &Reader, jobs: Vec<Job>) -> WbResult<Vec<Job>> {
        let reads: Vec<_> = jobs.iter().map(|job| (job.address, job.len)).collect();
        let mut next = Vec::new();
        for (job, bytes) in jobs.into_iter().zip(reader.fetch(&reads)?) {
            let bytes = match bytes {
                Ok(bytes) => bytes,
                Err(error) => {
                    self.gap(job.source, label(&job.path.steps()), error);
                    continue;
                }
            };
            let Job {
                source,
                path,
                address,
                ..
            } = job;
            match job.what {
                What::Property(property) => {
                    self.follow(reader, source, &property, &bytes, address, path, &mut next);
                }
                What::Bits(view, count) => {
                    let (address, len) = view.block(0, count);
                    next.push(Job {
                        source,
                        path,
                        address,
                        len,
                        what: What::Block(view, count, Some(bytes)),
                    });
                }
                What::Block(view, count, bits) => {
                    for ordinal in (0..count).filter(|at| used(bits.as_deref(), 0, *at)) {
                        for (side, property) in view.sides().filter(|(_, part)| part.leads_on()) {
                            let part = view.part(&bytes, ordinal, property);
                            let at = view.element(ordinal) + u64::from(property.offset);
                            let path = Rc::new(Path {
                                parent: Some(path.clone()),
                                step: PathStep::Element(view.kind, ordinal as u32, side),
                            });
                            self.follow(reader, source, property, part, at, path, &mut next);
                        }
                    }
                }
            }
        }
        Ok(next)
    }

    #[allow(clippy::too_many_arguments)]
    fn follow(
        &mut self,
        reader: &Reader,
        source: u64,
        property: &Property,
        bytes: &[u8],
        address: u64,
        path: Rc<Path>,
        next: &mut Vec<Job>,
    ) {
        if let Shape::Object = property.shape {
            let kind = UnrealEdgeKind::Property;
            return self.edge(source, word(bytes, 0), kind, address, Some(path));
        }
        let view = match reader.view(&property.shape, bytes) {
            Ok(view) => view,
            Err(error) => return self.gap(source, label(&path.steps()), error),
        };
        let left = MAX_SCAN_ELEMENTS - self.elements;
        let bytes = MAX_CONTAINER_BYTES.min(MAX_SCAN_BYTES - self.bytes);
        let count = view.count.min(MAX_CONTAINER_SCAN).min(left);
        let count = count.min(bytes / view.stride);
        self.truncated |= count < view.count;
        self.elements += count;
        self.bytes += count * view.stride;
        if count == 0 {
            return;
        }
        let ((address, len), what) = match view.bits(0, count) {
            Some(bits) => (bits, What::Bits(view, count)),
            None => (view.block(0, count), What::Block(view, count, None)),
        };
        next.push(Job {
            source,
            path,
            address,
            len,
            what,
        });
    }
}
