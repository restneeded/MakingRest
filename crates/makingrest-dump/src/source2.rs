//! Reads the schemas of a Source 2 game (`schemas.json`), as DumpSource2 writes them, into the
//! semantic graph of the artifact registry. Nothing is stored here.
//!
//! The format is that of <https://github.com/ValveResourceFormat/DumpSource2>, read here as of
//! commit 8bd549b (`json_exporter.cpp` and `WriteSchemasJson` in `main.cpp`). The file has no
//! version of its own. Files of older games have no sizes and offsets, so those are optional.
//!
//! # Nodes
//!
//! | class | key | properties |
//! |---|---|---|
//! | `source2_schema` | `schema` | `file_bytes`, `generator`, `revision`, `version_date`, `version_time`, `module_count`, `class_count`, `enum_count`, `has_layout` |
//! | `module` | `module:NAME` | |
//! | `class` | `MODULE/class:NAME` | `module`, `size`, `alignment`, `flags`, `parents`, `metadata` |
//! | `field` | `CLASS/field:NAME` | `type`, `type_category`, `type_size`, `bit_count`, `offset`, `metadata` |
//! | `enum` | `MODULE/enum:NAME` | `module`, `storage`, `size`, `flags`, `metadata` |
//! | `enum_value` | `ENUM/value:NAME` | `value`, `metadata` |
//!
//! Keys are escaped as in [`crate::registry`]. As there, `#2` at the end of one is the second
//! thing of that name, which also has `occurrence`.
//!
//! The file does not tell classes and structs apart, so all are `class`. A module is a project
//! that registers schemas, which is not always a DLL of that name.
//!
//! The file has no sizes of fields. `type_size` is what the type makes of it: the size the file
//! gives for a class, enum, or atomic type, that of a builtin type, and 8 for a pointer, since
//! Source 2 is only dumped as 64-bit. It is left out if any part is not known.
//!
//! An entry of `metadata` has a `name` and a `value`, or `value_omitted` for one that is too long
//! or has parts, such as the defaults of a class. `metadata_omitted` counts entries that did not
//! fit.
//!
//! # Edges
//!
//! `contains` goes from the schema to its modules, from those to their types, and from those to
//! their members. `inherits` goes to each base, with its place among them, and `references` from
//! a field to each class and enum in its type. What is missing or ambiguous has no edge, and a
//! diagnostic.
//!
//! # Left out
//!
//! Convars, commands, entities, and what the file says on networking.

use crate::registry::{DiagnosticCode, Diagnostics, Keys, Projection, escaped};
use makingrest_bindb::registry::{self, Adapter, Edge, Node, Severity};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::fmt;

const SCHEMA_KEY: &str = "schema";

/// The largest file that is read.
pub const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
/// How many values the JSON can have, with those inside of others.
const MAX_VALUES: usize = 4_000_000;
/// How many arrays and objects can be inside each other.
pub const MAX_DEPTH: usize = 64;
/// How long a text can be that is not a name.
const MAX_STRING_BYTES: usize = 1024 * 1024;
const MAX_NAME_BYTES: usize = registry::MAX_TEXT_BYTES;
/// How long the keys of all nodes and edges are together.
const MAX_KEY_BYTES: usize = 256 * 1024 * 1024;
/// How much of the properties of a node its metadata can take.
const MAX_METADATA_BYTES: usize = 8 * 1024;
/// How much of the properties of a class its bases can take.
const MAX_PARENT_BYTES: usize = 4 * 1024;
const MAX_FLAGS: usize = 16;
const MAX_FLAG_BYTES: usize = 64;
const POINTER_BYTES: u64 = 8;
/// How much of a file is looked at to tell what it is.
const DETECT_BYTES: usize = 4096;

/// The parts of the file that are read. The others are only checked to be JSON.
const ROOT_FIELDS: [&str; 6] = [
    "generator",
    "revision",
    "version_date",
    "version_time",
    "classes",
    "enums",
];

/// What a file has.
#[derive(Debug, Clone, PartialEq)]
pub struct Source2File {
    /// Whether it has the offset of any field or base. Those are only right for one binary.
    pub has_layout: bool,
    /// Whether it says that DumpSource2 made it.
    pub is_dumpsource2: bool,
    pub graph: Projection,
}

/// What to name as the adapter of an artifact with this graph. The version changes whenever
/// the same file gives another graph.
pub fn adapter() -> Adapter {
    Adapter {
        name: "source2-schema".into(),
        version: "1".into(),
    }
}

