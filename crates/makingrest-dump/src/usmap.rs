//! Reads the mappings of an Unreal game (`.usmap`), as Dumper-7, UE4SS, and
//! UnrealMappingsDumper write them, into the semantic graph of the artifact registry. Nothing
//! is stored here.
//!
//! Mappings say in which order the properties of a type are serialized and of what type they
//! are. They have no offsets, sizes, or addresses, so a graph of them is never a layout.
//!
//! # Nodes
//!
//! | class | key | properties |
//! |---|---|---|
//! | `usmap_document` | `mappings` | `format_version`, `compression`, `file_bytes`, `compressed_bytes`, `decompressed_bytes`, `name_count`, `enum_count`, `schema_count`, `extensions`, and if the file has them `engine_version`, `licensee`, `ue4_version`, `ue5_version`, `net_cl` |
//! | `custom_version` | `custom_version:GUID` | `version` |
//! | `class`, `struct`, `schema` | `type:NAME` | `slots`, `parent`, `parent_resolution`, `parent_candidates`, `path`, `flags` |
//! | `enum` | `enum:NAME` | `path`, `flags` |
//! | `field` | `TYPE/field:NAME` | `type`, `type_info`, `schema_index`, `array_dim`, `flags` |
//! | `enum_value` | `ENUM/value:NAME` | `value`, `value_source` |
//!
//! Keys are as in [`crate::registry`], with `occurrence` and `#2` for the second thing of a name.
//! The format itself does not tell a class from a struct. Only the attributes that UE4SS adds
//! do, and without those a type is a `schema`. `path` is the package, also only from there.
//!
//! `schema_index` is the place in the serialized schema, not an offset. `type_info` is the type
//! with its parts: `kind`, `inner`, `key`, `value`, and the `name` of a struct or enum with its
//! `resolution`.
//!
//! # Edges
//!
//! `contains` and `inherits` are as in [`crate::registry`], and `has_version` goes from the
//! document to the custom versions. `references` goes from a field to the
//! structs and enums of its type. What is missing or ambiguous has no edge but a resolution of
//! `ambiguous`, `unresolved`, or for a base `cyclic`. `inferred` is a name that only matches in
//! another case, which Unreal does not tell apart.

use crate::registry::{DiagnosticCode, Diagnostics, Keys, Projection, escaped};
use crate::zstd;
use makingrest_bindb::registry::{self, Adapter, Edge, Node, Severity};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const MAGIC: [u8; 2] = [0xc4, 0x30];
const DOCUMENT_KEY: &str = "mappings";

/// The newest version of the format, which has the version of the engine.
const LATEST: u8 = 5;
/// What the contents can be when they are decompressed.
const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_NAMES: usize = 2_000_000;
const MAX_NAME_BYTES: usize = registry::MAX_TEXT_BYTES;
/// How long all names are together, counted each time one is used. A short file can use a long
/// name very often.
const MAX_USED_NAME_BYTES: usize = 64 * 1024 * 1024;
/// How deep types can be in each other, such as a map in an array. Unreal itself allows 3 or so.
const MAX_TYPE_DEPTH: usize = 8;
/// How many types all properties have together, with those inside of others.
const MAX_TYPES: usize = 1_000_000;
const MAX_CUSTOM_VERSIONS: usize = 4096;
const MAX_EXTENSIONS: usize = 16;
const MAX_BRANCH_UNITS: usize = 256;

/// Types by their number in the file. Those after `CustomProperty_FD` are not in the list.
const TYPES: [&str; 37] = [
    "ByteProperty",
    "BoolProperty",
    "IntProperty",
    "FloatProperty",
    "ObjectProperty",
    "NameProperty",
    "DelegateProperty",
    "DoubleProperty",
    "ArrayProperty",
    "StructProperty",
    "StrProperty",
    "TextProperty",
    "InterfaceProperty",
    "MulticastDelegateProperty",
    "WeakObjectProperty",
    "LazyObjectProperty",
    "AssetObjectProperty",
    "SoftObjectProperty",
    "UInt64Property",
    "UInt32Property",
    "UInt16Property",
    "Int64Property",
    "Int16Property",
    "Int8Property",
    "MapProperty",
    "SetProperty",
    "EnumProperty",
    "FieldPathProperty",
    "OptionalProperty",
    "Utf8StrProperty",
    "AnsiStrProperty",
    "ClassProperty",
    "MulticastInlineDelegateProperty",
    "SoftClassProperty",
    "VerseStringProperty",
    "VerseDynamicProperty",
    "VerseFunctionProperty",
];

/// What a file has.
#[derive(Debug, Clone, PartialEq)]
pub struct UsmapFile {
    /// The version of the format.
    pub version: String,
    /// The engine that the file says it is of, written as Unreal does, such as
    /// `5.3.2-29314046+++UE5+Release-5.3`. Few tools write it.
    pub engine_version: Option<String>,
    pub graph: Projection,
}

