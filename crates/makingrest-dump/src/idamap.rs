//! Reads the IDA mappings of an Unreal game (`.idmap`), as Dumper-7 writes them, into the
//! semantic graph of the artifact registry. Nothing is stored here.
//!
//! The file names native addresses of one module, and the layouts of the reflected types. It
//! does not say which module, game, or build that is, so the importer has to. Nothing here was
//! compared with the module or a running game.
//!
//! Only version 2 of the format is read, which is what Dumper-7 7.1.0 writes. The layout of
//! version 1 is not in its source.
//!
//! # Nodes
//!
//! | class | key | properties |
//! |---|---|---|
//! | `idamap_document` | `idamap` | `format_version`, `address_base`, `file_bytes`, `string_count`, `enum_count`, `type_count`, `global_count`, `vtable_count`, `function_count` |
//! | `type` | `type:NAME` | `size`, `alignment`, `parent`, `parent_resolution`, `parent_candidates` |
//! | `field` | `TYPE/field:NAME` | `type`, `offset`, `size`, `array_dim`, `pointer`, `bit` |
//! | `enum` | `enum:NAME` | `underlying_size` |
//! | `enum_value` | `ENUM/value:NAME` | `value` |
//! | `global` | `global:NAME` | `rva`, `symbol`, `type` |
//! | `vtable` | `vtable:NAME` | `rva`, `symbol`, `super_rva`, `owner`, `owner_resolution`, `owner_candidates` |
//! | `function` | `function:OWNER::NAME` | `rva`, `symbol`, `role`, `owner`, `owner_resolution`, `owner_candidates`, `cpp_signature`, `signature` |
//!
//! Keys are as in [`crate::registry`], with `occurrence` and `#2` for the second thing of a name.
//! The format does not tell a class from a struct. An `rva` counts from the base of the image.
//! `size` of a field is that of one element. `symbol` is the name the tool gives the address in
//! IDA, which is mangled for a function.
//!
//! The `role` of every function is `exec_thunk`: the address is that of what the script VM
//! calls, not of the native function behind it. When several functions have one thunk,
//! Dumper-7 only writes the first, so a function that is missing here can still be native.
//!
//! # Edges
//!
//! `contains` goes from the document to all but fields and enum values, and from types and
//! enums to those. `inherits` goes to the base, `has_vtable` from a type to its vtable, and
//! `has_function` from a type to its functions. What is missing or ambiguous has no edge but a
//! resolution of `ambiguous`, `unresolved`, or for a base `cyclic`. `inferred` is a name that
//! only matches in another case, or without the package that Dumper-7 puts before it.
//!
//! # Duplicates
//!
//! Dumper-7 writes types of different packages with the same name, so those are kept as
//! ambiguous, and so are their vtables. Any other name or address that is there twice
//! contradicts itself, and the file is refused.

use crate::registry::{DiagnosticCode, Diagnostics, Keys, Projection, escaped};
use crate::usmap::{Index, Resolved, cyclic};
use makingrest_bindb::registry::{self, Adapter, Edge, Node, Severity};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const MAGIC: u8 = 0xd7;
const VERSION: u8 = 2;
const HEADER_BYTES: usize = 51;
const DOCUMENT_KEY: &str = "idamap";
/// Says that there is no text, or no address of a base vtable.
const NONE: u32 = u32::MAX;

const MAX_STRINGS: usize = 2_000_000;
const MAX_NAME_BYTES: usize = registry::MAX_TEXT_BYTES;
/// How long all texts are together, counted each time one is used. A short file can use a long
/// text very often.
const MAX_USED_TEXT_BYTES: usize = 64 * 1024 * 1024;
/// How long a signature can be as JSON. Two of them and the names fit into the properties of
/// one node.
const MAX_SIGNATURE_BYTES: usize = 4096;
/// Windows loads no image that is larger.
const MAX_IMAGE_BYTES: u32 = 0x8000_0000;

/// What a file has.
#[derive(Debug, Clone, PartialEq)]
pub struct IdamapFile {
    /// The version of the format.
    pub version: String,
    pub graph: Projection,
}

