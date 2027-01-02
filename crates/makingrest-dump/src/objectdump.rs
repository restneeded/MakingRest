//! Reads the object dump of an Unreal game (`UE4SS_ObjectDump.txt`), as UE4SS writes it, into the
//! semantic graph of the artifact registry. Nothing is stored here.
//!
//! The format is that of UE4SS 4.0.0 (30afe5f): `UE4SSProgram::dump_all_objects_and_properties`
//! and `UE4SS/src/ObjectDumper/ObjectToString.cpp`. The file is UTF-8 without a byte order mark,
//! and each line ends in `\n`. It has no header, version, or end.
//!
//! # Lines
//!
//! | what | line |
//! |---|---|
//! | object | `[ADDRESS] CLASS PATH [n: ] [c: ] [or: ]`, then `[sps: ]` of a class or struct, or `[f: ]` of a function |
//! | property | `[ADDRESS] CLASS PATH [o: ] [n: ] [c: ]`, `[owr: ]` since Unreal 4.25, then what its type refers to |
//! | enum value | `[0000000000000000] NAME [n: ] [v: ]`, after its enum |
//! | inner property | after its array or map, as a property, or only `CLASS PATH` if UE4SS does not know the type |
//!
//! In a map that is inside of another container, UE4SS writes no line end between the key and the
//! value. That is read too, unless it does not know the type of both.
//!
//! # Nodes
//!
//! | class | key | properties |
//! |---|---|---|
//! | `objectdump_document` | `objectdump` | `file_bytes`, `line_count`, `record_count`, `address_mode` |
//! | `package`, `object`, `class`, `struct`, `enum` | `object:PATH` | `path`, `object_class`, `parent_resolution` |
//! | `function` | `object:PATH` | `path`, `object_class`, `role`, and where it is |
//! | `property` | `property:PATH` | `path`, `type`, `offset`, `offset_status`, `field_mask`, `byte_mask`, `name_only` |
//! | `enum_value` | `ENUM/value:NAME` | `value` |
//!
//! Keys are escaped as in [`crate::registry`]. Things with the same path are told apart by their
//! order in the file, with `#2` and so on, and have an `occurrence`. A line that is there again
//! makes no other node, but the node has `line_occurrences`.
//!
//! The addresses of objects and properties are only right while that process runs. They are used
//! to find what the lines refer to, and are not in the graph.
//!
//! # Addresses of functions
//!
//! With `UseModuleOffsets = 1`, UE4SS writes `f` as an offset from the main executable, and as an
//! address otherwise. The file does not say which, so the importer has to ([`AddressMode`]). The
//! `role` is `unknown`: it can be an exec thunk or the interpreter. The `address_status` is:
//!
//! - `image_relative`: the importer said that these are offsets, and `rva` is one.
//! - `outside_image`: it said so, but `raw_address` cannot be in an image.
//! - `base_unknown`: `raw_address` is what the file has, and there is no RVA.
//! - `missing`: the address is 0.
//!
//! # Edges
//!
//! `contains` goes from an outer or owner to what is in it, and from the document to all without
//! one. `instance_of` goes to the class of an object, `inherits` to the base, `inner`, `key`, and
//! `value` from a container to its parts, and `references` from a property to its type. What the
//! file does not have, or has twice at one address, has no edge.

use crate::jmap::{hex, is_inside};
use crate::registry::{DiagnosticCode, Diagnostics, Keys, Projection, escaped};
use crate::usmap::cyclic;
use makingrest_bindb::registry::{self, Adapter, Edge, Node, Severity};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::collections::hash_map::Entry;

const DOCUMENT_KEY: &str = "objectdump";

/// The largest file that is read.
pub const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
/// How many lines are read, with those that are there again.
const MAX_LINES: usize = 1_000_000;
const MAX_LINE_BYTES: usize = 8 * 1024;
const MAX_NAME_BYTES: usize = registry::MAX_TEXT_BYTES;
/// How long the keys of all nodes and edges are together.
const MAX_KEY_BYTES: usize = 256 * 1024 * 1024;
/// Windows loads no image that is larger.
const MAX_IMAGE_BYTES: u64 = 0x8000_0000;
const BOM: &[u8] = b"\xef\xbb\xbf";