/// Whether the bytes begin as DumpSource2 begins a file, with its own address.
pub fn is_source2(bytes: &[u8]) -> bool {
    let start = &bytes[..bytes.len().min(DETECT_BYTES)];
    let after = |from: &'_ [u8], sign: &[u8]| {
        let rest = from.trim_ascii_start().strip_prefix(sign)?;
        Some(rest.len())
    };
    let mut rest = start;
    for sign in [&b"{"[..], b"\"generator\"", b":", b"\""] {
        let Some(left) = after(rest, sign) else {
            return false;
        };
        rest = &rest[rest.len() - left..];
    }
    let generator = rest.split(|&b| b == b'"').next().unwrap_or_default();
    generator.len() < rest.len() && std::str::from_utf8(generator).is_ok_and(is_dumpsource2)
}

fn is_dumpsource2(generator: &str) -> bool {
    generator.ends_with("/DumpSource2")
}

/// Makes the graph of a file. The same bytes always give the same one. What is damaged,
/// incomplete, or contradicts itself is refused as a whole.
pub fn parse(bytes: &[u8]) -> WbResult<Source2File> {
    let mut at = Place("the file", 0);
    let root = read(bytes, &mut at).map_err(|refused| refused.failure(at))?;
    at = Place("the file", 0);
    let mut out = Builder::default();
    let is_dumpsource2 = out
        .file(&root, bytes.len(), &mut at)
        .map_err(|refused| refused.failure(at))?;
    let graph = Projection {
        nodes: out.nodes,
        edges: out.edges,
        diagnostics: out.diagnostics.finish(),
    };
    registry::check_graph(&graph.nodes, &graph.edges, &graph.diagnostics)?;
    Ok(Source2File {
        has_layout: out.offsets > 0,
        is_dumpsource2,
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
                "Source2SchemaInvalid",
                format!("{why}, in {at}"),
                "pass the whole schemas.json of a DumpSource2 run that did not fail",
            )
        };
        match self {
            Self::Malformed(why) => invalid(why.into()),
            Self::Field(name) => invalid(format!("`{name}` is missing or not as it should be")),
            Self::Contradiction(why) => TypedFailure::new(
                "Source2SchemaContradictory",
                format!("{why}, in {at}"),
                "make the schemas.json again with an unchanged DumpSource2",
            ),
            Self::TooLarge(what, limit) => TypedFailure::new(
                "Source2SchemaTooLarge",
                format!("the file has more {what} than the limit of {limit}, in {at}"),
                "import a schemas.json of fewer modules",
            ),
            Self::Unsupported(what) => TypedFailure::new(
                "Source2SchemaUnsupported",
                format!("{what} is not supported, in {at}"),
                "make the schemas.json with DumpSource2 as of commit 8bd549b",
            ),
        }
    }
}

type Found<T> = Result<T, Refused>;

// Reading JSON.

type Map<'a> = BTreeMap<Cow<'a, str>, Json<'a>>;