/// What to name as the adapter of an artifact with this graph. The version changes whenever
/// the same file gives another graph.
pub fn adapter() -> Adapter {
    Adapter {
        name: "unreal-idamap".into(),
        version: "1".into(),
    }
}

/// Whether the bytes begin as IDA mappings of any version do. The first byte alone says
/// little, so this also looks at where the texts begin.
pub fn is_idamap(bytes: &[u8]) -> bool {
    bytes.first() == Some(&MAGIC)
        && bytes.get(2) == Some(&0)
        && bytes.get(7..11) == Some(&(HEADER_BYTES as u32).to_le_bytes())
}

/// Makes the graph of a file. The same bytes always give the same one. What is damaged or
/// contradicts itself is refused as a whole.
pub fn parse(bytes: &[u8]) -> WbResult<IdamapFile> {
    let mut at = Place("the header", 0);
    let contents = contents(bytes, &mut at).map_err(|refused| refused.failure(at))?;
    let mut out = Builder::default();
    out.contents(&contents, bytes.len());
    let graph = Projection {
        nodes: out.nodes,
        edges: out.edges,
        diagnostics: out.diagnostics.finish(),
    };
    registry::check_graph(&graph.nodes, &graph.edges, &graph.diagnostics)?;
    Ok(IdamapFile {
        version: VERSION.to_string(),
        graph,
    })
}

/// A part of the file, and which one if there are several.
#[derive(Clone, Copy)]
struct Place(&'static str, usize);

/// Why a file is refused. It does not repeat the file, which is untrusted.
enum Refused {
    Malformed(&'static str),
    Contradiction(&'static str),
    TooLarge(&'static str, usize),
    Unsupported(u8),
}

impl Refused {
    fn failure(self, at: Place) -> TypedFailure {
        let at = match at {
            Place(what, 0) => what.to_string(),
            Place(what, number) => format!("{what} {number}"),
        };
        match self {
            Self::Malformed(why) => TypedFailure::new(
                "IdamapInvalid",
                format!("{why}, in {at}"),
                "make the .idmap file again, and copy it only when Dumper-7 is done",
            ),
            Self::Contradiction(why) => TypedFailure::new(
                "IdamapContradictory",
                format!("{why}, in {at}"),
                "make the .idmap file again with an unchanged Dumper-7",
            ),
            Self::TooLarge(what, limit) => TypedFailure::new(
                "IdamapTooLarge",
                format!("the file has more {what} than the limit of {limit}, in {at}"),
                "make the mappings when fewer types are loaded, such as in the main menu",
            ),
            Self::Unsupported(version) => TypedFailure::new(
                "IdamapUnsupported",
                format!("version {version} of the format is not supported, in {at}"),
                "make the mappings with Dumper-7 7.1.0, which writes version 2",
            ),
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

    fn u8(&mut self) -> Found<u8> {
        self.array().map(|[byte]| byte)
    }

    fn u32(&mut self) -> Found<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn size(&mut self) -> Found<usize> {
        usize::try_from(self.u32()?).map_err(|_| "a size is too large".into())
    }

    /// A signed number that cannot be negative.
    fn positive(&mut self) -> Found<u32> {
        let number = i32::from_le_bytes(self.array()?);
        u32::try_from(number).map_err(|_| "a size, offset, or count is negative".into())
    }

    /// An address of something, or 0 if the tool did not find it.
    fn rva(&mut self) -> Found<u32> {
        in_image(self.u32()?)
    }

    /// Fails if `count` things of at least `least` bytes each do not fit into the rest.
    fn fits(&self, count: usize, least: usize) -> Found<()> {
        if count > self.0.len() / least {
            return Err("the data ends too early".into());
        }
        Ok(())
    }
}

fn in_image(rva: u32) -> Found<u32> {
    if rva >= MAX_IMAGE_BYTES {
        // The tool cuts addresses to 32 bits, so those of another module also end up here.
        return Err("an address is not inside of the module".into());
    }
    Ok(rva)
}

// The contents.

struct Enum<'a> {
    name: &'a str,
    underlying_size: u8,
    values: Vec<(&'a str, i64)>,
}

struct Member<'a> {
    ty: &'a str,
    name: &'a str,
    offset: u32,
    size: u32,
    array_dim: u32,
    is_pointer: bool,
    bit: Option<u8>,
}

struct Struct<'a> {
    name: &'a str,
    parent: Option<&'a str>,
    size: u32,
    alignment: u32,
    members: Vec<Member<'a>>,
}

struct Global<'a> {
    name: &'a str,
    ty: &'a str,
    rva: u32,
}

struct VTable<'a> {
    name: &'a str,
    rva: u32,
    parent: Option<u32>,
}

struct Function<'a> {
    name: &'a str,
    symbol: &'a str,
    rva: u32,
    cpp_signature: Option<&'a str>,
    signature: Option<Value>,
}

struct Contents<'a> {
    strings: usize,
    enums: Vec<Enum<'a>>,
    structs: Vec<Struct<'a>>,
    globals: Vec<Global<'a>>,
    vtables: Vec<VTable<'a>>,
    functions: Vec<Function<'a>>,
}