/// What the addresses of functions are. Only who made the dump knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AddressMode {
    /// Not known. Nothing is guessed from the numbers.
    #[default]
    Auto,
    /// Addresses in the process, with `UseModuleOffsets = 0`.
    Absolute,
    /// Offsets from the main executable, with `UseModuleOffsets = 1`.
    Rva,
}

impl AddressMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "unknown",
            Self::Absolute => "absolute",
            Self::Rva => "rva",
        }
    }
}

/// What a file has.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectDumpFile {
    /// Whether it has offsets or addresses that are only right for one build of a module.
    pub has_layout: bool,
    pub graph: Projection,
}

/// What to name as the adapter of an artifact with this graph. The version changes whenever
/// the same file gives another graph.
pub fn adapter() -> Adapter {
    Adapter {
        name: "ue4ss-objectdump".into(),
        version: "1".into(),
    }
}

/// Whether the first line is one of an object, as in every dump.
pub fn is_objectdump(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(BOM).unwrap_or(bytes);
    let start = &bytes[..bytes.len().min(MAX_LINE_BYTES)];
    let line = start.split(|b| *b == b'\n').next().unwrap_or_default();
    std::str::from_utf8(line)
        .ok()
        .and_then(|line| addressed(line.trim_end_matches('\r')))
        .is_some_and(|(_, rest)| {
            let (_, tags) = split_tags(rest);
            matches!(shape(tags), Some(Shape::Object))
        })
}

/// Whether this is the name that UE4SS gives the file.
pub fn is_objectdump_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("UE4SS_ObjectDump.txt")
}

/// Makes the graph of a file. The same bytes and mode always give the same one. What is damaged
/// or contradicts itself is refused as a whole.
pub fn parse(bytes: &[u8], mode: AddressMode) -> WbResult<ObjectDumpFile> {
    let mut line = 0;
    let file = read(bytes, &mut line).map_err(|refused| refused.failure(line))?;
    let mut out = Builder::default();
    out.file(&file, bytes.len(), mode, &mut line)
        .map_err(|refused| refused.failure(line))?;
    let graph = Projection {
        nodes: out.nodes,
        edges: out.edges,
        diagnostics: out.diagnostics.finish(),
    };
    registry::check_graph(&graph.nodes, &graph.edges, &graph.diagnostics)?;
    Ok(ObjectDumpFile {
        has_layout: file.has_layout(),
        graph,
    })
}