/// What to name as the adapter of an artifact with this graph. The version changes whenever
/// the same file gives another graph.
pub fn adapter() -> Adapter {
    Adapter {
        name: "unreal-usmap".into(),
        version: "1".into(),
    }
}

/// Whether the bytes begin as mappings do. No UTF-8 text begins like this.
pub fn is_usmap(bytes: &[u8]) -> bool {
    bytes.starts_with(&MAGIC)
}

/// Makes the graph of a file. The same bytes always give the same one. What is damaged is
/// refused as a whole.
pub fn parse(bytes: &[u8]) -> WbResult<UsmapFile> {
    let mut at = Place("the header", 0);
    let (header, payload) = header(bytes).map_err(|refused| refused.failure(at))?;
    let decompressed;
    let payload = match header.compression {
        Compression::None => payload,
        Compression::Zstd => {
            decompressed = zstd::decompress(payload, header.size).ok_or_else(|| {
                let why = "the compressed data is damaged or not of the size it says";
                Refused::Malformed(why).failure(at)
            })?;
            &decompressed
        }
    };
    let mut reader = Reader {
        bytes: Bytes(payload),
        version: header.version,
        names: Vec::new(),
        name_bytes: 0,
        nodes: 1 + header.versions.as_ref().map_or(0, |v| v.custom.len()),
        types: 0,
    };
    let contents = reader
        .contents(&mut at)
        .map_err(|refused| refused.failure(at))?;
    let engine_version = header.versions.as_ref().and_then(|v| v.engine.clone());
    let mut out = Builder::default();
    out.document(&header, bytes.len(), reader.names.len(), &contents);
    out.contents(&contents);
    let graph = Projection {
        nodes: out.nodes,
        edges: out.edges,
        diagnostics: out.diagnostics.finish(),
    };
    registry::check_graph(&graph.nodes, &graph.edges, &graph.diagnostics)?;
    Ok(UsmapFile {
        version: header.version.to_string(),
        engine_version,
        graph,
    })
}