/// Unlike [`Value`], this refuses names that are there twice and borrows from the file.
#[derive(PartialEq)]
enum Json<'a> {
    Null,
    Bool(bool),
    Integer(i128),
    Float(f64),
    Text(Cow<'a, str>),
    List(Vec<Json<'a>>),
    Map(Map<'a>),
    /// Something that was checked but not kept.
    Skipped,
}

/// How much of a value is used.
#[derive(Clone, Copy, PartialEq)]
enum Keep {
    All,
    /// It is used if it has no parts.
    Single,
    Nothing,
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
        keep: Keep::All,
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
    keep: Keep,
}

impl Seed<'_> {
    /// For what is in this array or object.
    fn inside<E: de::Error>(self) -> Result<Self, E> {
        if self.depth == MAX_DEPTH {
            let why = Refused::TooLarge("values inside each other", MAX_DEPTH);
            return Err(self.limits.refuse(why));
        }
        Ok(Self {
            depth: self.depth + 1,
            keep: match self.keep {
                Keep::All => Keep::All,
                _ => Keep::Nothing,
            },
            ..self
        })
    }

    /// For a field of an object, where this is for all in it.
    fn field(self, name: &str) -> Self {
        let keep = match (self.keep, self.depth, name) {
            (Keep::All, 1, name) if !ROOT_FIELDS.contains(&name) => Keep::Nothing,
            (Keep::All, _, "network") => Keep::Nothing,
            // That of metadata can be large. That of an enum is only a number.
            (Keep::All, _, "value") => Keep::Single,
            (keep, ..) => keep,
        };
        Self { keep, ..self }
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

    fn visit_bool<E>(self, value: bool) -> Result<Json<'de>, E> {
        Ok(Json::Bool(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Json<'de>, E> {
        Ok(Json::Integer(value.into()))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Json<'de>, E> {
        Ok(Json::Integer(value.into()))
    }

    /// Only metadata can have one.
    fn visit_f64<E>(self, value: f64) -> Result<Json<'de>, E> {
        Ok(Json::Float(value))
    }

    fn visit_borrowed_str<E: de::Error>(self, text: &'de str) -> Result<Json<'de>, E> {
        Key(self.limits).visit_borrowed_str(text).map(Json::Text)
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Json<'de>, E> {
        if self.keep == Keep::Nothing {
            return self.limits.check_text(text).map(|()| Json::Skipped);
        }
        Key(self.limits).visit_str(text).map(Json::Text)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut from: A) -> Result<Json<'de>, A::Error> {
        let inside = self.inside()?;
        let mut out = Vec::new();
        while let Some(value) = from.next_element_seed(inside)? {
            if self.keep == Keep::All {
                out.push(value);
            }
        }
        Ok(match self.keep {
            Keep::All => Json::List(out),
            _ => Json::Skipped,
        })
    }

    fn visit_map<A: MapAccess<'de>>(self, mut from: A) -> Result<Json<'de>, A::Error> {
        let inside = self.inside()?;
        let mut out = Map::new();
        while let Some(name) = from.next_key_seed(Key(self.limits))? {
            if out.contains_key(&name) {
                let why = Refused::Contradiction("a name is there twice in one object");
                return Err(self.limits.refuse(why));
            }
            let value = from.next_value_seed(inside.field(&name))?;
            out.insert(name, value);
        }
        Ok(match self.keep {
            Keep::All => Json::Map(out),
            _ => Json::Skipped,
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

/// The objects in a list. The exporter leaves out lists that are empty.
fn objects<'t, 'a>(map: &'t Map<'a>, name: &'static str) -> Found<Vec<&'t Map<'a>>> {
    let Some(found) = map.get(name) else {
        return Ok(Vec::new());
    };
    let Json::List(list) = found else {
        return Err(Refused::Field(name));
    };
    list.iter()
        .map(|one| match one {
            Json::Map(map) => Ok(map),
            _ => Err(Refused::Field(name)),
        })
        .collect()
}

fn name<'t>(map: &'t Map, field: &'static str) -> Found<&'t str> {
    let Some(Json::Text(text)) = map.get(field) else {
        return Err(Refused::Field(field));
    };
    if text.trim().is_empty() {
        return Err(Refused::Malformed("a name is empty"));
    }
    if text.len() > MAX_NAME_BYTES {
        return Err(Refused::TooLarge("bytes in a name", MAX_NAME_BYTES));
    }
    if text.contains(char::is_control) {
        return Err(Refused::Malformed("a name has control characters"));
    }
    Ok(text)
}

fn optional_name<'t>(map: &'t Map, field: &'static str) -> Found<Option<&'t str>> {
    match map.get(field) {
        None | Some(Json::Null) => Ok(None),
        _ => name(map, field).map(Some),
    }
}

/// A size, offset, or count, which the game has as a signed number of 32 bits.
fn number(map: &Map, name: &'static str) -> Found<Option<u32>> {
    match map.get(name) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Integer(number)) => i32::try_from(*number)
            .ok()
            .and_then(|number| u32::try_from(number).ok())
            .map(Some)
            .ok_or(Refused::Field(name)),
        _ => Err(Refused::Field(name)),
    }
}

fn flags<'t>(map: &'t Map) -> Found<Option<Vec<&'t str>>> {
    let list = match map.get("flags") {
        None => return Ok(None),
        Some(Json::List(list)) => list,
        _ => return Err(Refused::Field("flags")),
    };
    if list.len() > MAX_FLAGS {
        return Err(Refused::TooLarge("flags", MAX_FLAGS));
    }
    let is_flag = |flag: &str| {
        (1..=MAX_FLAG_BYTES).contains(&flag.len())
            && flag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    };
    list.iter()
        .map(|flag| match flag {
            Json::Text(flag) if is_flag(flag) => Ok(&**flag),
            _ => Err(Refused::Field("flags")),
        })
        .collect::<Found<_>>()
        .map(Some)
}

/// The exporter writes numbers as text that JavaScript cannot hold.
fn enum_value(map: &Map) -> Found<i64> {
    let found = match map.get("value") {
        Some(Json::Integer(number)) => i64::try_from(*number).ok(),
        Some(Json::Text(text)) => text.parse().ok(),
        _ => None,
    };
    found.ok_or(Refused::Field("value"))
}

/// The bytes of a type that every build has.
fn builtin_size(name: &str) -> Option<u64> {
    Some(match name {
        "bool" | "char" | "int8" | "uint8" => 1,
        "int16" | "uint16" => 2,
        "int32" | "uint32" | "float32" => 4,
        "int64" | "uint64" | "float64" => 8,
        _ => return None,
    })
}

// The contents.

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Class,
    Enum,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Class => "class",
            Self::Enum => "enum",
        }
    }
}