/// Why a file is refused. It does not repeat the file, which is untrusted.
#[derive(Clone, Copy)]
enum Refused {
    Malformed(&'static str),
    Contradiction(&'static str),
    TooLarge(&'static str, usize),
    Unsupported(&'static str),
}

type Found<T> = Result<T, Refused>;

impl Refused {
    fn failure(self, line: usize) -> TypedFailure {
        let at = match line {
            0 => "the file".to_string(),
            line => format!("line {line}"),
        };
        match self {
            Self::Malformed(why) => TypedFailure::new(
                "ObjectDumpInvalid",
                format!("{why}, in {at}"),
                "make the object dump again, and copy it only when UE4SS is done",
            ),
            Self::Contradiction(why) => TypedFailure::new(
                "ObjectDumpContradictory",
                format!("{why}, in {at}"),
                "make the object dump again, and pass the address mode that UE4SS was set to",
            ),
            Self::TooLarge(what, limit) => TypedFailure::new(
                "ObjectDumpTooLarge",
                format!("the file has more {what} than the limit of {limit}, in {at}"),
                "make the dump in the main menu, without loading all assets, or import a .jmap or .usmap file",
            ),
            Self::Unsupported(what) => TypedFailure::new(
                "ObjectDumpUnsupported",
                format!("{what} is not supported, in {at}"),
                "pass the file as UE4SS 4.0.0 wrote it",
            ),
        }
    }
}

// Reading lines.

/// The fields of a line, such as ` [n: 1] [c: 00007FF683722CC0]`. They were all checked.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Tags<'t>(&'t str);

impl<'t> Tags<'t> {
    fn all(self) -> impl Iterator<Item = (&'t str, &'t str)> {
        self.0
            .split(" [")
            .skip(1)
            .filter_map(|tag| tag.strip_suffix(']')?.split_once(": "))
    }

    fn get(self, name: &str) -> Option<&'t str> {
        self.all().find(|(one, _)| *one == name).map(|(_, v)| v)
    }

    fn pointer(self, name: &str) -> Option<u64> {
        pointer(self.get(name)?)
    }
}

/// An address as UE4SS writes it, always with 16 digits.
fn pointer(text: &str) -> Option<u64> {
    (text.len() == 16).then(|| unsigned(text)).flatten()
}

fn unsigned(text: &str) -> Option<u64> {
    // A sign would be read as a part of the number.
    let is_hex = text.bytes().all(|b| b.is_ascii_hexdigit());
    is_hex.then(|| u64::from_str_radix(text, 16).ok()).flatten()
}

/// UE4SS writes an offset as a signed number.
fn offset(text: &str) -> Option<i32> {
    match text.strip_prefix('-') {
        Some(digits) => i32::try_from(-i64::try_from(unsigned(digits)?).ok()?).ok(),
        None => i32::try_from(unsigned(text)?).ok(),
    }
}

/// Whether the text is right for the tag, and none if there is no such tag.
fn is_valid(name: &str, text: &str) -> Option<bool> {
    Some(match name {
        "c" | "or" | "sps" | "f" | "owr" | "ai" | "kp" | "vp" | "mc" | "df" | "pc" | "ic"
        | "ss" | "em" => pointer(text).is_some(),
        "n" => unsigned(text).is_some_and(|n| u32::try_from(n).is_ok()),
        "fm" | "bm" => unsigned(text).is_some_and(|n| u8::try_from(n).is_ok()),
        "o" => offset(text).is_some(),
        "v" => text.parse::<i64>().is_ok(),
        _ => return None,
    })
}

/// Splits a line into the names and the tags at its end. Names can have spaces and brackets.
fn split_tags(text: &str) -> (&str, Tags<'_>) {
    let mut end = text.len();
    while let Some(head) = text[..end].strip_suffix(']') {
        let Some(at) = head.rfind(" [") else { break };
        let is_tag = head[at + 2..]
            .split_once(": ")
            .is_some_and(|(name, _)| is_valid(name, "").is_some());
        if !is_tag {
            break;
        }
        end = at;
    }
    (&text[..end], Tags(&text[end..]))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Object,
    Property,
    Value,
}

/// What a line with these tags is. They always have the same order.
fn shape(tags: Tags) -> Option<Shape> {
    let mut names = Vec::new();
    for (name, text) in tags.all() {
        if !is_valid(name, text)? {
            return None;
        }
        names.push(name);
    }
    match &names[..] {
        ["n", "c", "or"] | ["n", "c", "or", "sps" | "f"] => Some(Shape::Object),
        ["n", "v"] => Some(Shape::Value),
        ["o", "n", "c", rest @ ..] => {
            let rest = rest.strip_prefix(&["owr"]).unwrap_or(rest);
            let is_known = matches!(
                rest,
                [] | ["ai" | "mc" | "df" | "pc" | "ic" | "ss" | "em"] | ["kp", "vp"] | ["fm", "bm"]
            );
            is_known.then_some(Shape::Property)
        }
        _ => None,
    }
}

/// Splits `[ADDRESS] ` off.
fn addressed(text: &str) -> Option<(u64, &str)> {
    let (address, rest) = text.strip_prefix('[')?.split_once("] ")?;
    Some((pointer(address)?, rest))
}

/// Where the next record in the same line begins.
fn next_record(text: &str) -> Option<usize> {
    text.match_indices('[')
        .map(|(at, _)| at)
        .find(|&at| at > 0 && addressed(&text[at..]).is_some())
}

fn checked_name(text: &str) -> Found<&str> {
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Object,
    Package,
    Class,
    Struct,
    Enum,
    Function,
    Property,
}

impl Kind {
    /// UE4SS only writes the name of the class, so one that a game adds is an `Object`.
    fn of(class: &str, tags: Tags) -> Self {
        match class {
            "Package" => Self::Package,
            "Class"
            | "BlueprintGeneratedClass"
            | "WidgetBlueprintGeneratedClass"
            | "AnimBlueprintGeneratedClass" => Self::Class,
            "ScriptStruct" | "UserDefinedStruct" => Self::Struct,
            "Enum" | "UserDefinedEnum" => Self::Enum,
            "Function" | "DelegateFunction" | "SparseDelegateFunction" => Self::Function,
            _ if tags.get("f").is_some() => Self::Function,
            _ => Self::Object,
        }
    }

    fn class(self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::Package => "package",
            Self::Class => "class",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Function => "function",
            Self::Property => "property",
        }
    }
}

struct Record<'t> {
    line: usize,
    address: u64,
    kind: Kind,
    class: &'t str,
    path: &'t str,
    /// Empty if the line only has the class and path.
    tags: Tags<'t>,
    /// Of an enum.
    values: Vec<(&'t str, i64)>,
    /// The record of the array or map that this is in, and as what.
    container: Option<(usize, &'static str)>,
    /// How many times the same line is there.
    count: usize,
}

/// An inner property that has to come next.
struct Wanted {
    container: usize,
    role: &'static str,
    address: u64,
}

#[derive(Default)]
struct File<'t> {
    records: Vec<Record<'t>>,
    lines: usize,
    record_count: usize,
    by_address: HashMap<u64, At>,
    /// By address, class, and path, to find a line that is there again.
    by_identity: HashMap<(u64, &'t str, &'t str), usize>,
    /// None if several have the path.
    by_path: HashMap<&'t str, Option<usize>>,
    wanted: Vec<Wanted>,
    /// Whether the last container is inside of another, where line ends are missing or doubled.
    is_nested: bool,
    /// The enum that values can follow, and the values of this line of it.
    open_enum: Option<(usize, Vec<(&'t str, i64)>)>,
    /// Whether properties have an owner, which is the same for the whole file.
    has_owners: Option<bool>,
}

/// What is at an address.
#[derive(Clone, Copy)]
enum At {
    One(usize),
    /// Different things were there while the dump was made.
    Several,
}

fn read<'t>(bytes: &'t [u8], line: &mut usize) -> Found<File<'t>> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(Refused::TooLarge("bytes", MAX_FILE_BYTES));
    }
    if bytes.starts_with(b"\xff\xfe") || bytes.starts_with(b"\xfe\xff") {
        return Err(Refused::Unsupported("UTF-16"));
    }
    let bytes = bytes.strip_prefix(BOM).unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| Refused::Malformed("it is not UTF-8"))?;
    if text.is_empty() {
        return Err(Refused::Malformed("it is empty"));
    }
    let text = text
        .strip_suffix('\n')
        .ok_or(Refused::Malformed("the last line has no end, so it is cut"))?;
    let mut file = File::default();
    for (number, one) in (1..).zip(text.split('\n')) {
        *line = number;
        if number > MAX_LINES {
            return Err(Refused::TooLarge("lines", MAX_LINES));
        }
        if one.len() > MAX_LINE_BYTES {
            return Err(Refused::TooLarge("bytes in a line", MAX_LINE_BYTES));
        }
        file.lines = number;
        file.line(one.strip_suffix('\r').unwrap_or(one), number)?;
    }
    file.close_enum()?;
    if !file.wanted.is_empty() {
        return Err(Refused::Malformed(
            "it ends before the inner property of a container",
        ));
    }
    Ok(file)
}