/// A part of the file, and which one if there are several.
#[derive(Clone, Copy)]
struct Place(&'static str, usize);

/// Why a file is refused. It does not repeat the file, which is untrusted.
enum Refused {
    Malformed(&'static str),
    TooLarge(&'static str, usize),
    Unsupported(String, &'static str),
}

impl Refused {
    fn failure(self, at: Place) -> TypedFailure {
        let at = match at {
            Place(what, 0) => what.to_string(),
            Place(what, number) => format!("{what} {number}"),
        };
        match self {
            Self::Malformed(why) => TypedFailure::new(
                "UsmapInvalid",
                format!("{why}, in {at}"),
                "make the .usmap file again, and copy it only when the dumper is done",
            ),
            Self::TooLarge(what, limit) => TypedFailure::new(
                "UsmapTooLarge",
                format!("the file has more {what} than the limit of {limit}, in {at}"),
                "make mappings of fewer types, such as without those of blueprints",
            ),
            Self::Unsupported(what, fix) => {
                TypedFailure::new("UsmapUnsupported", format!("{what}, in {at}"), fix)
            }
        }
    }
}

impl From<&'static str> for Refused {
    fn from(why: &'static str) -> Self {
        Self::Malformed(why)
    }
}

type Found<T> = Result<T, Refused>;

// Reading bytes.

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, count: usize) -> Found<&'a [u8]> {
        let (taken, rest) = self
            .0
            .split_at_checked(count)
            .ok_or("the data ends too early")?;
        self.0 = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Found<[u8; N]> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn end(&self) -> Found<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        Err("there is more data than there should be".into())
    }

    fn u8(&mut self) -> Found<u8> {
        self.array().map(|[byte]| byte)
    }

    fn u16(&mut self) -> Found<u16> {
        self.array().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Found<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn i32(&mut self) -> Found<i32> {
        self.array().map(i32::from_le_bytes)
    }

    fn size(&mut self) -> Found<usize> {
        usize::try_from(self.u32()?).map_err(|_| "a size is too large".into())
    }

    /// How many of something follow that take at least `least` bytes each.
    fn count(&mut self, what: &'static str, limit: usize, least: usize) -> Found<usize> {
        let count = self.size()?;
        if count > self.0.len() / least {
            return Err("the data ends too early".into());
        }
        if count > limit {
            return Err(Refused::TooLarge(what, limit));
        }
        Ok(count)
    }

    /// A text with a zero at the end. A negative size is that of UTF-16.
    fn branch(&mut self) -> Found<String> {
        let size = self.i32()?;
        let units = size.unsigned_abs() as usize;
        if units > MAX_BRANCH_UNITS {
            return Err("the branch of the engine is too long".into());
        }
        let text = if size < 0 {
            let units: Vec<u16> = self
                .take(units * 2)?
                .as_chunks()
                .0
                .iter()
                .map(|unit| u16::from_le_bytes(*unit))
                .collect();
            String::from_utf16(&units).ok()
        } else {
            String::from_utf8(self.take(units)?.to_vec()).ok()
        };
        let mut text = text.ok_or("the branch of the engine is not text")?;
        if size != 0 && text.pop() != Some('\0') || text.contains('\0') {
            return Err("the branch of the engine does not end where it says".into());
        }
        Ok(text)
    }
}

// The header.

#[derive(Clone, Copy, PartialEq)]
enum Compression {
    None,
    Zstd,
}

struct Versions {
    engine: Option<String>,
    is_licensee: bool,
    ue4: i32,
    ue5: i32,
    custom: Vec<(String, i32)>,
    net_cl: u32,
}

struct Header {
    version: u8,
    versions: Option<Versions>,
    compression: Compression,
    compressed: usize,
    /// How many bytes the contents are when decompressed.
    size: usize,
}

fn header(bytes: &[u8]) -> Found<(Header, &[u8])> {
    let mut file = Bytes(bytes);
    if file.array()? != MAGIC {
        return Err("the file does not begin as a .usmap file does".into());
    }
    let version = file.u8()?;
    if version > LATEST {
        return Err(Refused::Unsupported(
            format!("version {version} of the format is not known"),
            "make the mappings in version 5 of the format or an older one",
        ));
    }
    let has_versions = match version {
        0 => 0,
        _ => file.i32()?,
    };
    let versions = match has_versions {
        0 => None,
        1 => Some(versions(&mut file, version)?),
        _ => return Err("whether there are versions is neither yes nor no".into()),
    };
    let fix = "make the mappings again without compression or with Zstandard";
    let unsupported = |name: &str| Refused::Unsupported(format!("{name} is not supported"), fix);
    let compression = match file.u8()? {
        0 => Compression::None,
        1 => return Err(unsupported("Oodle compression")),
        2 => return Err(unsupported("Brotli compression")),
        3 => Compression::Zstd,
        other => return Err(unsupported(&format!("compression method {other}"))),
    };
    let (compressed, size) = (file.size()?, file.size()?);
    if size > MAX_TOTAL_BYTES {
        return Err(Refused::TooLarge("decompressed bytes", MAX_TOTAL_BYTES));
    }
    if compression == Compression::None && compressed != size {
        return Err("the two sizes of data without compression differ".into());
    }
    let payload = file.take(compressed)?;
    file.end()?;
    let header = Header {
        version,
        versions,
        compression,
        compressed,
        size,
    };
    Ok((header, payload))
}

fn versions(file: &mut Bytes, version: u8) -> Found<Versions> {
    let mut engine = None;
    let mut is_licensee = false;
    if version >= 5 {
        let (major, minor, patch) = (file.u16()?, file.u16()?, file.u16()?);
        let changelist = file.u32()?;
        let branch = file.branch()?;
        is_licensee = changelist >> 31 == 1;
        // A tool that does not know it writes zeros.
        if (major, minor, patch) != (0, 0, 0) {
            let changelist = changelist & 0x7fff_ffff;
            let mut text = format!("{major}.{minor}.{patch}-{changelist}");
            if !branch.is_empty() {
                text = format!("{text}+{branch}");
            }
            engine = Some(text);
        }
    }
    let (ue4, ue5) = (file.i32()?, file.i32()?);
    let count = file.count("custom versions", MAX_CUSTOM_VERSIONS, 20)?;
    let mut custom = Vec::with_capacity(count);
    let mut seen = HashSet::new();
    for _ in 0..count {
        let mut guid = String::new();
        for _ in 0..4 {
            guid.push_str(&format!("{:08X}", file.u32()?));
        }
        if !seen.insert(guid.clone()) {
            return Err("a custom version is there twice".into());
        }
        custom.push((guid, file.i32()?));
    }
    Ok(Versions {
        engine,
        is_licensee,
        ue4,
        ue5,
        custom,
        net_cl: file.u32()?,
    })
}

// The contents.

/// What the extensions of UE4SS add to an enum or schema.
#[derive(Default)]
struct Extra<'a> {
    path: Option<&'a str>,
    /// Whether it is a struct or a class.
    kind: Option<&'static str>,
    flags: Option<u32>,
}

struct Enum<'a> {
    name: &'a str,
    /// Without a value in the older versions of the format.
    values: Vec<(&'a str, Option<i64>)>,
    extra: Extra<'a>,
}

