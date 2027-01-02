//! Reads the reflection data of an Unreal game (`.jmap`), as UE4SS writes it, into the semantic
//! graph of the artifact registry. Nothing is stored here.
//!
//! The format is that of <https://github.com/trumank/jmap>, read here as of commit 0635874. It
//! was compared with `UE4SS/src/JMapGenerator/JMapGenerator.cpp` of UE4SS 4.0.0 (30afe5f), which
//! adds `engine_offsets`. The file has no version of its own.
//!
//! # Nodes
//!
//! | class | key | properties |
//! |---|---|---|
//! | `jmap_document` | `jmap` | `file_bytes`, `image_base`, `image_base_status`, `tool`, `timestamp`, `source`, `engine_version`, `build_change_list`, `object_count`, `vtable_count` |
//! | `package`, `object` | `object:PATH` | `path`, `object_flags`, `outer`, `object_class` |
//! | `class`, `struct` | `object:PATH` | those, `parent`, `parent_resolution`, `size`, `alignment`, `script_bytes`, and `class_flags` or `struct_flags` |
//! | `function` | `object:PATH` | those of a struct, `function_flags`, `role`, and where it is |
//! | `enum` | `object:PATH` | those of an object, `cpp_type`, `cpp_form`, `enum_flags` |
//! | `enum_value` | `ENUM/value:NAME` | `value` |
//! | `property` | `OWNER/property:NAME` | `type`, `offset`, `size`, `array_dim`, `flags`, and of a bool `field_size`, `byte_offset`, `byte_mask`, `field_mask` |
//! | `vtable` | `vtable:rva:HEX` or `vtable:address:HEX` | `slot_count`, and where it is |
//! | `engine_address` | `engine:NAME` | `role`, and where it is |
//!
//! Keys are escaped as in [`crate::registry`]. Paths are unique in the file, so nothing is
//! ambiguous. Objects and properties have addresses in the file that are only right while that
//! process runs, so those are checked but not in the graph.
//!
//! # Addresses
//!
//! Where something is has an `address_status`:
//!
//! - `image_relative`: `rva` counts from the base of the image that the file names.
//! - `base_unknown`: the file names no base. `address` is what the file has, and there is no RVA.
//! - `outside_image`: `address` cannot be in the image, such as that of a hook.
//! - `missing`: the address is 0.
//!
//! The file does not say how large the image is, so an RVA can still be past its end.
//!
//! The `role` of a function with `FUNC_Native` is `exec_thunk`: what the script VM calls, not
//! the native function behind it, which the file does not have. That of others is `script_vm`,
//! since their address is that of the interpreter. Only the `engine_address` nodes are of
//! `native_function`s, or of `data`.
//!
//! # Edges
//!
//! `contains` goes from an outer to what is in it, and from the document to all without one.
//! `instance_of` goes to the class of an object, `inherits` to the base, `implements` to an
//! interface, `default_object` and `has_vtable` from a class, and `references` from a property
//! to each type in its type. What the file does not have has no edge.
//!
//! # Left out
//!
//! The values of objects, the slots of vtables, the bytes of scripts, and the name table.

use crate::registry::{DiagnosticCode, Diagnostics, Projection, escaped};
use crate::usmap::cyclic;
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use makingrest_bindb::registry::{self, Adapter, Edge, Node, Severity};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

const DOCUMENT_KEY: &str = "jmap";

/// The largest file that is read.
pub const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
/// How many values the JSON can have, with those inside of others.
const MAX_VALUES: usize = 4_000_000;
/// How many arrays and objects can be inside each other.
const MAX_DEPTH: usize = 64;
/// How long a text can be that is not a name, such as a script.
const MAX_STRING_BYTES: usize = 4 * 1024 * 1024;
const MAX_NAME_BYTES: usize = registry::MAX_TEXT_BYTES;
/// How long the keys of all nodes and edges are together. A short file can repeat a long path
/// very often.
const MAX_KEY_BYTES: usize = 256 * 1024 * 1024;
/// Windows loads no image that is larger.
const MAX_IMAGE_BYTES: u64 = 0x8000_0000;
const PAGE_BYTES: u64 = 0x1000;
/// How much of a file is looked at to tell what it is.
const DETECT_BYTES: usize = 4096;

/// What a file has.
#[derive(Debug, Clone, PartialEq)]
pub struct JmapFile {
    /// The tool that the file says it is from.
    pub tool: Option<String>,
    /// The module that the file says its addresses are of.
    pub module: Option<String>,
    pub graph: Projection,
}

/// What to name as the adapter of an artifact with this graph. The version changes whenever
/// the same file gives another graph.
pub fn adapter() -> Adapter {
    Adapter {
        name: "ue4ss-jmap".into(),
        version: "1".into(),
    }
}

/// Whether the bytes begin as a file with an image base does. One without is only known by its
/// name.
pub fn is_jmap(bytes: &[u8]) -> bool {
    let start = &bytes[..bytes.len().min(DETECT_BYTES)];
    let Some(rest) = start.trim_ascii_start().strip_prefix(b"{") else {
        return false;
    };
    let rest = rest.trim_ascii_start();
    let base = b"\"image_base_address\"";
    rest.starts_with(base)
        || (rest.starts_with(b"\"metadata\"") && rest.windows(base.len()).any(|at| at == base))
}