/// How many things a part of the file has, and where it begins.
struct Section {
    count: usize,
    offset: usize,
}

fn contents<'a>(file: &'a [u8], at: &mut Place) -> Found<Contents<'a>> {
    let mut bytes = Bytes(file);
    if bytes.u8()? != MAGIC {
        return Err("the file does not begin as a .idmap file does".into());
    }
    let version = bytes.u8()?;
    if version != VERSION {
        return Err(Refused::Unsupported(version));
    }
    if bytes.u8()? != 0 {
        return Err("the reserved byte is used".into());
    }
    let mut sections = Vec::with_capacity(6);
    for _ in 0..6 {
        sections.push(Section {
            count: bytes.size()?,
            offset: bytes.size()?,
        });
    }
    let [strings, enums, structs, globals, vtables, functions] = &sections[..] else {
        unreachable!("six were just read");
    };

    let mut reader = Reader {
        file: file.len(),
        bytes,
        strings: Vec::new(),
        text_bytes: 0,
        nodes: 1,
    };
    *at = Place("the texts", 0);
    // The size of this one is in bytes.
    reader.begins(strings)?;
    let data = reader.bytes.take(strings.count)?;
    reader.read_strings(data)?;

    *at = Place("the enums", 0);
    reader.section(enums, 9)?;
    let mut out = Contents {
        strings: reader.strings.len(),
        enums: Vec::with_capacity(enums.count),
        structs: Vec::new(),
        globals: Vec::new(),
        vtables: Vec::new(),
        functions: Vec::new(),
    };
    for number in 1..=enums.count {
        *at = Place("enum", number);
        out.enums.push(reader.one_enum()?);
    }

    *at = Place("the types", 0);
    reader.section(structs, 20)?;
    out.structs.reserve_exact(structs.count);
    for number in 1..=structs.count {
        *at = Place("type", number);
        out.structs.push(reader.one_struct()?);
    }

    let mut addresses = Addresses::default();
    *at = Place("the globals", 0);
    reader.section(globals, 12)?;
    let mut names = HashSet::new();
    for number in 1..=globals.count {
        *at = Place("global", number);
        let global = reader.global()?;
        if !names.insert(global.name) {
            return Err(Refused::Contradiction("a global is there twice"));
        }
        if global.rva != 0 {
            addresses.add(global.rva, false)?;
        }
        out.globals.push(global);
    }

    *at = Place("the vtables", 0);
    reader.section(vtables, 12)?;
    // Types of different packages can have one name, and then so do their vtables.
    let mut left: HashMap<&str, usize> = HashMap::new();
    for one in &out.structs {
        *left.entry(one.name).or_default() += 1;
    }
    let mut names = HashSet::new();
    for number in 1..=vtables.count {
        *at = Place("vtable", number);
        let vtable = reader.vtable()?;
        let owner = vtable_owner(vtable.name).and_then(|owner| left.get_mut(owner));
        let is_first = names.insert(vtable.name);
        let is_expected = match owner {
            Some(left) => {
                let is_expected = *left > 0;
                *left = left.saturating_sub(1);
                is_expected
            }
            None => is_first,
        };
        if !is_expected {
            return Err(Refused::Contradiction(
                "there are more vtables of a name than types",
            ));
        }
        addresses.add(vtable.rva, true)?;
        out.vtables.push(vtable);
    }

    *at = Place("the functions", 0);
    reader.section(functions, 20)?;
    let mut names = HashSet::new();
    for number in 1..=functions.count {
        *at = Place("function", number);
        let function = reader.function()?;
        if !names.insert(function.name) {
            return Err(Refused::Contradiction("a function is there twice"));
        }
        addresses.add(function.rva, false)?;
        out.functions.push(function);
    }

    *at = Place("the end of the file", 0);
    if !reader.bytes.0.is_empty() {
        return Err("there is more data than there should be".into());
    }
    Ok(out)
}