struct Type<'a> {
    tag: u8,
    /// Of the struct or enum.
    name: Option<&'a str>,
    parts: Vec<Type<'a>>,
}

struct Property<'a> {
    index: u16,
    array_dim: u8,
    name: &'a str,
    ty: Type<'a>,
    flags: Option<u64>,
}

struct Schema<'a> {
    name: &'a str,
    parent: Option<&'a str>,
    /// How many places the properties take, which is more than one for a static array.
    slots: u16,
    properties: Vec<Property<'a>>,
    extra: Extra<'a>,
}

struct Extension {
    id: String,
    bytes: usize,
    is_used: bool,
}

struct Contents<'a> {
    enums: Vec<Enum<'a>>,
    schemas: Vec<Schema<'a>>,
    extensions: Vec<Extension>,
}

struct Reader<'a> {
    bytes: Bytes<'a>,
    version: u8,
    names: Vec<&'a str>,
    name_bytes: usize,
    /// How many nodes and types there are so far.
    nodes: usize,
    types: usize,
}

impl<'a> Reader<'a> {
    fn contents(&mut self, at: &mut Place) -> Found<Contents<'a>> {
        *at = Place("the names", 0);
        let least = if self.version >= 2 { 2 } else { 1 };
        let count = self.bytes.count("names", MAX_NAMES, least)?;
        self.names.reserve_exact(count);
        for _ in 0..count {
            let size = self.short_count(2)?;
            if size > MAX_NAME_BYTES {
                return Err(Refused::TooLarge("bytes in a name", MAX_NAME_BYTES));
            }
            let name = std::str::from_utf8(self.bytes.take(size)?);
            self.names.push(name.map_err(|_| "a name is not UTF-8")?);
        }

        *at = Place("the enums", 0);
        let count = self.bytes.count("enums", registry::MAX_NODES, 5)?;
        let mut enums = Vec::with_capacity(count);
        for number in 1..=count {
            *at = Place("enum", number);
            enums.push(self.one_enum()?);
        }

        *at = Place("the schemas", 0);
        let count = self.bytes.count("schemas", registry::MAX_NODES, 12)?;
        let mut schemas = Vec::with_capacity(count);
        for number in 1..=count {
            *at = Place("schema", number);
            schemas.push(self.schema()?);
        }