/// A class or enum.
struct Item<'t, 'a> {
    kind: Kind,
    module: &'t str,
    name: &'t str,
    key: String,
    occurrence: usize,
    fields: &'t Map<'a>,
    size: Option<u32>,
}

enum Resolved {
    Exact(usize),
    Ambiguous,
    Missing,
}

/// The types by what others refer to them with.
#[derive(Default)]
struct Items<'t, 'a> {
    all: Vec<Item<'t, 'a>>,
    by_name: HashMap<(Kind, &'t str, &'t str), Vec<usize>>,
}

impl Items<'_, '_> {
    fn find(&self, kind: Kind, module: Option<&str>, name: &str) -> Resolved {
        let found = module.and_then(|module| self.by_name.get(&(kind, module, name)));
        match found.map_or(&[][..], Vec::as_slice) {
            [] => Resolved::Missing,
            [one] => Resolved::Exact(*one),
            _ => Resolved::Ambiguous,
        }
    }
}

struct TypeRef<'t> {
    kind: Kind,
    module: Option<&'t str>,
    name: &'t str,
}

/// The type of a field, with what is in it.
#[derive(Default)]
struct Type<'t> {
    /// Such as `CUtlVector<CHandle<CBaseEntity>>`, with a `?` for what the file does not know.
    text: String,
    category: Option<&'t str>,
    size: Option<u64>,
    bits: Option<u32>,
    references: Vec<TypeRef<'t>>,
    is_incomplete: bool,
}

impl<'t> Type<'t> {
    fn read(found: Option<&'t Json>, items: &Items) -> Found<Self> {
        let map = match found {
            Some(Json::Map(map)) => map,
            // What the exporter writes for a type that it does not know.
            Some(Json::Null) => {
                return Ok(Self {
                    text: "?".into(),
                    is_incomplete: true,
                    ..Self::default()
                });
            }
            _ => return Err(Refused::Field("type")),
        };
        let category = name(map, "category")?;
        let mut out = Self {
            category: Some(category),
            ..Self::default()
        };
        match category {
            "builtin" => {
                out.text = name(map, "name")?.into();
                out.size = builtin_size(&out.text);
            }
            "ptr" => {
                let inner = out.part(map, "inner", items)?;
                out.text = format!("{}*", inner.0);
                out.size = Some(POINTER_BYTES);
            }
            "fixed_array" => {
                let count = number(map, "count")?.ok_or(Refused::Field("count"))?;
                let (inner, size) = out.part(map, "inner", items)?;
                // The outermost count is written first, as in C.
                let at = inner.find('[').unwrap_or(inner.len());
                let is_array = inner.ends_with(']') && !inner[..at].contains(['<', '*']);
                let at = if is_array { at } else { inner.len() };
                out.text = format!("{}[{count}]{}", &inner[..at], &inner[at..]);
                out.size = size.and_then(|size| size.checked_mul(count.into()));
            }
            "atomic" => {
                out.text = name(map, "name")?.into();
                let mut parts = Vec::new();
                for field in ["inner", "inner2"] {
                    if map.contains_key(field) {
                        parts.push(out.part(map, field, items)?.0);
                    }
                }
                parts.extend(number(map, "count")?.map(|count| count.to_string()));
                if !parts.is_empty() {
                    out.text = format!("{}<{}>", out.text, parts.join(", "));
                }
                out.size = number(map, "size")?.filter(|size| *size > 0).map(u64::from);
            }
            "declared_class" | "declared_enum" => {
                let one = TypeRef {
                    kind: match category {
                        "declared_class" => Kind::Class,
                        _ => Kind::Enum,
                    },
                    module: optional_name(map, "module")?,
                    name: name(map, "name")?,
                };
                out.text = one.name.into();
                if let Resolved::Exact(at) = items.find(one.kind, one.module, one.name) {
                    out.size = items.all[at].size.map(u64::from);
                }
                out.references.push(one);
            }
            "bitfield" => {
                let bits = number(map, "count")?.ok_or(Refused::Field("count"))?;
                out.text = format!("bitfield:{bits}");
                out.bits = Some(bits);
            }
            _ => return Err(Refused::Unsupported("this category of type")),
        }
        Ok(out)
    }

    /// Reads a type inside of this one, and gives its text and size.
    fn part(
        &mut self,
        map: &'t Map,
        field: &'static str,
        items: &Items,
    ) -> Found<(String, Option<u64>)> {
        let found = map.get(field).ok_or(Refused::Field(field))?;
        let part = Self::read(Some(found), items)?;
        self.references.extend(part.references);
        self.is_incomplete |= part.is_incomplete;
        Ok((part.text, part.size))
    }
}