/// What is at each address. Only vtables can share one, since linkers fold equal ones.
#[derive(Default)]
struct Addresses(HashMap<u32, bool>);

impl Addresses {
    fn add(&mut self, rva: u32, is_vtable: bool) -> Found<()> {
        match self.0.insert(rva, is_vtable) {
            None => Ok(()),
            Some(true) if is_vtable => Ok(()),
            Some(_) => Err(Refused::Contradiction(
                "an address already belongs to something else",
            )),
        }
    }
}

struct Reader<'a> {
    /// How many bytes the whole file has.
    file: usize,
    bytes: Bytes<'a>,
    /// Every text by where it begins, in that order.
    strings: Vec<(u32, &'a str)>,
    text_bytes: usize,
    nodes: usize,
}

impl<'a> Reader<'a> {
    /// The parts follow each other without gaps, so each begins where the last one ended.
    fn begins(&self, section: &Section) -> Found<()> {
        if self.file - self.bytes.0.len() == section.offset {
            return Ok(());
        }
        Err("it does not begin where the part before it ends".into())
    }

    fn section(&self, section: &Section, least: usize) -> Found<()> {
        self.begins(section)?;
        self.bytes.fits(section.count, least)?;
        self.check_nodes(section.count)
    }

    fn check_nodes(&self, more: usize) -> Found<()> {
        if more > registry::MAX_NODES - self.nodes {
            return Err(Refused::TooLarge(
                "types, members, and symbols",
                registry::MAX_NODES,
            ));
        }
        Ok(())
    }

    /// Counts a node whose key has the name of its owner.
    fn add_node(&mut self, owner: &str) -> Found<()> {
        self.check_nodes(1)?;
        self.nodes += 1;
        self.use_text(owner)
    }

    fn use_text(&mut self, text: &str) -> Found<()> {
        self.text_bytes += text.len();
        if self.text_bytes > MAX_USED_TEXT_BYTES {
            return Err(Refused::TooLarge("bytes of texts", MAX_USED_TEXT_BYTES));
        }
        Ok(())
    }

    fn read_strings(&mut self, data: &'a [u8]) -> Found<()> {
        let mut rest = Bytes(data);
        while !rest.0.is_empty() {
            if self.strings.len() == MAX_STRINGS {
                return Err(Refused::TooLarge("texts", MAX_STRINGS));
            }
            let at = u32::try_from(data.len() - rest.0.len());
            let at = at.map_err(|_| "a size is too large")?;
            let size = u16::from_le_bytes(rest.array()?);
            let text = std::str::from_utf8(rest.take(size.into())?);
            self.strings
                .push((at, text.map_err(|_| "a text is not UTF-8")?));
        }
        Ok(())
    }