        *at = Place("the extensions", 0);
        let mut out = Contents {
            enums,
            schemas,
            extensions: Vec::new(),
        };
        if !self.bytes.0.is_empty() {
            self.extensions(&mut out)?;
        }
        Ok(out)
    }

    /// A number that takes one byte before this version of the format, and two since.
    fn short_count(&mut self, since: u8) -> Found<usize> {
        if self.version >= since {
            self.bytes.u16().map(usize::from)
        } else {
            self.bytes.u8().map(usize::from)
        }
    }

    fn add_node(&mut self, owner: &str) -> Found<()> {
        self.nodes += 1;
        if self.nodes > registry::MAX_NODES {
            return Err(Refused::TooLarge(
                "types, properties, and enum values",
                registry::MAX_NODES,
            ));
        }
        // The key of each member has the name of its owner.
        self.use_name(owner)
    }

    fn use_name(&mut self, name: &str) -> Found<()> {
        self.name_bytes += name.len();
        if self.name_bytes > MAX_USED_NAME_BYTES {
            return Err(Refused::TooLarge("bytes of names", MAX_USED_NAME_BYTES));
        }
        Ok(())
    }

    fn named(&mut self, index: u32) -> Found<&'a str> {
        let name = usize::try_from(index)
            .ok()
            .and_then(|index| self.names.get(index).copied())
            .ok_or("a name is used that the file does not have")?;
        if name.trim().is_empty() {
            return Err("a name is empty".into());
        }
        self.use_name(name)?;
        Ok(name)
    }

    fn name(&mut self) -> Found<&'a str> {
        let index = self.bytes.u32()?;
        self.named(index)
    }

    fn one_enum(&mut self) -> Found<Enum<'a>> {
        let name = self.name()?;
        self.add_node("")?;
        let count = self.short_count(3)?;
        let mut values = Vec::new();
        for _ in 0..count {
            let value = if self.version >= 4 {
                Some(i64::from_le_bytes(self.bytes.array()?))
            } else {
                None
            };
            values.push((self.name()?, value));
            self.add_node(name)?;
        }
        Ok(Enum {
            name,
            values,
            extra: Extra::default(),
        })
    }

    fn schema(&mut self) -> Found<Schema<'a>> {
        let name = self.name()?;
        self.add_node("")?;
        let parent = match self.bytes.u32()? {
            u32::MAX => None,
            index => Some(self.named(index)?),
        };
        let slots = self.bytes.u16()?;
        let count = self.bytes.u16()?;
        let mut properties = Vec::new();
        for _ in 0..count {
            let (index, array_dim) = (self.bytes.u16()?, self.bytes.u8()?);
            let property = self.name()?;
            self.add_node(name)?;
            properties.push(Property {
                index,
                array_dim,
                name: property,
                ty: self.ty(1)?,
                flags: None,
            });
        }
        Ok(Schema {
            name,
            parent,
            slots,
            properties,
            extra: Extra::default(),
        })
    }

    fn ty(&mut self, depth: usize) -> Found<Type<'a>> {
        if depth > MAX_TYPE_DEPTH {
            return Err(Refused::TooLarge("types inside each other", MAX_TYPE_DEPTH));
        }
        self.types += 1;
        if self.types > MAX_TYPES {
            return Err(Refused::TooLarge("types of properties", MAX_TYPES));
        }
        let tag = self.bytes.u8()?;
        let Some(kind) = type_name(tag) else {
            // What follows it cannot be told, so neither can the rest of the file.
            return Err(Refused::Unsupported(
                format!("property type {tag} is not known"),
                "make the mappings with a tool that only writes the property types of the format",
            ));
        };
        let (parts, has_name) = match kind {
            "EnumProperty" => (1, true),
            "StructProperty" => (0, true),
            "ArrayProperty" | "SetProperty" | "OptionalProperty" => (1, false),
            "MapProperty" => (2, false),
            _ => (0, false),
        };
        let parts = (0..parts)
            .map(|_| self.ty(depth + 1))
            .collect::<Found<_>>()?;
        let name = if has_name { Some(self.name()?) } else { None };
        Ok(Type { tag, name, parts })
    }

    /// What UE4SS and others add after the schemas. Other readers ignore it.
    fn extensions(&mut self, out: &mut Contents<'a>) -> Found<()> {
        if self.bytes.take(4)? != b"CEXT" {
            return Err("there is more data than there should be".into());
        }
        let version = self.bytes.u8()?;
        if version != 0 {
            return Err(Refused::Unsupported(
                format!("version {version} of the extensions is not known"),
                "make the mappings without extensions",
            ));
        }
        let count = self.bytes.count("extensions", MAX_EXTENSIONS, 8)?;
        for _ in 0..count {
            let id = self.bytes.take(4)?;
            let size = self.bytes.size()?;
            let data = self.bytes.take(size)?;
            let id = id.escape_ascii().to_string();
            if out.extensions.iter().any(|one| one.id == id) {
                return Err("an extension is there twice".into());
            }
            let is_used = matches!(id.as_str(), "PPTH" | "EATR") && data.first() == Some(&0);
            if is_used {
                let rest = std::mem::replace(&mut self.bytes, Bytes(&data[1..]));
                if id == "PPTH" {
                    self.paths(out)?;
                } else {
                    self.attributes(out)?;
                }
                self.bytes.end()?;
                self.bytes = rest;
            }
            out.extensions.push(Extension {
                id,
                bytes: size,
                is_used,
            });
        }
        self.bytes.end()
    }

    /// There has to be one entry for each enum or schema.
    fn same_count(&mut self, count: usize) -> Found<()> {
        if self.bytes.size()? == count {
            return Ok(());
        }
        Err("an extension is of another number of types or properties".into())
    }

    fn paths(&mut self, out: &mut Contents<'a>) -> Found<()> {
        self.same_count(out.enums.len())?;
        for one in &mut out.enums {
            one.extra.path = Some(self.name()?);
        }
        self.same_count(out.schemas.len())?;
        for schema in &mut out.schemas {
            schema.extra.path = Some(self.name()?);
        }
        Ok(())
    }

    fn attributes(&mut self, out: &mut Contents<'a>) -> Found<()> {
        self.same_count(out.enums.len())?;
        for one in &mut out.enums {
            one.extra.flags = Some(self.bytes.u32()?);
        }
        self.same_count(out.schemas.len())?;
        for schema in &mut out.schemas {
            schema.extra.kind = match self.bytes.u8()? {
                1 => Some("struct"),
                2 => Some("class"),
                _ => None,
            };
            schema.extra.flags = Some(self.bytes.u32()?);
            self.same_count(schema.properties.len())?;
            for property in &mut schema.properties {
                property.flags = Some(u64::from_le_bytes(self.bytes.array()?));
            }
        }
        Ok(())
    }
}

fn type_name(tag: u8) -> Option<&'static str> {
    match tag {
        0xfd => Some("CustomProperty_FD"),
        0xfe => Some("CustomProperty_FE"),
        0xff => Some("Unknown"),
        _ => TYPES.get(usize::from(tag)).copied(),
    }
}

// Making the graph.

pub(crate) enum Resolved {
    Exact(usize),
    /// Only the case of the name differs.
    Inferred(usize),
    Ambiguous(usize),
    Missing,
}