// Making the graph.

#[derive(Default)]
struct Builder {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    diagnostics: Diagnostics<Code>,
    key_bytes: usize,
    offsets: usize,
    missing_offsets: usize,
    omitted_metadata: usize,
    networks: usize,
    unknown_fields: usize,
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
                "types, fields, and values",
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

    /// Gives each its key and how manieth with it this is, and says which are there again and
    /// whether those are the same.
    fn keys(
        &mut self,
        all: impl IntoIterator<Item = (String, impl PartialEq)>,
        duplicate: Code,
        conflicting: Code,
    ) -> Vec<(String, usize)> {
        let mut keys = Keys::default();
        let mut firsts = HashMap::new();
        let mut out = Vec::new();
        for (key, one) in all {
            let taken = keys.take(key.clone());
            match firsts.get_mut(&key) {
                None => {
                    firsts.insert(key, (one, true));
                }
                Some((first, is_same)) => *is_same &= *first == one,
            }
            out.push(taken);
        }
        for (key, count) in keys.repeated() {
            let is_same = firsts.get(&key).is_some_and(|(_, is_same)| *is_same);
            let code = if is_same { duplicate } else { conflicting };
            self.diagnostics.repeated(code, &key, count);
        }
        out
    }

    /// Gives whether the file says that it is from DumpSource2.
    fn file(&mut self, root: &Map, file_bytes: usize, at: &mut Place) -> Found<bool> {
        for field in ["classes", "enums"] {
            if !root.contains_key(field) {
                return Err(Refused::Field(field));
            }
        }
        let generator = optional_name(root, "generator")?;
        let items = self.items(root, at)?;
        *at = Place("the file", 0);
        if items.all.is_empty() {
            return Err(Refused::Malformed("it has no types"));
        }
        let mut modules = BTreeMap::new();
        for item in &items.all {
            let key = format!("module:{}", escaped(item.module));
            modules.entry(item.module).or_insert(key);
        }
        for (order, (module, key)) in modules.iter().enumerate() {
            self.node(key, "module", module, json!({}))?;
            self.edge(SCHEMA_KEY, "contains", key, order)?;
        }
        let parents = self.parents(&items, at)?;
        let mut parents = parents.into_iter();
        let (mut classes, mut enums) = (0, 0);
        for (order, item) in items.all.iter().enumerate() {
            match item.kind {
                Kind::Class => {
                    classes += 1;
                    *at = Place("class", classes);
                    let parents = parents.next().unwrap_or(Value::Null);
                    self.class(item, parents, &items)?;
                }
                Kind::Enum => {
                    enums += 1;
                    *at = Place("enum", enums);
                    self.values(item)?;
                }
            }
            self.edge(&modules[item.module], "contains", &item.key, order)?;
        }
        *at = Place("the file", 0);
        let properties = json!({
            "file_bytes": file_bytes,
            "generator": generator,
            "revision": number(root, "revision")?,
            "version_date": optional_name(root, "version_date")?,
            "version_time": optional_name(root, "version_time")?,
            "module_count": modules.len(),
            "class_count": classes,
            "enum_count": enums,
            "has_layout": self.offsets > 0,
        });
        self.node(SCHEMA_KEY, "source2_schema", "", properties)?;
        self.summary(root, modules.len());
        Ok(generator.is_some_and(is_dumpsource2))
    }

    /// Says once what is true of the file as a whole.
    fn summary(&mut self, root: &Map, modules: usize) {
        let sections = root
            .keys()
            .filter(|name| !ROOT_FIELDS.contains(&&***name))
            .count();
        let mut add = |code, message: String| {
            self.diagnostics.add(code, SCHEMA_KEY.into(), message);
        };
        add(
            Code::NoBinaryIdentity,
            format!(
                "the file is of {modules} modules and has the hash of none, so only the importer names one"
            ),
        );
        if self.offsets == 0 {
            add(
                Code::NoLayout,
                "the file has no offsets, so it only has names and types".into(),
            );
        } else if self.missing_offsets > 0 {
            let count = self.missing_offsets;
            add(
                Code::MissingOffset,
                format!("{count} fields have no offset, though others have one"),
            );
        }
        for (code, count, what) in [
            (
                Code::MetadataOmitted,
                self.omitted_metadata,
                "values of metadata are too long or have parts, and are not in the graph",
            ),
            (
                Code::NetworkOmitted,
                self.networks,
                "classes and fields have network settings that are not in the graph",
            ),
            (
                Code::SectionsOmitted,
                sections,
                "other parts of the file, such as convars, are not in the graph",
            ),
            (
                Code::UnknownFields,
                self.unknown_fields,
                "fields of the JSON are not known, and are not in the graph",
            ),
        ] {
            if count > 0 {
                add(code, format!("{count} {what}"));
            }
        }
    }