    fn text_at(&mut self, at: u32) -> Found<&'a str> {
        let found = self.strings.binary_search_by_key(&at, |one| one.0);
        let found = found.map_err(|_| "a text is used that the file does not have")?;
        let text = self.strings[found].1;
        self.use_text(text)?;
        Ok(text)
    }

    /// A text that fits into the registry, but can be empty.
    fn short_text(&mut self) -> Found<&'a str> {
        let at = self.bytes.u32()?;
        self.short_text_at(at)
    }

    fn short_text_at(&mut self, at: u32) -> Found<&'a str> {
        let text = self.text_at(at)?;
        if text.len() > MAX_NAME_BYTES {
            return Err(Refused::TooLarge("bytes in a name", MAX_NAME_BYTES));
        }
        if text.contains(char::is_control) {
            return Err("a name has control characters".into());
        }
        Ok(text)
    }

    fn name(&mut self) -> Found<&'a str> {
        let at = self.bytes.u32()?;
        self.name_at(at)
    }

    fn name_at(&mut self, at: u32) -> Found<&'a str> {
        let name = self.short_text_at(at)?;
        if name.trim().is_empty() {
            return Err("a name is empty".into());
        }
        Ok(name)
    }

    fn signature(&mut self) -> Found<Option<&'a str>> {
        let text = match self.bytes.u32()? {
            NONE => return Ok(None),
            at => self.text_at(at)?,
        };
        Ok(Some(text).filter(|text| !text.is_empty()))
    }

    /// How many members or values follow, of `least` bytes each.
    fn members(&mut self, least: usize) -> Found<usize> {
        let count = self.bytes.positive()? as usize;
        self.bytes.fits(count, least)?;
        self.check_nodes(count)?;
        Ok(count)
    }

    fn one_enum(&mut self) -> Found<Enum<'a>> {
        let name = self.name()?;
        self.add_node("")?;
        let underlying_size = self.bytes.u8()?;
        if underlying_size > 8 {
            return Err("the numbers of the enum are too large".into());
        }
        let count = self.members(12)?;
        let mut values = Vec::with_capacity(count);
        let mut names = HashSet::with_capacity(count);
        for _ in 0..count {
            let value = self.name()?;
            self.add_node(name)?;
            if !names.insert(value) {
                return Err(Refused::Contradiction("a value is there twice"));
            }
            values.push((value, i64::from_le_bytes(self.bytes.array()?)));
        }
        Ok(Enum {
            name,
            underlying_size,
            values,
        })
    }

    fn one_struct(&mut self) -> Found<Struct<'a>> {
        let name = self.name()?;
        self.add_node("")?;
        let parent = match self.bytes.u32()? {
            NONE => None,
            at => Some(self.name_at(at)?),
        };
        let (size, alignment) = (self.bytes.positive()?, self.bytes.positive()?);
        let count = self.members(22)?;
        let mut members = Vec::with_capacity(count);
        let mut names = HashSet::with_capacity(count);
        for _ in 0..count {
            let member = self.member()?;
            self.add_node(name)?;
            if !names.insert(member.name) {
                return Err(Refused::Contradiction("a member is there twice"));
            }
            members.push(member);
        }
        Ok(Struct {
            name,
            parent,
            size,
            alignment,
            members,
        })
    }

    fn member(&mut self) -> Found<Member<'a>> {
        Ok(Member {
            ty: self.short_text()?,
            name: self.name()?,
            offset: self.bytes.positive()?,
            size: self.bytes.positive()?,
            array_dim: self.bytes.positive()?,
            is_pointer: match self.bytes.u8()? {
                0 => false,
                1 => true,
                _ => return Err("whether a member is a pointer is neither yes nor no".into()),
            },
            bit: match self.bytes.u8()? {
                0xff => None,
                bit @ 0..64 => Some(bit),
                _ => return Err("the bit of a member is too large".into()),
            },
        })
    }

    fn global(&mut self) -> Found<Global<'a>> {
        self.add_node("")?;
        Ok(Global {
            rva: self.bytes.rva()?,
            ty: self.short_text()?,
            name: self.name()?,
        })
    }

    /// An address that has to be known.
    fn known_rva(&mut self) -> Found<u32> {
        match self.bytes.rva()? {
            0 => Err("an address is missing".into()),
            rva => Ok(rva),
        }
    }

    fn vtable(&mut self) -> Found<VTable<'a>> {
        self.add_node("")?;
        Ok(VTable {
            rva: self.known_rva()?,
            parent: match self.bytes.u32()? {
                NONE => None,
                rva => Some(in_image(rva)?),
            },
            name: self.name()?,
        })
    }

    fn function(&mut self) -> Found<Function<'a>> {
        self.add_node("")?;
        Ok(Function {
            symbol: self.name()?,
            name: self.name()?,
            rva: self.known_rva()?,
            cpp_signature: self.signature()?,
            signature: match self.signature()? {
                Some(text) => Some(signature(text).ok_or("a signature is damaged")?),
                None => None,
            },
        })
    }
}