impl Resolved {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Exact(_) => "exact",
            Self::Inferred(_) => "inferred",
            Self::Ambiguous(_) => "ambiguous",
            Self::Missing => "unresolved",
        }
    }

    pub(crate) fn found(&self) -> Option<usize> {
        match self {
            Self::Exact(at) | Self::Inferred(at) => Some(*at),
            _ => None,
        }
    }
}

/// The enums or schemas by their names, which are all that others refer to them with.
#[derive(Default)]
pub(crate) struct Index<'a> {
    /// The key and occurrence of each.
    pub(crate) keys: Vec<(String, usize)>,
    exact: HashMap<&'a str, Vec<usize>>,
    any_case: HashMap<String, Vec<usize>>,
    /// The keys that several have, with how many.
    pub(crate) repeated: Vec<(String, usize)>,
}

impl<'a> Index<'a> {
    pub(crate) fn new(space: &str, names: impl Iterator<Item = &'a str>) -> Self {
        let mut out = Self::default();
        let mut keys = Keys::default();
        for (at, name) in names.enumerate() {
            out.keys
                .push(keys.take(format!("{space}:{}", escaped(name))));
            out.exact.entry(name).or_default().push(at);
            let folded = name.to_lowercase();
            out.any_case.entry(folded).or_default().push(at);
        }
        out.repeated = keys.repeated().collect();
        out
    }

    pub(crate) fn find(&self, name: &str) -> Resolved {
        if let Some(found) = self.exact.get(name) {
            return match found[..] {
                [one] => Resolved::Exact(one),
                _ => Resolved::Ambiguous(found.len()),
            };
        }
        match self.any_case.get(&name.to_lowercase()).map(Vec::as_slice) {
            None | Some([]) => Resolved::Missing,
            Some([one]) => Resolved::Inferred(*one),
            Some(found) => Resolved::Ambiguous(found.len()),
        }
    }
}

/// Which schemas derive from themselves over others, by the base of each.
pub(crate) fn cyclic(bases: &[Option<usize>]) -> Vec<bool> {
    let mut out = vec![false; bases.len()];
    // In which walk each was first seen.
    let mut seen = vec![0; bases.len()];
    for start in 0..bases.len() {
        let mut next = Some(start);
        while let Some(at) = next.filter(|&at| seen[at] == 0) {
            seen[at] = start + 1;
            next = bases[at];
        }
        // This walk came back to where it already was.
        while let Some(at) = next.filter(|&at| seen[at] == start + 1 && !out[at]) {
            out[at] = true;
            next = bases[at];
        }
    }
    out
}

#[derive(Default)]
struct Builder {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    diagnostics: Diagnostics<Code>,
}

impl Builder {
    /// Adds a node without the properties that are null.
    fn node(&mut self, key: &str, class: &str, name: &str, properties: Value) {
        let Value::Object(properties) = properties else {
            unreachable!("properties are written as objects");
        };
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
    }

    fn edge(&mut self, from: &str, kind: &str, to: &str, ordinal: usize) {
        self.edges.push(Edge {
            from: from.into(),
            kind: kind.into(),
            to: to.into(),
            ordinal: u32::try_from(ordinal).unwrap_or(u32::MAX),
        });
    }

    fn document(&mut self, header: &Header, bytes: usize, names: usize, contents: &Contents) {
        let versions = header.versions.as_ref();
        let extensions: Vec<Value> = contents
            .extensions
            .iter()
            .map(|one| json!({ "id": one.id, "bytes": one.bytes, "used": one.is_used }))
            .collect();
        let engine = versions.and_then(|v| v.engine.as_ref());
        let properties = json!({
            "format_version": header.version,
            "compression": match header.compression {
                Compression::None => "none",
                Compression::Zstd => "zstd",
            },
            "file_bytes": bytes,
            "compressed_bytes": header.compressed,
            "decompressed_bytes": header.size,
            "name_count": names,
            "enum_count": contents.enums.len(),
            "schema_count": contents.schemas.len(),
            "extensions": (!extensions.is_empty()).then_some(extensions),
            "engine_version": engine,
            "licensee": engine.and(versions).map(|v| v.is_licensee),
            "ue4_version": versions.map(|v| v.ue4),
            "ue5_version": versions.map(|v| v.ue5),
            "net_cl": versions.map(|v| v.net_cl),
        });
        self.node(DOCUMENT_KEY, "usmap_document", "", properties);
        for (order, (guid, version)) in versions.iter().flat_map(|v| &v.custom).enumerate() {
            let key = format!("custom_version:{guid}");
            self.node(&key, "custom_version", guid, json!({ "version": version }));
            self.edge(DOCUMENT_KEY, "has_version", &key, order);
        }
        if engine.is_none() {
            self.diagnostics.add(
                Code::NoEngineVersion,
                DOCUMENT_KEY.into(),
                "the file does not say which engine or game it is of, so only the importer does",
            );
        }
        for one in contents.extensions.iter().filter(|one| !one.is_used) {
            self.diagnostics.add(
                Code::ExtensionOmitted,
                DOCUMENT_KEY.into(),
                format!("an extension of {} bytes is not in the graph", one.bytes),
            );
        }
    }