/// Makes the graph of a file. The same bytes always give the same one. What is damaged or
/// contradicts itself is refused as a whole.
pub fn parse(bytes: &[u8]) -> WbResult<JmapFile> {
    let mut at = Place("the file", 0);
    let root = read(bytes, &mut at).map_err(|refused| refused.failure(at))?;
    at = Place("the file", 0);
    let mut out = Builder::default();
    let (tool, module) = out
        .file(&root, bytes.len(), &mut at)
        .map_err(|refused| refused.failure(at))?;
    let graph = Projection {
        nodes: out.nodes,
        edges: out.edges,
        diagnostics: out.diagnostics.finish(),
    };
    registry::check_graph(&graph.nodes, &graph.edges, &graph.diagnostics)?;
    Ok(JmapFile {
        tool,
        module,
        graph,
    })
}

/// A part of the file, and which one if there are several.
#[derive(Clone, Copy)]
struct Place(&'static str, usize);

/// Why a file is refused. It does not repeat the file, which is untrusted.
#[derive(Clone, Copy)]
enum Refused {
    Malformed(&'static str),
    /// The field with this name is missing or wrong.
    Field(&'static str),
    Contradiction(&'static str),
    TooLarge(&'static str, usize),
    Unsupported(&'static str),
}

impl Refused {
    fn failure(self, at: Place) -> TypedFailure {
        let at = match at {
            Place(what, 0) => what.to_string(),
            Place(what, number) => format!("{what} {number}"),
        };
        let invalid = |why: String| {
            TypedFailure::new(
                "JmapInvalid",
                format!("{why}, in {at}"),
                "make the .jmap file again, and copy it only when UE4SS is done",
            )
        };
        match self {
            Self::Malformed(why) => invalid(why.into()),
            Self::Field(name) => invalid(format!("`{name}` is missing or not as it should be")),
            Self::Contradiction(why) => TypedFailure::new(
                "JmapContradictory",
                format!("{why}, in {at}"),
                "make the .jmap file again with an unchanged UE4SS",
            ),
            Self::TooLarge(what, limit) => TypedFailure::new(
                "JmapTooLarge",
                format!("the file has more {what} than the limit of {limit}, in {at}"),
                "make the dump without Blueprint types and property values, in the main menu",
            ),
            Self::Unsupported(what) => TypedFailure::new(
                "JmapUnsupported",
                format!("{what} is not supported, in {at}"),
                "make the dump with UE4SS 4.0.0",
            ),
        }
    }
}

type Found<T> = Result<T, Refused>;

// Reading JSON.

type Map<'a> = BTreeMap<Cow<'a, str>, Json<'a>>;

/// Unlike [`Value`], this refuses names that are there twice and borrows from the file.
enum Json<'a> {
    Null,
    Bool,
    Integer(i128),
    /// A number that is not an integer. The graph needs none.
    Float,
    Text(Cow<'a, str>),
    List(Vec<Json<'a>>),
    Map(Map<'a>),
    /// An object that was checked but not kept, with how many fields it has.
    Skipped(usize),
}

/// What is known of where a value is.
#[derive(Clone, Copy, PartialEq)]
enum Level {
    Root,
    Objects,
    Object,
    Other,
}

#[derive(Default)]
struct Limits {
    values: Cell<usize>,
    refused: RefCell<Option<Refused>>,
}

impl Limits {
    fn refuse<E: de::Error>(&self, why: Refused) -> E {
        *self.refused.borrow_mut() = Some(why);
        E::custom("refused")
    }

    fn check_text<E: de::Error>(&self, text: &str) -> Result<(), E> {
        if text.len() > MAX_STRING_BYTES {
            return Err(self.refuse(Refused::TooLarge("bytes in a text", MAX_STRING_BYTES)));
        }
        Ok(())
    }
}

fn read<'a>(bytes: &'a [u8], at: &mut Place) -> Found<Map<'a>> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(Refused::TooLarge("bytes", MAX_FILE_BYTES));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Refused::Malformed("it is not UTF-8"))?;
    let limits = Limits::default();
    let mut from = serde_json::Deserializer::from_str(text);
    let seed = Seed {
        limits: &limits,
        depth: 0,
        level: Level::Root,
        keep: true,
    };
    let found = seed
        .deserialize(&mut from)
        .and_then(|found| from.end().map(|()| found));
    match found {
        Ok(Json::Map(root)) => Ok(root),
        Ok(_) => Err(Refused::Malformed("it is not a JSON object")),
        Err(error) => {
            *at = Place("line", error.line());
            let refused = limits.refused.take();
            Err(refused.unwrap_or(Refused::Malformed("it is not JSON or ends too early")))
        }
    }
}

#[derive(Clone, Copy)]
struct Seed<'s> {
    limits: &'s Limits,
    depth: usize,
    level: Level,
    /// Whether the value is used. If not, it is only checked.
    keep: bool,
}

impl Seed<'_> {
    fn inside<E: de::Error>(self) -> Result<Self, E> {
        if self.depth == MAX_DEPTH {
            let why = Refused::TooLarge("values inside each other", MAX_DEPTH);
            return Err(self.limits.refuse(why));
        }
        Ok(Self {
            depth: self.depth + 1,
            level: Level::Other,
            ..self
        })
    }

    fn field(self, name: &str) -> Self {
        let level = match self.level {
            Level::Root if name == "objects" => Level::Objects,
            Level::Objects => Level::Object,
            _ => Level::Other,
        };
        let is_used = self.level != Level::Object || name != "property_values";
        Self {
            level,
            keep: self.keep && is_used,
            ..self
        }
    }
}

impl<'de> DeserializeSeed<'de> for Seed<'_> {
    type Value = Json<'de>;

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> Result<Json<'de>, D::Error> {
        let count = self.limits.values.get() + 1;
        if count > MAX_VALUES {
            let why = Refused::TooLarge("JSON values", MAX_VALUES);
            return Err(self.limits.refuse(why));
        }
        self.limits.values.set(count);
        from.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Seed<'_> {
    type Value = Json<'de>;

    fn expecting(&self, out: &mut fmt::Formatter) -> fmt::Result {
        out.write_str("JSON")
    }

    fn visit_unit<E>(self) -> Result<Json<'de>, E> {
        Ok(Json::Null)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Json<'de>, E> {
        Ok(Json::Bool)
    }

    fn visit_u64<E>(self, value: u64) -> Result<Json<'de>, E> {
        Ok(Json::Integer(value.into()))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Json<'de>, E> {
        Ok(Json::Integer(value.into()))
    }

    fn visit_f64<E>(self, _: f64) -> Result<Json<'de>, E> {
        Ok(Json::Float)
    }

    fn visit_borrowed_str<E: de::Error>(self, text: &'de str) -> Result<Json<'de>, E> {
        Key(self.limits).visit_borrowed_str(text).map(Json::Text)
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Json<'de>, E> {
        if !self.keep {
            return self.limits.check_text(text).map(|()| Json::Null);
        }
        Key(self.limits).visit_str(text).map(Json::Text)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut from: A) -> Result<Json<'de>, A::Error> {
        let seed = self.inside()?;
        let mut out = Vec::new();
        while let Some(value) = from.next_element_seed(seed)? {
            if self.keep {
                out.push(value);
            }
        }
        Ok(Json::List(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut from: A) -> Result<Json<'de>, A::Error> {
        let inside = self.inside()?;
        let mut out = Map::new();
        while let Some(name) = from.next_key_seed(Key(self.limits))? {
            if out.contains_key(&name) {
                let why = Refused::Contradiction("a name is there twice in one object");
                return Err(self.limits.refuse(why));
            }
            let Seed { level, keep, .. } = self.field(&name);
            let value = from.next_value_seed(Seed {
                level,
                keep,
                ..inside
            })?;
            out.insert(name, value);
        }
        Ok(if self.keep {
            Json::Map(out)
        } else {
            Json::Skipped(out.len())
        })
    }
}

/// Reads a text, without a copy if the file has it as it is.
struct Key<'s>(&'s Limits);