/// Reads the signature that is meant for tools without a C++ parser. Its parts are the result
/// and then each parameter.
fn signature(text: &str) -> Option<Value> {
    let flag = |text: &str| match text {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    };
    let mut parts = text.split('\x1e');
    let result: Vec<&str> = parts.next()?.split('\x1f').collect();
    let [ty, is_pointer, is_static] = result[..] else {
        return None;
    };
    let mut parameters = Vec::new();
    for part in parts {
        let part: Vec<&str> = part.split('\x1f').collect();
        let [ty, name, is_pointer, array_dim] = part[..] else {
            return None;
        };
        parameters.push(json!({
            "type": ty,
            "name": name,
            "pointer": flag(is_pointer)?,
            "array_dim": array_dim.parse::<u32>().ok()?,
        }));
    }
    Some(json!({
        "returns": { "type": ty, "pointer": flag(is_pointer)? },
        "static": flag(is_static)?,
        "parameters": parameters,
    }))
}

fn vtable_owner(name: &str) -> Option<&str> {
    name.strip_suffix("_VFT").filter(|owner| !owner.is_empty())
}

/// The class in a symbol such as `_ZN6AActor9execSpawnEv`.
fn mangled_class(symbol: &str) -> Option<&str> {
    let rest = symbol.strip_prefix("_ZN")?;
    let digits = rest.find(|c: char| !c.is_ascii_digit())?;
    let size = rest[..digits].parse().ok()?;
    rest[digits..].get(..size).filter(|class| !class.is_empty())
}

/// The type that has a function. A type whose name is not the only one of its kind has its
/// package before it here, but not in the symbol.
fn function_owner(owner: &str, symbol: &str, types: &Index) -> Resolved {
    let found = types.find(owner);
    if !matches!(found, Resolved::Missing) {
        return found;
    }
    let class = mangled_class(symbol).filter(|class| {
        owner
            .strip_suffix(class)
            .is_some_and(|package| package.ends_with('_'))
    });
    match class.map(|class| types.find(class)) {
        Some(Resolved::Exact(at)) => Resolved::Inferred(at),
        Some(found) => found,
        None => Resolved::Missing,
    }
}

// Making the graph.

#[derive(Default)]
struct Builder {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    diagnostics: Diagnostics<Code>,
    /// How many things the document contains so far.
    contained: usize,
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

    /// Adds a node that the document contains.
    fn top(&mut self, key: &str, class: &str, name: &str, properties: Value) {
        self.node(key, class, name, properties);
        self.edge(DOCUMENT_KEY, "contains", key, self.contained);
        self.contained += 1;
    }

    fn edge(&mut self, from: &str, kind: &str, to: &str, ordinal: usize) {
        self.edges.push(Edge {
            from: from.into(),
            kind: kind.into(),
            to: to.into(),
            ordinal: u32::try_from(ordinal).unwrap_or(u32::MAX),
        });
    }

    fn contents(&mut self, contents: &Contents, file_bytes: usize) {
        let properties = json!({
            "format_version": VERSION,
            "address_base": "image",
            "file_bytes": file_bytes,
            "string_count": contents.strings,
            "enum_count": contents.enums.len(),
            "type_count": contents.structs.len(),
            "global_count": contents.globals.len(),
            "vtable_count": contents.vtables.len(),
            "function_count": contents.functions.len(),
        });
        self.node(DOCUMENT_KEY, "idamap_document", "", properties);
        self.diagnostics.add(
            Code::NoBinaryIdentity,
            DOCUMENT_KEY.into(),
            "the file does not say which module its addresses are of, so only the importer does",
        );
        let enums = Index::new("enum", contents.enums.iter().map(|one| one.name));
        let types = Index::new("type", contents.structs.iter().map(|one| one.name));
        for (key, count) in enums.repeated.iter().chain(&types.repeated) {
            self.diagnostics.repeated(Code::DuplicateType, key, *count);
        }
        for (one, key) in contents.enums.iter().zip(&enums.keys) {
            self.one_enum(one, key);
        }
        self.types(&contents.structs, &types);
        for global in &contents.globals {
            self.global(global);
        }
        self.vtables(&contents.vtables, &types);
        for (order, function) in contents.functions.iter().enumerate() {
            self.function(function, order, &types);
        }
    }