impl<'t> File<'t> {
    fn line(&mut self, mut text: &'t str, line: usize) -> Found<()> {
        if text.is_empty() && self.is_nested {
            return Ok(());
        }
        // Only a map in another container has its key and value in one line.
        while self.is_nested && !self.wanted.is_empty() {
            let Some(at) = next_record(text) else { break };
            self.record(&text[..at], line)?;
            text = &text[at..];
        }
        self.record(text, line)
    }

    fn record(&mut self, text: &'t str, line: usize) -> Found<()> {
        self.record_count += 1;
        let wanted = self.wanted.pop();
        let (address, names, tags, shape) = match (addressed(text), &wanted) {
            (Some((address, rest)), _) => {
                let (names, tags) = split_tags(rest);
                let shape = shape(tags).ok_or(Refused::Malformed("its fields are damaged"))?;
                (address, names, tags, shape)
            }
            (None, Some(wanted)) => (wanted.address, text, Tags(""), Shape::Property),
            (None, None) => return Err(Refused::Malformed("it does not begin with an address")),
        };
        if let Some(wanted) = &wanted
            && (shape != Shape::Property || address != wanted.address)
        {
            return Err(Refused::Malformed(
                "the inner property of a container has to be here",
            ));
        }
        if shape == Shape::Value {
            return self.value(address, names, tags);
        }
        self.close_enum()?;
        if address == 0 {
            return Err(Refused::Malformed("its address is 0"));
        }
        let (class, path) = names
            .split_once(' ')
            .ok_or(Refused::Malformed("it has no class or no path"))?;
        let (class, path) = (checked_name(class)?, checked_name(path)?);
        let kind = match shape {
            Shape::Property => Kind::Property,
            _ => Kind::of(class, tags),
        };
        if tags.0.is_empty() && !class.ends_with("Property") {
            return Err(Refused::Malformed(
                "the inner property of a container has to be here",
            ));
        }
        if kind == Kind::Property && !tags.0.is_empty() {
            let has_owner = tags.get("owr").is_some();
            if *self.has_owners.get_or_insert(has_owner) != has_owner {
                return Err(Refused::Contradiction(
                    "only some of the properties have an owner",
                ));
            }
        }
        let at = self.add(Record {
            line,
            address,
            kind,
            class,
            path,
            tags,
            values: Vec::new(),
            container: wanted.as_ref().map(|one| (one.container, one.role)),
            count: 1,
        })?;
        if kind == Kind::Enum {
            self.open_enum = Some((at, Vec::new()));
        }
        self.want(at, tags, wanted.is_some());
        Ok(())
    }

