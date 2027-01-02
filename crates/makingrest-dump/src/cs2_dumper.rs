//! Reads the schemas of one Source 2 module (`client_dll.json` and those next to it), as
//! cs2-dumper writes them, into the semantic graph of the artifact registry. Nothing is stored
//! here.
//!
//! The format is that of <https://github.com/a2x/cs2-dumper>, read here as of commit 1ad41d1
//! (`src/output/schemas.rs` and `src/analysis/schemas.rs`). The file has no version, and names
//! its module but neither the build nor the hash of it.
//!
//! cs2-dumper writes one module into each file. If there are more, only the one that the importer
//! names is in the graph. The others are still checked, and listed by name.
//!
//! # Nodes
//!
//! | class | key | properties |
//! |---|---|---|
//! | `cs2_dumper_schema` | `schema` | `file_bytes`, `module_count`, `other_modules`, `class_count`, `field_count`, `enum_count`, `enum_value_count` |
//! | `module` | `module:NAME` | |
//! | `class` | `MODULE/class:NAME` | `module`, `parent`, `parent_resolution`, `metadata`, `metadata_omitted` |
//! | `field` | `CLASS/field:NAME` | `offset` |
//! | `enum` | `MODULE/enum:NAME` | `module`, `storage`, `alignment` |
//! | `enum_value` | `ENUM/value:NAME` | `value` |
//!
//! Keys are escaped as in [`crate::registry`].
//!
//! cs2-dumper replaces every sign in the name of a class or enum that is not a letter or digit
//! with `_`, but not in that of a parent. So `parent_resolution` is
//!
//! - `matching` if the module has a class of just that name,
//! - `inferred` if it has one only after the same replacement, which another name can also give,
//! - `unresolved` if it has none, as for a parent in another module.
//!
//! An entry of `metadata` has a `type` and a `name`, and a `type_name` if the type is
//! `NetworkVarNames`. What that says of a variable is not taken as the type of a field.
//!
//! # Edges
//!
//! `contains` goes from the schema to the module, from that to its types, and from those to their
//! members. `inherits` goes to a parent that is `matching` or `inferred`.
//!
//! # Left out
//!
//! The types and sizes of fields and the sizes of classes, since the file does not have them.
//! Nothing is guessed in their place. The buttons, interfaces, and offsets that cs2-dumper writes
//! into other files are refused here. The first two are for [`parse_flat`].

mod flat;

use crate::registry::{DiagnosticCode, Diagnostics, Projection, escaped};
use crate::source2_roots::{is_module, module_start};
use makingrest_bindb::registry::{self, Adapter, Edge, Node, Severity};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fmt;

pub use flat::{Feed, MAX_ENTRIES, is_cs2_dumper_flat, parse_flat};

const SCHEMA_KEY: &str = "schema";

/// The largest file that is read. Real ones have some hundred KiB.
pub const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_MODULES: usize = 64;
/// How many classes and enums all modules can have together.
pub const MAX_TYPES: usize = 20_000;
/// How many fields, enum values, and entries of metadata all modules can have together.
pub const MAX_MEMBERS: usize = 100_000;
/// cs2-dumper reads 128 bytes of a name, and each that is not UTF-8 becomes 3.
pub const MAX_NAME_BYTES: usize = 3 * 128;
/// How much of the properties of a class its metadata can take.
const MAX_METADATA_BYTES: usize = 8 * 1024;
/// How much of a file is looked at to tell what it is.
const DETECT_BYTES: usize = 4096;

/// What to name as the adapter of an artifact with this graph. The version changes whenever
/// the same file gives another graph.
pub fn adapter() -> Adapter {
    Adapter {
        name: "cs2-dumper-schema".into(),
        version: "1".into(),
    }
}

/// Whether the bytes begin with a module that has `classes` or `enums`.
pub fn is_cs2_dumper_schema(bytes: &[u8]) -> bool {
    let start = &bytes[..bytes.len().min(DETECT_BYTES)];
    module_start(start)
        .is_some_and(|rest| rest.starts_with(b"classes\"") || rest.starts_with(b"enums\""))
}