    fn contents(&mut self, contents: &Contents) {
        let enums = Index::new("enum", contents.enums.iter().map(|one| one.name));
        let schemas = Index::new("type", contents.schemas.iter().map(|one| one.name));
        for (key, count) in enums.repeated.iter().chain(&schemas.repeated) {
            self.diagnostics.repeated(Code::DuplicateType, key, *count);
        }
        for (at, one) in contents.enums.iter().enumerate() {
            self.one_enum(one, &enums.keys[at]);
            self.edge(DOCUMENT_KEY, "contains", &enums.keys[at].0, at);
        }
        let parents: Vec<Option<Resolved>> = contents
            .schemas
            .iter()
            .map(|schema| schema.parent.map(|name| schemas.find(name)))
            .collect();
        let bases: Vec<Option<usize>> = parents
            .iter()
            .map(|parent| parent.as_ref().and_then(Resolved::found))
            .collect();
        let is_cyclic = cyclic(&bases);
        for (at, schema) in contents.schemas.iter().enumerate() {
            let (key, occurrence) = &schemas.keys[at];
            let mut properties = json!({
                "slots": schema.slots,
                "parent": schema.parent,
                "path": schema.extra.path,
                "flags": schema.extra.flags,
                "occurrence": (*occurrence > 1).then_some(occurrence),
            });
            if let Some(parent) = &parents[at] {
                self.parent(key, parent, is_cyclic[at], &schemas, &mut properties);
            }
            let class = schema.extra.kind.unwrap_or("schema");
            self.node(key, class, schema.name, properties);
            self.edge(DOCUMENT_KEY, "contains", key, contents.enums.len() + at);
            self.properties(key, schema, &enums, &schemas);
        }
    }

    fn one_enum(&mut self, one: &Enum, (key, occurrence): &(String, usize)) {
        let properties = json!({
            "path": one.extra.path,
            "flags": one.extra.flags,
            "occurrence": (*occurrence > 1).then_some(occurrence),
        });
        self.node(key, "enum", one.name, properties);
        let mut keys = Keys::default();
        for (order, (name, value)) in one.values.iter().enumerate() {
            let (value_key, occurrence) = keys.take(format!("{key}/value:{}", escaped(name)));
            let properties = json!({
                "value": value.unwrap_or(order as i64),
                "value_source": if value.is_some() { "explicit" } else { "position" },
                "occurrence": (occurrence > 1).then_some(occurrence),
            });
            self.node(&value_key, "enum_value", name, properties);
            self.edge(key, "contains", &value_key, order);
        }
        if one.values.iter().any(|(_, value)| value.is_none()) {
            self.diagnostics.add(
                Code::PositionalEnum,
                key.clone(),
                "this version of the format has no enum values, so they are the places in the list",
            );
        }
        for (key, count) in keys.repeated() {
            self.diagnostics
                .repeated(Code::DuplicateEnumValue, &key, count);
        }
    }

    fn parent(
        &mut self,
        key: &str,
        parent: &Resolved,
        is_cyclic: bool,
        schemas: &Index,
        properties: &mut Value,
    ) {
        if is_cyclic {
            properties["parent_resolution"] = json!("cyclic");
            self.diagnostics.add(
                Code::CyclicParent,
                key.into(),
                "by the names in the file, the type derives from itself",
            );
            return;
        }
        properties["parent_resolution"] = json!(parent.as_str());
        if let Some(base) = parent.found() {
            self.edge(key, "inherits", &schemas.keys[base].0, 0);
        }
        let (code, message) = match parent {
            Resolved::Exact(_) => return,
            Resolved::Inferred(_) => (
                Code::InferredParent,
                "the name of the base only matches in another case".into(),
            ),
            Resolved::Ambiguous(count) => {
                properties["parent_candidates"] = json!(count);
                (
                    Code::AmbiguousParent,
                    format!("{count} types have the name of the base"),
                )
            }
            Resolved::Missing => (
                Code::UnresolvedParent,
                "the file does not have the base".into(),
            ),
        };
        self.diagnostics.add(code, key.into(), message);
    }