    fn items<'t, 'a>(&mut self, root: &'t Map<'a>, at: &mut Place) -> Found<Items<'t, 'a>> {
        let mut out = Items::default();
        for (kind, field) in [(Kind::Class, "classes"), (Kind::Enum, "enums")] {
            for (number_of, fields) in (1..).zip(objects(root, field)?) {
                *at = Place(kind.as_str(), number_of);
                let (module, name) = (name(fields, "module")?, name(fields, "name")?);
                let size = match kind {
                    Kind::Class => number(fields, "size")?,
                    Kind::Enum => storage(fields)?.map(|(_, size)| size),
                };
                let (module_key, name_key) = (escaped(module), escaped(name));
                let key = format!("module:{module_key}/{}:{name_key}", kind.as_str());
                let same = out.by_name.entry((kind, module, name)).or_default();
                same.push(out.all.len());
                out.all.push(Item {
                    kind,
                    module,
                    name,
                    key,
                    occurrence: 1,
                    fields,
                    size,
                });
            }
        }
        let all = out.all.iter().map(|item| (item.key.clone(), item.fields));
        let keys = self.keys(all, Code::DuplicateType, Code::ConflictingType);
        for (item, (key, occurrence)) in out.all.iter_mut().zip(keys) {
            (item.key, item.occurrence) = (key, occurrence);
        }
        Ok(out)
    }

    /// Adds the edges to the bases, and gives the property with them for each class.
    fn parents(&mut self, items: &Items, at: &mut Place) -> Found<Vec<Value>> {
        let mut out = Vec::new();
        let mut children = vec![Vec::new(); items.all.len()];
        let mut waiting = vec![0usize; items.all.len()];
        for (order, item) in items.all.iter().enumerate() {
            if item.kind != Kind::Class {
                continue;
            }
            *at = Place("class", order + 1);
            let mut listed = Vec::new();
            for (ordinal, fields) in objects(item.fields, "parents")?.into_iter().enumerate() {
                self.check_fields(fields, &["name", "module", "offset"]);
                let (name, module) = (name(fields, "name")?, optional_name(fields, "module")?);
                let offset = number(fields, "offset")?;
                self.offsets += usize::from(offset.is_some());
                let found = items.find(Kind::Class, module, name);
                let resolution = match found {
                    Resolved::Exact(base) => {
                        self.edge(&item.key, "inherits", &items.all[base].key, ordinal)?;
                        children[base].push(order);
                        waiting[order] += 1;
                        "exact"
                    }
                    Resolved::Ambiguous => {
                        self.diagnostics.add(
                            Code::AmbiguousParent,
                            item.key.clone(),
                            format!("the file has several of its base {}", ordinal + 1),
                        );
                        "ambiguous"
                    }
                    Resolved::Missing => {
                        self.diagnostics.add(
                            Code::UnresolvedParent,
                            item.key.clone(),
                            format!("the file does not have its base {}", ordinal + 1),
                        );
                        "unresolved"
                    }
                };
                if let (Some(offset), Some(size)) = (offset, item.size)
                    && offset > size
                {
                    self.irregular(&item.key, "a base begins after the class ends");
                }
                let mut one = json!({ "name": name, "resolution": resolution });
                if let Some(module) = module {
                    one["module"] = json!(module);
                }
                if let Some(offset) = offset {
                    one["offset"] = json!(offset);
                }
                listed.push(one);
            }
            let listed = match listed.is_empty() {
                true => Value::Null,
                false => Value::Array(listed),
            };
            if listed.to_string().len() > MAX_PARENT_BYTES {
                return Err(Refused::TooLarge("bytes of bases", MAX_PARENT_BYTES));
            }
            out.push(listed);
        }
        // Takes away what has no base left until nothing changes. What stays is in a cycle, or
        // derives from one.
        let mut ready: Vec<usize> = (0..waiting.len()).filter(|&at| waiting[at] == 0).collect();
        let mut done = 0;
        while let Some(base) = ready.pop() {
            done += 1;
            for &child in &children[base] {
                waiting[child] -= 1;
                if waiting[child] == 0 {
                    ready.push(child);
                }
            }
        }
        if done < waiting.len() {
            *at = Place("the classes", 0);
            return Err(Refused::Contradiction("a class derives from itself"));
        }
        Ok(out)
    }