/// Makes the graph of what a file has of `module`, whose name can differ in case. The same
/// arguments always give the same one. What is damaged, incomplete, or contradicts itself is
/// refused as a whole, also when it is of another module.
pub fn parse(bytes: &[u8], module: &str) -> WbResult<Projection> {
    let root = read(bytes).map_err(|(refused, at)| refused.failure(at))?;
    let modules = modules(&root)?;
    let found = modules
        .iter()
        .find(|one| one.name.eq_ignore_ascii_case(module));
    let Some(found) = found else {
        return Err(TypedFailure::new(
            "ArtifactModuleConflict",
            "the file has no schemas of the module given",
            "pass the file name of the module that the file names, such as client.dll, with its SHA-256",
        ));
    };
    let graph = graph(&modules, found, bytes.len())?;
    registry::check_graph(&graph.nodes, &graph.edges, &graph.diagnostics)?;
    Ok(graph)
}

/// A part of the file, and which one if there are several.
#[derive(Clone, Copy)]
struct Place(&'static str, usize);

const FILE: Place = Place("the file", 0);

/// What to call a file when it is refused.
struct Source {
    /// How the codes begin.
    code: &'static str,
    file: &'static str,
}

const SCHEMA: Source = Source {
    code: "Cs2DumperSchema",
    file: "JSON of one module, such as client_dll.json,",
};

/// Why a file is refused. It does not repeat the file, which is untrusted.
#[derive(Clone, Copy)]
enum Refused {
    Malformed(&'static str),
    /// The field with this name is missing or wrong.
    Field(&'static str),
    Contradiction(&'static str),
    /// A number is too large to be relative to a module.
    Absolute,
    /// A number is not where what it is of can be.
    Outlier(&'static str),
    TooLarge(&'static str, usize),
    Unsupported(&'static str),
}

impl Refused {
    fn failure(self, at: Place) -> TypedFailure {
        self.failure_of(at, &SCHEMA)
    }

    fn failure_of(self, at: Place, Source { code, file }: &Source) -> TypedFailure {
        let at = match at {
            Place(what, 0) => what.to_string(),
            Place(what, number) => format!("{what} {number}"),
        };
        let invalid = |why: String| {
            TypedFailure::new(
                format!("{code}Invalid"),
                format!("{why}, in {at}"),
                format!("pass the whole {file} of a cs2-dumper run that did not fail"),
            )
        };
        match self {
            Self::Malformed(why) => invalid(why.into()),
            Self::Field(name) => invalid(format!("`{name}` is missing or not as it should be")),
            Self::Contradiction(why) => TypedFailure::new(
                format!("{code}Contradictory"),
                format!("{why}, in {at}"),
                "make the file again with an unchanged cs2-dumper",
            ),
            Self::Absolute => TypedFailure::new(
                format!("{code}Absolute"),
                format!(
                    "a number is too large to be relative to a module, so it is an address in a process, in {at}"
                ),
                "make the file with offsets from the base of each module, as cs2-dumper does",
            ),
            Self::Outlier(why) => TypedFailure::new(
                format!("{code}Outlier"),
                format!("{why}, in {at}"),
                "make the file again with a cs2-dumper that is right for this build, since it found something else",
            ),
            Self::TooLarge(what, limit) => TypedFailure::new(
                format!("{code}TooLarge"),
                format!("there are more {what} than the limit of {limit}, in {at}"),
                format!("pass the {file} as cs2-dumper wrote it"),
            ),
            Self::Unsupported(what) => TypedFailure::new(
                format!("{code}Unsupported"),
                format!("{what} is not supported, in {at}"),
                format!("pass the {file} of cs2-dumper as of commit 1ad41d1"),
            ),
        }
    }
}

type Found<T> = Result<T, Refused>;

// Reading JSON.

/// Unlike [`Value`], this keeps names that are there twice, for [`object`] to refuse.
enum Json {
    Null,
    Integer(i64),
    Text(String),
    List(Vec<Json>),
    Map(Entries),
    /// A whole number that only a `u64` can hold.
    Large,
    /// A truth value, or a number that is not whole or that nothing above can hold. The format has
    /// none.
    Other,
}

type Entries = Vec<(String, Json)>;

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Reader;

        impl<'de> Visitor<'de> for Reader {
            type Value = Json;

            fn expecting(&self, out: &mut fmt::Formatter) -> fmt::Result {
                out.write_str("JSON")
            }

            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }

            fn visit_bool<E>(self, _: bool) -> Result<Json, E> {
                Ok(Json::Other)
            }

            fn visit_u64<E>(self, value: u64) -> Result<Json, E> {
                Ok(i64::try_from(value).map_or(Json::Large, Json::Integer))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Json, E> {
                Ok(Json::Integer(value))
            }

            fn visit_f64<E>(self, _: f64) -> Result<Json, E> {
                Ok(Json::Other)
            }

            fn visit_str<E>(self, text: &str) -> Result<Json, E> {
                Ok(Json::Text(text.into()))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut from: A) -> Result<Json, A::Error> {
                let mut out = Vec::new();
                while let Some(value) = from.next_element()? {
                    out.push(value);
                }
                Ok(Json::List(out))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut from: A) -> Result<Json, A::Error> {
                let mut out = Vec::new();
                while let Some(entry) = from.next_entry()? {
                    out.push(entry);
                }
                Ok(Json::Map(out))
            }
        }

        from.deserialize_any(Reader)
    }
}

fn read(bytes: &[u8]) -> Result<Json, (Refused, Place)> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err((Refused::TooLarge("bytes", MAX_FILE_BYTES), FILE));
    }
    let text =
        std::str::from_utf8(bytes).map_err(|_| (Refused::Malformed("it is not UTF-8"), FILE))?;
    serde_json::from_str(text).map_err(|error| {
        let why = Refused::Malformed("it is not JSON or ends too early");
        (why, Place("line", error.line()))
    })
}

/// The entries of an object, none of which has the name of another.
fn object<'t>(value: &'t Json, field: &'static str) -> Found<&'t Entries> {
    let Json::Map(entries) = value else {
        return Err(Refused::Field(field));
    };
    let mut names = HashSet::with_capacity(entries.len());
    if !entries.iter().all(|(name, _)| names.insert(name)) {
        return Err(Refused::Contradiction(
            "a name is there twice in one object",
        ));
    }
    Ok(entries)
}

/// The values of an object that has just these fields, in their order here.
fn exact<'t, const N: usize>(
    value: &'t Json,
    field: &'static str,
    names: [&'static str; N],
) -> Found<[&'t Json; N]> {
    let entries = object(value, field)?;
    let mut out = [value; N];
    for (place, name) in out.iter_mut().zip(names) {
        let found = entries.iter().find(|(one, _)| one == name);
        *place = &found.ok_or(Refused::Field(name))?.1;
    }
    // None is there twice, so any more than these are others.
    if entries.len() > N {
        return Err(Refused::Unsupported(
            "a field that cs2-dumper does not write",
        ));
    }
    Ok(out)
}

fn check_name(name: &str) -> Found<&str> {
    if name.trim().is_empty() {
        return Err(Refused::Malformed("a name is empty"));
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(Refused::TooLarge("bytes in a name", MAX_NAME_BYTES));
    }
    if name.contains(char::is_control) {
        return Err(Refused::Malformed("a name has control characters"));
    }
    Ok(name)
}

fn text<'t>(value: &'t Json, field: &'static str) -> Found<&'t str> {
    match value {
        Json::Text(text) => check_name(text),
        _ => Err(Refused::Field(field)),
    }
}

/// What cs2-dumper makes of the name of a class or enum.
fn slug(name: &str) -> String {
    name.replace(|c: char| !c.is_alphanumeric(), "_")
}

fn type_name(name: &str) -> Found<&str> {
    check_name(name)?;
    if name.contains(|c: char| !c.is_alphanumeric() && c != '_') {
        return Err(Refused::Malformed(
            "the name of a type has signs that cs2-dumper replaces",
        ));
    }
    Ok(name)
}

// The contents.

struct Module<'t> {
    name: &'t str,
    classes: Vec<Class<'t>>,
    enums: Vec<Enum<'t>>,
}

struct Class<'t> {
    name: &'t str,
    parent: Option<&'t str>,
    fields: Vec<(&'t str, u32)>,
    metadata: Vec<Metadata<'t>>,
}

enum Metadata<'t> {
    Unknown(&'t str),
    NetworkChangeCallback(&'t str),
    NetworkVarNames { name: &'t str, type_name: &'t str },
}

struct Enum<'t> {
    name: &'t str,
    alignment: u8,
    /// `None` if cs2-dumper does not know it.
    storage: Option<&'t str>,
    values: Vec<(&'t str, i64)>,
}

fn modules(root: &Json) -> WbResult<Vec<Module<'_>>> {
    let in_file = |refused: Refused| refused.failure(FILE);
    if !matches!(root, Json::Map(_)) {
        return Err(in_file(Refused::Malformed("it is not a JSON object")));
    }
    let entries = object(root, "modules").map_err(in_file)?;
    if entries.is_empty() {
        return Err(in_file(Refused::Malformed("it has no modules")));
    }
    if entries.len() > MAX_MODULES {
        return Err(in_file(Refused::TooLarge("modules", MAX_MODULES)));
    }
    let mut names = HashSet::new();
    let (mut types, mut members) = (0, 0);
    let mut out = Vec::new();
    for (number, (name, value)) in (1..).zip(entries) {
        let in_module = |refused: Refused| refused.failure(Place("module", number));
        if !is_module(name) {
            return Err(in_module(Refused::Malformed(
                "a module has no file name of one",
            )));
        }
        // Windows does not tell such names apart.
        if !names.insert(name.to_ascii_lowercase()) {
            return Err(in_module(Refused::Contradiction("a module is there twice")));
        }
        let [classes, enums] = exact(value, "module", ["classes", "enums"]).map_err(in_module)?;
        let classes = object(classes, "classes").map_err(in_module)?;
        let enums = object(enums, "enums").map_err(in_module)?;
        types += classes.len() + enums.len();
        if types > MAX_TYPES {
            return Err(in_module(Refused::TooLarge("types", MAX_TYPES)));
        }
        if classes.is_empty() && enums.is_empty() {
            return Err(in_module(Refused::Malformed("it has no types")));
        }
        let mut module = Module {
            name,
            classes: Vec::with_capacity(classes.len()),
            enums: Vec::with_capacity(enums.len()),
        };
        let mut count = |more: usize| {
            members += more;
            match members > MAX_MEMBERS {
                true => Err(Refused::TooLarge("members", MAX_MEMBERS)),
                false => Ok(()),
            }
        };
        for (number, (name, value)) in (1..).zip(classes) {
            let class = class(name, value)
                .and_then(|one| count(one.fields.len() + one.metadata.len()).map(|()| one));
            let class = class.map_err(|refused| refused.failure(Place("class", number)))?;
            module.classes.push(class);
        }
        for (number, (name, value)) in (1..).zip(enums) {
            let found =
                enumeration(name, value).and_then(|one| count(one.values.len()).map(|()| one));
            let found = found.map_err(|refused| refused.failure(Place("enum", number)))?;
            module.enums.push(found);
        }
        check_parents(&module).map_err(in_module)?;
        out.push(module);
    }
    Ok(out)
}

fn class<'t>(name: &'t str, value: &'t Json) -> Found<Class<'t>> {
    let name = type_name(name)?;
    let [parent, fields, metadata] = exact(value, "class", ["parent", "fields", "metadata"])?;
    let parent = match parent {
        Json::Null => None,
        parent => Some(text(parent, "parent")?),
    };
    let fields = object(fields, "fields")?.iter().map(|(name, offset)| {
        // The game has it as a signed number of 32 bits.
        let offset = match offset {
            Json::Integer(offset) => i32::try_from(*offset).ok(),
            _ => None,
        };
        let offset = offset.and_then(|offset| u32::try_from(offset).ok());
        let offset = offset.ok_or(Refused::Malformed(
            "the offset of a field is not a whole number from 0 to 2147483647",
        ))?;
        Ok((check_name(name)?, offset))
    });
    let fields = fields.collect::<Found<_>>()?;
    let Json::List(metadata) = metadata else {
        return Err(Refused::Field("metadata"));
    };
    Ok(Class {
        name,
        parent,
        fields,
        metadata: metadata.iter().map(metadata_entry).collect::<Found<_>>()?,
    })
}

fn metadata_entry(value: &Json) -> Found<Metadata<'_>> {
    let entries = object(value, "metadata")?;
    let kind = entries.iter().find(|(name, _)| name == "type");
    let kind = text(&kind.ok_or(Refused::Field("type"))?.1, "type")?;
    let named = || {
        let [_, name] = exact(value, "metadata", ["type", "name"])?;
        text(name, "name")
    };
    Ok(match kind {
        "Unknown" => Metadata::Unknown(named()?),
        "NetworkChangeCallback" => Metadata::NetworkChangeCallback(named()?),
        "NetworkVarNames" => {
            let [_, name, type_name] = exact(value, "metadata", ["type", "name", "type_name"])?;
            Metadata::NetworkVarNames {
                name: text(name, "name")?,
                type_name: text(type_name, "type_name")?,
            }
        }
        _ => return Err(Refused::Unsupported("this type of metadata")),
    })
}

fn enumeration<'t>(name: &'t str, value: &'t Json) -> Found<Enum<'t>> {
    let name = type_name(name)?;
    let [alignment, storage, values] = exact(value, "enum", ["alignment", "type", "members"])?;
    let alignment = match alignment {
        Json::Integer(alignment) => u8::try_from(*alignment).ok(),
        _ => None,
    };
    let alignment = alignment.ok_or(Refused::Field("alignment"))?;
    let storage = text(storage, "type")?;
    let expected = match alignment {
        1 => "uint8",
        2 => "uint16",
        4 => "uint32",
        8 => "uint64",
        _ => "unknown",
    };
    if storage != expected {
        return Err(Refused::Contradiction(
            "the type of an enum is not that of its alignment",
        ));
    }
    let values = object(values, "members")?
        .iter()
        .map(|(name, value)| match value {
            Json::Integer(value) => Ok((check_name(name)?, *value)),
            _ => Err(Refused::Malformed(
                "the value of an enum is not a whole number of 64 bits with a sign",
            )),
        });
    Ok(Enum {
        name,
        alignment,
        storage: (storage != "unknown").then_some(storage),
        values: values.collect::<Found<_>>()?,
    })
}

#[derive(Clone, Copy)]
enum Parent {
    Matching(usize),
    Inferred(usize),
    Unresolved,
}

impl Parent {
    fn as_str(self) -> &'static str {
        match self {
            Self::Matching(_) => "matching",
            Self::Inferred(_) => "inferred",
            Self::Unresolved => "unresolved",
        }
    }

    fn class(self) -> Option<usize> {
        match self {
            Self::Matching(at) | Self::Inferred(at) => Some(at),
            Self::Unresolved => None,
        }
    }
}