    fn one_enum(&mut self, one: &Enum, (key, occurrence): &(String, usize)) {
        let properties = json!({
            "underlying_size": one.underlying_size,
            "occurrence": (*occurrence > 1).then_some(occurrence),
        });
        self.top(key, "enum", one.name, properties);
        for (order, (name, value)) in one.values.iter().enumerate() {
            let value_key = format!("{key}/value:{}", escaped(name));
            self.node(&value_key, "enum_value", name, json!({ "value": value }));
            self.edge(key, "contains", &value_key, order);
        }
    }

    fn types(&mut self, structs: &[Struct], types: &Index) {
        let parents: Vec<Option<Resolved>> = structs
            .iter()
            .map(|one| one.parent.map(|name| types.find(name)))
            .collect();
        let bases: Vec<Option<usize>> = parents
            .iter()
            .map(|parent| parent.as_ref().and_then(Resolved::found))
            .collect();
        let is_cyclic = cyclic(&bases);
        for (at, one) in structs.iter().enumerate() {
            let (key, occurrence) = &types.keys[at];
            let mut properties = json!({
                "size": one.size,
                "alignment": one.alignment,
                "parent": one.parent,
                "occurrence": (*occurrence > 1).then_some(occurrence),
            });
            if let Some(parent) = &parents[at] {
                self.parent(key, parent, is_cyclic[at], types, &mut properties);
            }
            self.top(key, "type", one.name, properties);
            self.members(key, one);
        }
    }