    fn class(&mut self, item: &Item, parents: Value, items: &Items) -> Found<()> {
        let Item { key, fields, .. } = item;
        self.check_fields(
            fields,
            &[
                "name",
                "module",
                "size",
                "alignment",
                "flags",
                "metadata",
                "parents",
                "fields",
                "network",
            ],
        );
        let alignment = number(fields, "alignment")?;
        if alignment.is_some_and(|alignment| alignment > u8::MAX.into()) {
            return Err(Refused::Field("alignment"));
        }
        let mut properties = json!({
            "module": item.module,
            "size": item.size,
            "alignment": alignment,
            "flags": flags(fields)?,
            "parents": parents,
            "occurrence": again(item.occurrence),
        });
        self.metadata(fields, &mut properties)?;
        self.node(key, "class", item.name, properties)?;

        let list = objects(fields, "fields")?;
        let mut named = Vec::with_capacity(list.len());
        for &fields in &list {
            let name = escaped(name(fields, "name")?);
            named.push((format!("{key}/field:{name}"), fields));
        }
        let keys = self.keys(named, Code::DuplicateField, Code::ConflictingField);
        let mut is_inside = true;
        for (order, (fields, (key, occurrence))) in list.into_iter().zip(keys).enumerate() {
            let end = self.field(&key, occurrence, fields, items)?;
            is_inside &= match (end, item.size) {
                (Some(end), Some(size)) => end <= size.into(),
                _ => true,
            };
            self.edge(&item.key, "contains", &key, order)?;
        }
        if !is_inside {
            self.irregular(key, "a field ends after the class does");
        }
        Ok(())
    }

    /// Gives where the field ends, or begins if its size is not known.
    fn field(
        &mut self,
        key: &str,
        occurrence: usize,
        fields: &Map,
        items: &Items,
    ) -> Found<Option<u64>> {
        self.check_fields(fields, &["name", "offset", "type", "metadata", "network"]);
        let ty = Type::read(fields.get("type"), items)?;
        let offset = number(fields, "offset")?;
        match offset {
            Some(_) => self.offsets += 1,
            None => self.missing_offsets += 1,
        }
        let is_short = ty.text.len() <= MAX_NAME_BYTES;
        let mut properties = json!({
            "type": is_short.then_some(&ty.text),
            "type_category": ty.category,
            "type_size": ty.size,
            "bit_count": ty.bits,
            "offset": offset,
            "occurrence": again(occurrence),
        });
        self.metadata(fields, &mut properties)?;
        self.node(key, "field", name(fields, "name")?, properties)?;
        if !is_short {
            self.diagnostics.add(
                Code::TypeOmitted,
                key.into(),
                "its type is too long, so the graph only has its category",
            );
        }
        if ty.is_incomplete {
            self.diagnostics.add(
                Code::UnknownType,
                key.into(),
                "the file does not say what all of its type is",
            );
        }
        for (ordinal, one) in ty.references.iter().enumerate() {
            let (code, message) = match items.find(one.kind, one.module, one.name) {
                Resolved::Exact(to) => {
                    self.edge(key, "references", &items.all[to].key, ordinal)?;
                    continue;
                }
                Resolved::Ambiguous => (
                    Code::AmbiguousReference,
                    "the file has several of a type that it names",
                ),
                Resolved::Missing if one.module.is_none() => (
                    Code::UnresolvedReference,
                    "the file names a type without its module, which is how it writes one that is only declared",
                ),
                Resolved::Missing => (
                    Code::UnresolvedReference,
                    "the file does not have a type that it names",
                ),
            };
            self.diagnostics.add(code, key.into(), message);
        }
        let end = |offset: u32| u64::from(offset).saturating_add(ty.size.unwrap_or(0));
        Ok(offset.map(end))
    }

    fn values(&mut self, item: &Item) -> Found<()> {
        let Item { key, fields, .. } = item;
        self.check_fields(
            fields,
            &[
                "name",
                "module",
                "alignment",
                "flags",
                "metadata",
                "members",
            ],
        );
        let mut properties = json!({
            "module": item.module,
            "storage": storage(fields)?.map(|(storage, _)| storage),
            "size": item.size,
            "flags": flags(fields)?,
            "occurrence": again(item.occurrence),
        });
        self.metadata(fields, &mut properties)?;
        self.node(key, "enum", item.name, properties)?;

        let list = objects(fields, "members")?;
        let mut named = Vec::with_capacity(list.len());
        for &fields in &list {
            let name = escaped(name(fields, "name")?);
            named.push((format!("{key}/value:{name}"), enum_value(fields)?));
        }
        let keys = self.keys(named, Code::DuplicateEnumValue, Code::ConflictingEnumValue);
        for (order, (fields, (key, occurrence))) in list.into_iter().zip(keys).enumerate() {
            self.check_fields(fields, &["name", "value", "metadata"]);
            let mut properties = json!({
                "value": enum_value(fields)?,
                "occurrence": again(occurrence),
            });
            self.metadata(fields, &mut properties)?;
            self.node(&key, "enum_value", name(fields, "name")?, properties)?;
            self.edge(&item.key, "contains", &key, order)?;
        }
        Ok(())
    }