impl<'de> DeserializeSeed<'de> for Key<'_> {
    type Value = Cow<'de, str>;

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> Result<Self::Value, D::Error> {
        from.deserialize_str(self)
    }
}

impl<'de> Visitor<'de> for Key<'_> {
    type Value = Cow<'de, str>;

    fn expecting(&self, out: &mut fmt::Formatter) -> fmt::Result {
        out.write_str("a text")
    }

    fn visit_borrowed_str<E: de::Error>(self, text: &'de str) -> Result<Self::Value, E> {
        self.0.check_text(text)?;
        Ok(Cow::Borrowed(text))
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Self::Value, E> {
        self.0.check_text(text)?;
        Ok(Cow::Owned(text.into()))
    }
}

// Reading fields.

fn list<'t, 'a>(map: &'t Map<'a>, name: &'static str) -> Found<&'t [Json<'a>]> {
    match map.get(name) {
        Some(Json::List(list)) => Ok(list),
        _ => Err(Refused::Field(name)),
    }
}

fn object<'t, 'a>(map: &'t Map<'a>, name: &'static str) -> Found<&'t Map<'a>> {
    match map.get(name) {
        Some(Json::Map(map)) => Ok(map),
        _ => Err(Refused::Field(name)),
    }
}

/// A text of any length up to that of all texts.
fn text<'t>(map: &'t Map, name: &'static str) -> Found<&'t str> {
    match map.get(name) {
        Some(Json::Text(text)) => Ok(text),
        _ => Err(Refused::Field(name)),
    }
}

/// Fails if the registry does not take the text.
fn short(text: &str) -> Found<&str> {
    if text.len() > MAX_NAME_BYTES {
        return Err(Refused::TooLarge("bytes in a name", MAX_NAME_BYTES));
    }
    if text.contains(char::is_control) {
        return Err(Refused::Malformed("a name has control characters"));
    }
    Ok(text)
}

fn checked_name(text: &str) -> Found<&str> {
    if text.trim().is_empty() {
        return Err(Refused::Malformed("a name is empty"));
    }
    short(text)
}

fn name<'t>(map: &'t Map, field: &'static str) -> Found<&'t str> {
    checked_name(text(map, field)?)
}

/// A name or null. Some writers leave out what is null.
fn optional_name<'t>(map: &'t Map, field: &'static str) -> Found<Option<&'t str>> {
    match map.get(field) {
        None | Some(Json::Null) => Ok(None),
        _ => name(map, field).map(Some),
    }
}

/// A size, offset, or count, which the engine has as a signed number of 32 bits.
fn number(map: &Map, name: &'static str) -> Found<u32> {
    match map.get(name) {
        Some(Json::Integer(number)) => i32::try_from(*number)
            .ok()
            .and_then(|number| u32::try_from(number).ok())
            .ok_or(Refused::Field(name)),
        _ => Err(Refused::Field(name)),
    }
}

fn byte(map: &Map, name: &'static str) -> Found<u8> {
    u8::try_from(number(map, name)?).map_err(|_| Refused::Field(name))
}

/// Flags as `A | B | 0x8`, or an empty text.
fn flags<'t>(map: &'t Map, name: &'static str) -> Found<&'t str> {
    let flags = short(text(map, name)?)?;
    let is_flag = |flag: &str| {
        !flag.is_empty() && flag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    };
    if !flags.is_empty() && !flags.split('|').all(|flag| is_flag(flag.trim())) {
        return Err(Refused::Field(name));
    }
    Ok(flags)
}

/// An address as UE4SS writes it, or in one of the other ways that the format allows.
fn address_text(text: &str) -> Option<u64> {
    let (digits, radix) = match text.strip_prefix("0x") {
        Some(digits) => (digits, 16),
        None => (text, 10),
    };
    // A sign would be read as a part of the number.
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(digits, radix).ok()
}

fn as_address(value: &Json) -> Option<u64> {
    match value {
        Json::Text(text) => address_text(text),
        Json::Integer(number) => u64::try_from(*number).ok(),
        _ => None,
    }
}

fn address(map: &Map, name: &'static str) -> Found<u64> {
    map.get(name)
        .and_then(as_address)
        .ok_or(Refused::Field(name))
}

fn optional_address(map: &Map, name: &'static str) -> Found<Option<u64>> {
    match map.get(name) {
        None | Some(Json::Null) => Ok(None),
        _ => address(map, name).map(Some),
    }
}

// The contents.

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Object,
    Package,
    Enum,
    ScriptStruct,
    Class,
    Function,
}