    fn parent(
        &mut self,
        key: &str,
        parent: &Resolved,
        is_cyclic: bool,
        types: &Index,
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
            self.edge(key, "inherits", &types.keys[base].0, 0);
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

    fn members(&mut self, owner: &str, one: &Struct) {
        let mut is_inside = true;
        for (order, member) in one.members.iter().enumerate() {
            let key = format!("{owner}/field:{}", escaped(member.name));
            let properties = json!({
                "type": (!member.ty.is_empty()).then_some(member.ty),
                "offset": member.offset,
                "size": member.size,
                "array_dim": member.array_dim,
                "pointer": member.is_pointer,
                "bit": member.bit,
            });
            self.node(&key, "field", member.name, properties);
            self.edge(owner, "contains", &key, order);
            // None of the three is over 31 bits, so this fits.
            let bytes = u128::from(member.size) * u128::from(member.array_dim);
            is_inside &= u128::from(member.offset) + bytes <= u128::from(one.size);
        }
        if !is_inside {
            self.diagnostics.add(
                Code::IrregularLayout,
                owner.into(),
                "a member ends after the type does",
            );
        }
    }

    fn global(&mut self, global: &Global) {
        let key = format!("global:{}", escaped(global.name));
        let properties = json!({
            "rva": (global.rva != 0).then_some(global.rva),
            "symbol": global.name,
            "type": (!global.ty.is_empty()).then_some(global.ty),
        });
        self.top(&key, "global", global.name, properties);
        if global.rva == 0 {
            self.diagnostics.add(
                Code::MissingAddress,
                key,
                "the dumper did not find the address of the global",
            );
        }
    }

    fn vtables(&mut self, vtables: &[VTable], types: &Index) {
        let mut keys = Keys::default();
        let mut addresses: HashMap<u32, usize> = HashMap::new();
        for (order, vtable) in vtables.iter().enumerate() {
            let (key, occurrence) = keys.take(format!("vtable:{}", escaped(vtable.name)));
            let owner = vtable_owner(vtable.name);
            let found = owner.map_or(Resolved::Missing, |owner| types.find(owner));
            let mut properties = json!({
                "rva": vtable.rva,
                "symbol": vtable.name,
                "super_rva": vtable.parent,
                "owner": owner,
                "occurrence": (occurrence > 1).then_some(occurrence),
            });
            self.owner(&key, &found, "has_vtable", order, types, &mut properties);
            self.top(&key, "vtable", vtable.name, properties);
            let count = addresses.entry(vtable.rva).or_default();
            *count += 1;
            if *count > 1 {
                self.diagnostics.add(
                    Code::SharedVtable,
                    key,
                    "a vtable before it has the same address",
                );
            }
        }
        for (key, count) in keys.repeated() {
            self.diagnostics
                .repeated(Code::DuplicateVtable, &key, count);
        }
    }

    fn function(&mut self, function: &Function, order: usize, types: &Index) {
        let key = format!("function:{}", escaped(function.name));
        let owner = function.name.rsplit_once("::").map(|(owner, _)| owner);
        let found = owner.map_or(Resolved::Missing, |owner| {
            function_owner(owner, function.symbol, types)
        });
        let cpp_signature = function.cpp_signature.map(|text| json!(text));
        let mut properties = json!({
            "rva": function.rva,
            "symbol": function.symbol,
            "role": "exec_thunk",
            "owner": owner,
            "cpp_signature": self.short(&key, cpp_signature),
            "signature": self.short(&key, function.signature.clone()),
        });
        self.owner(&key, &found, "has_function", order, types, &mut properties);
        self.top(&key, "function", function.name, properties);
    }

    /// The signature, unless it is too long for the node.
    fn short(&mut self, key: &str, signature: Option<Value>) -> Option<Value> {
        let signature = signature?;
        let size = signature.to_string().len();
        if size <= MAX_SIGNATURE_BYTES {
            return Some(signature);
        }
        self.diagnostics.add(
            Code::SignatureOmitted,
            key.into(),
            format!("a signature of {size} bytes is not in the graph"),
        );
        None
    }

    fn owner(
        &mut self,
        key: &str,
        owner: &Resolved,
        kind: &str,
        order: usize,
        types: &Index,
        properties: &mut Value,
    ) {
        properties["owner_resolution"] = json!(owner.as_str());
        if let Some(at) = owner.found() {
            self.edge(&types.keys[at].0, kind, key, order);
        }
        let (code, message) = match owner {
            Resolved::Exact(_) => return,
            Resolved::Inferred(_) => (
                Code::InferredOwner,
                "the name of its type only matches in another case or without the package".into(),
            ),
            Resolved::Ambiguous(count) => {
                properties["owner_candidates"] = json!(count);
                (
                    Code::AmbiguousOwner,
                    format!("{count} types have the name of its type"),
                )
            }
            Resolved::Missing => (
                Code::UnresolvedOwner,
                "the file does not have its type".into(),
            ),
        };
        self.diagnostics.add(code, key.into(), message);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Code {
    NoBinaryIdentity,
    DuplicateType,
    DuplicateVtable,
    SharedVtable,
    MissingAddress,
    AmbiguousParent,
    InferredParent,
    UnresolvedParent,
    CyclicParent,
    AmbiguousOwner,
    InferredOwner,
    UnresolvedOwner,
    IrregularLayout,
    SignatureOmitted,
}

impl DiagnosticCode for Code {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoBinaryIdentity => "no_binary_identity",
            Self::DuplicateType => "duplicate_type",
            Self::DuplicateVtable => "duplicate_vtable",
            Self::SharedVtable => "shared_vtable",
            Self::MissingAddress => "missing_address",
            Self::AmbiguousParent => "ambiguous_parent",
            Self::InferredParent => "inferred_parent",
            Self::UnresolvedParent => "unresolved_parent",
            Self::CyclicParent => "cyclic_parent",
            Self::AmbiguousOwner => "ambiguous_owner",
            Self::InferredOwner => "inferred_owner",
            Self::UnresolvedOwner => "unresolved_owner",
            Self::IrregularLayout => "irregular_layout",
            Self::SignatureOmitted => "signature_omitted",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::NoBinaryIdentity | Self::SharedVtable | Self::SignatureOmitted => Severity::Info,
            _ => Severity::Warning,
        }
    }
}