    /// Adds the metadata of anything to its properties.
    fn metadata(&mut self, fields: &Map, properties: &mut Value) -> Found<()> {
        let mut out = Vec::new();
        let (mut bytes, mut left_out) = (0, 0usize);
        for one in objects(fields, "metadata")? {
            self.check_fields(one, &["name", "value"]);
            let mut entry = json!({ "name": name(one, "name")? });
            let value = match one.get("value") {
                None | Some(Json::Null) => None,
                Some(Json::Text(text)) if text.len() <= MAX_NAME_BYTES => Some(json!(text)),
                Some(Json::Bool(value)) => Some(json!(value)),
                Some(Json::Float(value)) => Some(json!(value)),
                Some(Json::Integer(value)) => i64::try_from(*value).ok().map(|value| json!(value)),
                Some(_) => None,
            };
            let has_value = !matches!(one.get("value"), None | Some(Json::Null));
            let is_omitted = has_value && value.is_none();
            if let Some(value) = value {
                entry["value"] = value;
            } else if is_omitted {
                entry["value_omitted"] = json!(true);
            }
            bytes += entry.to_string().len() + 1;
            if bytes > MAX_METADATA_BYTES {
                left_out += 1;
                self.omitted_metadata += 1;
                continue;
            }
            self.omitted_metadata += usize::from(is_omitted);
            out.push(entry);
        }
        if !out.is_empty() {
            properties["metadata"] = Value::Array(out);
        }
        if left_out > 0 {
            properties["metadata_omitted"] = json!(left_out);
        }
        Ok(())
    }

    fn check_fields(&mut self, fields: &Map, known: &[&str]) {
        self.networks += usize::from(fields.contains_key("network"));
        let unknown = fields.keys().filter(|name| !known.contains(&&***name));
        self.unknown_fields += unknown.count();
    }

    fn irregular(&mut self, key: &str, message: &str) {
        self.diagnostics
            .add(Code::IrregularLayout, key.into(), message);
    }
}

fn again(occurrence: usize) -> Option<usize> {
    (occurrence > 1).then_some(occurrence)
}

/// What an enum is stored as, and its bytes. The exporter writes that as its alignment, or
/// null if it does not know.
fn storage<'t>(fields: &'t Map) -> Found<Option<(&'t str, u32)>> {
    let Some(storage) = optional_name(fields, "alignment")? else {
        return Ok(None);
    };
    let size = match storage {
        "uint8_t" => 1,
        "uint16_t" => 2,
        "uint32_t" => 4,
        "uint64_t" => 8,
        _ => return Err(Refused::Field("alignment")),
    };
    Ok(Some((storage, size)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Code {
    NoBinaryIdentity,
    NoLayout,
    MissingOffset,
    DuplicateType,
    ConflictingType,
    DuplicateField,
    ConflictingField,
    DuplicateEnumValue,
    ConflictingEnumValue,
    AmbiguousParent,
    UnresolvedParent,
    AmbiguousReference,
    UnresolvedReference,
    UnknownType,
    TypeOmitted,
    IrregularLayout,
    MetadataOmitted,
    NetworkOmitted,
    SectionsOmitted,
    UnknownFields,
}

impl DiagnosticCode for Code {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoBinaryIdentity => "no_binary_identity",
            Self::NoLayout => "no_layout",
            Self::MissingOffset => "missing_offset",
            Self::DuplicateType => "duplicate_type",
            Self::ConflictingType => "conflicting_type",
            Self::DuplicateField => "duplicate_field",
            Self::ConflictingField => "conflicting_field",
            Self::DuplicateEnumValue => "duplicate_enum_value",
            Self::ConflictingEnumValue => "conflicting_enum_value",
            Self::AmbiguousParent => "ambiguous_parent",
            Self::UnresolvedParent => "unresolved_parent",
            Self::AmbiguousReference => "ambiguous_reference",
            Self::UnresolvedReference => "unresolved_reference",
            Self::UnknownType => "unknown_type",
            Self::TypeOmitted => "type_omitted",
            Self::IrregularLayout => "irregular_layout",
            Self::MetadataOmitted => "metadata_omitted",
            Self::NetworkOmitted => "network_omitted",
            Self::SectionsOmitted => "sections_omitted",
            Self::UnknownFields => "unknown_fields",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::NoBinaryIdentity
            | Self::NoLayout
            | Self::TypeOmitted
            | Self::MetadataOmitted
            | Self::NetworkOmitted
            | Self::SectionsOmitted => Severity::Info,
            _ => Severity::Warning,
        }
    }
}