    /// Notes which inner properties follow.
    fn want(&mut self, at: usize, tags: Tags, is_inner: bool) {
        let of = |name| tags.pointer(name);
        let mut want = |role, address| {
            self.wanted.push(Wanted {
                container: at,
                role,
                address,
            });
        };
        let is_container = match (of("ai"), of("kp"), of("vp")) {
            (Some(inner), ..) => {
                if inner != 0 {
                    want("inner", inner);
                }
                true
            }
            (_, Some(key), Some(value)) => {
                // UE4SS writes both or none.
                if key != 0 && value != 0 {
                    want("value", value);
                    want("key", key);
                }
                true
            }
            _ => false,
        };
        if !is_inner {
            self.is_nested = false;
        } else if is_container {
            self.is_nested = true;
        }
    }

    /// Gives the place of the record, or of the same one if it was there before.
    fn add(&mut self, record: Record<'t>) -> Found<usize> {
        let at = self.records.len();
        match self
            .by_identity
            .entry((record.address, record.class, record.path))
        {
            Entry::Vacant(entry) => {
                entry.insert(at);
            }
            Entry::Occupied(entry) => {
                let first = &mut self.records[*entry.get()];
                if first.tags != record.tags {
                    return Err(Refused::Contradiction(
                        "the same object or property was there with other fields",
                    ));
                }
                first.count += 1;
                return Ok(*entry.get());
            }
        }
        self.by_address
            .entry(record.address)
            .and_modify(|found| *found = At::Several)
            .or_insert(At::One(at));
        if at == registry::MAX_NODES {
            return Err(Refused::TooLarge(
                "objects, properties, and values",
                registry::MAX_NODES,
            ));
        }
        self.by_path
            .entry(record.path)
            .and_modify(|found| *found = None)
            .or_insert(Some(at));
        self.records.push(record);
        Ok(at)
    }

    fn value(&mut self, address: u64, name: &'t str, tags: Tags) -> Found<()> {
        let name = checked_name(name)?;
        let value = tags.get("v").and_then(|text| text.parse().ok());
        match (&mut self.open_enum, value) {
            (Some((_, values)), Some(value)) if address == 0 => values.push((name, value)),
            _ => return Err(Refused::Malformed("a value does not follow an enum")),
        }
        Ok(())
    }

    fn close_enum(&mut self) -> Found<()> {
        let Some((at, values)) = self.open_enum.take() else {
            return Ok(());
        };
        let one = &mut self.records[at];
        if one.count == 1 {
            one.values = values;
        } else if one.values != values {
            return Err(Refused::Contradiction(
                "the same enum was there with other values",
            ));
        }
        Ok(())
    }

    fn has_layout(&self) -> bool {
        self.records
            .iter()
            .any(|one| one.tags.get("o").is_some() || one.tags.get("f").is_some())
    }

    fn find(&self, address: u64) -> Target {
        match self.by_address.get(&address) {
            _ if address == 0 => Target::Null,
            None => Target::Missing("the file does not have"),
            Some(At::Several) => Target::Missing("the file has several things at the address of"),
            Some(At::One(at)) => Target::Found(*at),
        }
    }
}

enum Target {
    Null,
    Missing(&'static str),
    Found(usize),
}

// Making the graph.

#[derive(Default)]
struct Builder {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    diagnostics: Diagnostics<Code>,
    key_bytes: usize,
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