/// What the parent of each class is, or `None` for one without.
fn parents(module: &Module) -> Vec<Option<Parent>> {
    let classes = module.classes.iter().enumerate();
    let by_name: HashMap<&str, usize> = classes.map(|(at, one)| (one.name, at)).collect();
    let find = |(at, class): (usize, &Class)| {
        let parent = class.parent?;
        if let Some(&found) = by_name.get(parent) {
            return Some(Parent::Matching(found));
        }
        Some(match by_name.get(&*slug(parent)) {
            // Two names became one here, and the file only has the class that this is.
            Some(&found) if found != at => Parent::Inferred(found),
            _ => Parent::Unresolved,
        })
    };
    module.classes.iter().enumerate().map(find).collect()
}

/// Fails if a class derives from itself.
fn check_parents(module: &Module) -> Found<()> {
    let parents = parents(module);
    // The walk that first came to each class.
    let mut seen = vec![None; parents.len()];
    for walk in 0..parents.len() {
        let mut at = Some(walk);
        while let Some(class) = at {
            match seen[class] {
                Some(by) if by == walk => {
                    return Err(Refused::Contradiction("a class derives from itself"));
                }
                Some(_) => break,
                None => seen[class] = Some(walk),
            }
            at = parents[class].and_then(Parent::class);
        }
    }
    Ok(())
}