    fn properties(&mut self, owner: &str, schema: &Schema, enums: &Index, schemas: &Index) {
        let mut keys = Keys::default();
        let mut end = 0;
        let mut is_regular = true;
        for (order, property) in schema.properties.iter().enumerate() {
            let name = escaped(property.name);
            let (key, occurrence) = keys.take(format!("{owner}/field:{name}"));
            let mut text = String::new();
            let mut references = 0;
            let info = self.ty(
                &key,
                &property.ty,
                enums,
                schemas,
                &mut text,
                &mut references,
            );
            let properties = json!({
                "type": text,
                "type_info": info,
                "schema_index": property.index,
                "array_dim": property.array_dim,
                "flags": property.flags,
                "occurrence": (occurrence > 1).then_some(occurrence),
            });
            self.node(&key, "field", property.name, properties);
            self.edge(owner, "contains", &key, order);

            let start = u32::from(property.index);
            is_regular &= property.array_dim > 0 && start >= end;
            end = start + u32::from(property.array_dim);
            is_regular &= end <= u32::from(schema.slots);
        }
        // The dumpers cut large array sizes to a byte, so this can be in an undamaged file.
        if !is_regular {
            self.diagnostics.add(
                Code::IrregularSlots,
                owner.into(),
                "the places of the properties overlap, are out of order, or do not fit the type",
            );
        }
        for (key, count) in keys.repeated() {
            self.diagnostics.repeated(Code::DuplicateField, &key, count);
        }
    }

    /// The type with its parts. Also writes it to `text`, and adds an edge for each name.
    fn ty(
        &mut self,
        key: &str,
        ty: &Type,
        enums: &Index,
        schemas: &Index,
        text: &mut String,
        references: &mut usize,
    ) -> Value {
        let kind = type_name(ty.tag).unwrap_or("Unknown");
        let mut out = json!({ "kind": kind });
        text.push_str(kind);
        if ty.tag >= 0xfd {
            self.diagnostics.add(
                Code::UnknownPropertyType,
                key.into(),
                "the dumper did not know the type of the property",
            );
        }
        if ty.name.is_none() && ty.parts.is_empty() {
            return out;
        }
        text.push('<');
        if let Some(name) = ty.name {
            let index = if kind == "EnumProperty" {
                enums
            } else {
                schemas
            };
            let found = index.find(name);
            text.push_str(name);
            out["name"] = json!(name);
            out["resolution"] = json!(found.as_str());
            if let Some(target) = found.found() {
                self.edge(key, "references", &index.keys[target].0, *references);
            }
            *references += 1;
            let problem = match found {
                Resolved::Exact(_) => None,
                Resolved::Inferred(_) => Some((
                    Code::InferredReference,
                    "the name of its struct or enum only matches in another case".into(),
                )),
                Resolved::Ambiguous(count) => Some((
                    Code::AmbiguousReference,
                    format!("{count} types have the name of its struct or enum"),
                )),
                Resolved::Missing => Some((
                    Code::UnresolvedReference,
                    "the file does not have its struct or enum".into(),
                )),
            };
            if let Some((code, message)) = problem {
                self.diagnostics.add(code, key.into(), message);
            }
        }
        let names: &[&str] = match ty.parts.len() {
            2 => &["key", "value"],
            _ => &["inner"],
        };
        for (at, (part, name)) in ty.parts.iter().zip(names).enumerate() {
            if at > 0 || ty.name.is_some() {
                text.push_str(", ");
            }
            out[*name] = self.ty(key, part, enums, schemas, text, references);
        }
        text.push('>');
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Code {
    NoEngineVersion,
    ExtensionOmitted,
    DuplicateType,
    DuplicateField,
    DuplicateEnumValue,
    PositionalEnum,
    AmbiguousParent,
    InferredParent,
    UnresolvedParent,
    CyclicParent,
    AmbiguousReference,
    InferredReference,
    UnresolvedReference,
    UnknownPropertyType,
    IrregularSlots,
}

impl DiagnosticCode for Code {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoEngineVersion => "no_engine_version",
            Self::ExtensionOmitted => "extension_omitted",
            Self::DuplicateType => "duplicate_type",
            Self::DuplicateField => "duplicate_field",
            Self::DuplicateEnumValue => "duplicate_enum_value",
            Self::PositionalEnum => "positional_enum",
            Self::AmbiguousParent => "ambiguous_parent",
            Self::InferredParent => "inferred_parent",
            Self::UnresolvedParent => "unresolved_parent",
            Self::CyclicParent => "cyclic_parent",
            Self::AmbiguousReference => "ambiguous_reference",
            Self::InferredReference => "inferred_reference",
            Self::UnresolvedReference => "unresolved_reference",
            Self::UnknownPropertyType => "unknown_property_type",
            Self::IrregularSlots => "irregular_slots",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::NoEngineVersion | Self::ExtensionOmitted | Self::PositionalEnum => Severity::Info,
            _ => Severity::Warning,
        }
    }
}