impl Kind {
    fn of(name: &str) -> Option<Self> {
        Some(match name {
            "Object" => Self::Object,
            "Package" => Self::Package,
            "Enum" => Self::Enum,
            "ScriptStruct" => Self::ScriptStruct,
            "Class" => Self::Class,
            "Function" => Self::Function,
            _ => return None,
        })
    }

    fn class(self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::Package => "package",
            Self::Enum => "enum",
            Self::ScriptStruct => "struct",
            Self::Class => "class",
            Self::Function => "function",
        }
    }

    fn is_struct(self) -> bool {
        matches!(self, Self::ScriptStruct | Self::Class | Self::Function)
    }
}

struct Item<'t, 'a> {
    path: &'t str,
    key: String,
    kind: Kind,
    fields: &'t Map<'a>,
    outer: Option<&'t str>,
    parent: Option<&'t str>,
}

#[derive(Default)]
struct Items<'t, 'a> {
    all: Vec<Item<'t, 'a>>,
    by_path: HashMap<&'t str, usize>,
}

impl<'t, 'a> Items<'t, 'a> {
    fn find(&self, path: &str) -> Option<&Item<'t, 'a>> {
        self.by_path.get(path).map(|&at| &self.all[at])
    }

    fn read(objects: &'t Map<'a>, at: &mut Place) -> Found<Self> {
        let mut out = Self::default();
        let mut addresses = HashSet::new();
        for (number, (path, fields)) in (1..).zip(objects) {
            *at = Place("object", number);
            let path = checked_name(path)?;
            let Json::Map(fields) = fields else {
                return Err(Refused::Malformed("it is not a JSON object"));
            };
            let kind = Kind::of(text(fields, "type")?)
                .ok_or(Refused::Unsupported("this type of object"))?;
            let address = address(fields, "address")?;
            if address != 0 && !addresses.insert(address) {
                return Err(Refused::Contradiction(
                    "another object has the same address",
                ));
            }
            let outer = optional_name(fields, "outer")?;
            if outer.is_some_and(|outer| !is_inside(path, outer)) {
                return Err(Refused::Contradiction(
                    "the path does not begin with that of the outer",
                ));
            }
            let parent = match kind.is_struct() {
                true => optional_name(fields, "super_struct")?,
                false => None,
            };
            out.by_path.insert(path, out.all.len());
            out.all.push(Item {
                path,
                key: format!("object:{}", escaped(path)),
                kind,
                fields,
                outer,
                parent,
            });
        }
        for (number, item) in (1..).zip(&out.all) {
            *at = Place("object", number);
            for child in list(item.fields, "children")? {
                let Json::Text(child) = child else {
                    return Err(Refused::Field("children"));
                };
                let found = out.find(child);
                if found.is_some_and(|child| child.outer != Some(item.path)) {
                    return Err(Refused::Contradiction("a child has another outer"));
                }
            }
            let parent = item.parent.and_then(|parent| out.find(parent));
            if parent.is_some_and(|parent| parent.kind != item.kind) {
                return Err(Refused::Contradiction("the base is not of the same kind"));
            }
        }
        Ok(out)
    }
}

/// Whether a path is that of something directly in `outer`. A name can have dots itself.
pub(crate) fn is_inside(path: &str, outer: &str) -> bool {
    path.strip_prefix(outer)
        .is_some_and(|rest| rest.len() > 1 && rest.starts_with(['.', ':']))
}

fn last_name<'t>(path: &'t str, outer: Option<&str>) -> &'t str {
    outer.map_or(path, |outer| &path[outer.len() + 1..])
}