// The graph.

fn graph(modules: &[Module], module: &Module, file_bytes: usize) -> WbResult<Projection> {
    let mut out = Builder::default();
    let others = modules.iter().filter(|one| one.name != module.name);
    let others: Vec<&str> = others.map(|one| one.name).collect();
    let fields: usize = module.classes.iter().map(|one| one.fields.len()).sum();
    let values: usize = module.enums.iter().map(|one| one.values.len()).sum();
    let properties = json!({
        "file_bytes": file_bytes,
        "module_count": modules.len(),
        "other_modules": others,
        "class_count": module.classes.len(),
        "field_count": fields,
        "enum_count": module.enums.len(),
        "enum_value_count": values,
    });
    let module_key = format!("module:{}", escaped(module.name));
    out.node(SCHEMA_KEY, "cs2_dumper_schema", "", properties)?;
    out.node(&module_key, "module", module.name, json!({}))?;
    out.edge(SCHEMA_KEY, "contains", &module_key, 0);

    let key_of = |class: &Class| format!("{module_key}/class:{}", class.name);
    let (mut without_value, mut left_out) = (0, 0);
    for (order, (class, parent)) in module.classes.iter().zip(parents(module)).enumerate() {
        let key = key_of(class);
        let (metadata, omitted) = metadata(&class.metadata);
        left_out += omitted;
        let is_unknown = |one: &&Metadata| matches!(one, Metadata::Unknown(_));
        without_value += class.metadata.iter().filter(is_unknown).count();
        let properties = json!({
            "module": module.name,
            "parent": class.parent,
            "parent_resolution": parent.map(Parent::as_str),
            "metadata": (!metadata.is_empty()).then_some(metadata),
            "metadata_omitted": (omitted > 0).then_some(omitted),
        });
        out.node(&key, "class", class.name, properties)?;
        out.edge(&module_key, "contains", &key, order);
        if let Some(base) = parent.and_then(Parent::class) {
            out.edge(&key, "inherits", &key_of(&module.classes[base]), 0);
        }
        match parent {
            Some(Parent::Inferred(_)) => out.diagnostics.add(
                Code::InferredParent,
                key.clone(),
                "its parent is only found by the name that cs2-dumper makes of it, which another class can also have",
            ),
            Some(Parent::Unresolved) => out.diagnostics.add(
                Code::UnresolvedParent,
                key.clone(),
                "the module does not have its parent, which can be in another one",
            ),
            _ => {}
        }
        for (order, (name, offset)) in class.fields.iter().enumerate() {
            let field = format!("{key}/field:{}", escaped(name));
            out.node(&field, "field", name, json!({ "offset": offset }))?;
            out.edge(&key, "contains", &field, order);
        }
    }
    for (order, one) in (module.classes.len()..).zip(&module.enums) {
        let key = format!("{module_key}/enum:{}", one.name);
        let properties = json!({
            "module": module.name,
            "storage": one.storage,
            "alignment": one.alignment,
        });
        out.node(&key, "enum", one.name, properties)?;
        out.edge(&module_key, "contains", &key, order);
        if one.storage.is_none() {
            out.diagnostics.add(
                Code::UnknownStorage,
                key.clone(),
                "cs2-dumper does not know what the enum is stored as",
            );
        }
        for (order, (name, value)) in one.values.iter().enumerate() {
            let member = format!("{key}/value:{}", escaped(name));
            out.node(&member, "enum_value", name, json!({ "value": value }))?;
            out.edge(&key, "contains", &member, order);
        }
    }

    let mut add = |code, message: String| {
        out.diagnostics.add(code, SCHEMA_KEY.into(), message);
    };
    add(
        Code::NoBinaryIdentity,
        "the file names its module but does not have the hash of it, so only the importer does"
            .into(),
    );
    add(
        Code::NamesReplaced,
        "the names of classes and enums have `_` for every sign that is not a letter or digit, and of those that became the same only one is there".into(),
    );
    if fields == 0 {
        add(Code::NoLayout, "the module has no fields".into());
    } else {
        add(
            Code::TypesOmitted,
            "the file does not have the types and sizes of fields or the sizes of classes".into(),
        );
    }
    for (code, count, what) in [
        (
            Code::ModulesOmitted,
            others.len(),
            "other modules are not in the graph; import the file again for each",
        ),
        (
            Code::MetadataValuesOmitted,
            without_value,
            "entries of metadata only have a name, since cs2-dumper does not write their values",
        ),
        (
            Code::MetadataOmitted,
            left_out,
            "entries of metadata did not fit, and are not in the graph",
        ),
    ] {
        if count > 0 {
            add(code, format!("{count} {what}"));
        }
    }
    Ok(out.finish())
}