    fn file(
        &mut self,
        file: &File,
        bytes: usize,
        mode: AddressMode,
        line: &mut usize,
    ) -> Found<()> {
        *line = 0;
        let functions = || file.records.iter().filter_map(|one| one.tags.pointer("f"));
        let has_functions = functions().any(|address| address != 0);
        if mode == AddressMode::Rva
            && has_functions
            && !functions().any(|address| (1..MAX_IMAGE_BYTES).contains(&address))
        {
            return Err(Refused::Contradiction(
                "no function has an offset that fits into an image, so these are not offsets",
            ));
        }
        let properties = json!({
            "file_bytes": bytes,
            "line_count": file.lines,
            "record_count": file.record_count,
            "address_mode": has_functions.then_some(mode.as_str()),
        });
        self.node(DOCUMENT_KEY, "objectdump_document", "", properties)?;
        self.about_document(file, mode, has_functions);

        let mut keys = Keys::default();
        let keyed: Vec<(String, usize)> = file
            .records
            .iter()
            .map(|one| {
                let space = match one.kind {
                    Kind::Property => "property",
                    _ => "object",
                };
                keys.take(format!("{space}:{}", escaped(one.path)))
            })
            .collect();
        for (key, count) in keys.repeated() {
            self.diagnostics.repeated(Code::DuplicatePath, &key, count);
        }
        let bases: Vec<Option<usize>> = file
            .records
            .iter()
            .map(|one| match file.find(one.tags.pointer("sps")?) {
                Target::Found(base) => Some(base),
                _ => None,
            })
            .collect();
        let is_cyclic = cyclic(&bases);
        for (at, one) in file.records.iter().enumerate() {
            *line = one.line;
            self.record(file, &keyed, at, is_cyclic[at], mode)?;
        }
        Ok(())
    }

    /// Says what is not known of the whole file.
    fn about_document(&mut self, file: &File, mode: AddressMode, has_functions: bool) {
        let mut add = |code, message: &str| {
            self.diagnostics.add(code, DOCUMENT_KEY.into(), message);
        };
        add(
            Code::NoBinaryIdentity,
            "the file does not name its module or game, so only the importer does",
        );
        add(
            Code::CompletenessUnknown,
            "the file has no end mark, so one that is cut after a whole line looks complete",
        );
        if file.records.iter().any(|one| one.tags.get("o").is_some()) {
            add(
                Code::OffsetsUnverified,
                "the offsets of properties are candidates that were not compared with the game",
            );
        }
        match mode {
            _ if !has_functions => {}
            AddressMode::Auto => add(
                Code::AddressModeUnknown,
                "the file does not say whether functions have addresses or offsets, so they have no RVA",
            ),
            AddressMode::Absolute => add(
                Code::BaseUnknown,
                "the file has no image base, so the addresses of functions have no RVA",
            ),
            AddressMode::Rva => {}
        }
    }