/// The fields of a kind of property: those with properties, and those with paths.
fn shape(ty: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    Some(match ty {
        "StructProperty" => (&[], &["struct"]),
        "MulticastInlineDelegateProperty"
        | "MulticastSparseDelegateProperty"
        | "MulticastDelegateProperty"
        | "DelegateProperty" => (&[], &["signature_function"]),
        "ArrayProperty" | "OptionalProperty" => (&["inner"], &[]),
        "EnumProperty" => (&["container"], &["enum"]),
        "ByteProperty" => (&[], &["enum"]),
        "MapProperty" => (&["key_prop", "value_prop"], &[]),
        "SetProperty" => (&["key_prop"], &[]),
        "ObjectProperty" | "WeakObjectProperty" | "SoftObjectProperty" | "LazyObjectProperty" => {
            (&[], &["property_class"])
        }
        "ClassProperty" | "SoftClassProperty" => (&[], &["property_class", "meta_class"]),
        "InterfaceProperty" => (&[], &["interface_class"]),
        "BoolProperty" | "StrProperty" | "NameProperty" | "TextProperty" | "FloatProperty"
        | "DoubleProperty" | "UInt16Property" | "UInt32Property" | "UInt64Property"
        | "Int8Property" | "Int16Property" | "IntProperty" | "Int64Property"
        | "FieldPathProperty" | "FUtf8StrProperty" | "AnsiStrProperty" => (&[], &[]),
        _ => return None,
    })
}

/// A property, with what those inside of it say.
struct Property<'t> {
    name: &'t str,
    address: u64,
    offset: u32,
    size: u32,
    array_dim: u32,
    flags: &'t str,
    /// Such as `ArrayProperty<ObjectProperty</Script/Engine.Actor>>`.
    ty: String,
    /// The paths in the type.
    references: Vec<&'t str>,
}

impl<'t> Property<'t> {
    fn read(fields: &'t Map) -> Found<Self> {
        let ty = text(fields, "type")?;
        let (inner, paths) = shape(ty).ok_or(Refused::Unsupported("this type of property"))?;
        let mut out = Self {
            name: name(fields, "name")?,
            address: address(fields, "address")?,
            offset: number(fields, "offset")?,
            size: number(fields, "size")?,
            array_dim: number(fields, "array_dim")?,
            flags: flags(fields, "flags")?,
            ty: ty.into(),
            references: Vec::new(),
        };
        let mut parts = Vec::new();
        for field in inner {
            let one = Property::read(object(fields, field)?)?;
            out.references.extend(one.references);
            parts.push(one.ty);
        }
        for field in paths {
            // UE4SS writes `None` where the format has no null.
            let path = optional_name(fields, field)?.filter(|path| *path != "None");
            out.references.extend(path);
            parts.extend(path.map(String::from));
        }
        if !parts.is_empty() {
            out.ty = format!("{ty}<{}>", parts.join(", "));
        }
        Ok(out)
    }
}

// Making the graph.

/// What the image base makes of an address.
enum Located {
    Rva(u64),
    BaseUnknown,
    Outside,
    Missing,
}

impl Located {
    fn of(address: u64, base: Option<u64>) -> Self {
        match (address, base) {
            (0, _) => Self::Missing,
            (_, None) => Self::BaseUnknown,
            // The base itself is the header of the image, and nothing that the file names.
            (address, Some(base)) => match address.checked_sub(base) {
                Some(rva @ 1..MAX_IMAGE_BYTES) => Self::Rva(rva),
                _ => Self::Outside,
            },
        }
    }
}

#[derive(Default)]
struct Builder {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    diagnostics: Diagnostics<Code>,
    key_bytes: usize,
    /// How many things the document contains so far.
    contained: usize,
    base: Option<u64>,
}

impl Builder {
    fn use_key(&mut self, size: usize) -> Found<()> {
        self.key_bytes += size;
        if self.key_bytes > MAX_KEY_BYTES {
            return Err(Refused::TooLarge("bytes of keys", MAX_KEY_BYTES));
        }
        Ok(())
    }

    /// Adds a node without the properties that are null.
    fn node(&mut self, key: &str, class: &str, name: &str, properties: Value) -> Found<()> {
        let Value::Object(properties) = properties else {
            unreachable!("properties are written as objects");
        };
        if self.nodes.len() == registry::MAX_NODES {
            return Err(Refused::TooLarge(
                "objects, properties, and values",
                registry::MAX_NODES,
            ));
        }
        if key.len() > MAX_NAME_BYTES {
            return Err(Refused::TooLarge("bytes in a path", MAX_NAME_BYTES));
        }
        self.use_key(key.len())?;
        self.nodes.push(Node {
            key: key.into(),
            class: class.into(),
            name: name.into(),
            transforms: Vec::new(),
            properties: properties
                .into_iter()
                .filter(|(_, value)| !value.is_null())
                .collect(),
        });
        Ok(())
    }

    fn edge(&mut self, from: &str, kind: &str, to: &str, ordinal: usize) -> Found<()> {
        if self.edges.len() == registry::MAX_EDGES {
            return Err(Refused::TooLarge("references", registry::MAX_EDGES));
        }
        self.use_key(from.len() + to.len())?;
        self.edges.push(Edge {
            from: from.into(),
            kind: kind.into(),
            to: to.into(),
            ordinal: u32::try_from(ordinal).unwrap_or(u32::MAX),
        });
        Ok(())
    }

    /// Says that the document contains a node.
    fn top(&mut self, key: &str) -> Found<()> {
        self.contained += 1;
        self.edge(DOCUMENT_KEY, "contains", key, self.contained - 1)
    }