/// The entries that fit, and how many do not.
fn metadata(all: &[Metadata]) -> (Vec<Value>, usize) {
    let mut out = Vec::new();
    let mut bytes = 0;
    for one in all {
        let entry = match one {
            Metadata::Unknown(name) => json!({ "type": "Unknown", "name": name }),
            Metadata::NetworkChangeCallback(name) => {
                json!({ "type": "NetworkChangeCallback", "name": name })
            }
            Metadata::NetworkVarNames { name, type_name } => {
                json!({ "type": "NetworkVarNames", "name": name, "type_name": type_name })
            }
        };
        bytes += entry.to_string().len() + 1;
        if bytes > MAX_METADATA_BYTES {
            break;
        }
        out.push(entry);
    }
    let omitted = all.len() - out.len();
    (out, omitted)
}

#[derive(Default)]
struct Builder {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    diagnostics: Diagnostics<Code>,
}

impl Builder {
    /// Adds a node without the properties that are null.
    fn node(&mut self, key: &str, class: &str, name: &str, properties: Value) -> WbResult<()> {
        if key.len() > registry::MAX_TEXT_BYTES {
            let why = Refused::TooLarge("bytes in a path", registry::MAX_TEXT_BYTES);
            return Err(why.failure(FILE));
        }
        let Value::Object(properties) = properties else {
            unreachable!("properties are written as objects");
        };
        let properties = properties.into_iter().filter(|(_, value)| !value.is_null());
        self.nodes.push(Node {
            key: key.into(),
            class: class.into(),
            name: name.into(),
            transforms: Vec::new(),
            properties: properties.collect(),
        });
        Ok(())
    }