    fn record(
        &mut self,
        file: &File,
        keyed: &[(String, usize)],
        at: usize,
        is_cyclic: bool,
        mode: AddressMode,
    ) -> Found<()> {
        let one = &file.records[at];
        let (key, occurrence) = &keyed[at];
        let is_property = one.kind == Kind::Property;
        let class_field = if is_property { "type" } else { "object_class" };
        let mut properties = json!({
            "path": one.path,
            class_field: one.class,
            "occurrence": (*occurrence > 1).then_some(occurrence),
            "line_occurrences": (one.count > 1).then_some(one.count),
        });
        if one.count > 1 {
            let message = format!("the file has this line {} times", one.count);
            self.diagnostics
                .add(Code::RepeatedLine, key.clone(), message);
        }
        if matches!(file.by_address.get(&one.address), Some(At::Several)) {
            self.diagnostics.add(
                Code::ReusedAddress,
                key.clone(),
                "something else has the same address, so nothing is linked to it",
            );
        }
        let mask = |name| one.tags.get(name).and_then(unsigned);
        if is_property {
            let offset = one.tags.get("o").and_then(offset);
            properties["offset"] = json!(offset);
            properties["offset_status"] = json!(offset.map(|_| "candidate"));
            properties["field_mask"] = json!(mask("fm"));
            properties["byte_mask"] = json!(mask("bm"));
            properties["name_only"] = json!(one.tags.0.is_empty().then_some(true));
        }
        if one.kind == Kind::Function {
            properties["role"] = json!("unknown");
            if let Some(address) = one.tags.pointer("f") {
                self.located(key, address, mode, &mut properties);
            }
        }

        let outer = self.outer(file, key, one);
        let from = outer.map_or(DOCUMENT_KEY, |outer| &keyed[outer].0);
        self.edge(from, "contains", key, at)?;
        if let Some((container, role)) = one.container {
            self.edge(&keyed[container].0, role, key, 0)?;
        }
        if let Some(base) = one.tags.pointer("sps") {
            let resolution = if is_cyclic {
                self.diagnostics.add(
                    Code::CyclicParent,
                    key.clone(),
                    "by the addresses in the file, it derives from itself",
                );
                Some("cyclic")
            } else {
                // A game can have its own kinds of classes, which are only known as objects.
                let is_base = |base: &Record| base.kind == one.kind || base.kind == Kind::Object;
                match self.link(file, key, "base", base, Code::UnresolvedParent, is_base) {
                    Ok(Some(base)) => {
                        self.edge(key, "inherits", &keyed[base].0, 0)?;
                        Some("exact")
                    }
                    Ok(None) => None,
                    Err(NotLinked) => Some("unresolved"),
                }
            };
            properties["parent_resolution"] = json!(resolution);
        }
        if is_property {
            self.reference(file, keyed, key, one)?;
        } else if let Some(class) = one.tags.pointer("c") {
            let is_class =
                |class: &Record| class.kind != Kind::Property && last_name(class.path) == one.class;
            let code = Code::UnresolvedClass;
            if let Ok(Some(class)) = self.link(file, key, "class", class, code, is_class) {
                self.edge(key, "instance_of", &keyed[class].0, 0)?;
            }
        }

        let name = match outer {
            Some(outer) => &one.path[file.records[outer].path.len() + 1..],
            None if one.kind == Kind::Package => one.path,
            None => last_name(one.path),
        };
        self.node(key, one.kind.class(), name, properties)?;
        self.values(key, &one.values)
    }

    /// Finds what a pointer is to. What is there but cannot be meant is not taken.
    fn link(
        &mut self,
        file: &File,
        key: &str,
        what: &str,
        address: u64,
        code: Code,
        is_right: impl Fn(&Record) -> bool,
    ) -> Result<Option<usize>, NotLinked> {
        let (code, why) = match file.find(address) {
            Target::Null => return Ok(None),
            Target::Found(at) if is_right(&file.records[at]) => return Ok(Some(at)),
            Target::Found(_) => (
                Code::MismatchedPointer,
                "something else is at the address of",
            ),
            Target::Missing(why) => (code, why),
        };
        self.diagnostics
            .add(code, key.into(), format!("{why} its {what}"));
        Err(NotLinked)
    }

    /// What contains a record. Before Unreal 4.25, only the path says so for a property.
    fn outer(&mut self, file: &File, key: &str, one: &Record) -> Option<usize> {
        let tag = match one.kind {
            Kind::Property => "owr",
            _ => "or",
        };
        let is_outer = |outer: &Record| is_inside(one.path, outer.path);
        if let Some(address) = one.tags.pointer(tag) {
            let code = Code::UnresolvedOuter;
            return self
                .link(file, key, "outer", address, code, is_outer)
                .unwrap_or_default();
        }
        if let Some((container, _)) = one.container
            && is_outer(&file.records[container])
        {
            return Some(container);
        }
        let end = one.path.rfind(['.', ':']).unwrap_or(0);
        let found = file.by_path.get(&one.path[..end]).copied().flatten();
        let (code, message) = match found {
            Some(_) => (Code::InferredOuter, "only its path says what it is in"),
            None => (
                Code::UnresolvedOuter,
                "the file does not have one thing with the path of its outer",
            ),
        };
        self.diagnostics.add(code, key.into(), message);
        // A path such as `A.:B` does not name what is in `A.`.
        found.filter(|&at| is_outer(&file.records[at]))
    }