    /// Gives the tool and module that the file names.
    fn file(
        &mut self,
        root: &Map,
        file_bytes: usize,
        at: &mut Place,
    ) -> Found<(Option<String>, Option<String>)> {
        self.base = optional_address(root, "image_base_address")?.filter(|base| *base != 0);
        if self.base.is_some_and(|base| base % PAGE_BYTES != 0) {
            return Err(Refused::Field("image_base_address"));
        }
        let objects = object(root, "objects")?;
        let slots = object(root, "vtables")?;
        let mut properties = json!({
            "file_bytes": file_bytes,
            "image_base": self.base.map(hex),
            "image_base_status": if self.base.is_some() { "known" } else { "base_unknown" },
            "object_count": objects.len(),
            "vtable_count": slots.len(),
        });
        *at = Place("the metadata", 0);
        let (tool, source) = metadata(root, &mut properties)?;
        self.node(DOCUMENT_KEY, "jmap_document", "", properties)?;
        self.diagnostics.add(
            Code::NoBinaryIdentity,
            DOCUMENT_KEY.into(),
            "the file does not have the hash of the module, so only the importer names it",
        );
        if self.base.is_none() {
            self.diagnostics.add(
                Code::BaseUnknown,
                DOCUMENT_KEY.into(),
                "the file has no image base, so its addresses have no RVA",
            );
        }

        let items = Items::read(objects, at)?;
        let mut vtables = vtables(slots, at)?;
        let bases: Vec<Option<usize>> = items
            .all
            .iter()
            .map(|one| one.parent.and_then(|p| items.by_path.get(p).copied()))
            .collect();
        let is_cyclic = cyclic(&bases);
        let mut addresses = HashSet::new();
        let mut with_values = 0;
        for (order, item) in items.all.iter().enumerate() {
            *at = Place("object", order + 1);
            with_values += usize::from(has_values(item.fields)?);
            self.item(
                item,
                order,
                &items,
                is_cyclic[order],
                &mut vtables,
                &mut addresses,
            )?;
        }
        *at = Place("the vtables", 0);
        for (&address, &slots) in &vtables {
            let key = self.vtable_key(address);
            let properties = self.located(&key, address, json!({ "slot_count": slots }));
            self.node(&key, "vtable", "", properties)?;
            self.top(&key)?;
        }
        *at = Place("the engine offsets", 0);
        self.engine_offsets(root)?;
        for (code, count, what) in [
            (Code::ValuesOmitted, with_values, "objects have values"),
            (Code::SlotsOmitted, slots.len(), "vtables have slots"),
        ] {
            if count > 0 {
                let message = format!("{count} {what} that are not in the graph");
                self.diagnostics.add(code, DOCUMENT_KEY.into(), message);
            }
        }
        // Another tool can name a memory dump or a process here.
        let module = source.filter(|source| {
            let source = source.to_ascii_lowercase();
            source.ends_with(".exe") || source.ends_with(".dll")
        });
        Ok((tool, module))
    }

    fn vtable_key(&self, address: u64) -> String {
        match Located::of(address, self.base) {
            Located::Rva(rva) => format!("vtable:rva:{}", hex(rva)),
            _ => format!("vtable:address:{}", hex(address)),
        }
    }

    /// Adds where something is to its properties.
    fn located(&mut self, key: &str, address: u64, mut properties: Value) -> Value {
        let status = match Located::of(address, self.base) {
            Located::Rva(rva) => {
                properties["rva"] = json!(rva);
                "image_relative"
            }
            Located::Missing => {
                self.diagnostics
                    .add(Code::MissingAddress, key.into(), "its address is 0");
                "missing"
            }
            // The document says this once for all.
            Located::BaseUnknown => {
                properties["address"] = json!(hex(address));
                "base_unknown"
            }
            Located::Outside => {
                properties["address"] = json!(hex(address));
                self.diagnostics.add(
                    Code::OutsideImage,
                    key.into(),
                    "its address is not in the image, such as when it is hooked",
                );
                "outside_image"
            }
        };
        properties["address_status"] = json!(status);
        properties
    }

    fn item(
        &mut self,
        item: &Item,
        order: usize,
        items: &Items,
        is_cyclic: bool,
        vtables: &mut BTreeMap<u64, Option<usize>>,
        addresses: &mut HashSet<u64>,
    ) -> Found<()> {
        let Item {
            key, kind, fields, ..
        } = item;
        address(fields, "vtable")?;
        let class = name(fields, "class")?;
        let mut properties = json!({
            "path": item.path,
            "object_flags": flags(fields, "object_flags")?,
            "outer": item.outer,
            "object_class": class,
        });
        if kind.is_struct() {
            let script = text(fields, "script")?;
            let script = BASE64_STANDARD
                .decode(script)
                .map_err(|_| Refused::Field("script"))?;
            properties["size"] = json!(number(fields, "properties_size")?);
            properties["alignment"] = json!(number(fields, "min_alignment")?);
            properties["script_bytes"] = json!((!script.is_empty()).then_some(script.len()));
            self.parent(item, is_cyclic, items, &mut properties)?;
        }
        match kind {
            Kind::Object | Kind::Package => {}
            Kind::ScriptStruct => {
                properties["struct_flags"] = json!(flags(fields, "struct_flags")?);
            }
            Kind::Class => {
                properties["class_flags"] = json!(flags(fields, "class_flags")?);
                flags(fields, "class_cast_flags")?;
                self.class(item, items, vtables)?;
            }
            Kind::Function => {
                let flags = flags(fields, "function_flags")?;
                let is_native = flags
                    .split('|')
                    .any(|flag| matches!(flag.trim(), "FUNC_Native" | "FUNC_AllFlags"));
                properties["function_flags"] = json!(flags);
                properties["role"] = json!(if is_native { "exec_thunk" } else { "script_vm" });
                properties = self.located(key, address(fields, "func")?, properties);
            }
            Kind::Enum => {
                let cpp_type = short(text(fields, "cpp_type")?)?;
                properties["cpp_type"] = json!((!cpp_type.is_empty()).then_some(cpp_type));
                properties["cpp_form"] = json!(name(fields, "cpp_form")?);
                if !matches!(fields.get("enum_flags"), None | Some(Json::Null)) {
                    properties["enum_flags"] = json!(flags(fields, "enum_flags")?);
                }
            }
        }
        self.node(
            key,
            kind.class(),
            last_name(item.path, item.outer),
            properties,
        )?;

        match item.outer.map(|outer| items.find(outer)) {
            Some(Some(outer)) => self.edge(&outer.key, "contains", key, order)?,
            outer => {
                self.top(key)?;
                if outer.is_some() {
                    self.diagnostics.add(
                        Code::UnresolvedOuter,
                        key.clone(),
                        "the file does not have its outer",
                    );
                }
            }
        }
        self.link(key, "instance_of", class, 0, items, Code::UnresolvedClass)?;
        if kind.is_struct() {
            self.properties(item, items, addresses)?;
        }
        if *kind == Kind::Enum {
            self.values(item)?;
        }
        Ok(())
    }