    fn edge(&mut self, from: &str, kind: &str, to: &str, ordinal: usize) {
        self.edges.push(Edge {
            from: from.into(),
            kind: kind.into(),
            to: to.into(),
            ordinal: u32::try_from(ordinal).unwrap_or(u32::MAX),
        });
    }

    fn finish(self) -> Projection {
        Projection {
            nodes: self.nodes,
            edges: self.edges,
            diagnostics: self.diagnostics.finish(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Code {
    NoBinaryIdentity,
    NoLayout,
    TypesOmitted,
    NamesReplaced,
    ModulesOmitted,
    InferredParent,
    UnresolvedParent,
    UnknownStorage,
    MetadataValuesOmitted,
    MetadataOmitted,
    InstancesInferred,
    OutliersOmitted,
}

impl DiagnosticCode for Code {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoBinaryIdentity => "no_binary_identity",
            Self::NoLayout => "no_layout",
            Self::TypesOmitted => "types_omitted",
            Self::NamesReplaced => "names_replaced",
            Self::ModulesOmitted => "modules_omitted",
            Self::InferredParent => "inferred_parent",
            Self::UnresolvedParent => "unresolved_parent",
            Self::UnknownStorage => "unknown_storage",
            Self::MetadataValuesOmitted => "metadata_values_omitted",
            Self::MetadataOmitted => "metadata_omitted",
            Self::InstancesInferred => "instances_inferred",
            Self::OutliersOmitted => "outliers_omitted",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::InferredParent
            | Self::UnresolvedParent
            | Self::UnknownStorage
            | Self::OutliersOmitted => Severity::Warning,
            _ => Severity::Info,
        }
    }
}