    /// Adds an edge to the class, struct, enum, or function in the type of a property.
    fn reference(
        &mut self,
        file: &File,
        keyed: &[(String, usize)],
        key: &str,
        one: &Record,
    ) -> Found<()> {
        // The class of a field is not an object, so the file never has it.
        if one.class == "FieldPathProperty" {
            return Ok(());
        }
        for (tag, kind) in [
            ("mc", Kind::Class),
            ("pc", Kind::Class),
            ("ic", Kind::Class),
            ("ss", Kind::Struct),
            ("em", Kind::Enum),
            ("df", Kind::Function),
        ] {
            let Some(address) = one.tags.pointer(tag) else {
                continue;
            };
            // A game can have its own kinds of classes, which are only known as objects.
            let is_right = |found: &Record| found.kind == kind || found.kind == Kind::Object;
            let code = Code::UnresolvedReference;
            if let Ok(Some(found)) = self.link(file, key, "type", address, code, is_right) {
                self.edge(key, "references", &keyed[found].0, 0)?;
            }
        }
        Ok(())
    }

    /// Adds where a function is to its properties.
    fn located(&mut self, key: &str, address: u64, mode: AddressMode, properties: &mut Value) {
        let status = match mode {
            AddressMode::Rva if (1..MAX_IMAGE_BYTES).contains(&address) => {
                properties["rva"] = json!(address);
                "image_relative"
            }
            // An address of 0 is not 0 here, since the base was subtracted from it.
            AddressMode::Rva => {
                properties["raw_address"] = json!(hex(address));
                self.diagnostics.add(
                    Code::OutsideImage,
                    key.into(),
                    "its offset is not in the image, such as when it is in another module",
                );
                "outside_image"
            }
            _ if address == 0 => {
                self.diagnostics
                    .add(Code::MissingAddress, key.into(), "its address is 0");
                "missing"
            }
            // The document says this once for all.
            _ => {
                properties["raw_address"] = json!(hex(address));
                "base_unknown"
            }
        };
        properties["address_status"] = json!(status);
    }

    fn values(&mut self, owner: &str, values: &[(&str, i64)]) -> Found<()> {
        let mut keys = Keys::default();
        for (order, (name, value)) in values.iter().enumerate() {
            let (key, occurrence) = keys.take(format!("{owner}/value:{}", escaped(name)));
            let properties = json!({
                "value": value,
                "occurrence": (occurrence > 1).then_some(occurrence),
            });
            self.node(&key, "enum_value", name, properties)?;
            self.edge(owner, "contains", &key, order)?;
        }
        for (key, count) in keys.repeated() {
            self.diagnostics
                .repeated(Code::DuplicateEnumValue, &key, count);
        }
        Ok(())
    }
}

/// A diagnostic says why.
struct NotLinked;

fn last_name(path: &str) -> &str {
    let name = path.rsplit(['.', ':']).next().unwrap_or(path);
    if name.is_empty() { path } else { name }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Code {
    NoBinaryIdentity,
    CompletenessUnknown,
    OffsetsUnverified,
    AddressModeUnknown,
    BaseUnknown,
    RepeatedLine,
    DuplicatePath,
    DuplicateEnumValue,
    ReusedAddress,
    MismatchedPointer,
    OutsideImage,
    MissingAddress,
    InferredOuter,
    UnresolvedOuter,
    UnresolvedClass,
    UnresolvedParent,
    CyclicParent,
    UnresolvedReference,
}

impl DiagnosticCode for Code {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoBinaryIdentity => "no_binary_identity",
            Self::CompletenessUnknown => "completeness_unknown",
            Self::OffsetsUnverified => "offsets_unverified",
            Self::AddressModeUnknown => "address_mode_unknown",
            Self::BaseUnknown => "base_unknown",
            Self::RepeatedLine => "repeated_line",
            Self::DuplicatePath => "duplicate_path",
            Self::DuplicateEnumValue => "duplicate_enum_value",
            Self::ReusedAddress => "reused_address",
            Self::MismatchedPointer => "mismatched_pointer",
            Self::OutsideImage => "outside_image",
            Self::MissingAddress => "missing_address",
            Self::InferredOuter => "inferred_outer",
            Self::UnresolvedOuter => "unresolved_outer",
            Self::UnresolvedClass => "unresolved_class",
            Self::UnresolvedParent => "unresolved_parent",
            Self::CyclicParent => "cyclic_parent",
            Self::UnresolvedReference => "unresolved_reference",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::NoBinaryIdentity
            | Self::CompletenessUnknown
            | Self::OffsetsUnverified
            | Self::RepeatedLine
            | Self::InferredOuter => Severity::Info,
            _ => Severity::Warning,
        }
    }
}