    /// Adds an edge to what has the path, or says that the file does not have it.
    fn link(
        &mut self,
        key: &str,
        kind: &str,
        path: &str,
        ordinal: usize,
        items: &Items,
        code: Code,
    ) -> Found<()> {
        if let Some(found) = items.find(path) {
            return self.edge(key, kind, &found.key, ordinal);
        }
        let message = format!("the file does not have what it names as `{kind}`");
        self.diagnostics.add(code, key.into(), message);
        Ok(())
    }

    fn parent(
        &mut self,
        item: &Item,
        is_cyclic: bool,
        items: &Items,
        properties: &mut Value,
    ) -> Found<()> {
        let Some(parent) = item.parent else {
            return Ok(());
        };
        properties["parent"] = json!(parent);
        if is_cyclic {
            properties["parent_resolution"] = json!("cyclic");
            self.diagnostics.add(
                Code::CyclicParent,
                item.key.clone(),
                "by the paths in the file, it derives from itself",
            );
            return Ok(());
        }
        let is_found = items.find(parent).is_some();
        properties["parent_resolution"] = json!(if is_found { "exact" } else { "unresolved" });
        let code = Code::UnresolvedParent;
        self.link(&item.key, "inherits", parent, 0, items, code)
    }

    fn class(
        &mut self,
        item: &Item,
        items: &Items,
        vtables: &mut BTreeMap<u64, Option<usize>>,
    ) -> Found<()> {
        let (key, fields) = (&item.key, item.fields);
        let code = Code::UnresolvedReference;
        if let Some(path) = optional_name(fields, "class_default_object")? {
            self.link(key, "default_object", path, 0, items, code)?;
        }
        let vtable = optional_address(fields, "instance_vtable")?;
        if let Some(address) = vtable.filter(|address| *address != 0) {
            vtables.entry(address).or_default();
            let vtable = self.vtable_key(address);
            self.edge(key, "has_vtable", &vtable, 0)?;
        }
        if !fields.contains_key("interfaces") {
            return Ok(());
        }
        for (order, one) in list(fields, "interfaces")?.iter().enumerate() {
            let Json::Map(one) = one else {
                return Err(Refused::Field("interfaces"));
            };
            if let Some(path) = optional_name(one, "class")? {
                self.link(key, "implements", path, order, items, code)?;
            }
        }
        Ok(())
    }

    fn properties(
        &mut self,
        item: &Item,
        items: &Items,
        addresses: &mut HashSet<u64>,
    ) -> Found<()> {
        let owner_size = number(item.fields, "properties_size")?;
        let mut names = HashSet::new();
        let mut is_inside = true;
        for (order, fields) in list(item.fields, "properties")?.iter().enumerate() {
            let Json::Map(fields) = fields else {
                return Err(Refused::Field("properties"));
            };
            let one = Property::read(fields)?;
            if !names.insert(one.name) {
                return Err(Refused::Contradiction("a property is there twice"));
            }
            // Before Unreal 4.25 a property is also an object, so it can have the address of one.
            if one.address != 0 && !addresses.insert(one.address) {
                return Err(Refused::Contradiction(
                    "another property has the same address",
                ));
            }
            let key = format!("{}/property:{}", item.key, escaped(one.name));
            let is_short = one.ty.len() <= MAX_NAME_BYTES;
            let mut properties = json!({
                "type": if is_short { &one.ty } else { text(fields, "type")? },
                "offset": one.offset,
                "size": one.size,
                "array_dim": one.array_dim,
                "flags": one.flags,
            });
            if one.ty == "BoolProperty" {
                for field in ["field_size", "byte_offset", "byte_mask", "field_mask"] {
                    properties[field] = json!(byte(fields, field)?);
                }
            }
            self.node(&key, "property", one.name, properties)?;
            self.edge(&item.key, "contains", &key, order)?;
            for (order, path) in one.references.iter().enumerate() {
                let code = Code::UnresolvedReference;
                self.link(&key, "references", path, order, items, code)?;
            }
            if !is_short {
                self.diagnostics.add(
                    Code::TypeShortened,
                    key,
                    "its type is too long, so the graph only has the outermost part",
                );
            }
            // None of these is over 31 bits, so this fits.
            let bytes = u128::from(one.size) * u128::from(one.array_dim);
            is_inside &= u128::from(one.offset) + bytes <= u128::from(owner_size);
        }
        if !is_inside {
            self.diagnostics.add(
                Code::IrregularLayout,
                item.key.clone(),
                "a property ends after its owner does",
            );
        }
        Ok(())
    }

    fn values(&mut self, item: &Item) -> Found<()> {
        let mut names = HashSet::new();
        for (order, pair) in list(item.fields, "names")?.iter().enumerate() {
            let pair = match pair {
                Json::List(pair) => &pair[..],
                _ => &[],
            };
            let [Json::Text(name), Json::Integer(value)] = pair else {
                return Err(Refused::Field("names"));
            };
            let name = checked_name(name)?;
            let value = i64::try_from(*value).map_err(|_| Refused::Field("names"))?;
            if !names.insert(name) {
                return Err(Refused::Contradiction("a value is there twice"));
            }
            let key = format!("{}/value:{}", item.key, escaped(name));
            self.node(&key, "enum_value", name, json!({ "value": value }))?;
            self.edge(&item.key, "contains", &key, order)?;
        }
        Ok(())
    }

    fn engine_offsets(&mut self, root: &Map) -> Found<()> {
        if !root.contains_key("engine_offsets") {
            return Ok(());
        }
        for (name, address) in object(root, "engine_offsets")? {
            let name = checked_name(name)?;
            let address = as_address(address).ok_or(Refused::Field("engine_offsets"))?;
            let role = match name {
                "guobject_array" | "gmalloc" | "gnatives" => "data",
                "process_event" | "process_internal" | "fname_to_string" => "native_function",
                _ => "unknown",
            };
            let key = format!("engine:{}", escaped(name));
            let properties = self.located(&key, address, json!({ "role": role }));
            self.node(&key, "engine_address", name, properties)?;
            self.top(&key)?;
        }
        Ok(())
    }
}

pub(crate) fn hex(number: u64) -> String {
    format!("0x{number:x}")
}

fn has_values(fields: &Map) -> Found<bool> {
    match fields.get("property_values") {
        Some(Json::Skipped(count)) => Ok(*count > 0),
        _ => Err(Refused::Field("property_values")),
    }
}

/// Adds what the file says about itself, and gives the tool and the source.
fn metadata(root: &Map, properties: &mut Value) -> Found<(Option<String>, Option<String>)> {
    if matches!(root.get("metadata"), None | Some(Json::Null)) {
        return Ok((None, None));
    }
    let fields = object(root, "metadata")?;
    let (tool, source) = (name(fields, "tool")?, name(fields, "source")?);
    let engine = object(fields, "engine_version")?;
    let (major, minor) = (number(engine, "major")?, number(engine, "minor")?);
    properties["tool"] = json!(tool);
    properties["source"] = json!(source);
    properties["timestamp"] = json!(name(fields, "timestamp")?);
    properties["engine_version"] = json!(format!("{major}.{minor}"));
    properties["build_change_list"] = json!(optional_name(fields, "build_change_list")?);
    Ok((Some(tool.into()), Some(source.into())))
}

/// How many slots each vtable has.
fn vtables(slots: &Map, at: &mut Place) -> Found<BTreeMap<u64, Option<usize>>> {
    let mut out = BTreeMap::new();
    for (number, (address, slots)) in (1..).zip(slots) {
        *at = Place("vtable", number);
        let address = address_text(address)
            .filter(|address| *address != 0)
            .ok_or(Refused::Malformed("its address is damaged"))?;
        let Json::List(slots) = slots else {
            return Err(Refused::Malformed("its slots are not a list"));
        };
        if slots.iter().any(|slot| as_address(slot).is_none()) {
            return Err(Refused::Malformed("the address of a slot is damaged"));
        }
        // The same address can be written in several ways.
        if out.insert(address, Some(slots.len())).is_some() {
            return Err(Refused::Contradiction("a vtable is there twice"));
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Code {
    NoBinaryIdentity,
    BaseUnknown,
    OutsideImage,
    MissingAddress,
    UnresolvedOuter,
    UnresolvedClass,
    UnresolvedParent,
    CyclicParent,
    UnresolvedReference,
    IrregularLayout,
    TypeShortened,
    ValuesOmitted,
    SlotsOmitted,
}

impl DiagnosticCode for Code {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoBinaryIdentity => "no_binary_identity",
            Self::BaseUnknown => "base_unknown",
            Self::OutsideImage => "outside_image",
            Self::MissingAddress => "missing_address",
            Self::UnresolvedOuter => "unresolved_outer",
            Self::UnresolvedClass => "unresolved_class",
            Self::UnresolvedParent => "unresolved_parent",
            Self::CyclicParent => "cyclic_parent",
            Self::UnresolvedReference => "unresolved_reference",
            Self::IrregularLayout => "irregular_layout",
            Self::TypeShortened => "type_shortened",
            Self::ValuesOmitted => "values_omitted",
            Self::SlotsOmitted => "vtable_slots_omitted",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::NoBinaryIdentity
            | Self::TypeShortened
            | Self::ValuesOmitted
            | Self::SlotsOmitted => Severity::Info,
            _ => Severity::Warning,
        }
    }
}
