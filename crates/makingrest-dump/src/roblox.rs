//! Reads a Roblox place or model, as XML (`.rbxlx`, `.rbxmx`) or binary (`.rbxl`, `.rbxm`),
//! into the semantic graph of the artifact registry. It has nothing to do with
//! [`crate::EngineModel`]: a file says what instances an asset has, not how a class is laid out
//! in memory. Nothing is stored here. Both formats give the same graph for the same content with
//! the same referents, and types have their XML names.
//!
//! # Nodes
//!
//! The file is the node `document` of the class `roblox_document`, with the number of
//! `shared_strings` that properties use and its `Meta` entries as `properties`. Every `Item` is a node:
//!
//! - The class is that of the instance, and the name its `Name`, or the class without one.
//! - The key is `item:REFERENT`, escaped as in [`crate::registry`]. The second item with a
//!   referent gets `#2` at the end. One without a referent is `index:N`, the place of the item
//!   in the file. Keys are as stable as the referents, which Studio can change when it saves.
//! - `referent` is as in the source, and `properties` has each property by its name as an
//!   object with its `type` and one of:
//!   - `value`. Structures are objects with the names of the source, such as `X`. A number that
//!     is not finite is the text `INF`, `-INF`, or `NAN`. All but a `double` are rounded to the
//!     32 bits that Roblox has them in. Binary data is Base64. A shared string is `sha256:` and
//!     the hash of its data.
//!   - `null`, when the source says that there is none.
//!   - `omitted` with the reason. Text that is too long also has its `bytes` and `sha256`.
//!
//! # Transforms
//!
//! A Roblox `CFrame` has its rotation by rows and is for column vectors, as the registry has it.
//! That of a part or camera is in world space, no matter what it is inside of. So `CFrame.world`
//! is as in the source, and `CFrame` is relative to the nearest part, attachment, or bone above
//! it, or to the world without one. That of an attachment or bone is already relative. Any other
//! one, such as `C0` of a weld, has its own name and an unknown space.
//!
//! # Edges
//!
//! `contains` goes from the document or an item to the items in it, in order. `references` goes
//! from an item to what a `Ref` property means. The property has the `target` and the `ordinal`
//! of that edge, or an `unresolved` or `ambiguous` `resolution` and no edge.
//!
//! What is not in the graph has a diagnostic, and a file that is not well-formed or too large is
//! refused as a whole.

mod binary;

pub use binary::parse_binary;

use crate::registry::{DiagnosticCode, Diagnostics, Keys, Projection, escaped};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use makingrest_bindb::registry::{self, Adapter, Edge, Node, Severity, Space, Transform};
use makingrest_wbcore::menu::sha256_hex;
use makingrest_wbcore::{TypedFailure, WbResult};
use quick_xml::XmlVersion;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

/// The longest a class, type, referent, or property name can be, so that keys and the subjects
/// of diagnostics fit into the registry.
const MAX_NAME_BYTES: usize = 256;
/// Each attribute is compared with those before it, and no element has more than a few.
const MAX_ATTRIBUTES: usize = 32;
/// How deep the elements of one property value can be, and how many can be in each other.
const MAX_VALUE_DEPTH: usize = 4;
const MAX_VALUE_CHILDREN: usize = 16;
/// The longest list of numbers that is read. Roblox allows 20 points.
const MAX_LIST_BYTES: usize = 8 * 1024;
/// What the properties of an item can take, with room for its referent.
const MAX_ITEM_PROPERTY_BYTES: usize = registry::MAX_PROPERTY_BYTES - 1024;

const DOCUMENT_KEY: &str = "document";

/// The classes whose `CFrame` is where the part is in the world.
const PARTS: [&str; 18] = [
    "CornerWedgePart",
    "FlagStand",
    "IntersectOperation",
    "MeshPart",
    "NegateOperation",
    "Part",
    "PartOperation",
    "Platform",
    "Seat",
    "SkateboardPlatform",
    "SpawnLocation",
    "Terrain",
    "TriangleMeshPart",
    "TrussPart",
    "UnionOperation",
    "VehicleSeat",
    "WedgePart",
    "BasePart",
];

/// A file with its graph.
#[derive(Debug, Clone, PartialEq)]
pub struct RobloxFile {
    /// The version of the format: 4 for XML, and 0 for binary files.
    pub version: String,
    /// Whether the top of the file has a `Workspace`, which only a place has.
    pub has_workspace: bool,
    pub graph: Projection,
}

/// What to name as the adapter of an artifact with this graph. The version changes whenever
/// the same file gives another graph.
pub fn adapter() -> Adapter {
    Adapter {
        name: "roblox-xml".into(),
        version: "2".into(),
    }
}

/// The same for a graph of [`parse_binary`].
pub fn binary_adapter() -> Adapter {
    Adapter {
        name: "roblox-binary".into(),
        version: "1".into(),
    }
}

/// Whether the bytes begin as a binary place or model does.
pub fn is_binary(bytes: &[u8]) -> bool {
    bytes.starts_with(b"<roblox!")
}

/// Whether the bytes begin with the root of an XML place or model.
pub fn is_xml(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    bytes
        .trim_ascii_start()
        .strip_prefix(b"<roblox")
        .and_then(|rest| rest.first())
        .is_some_and(|next| next.is_ascii_whitespace() || *next == b'>')
}

/// Makes the graph of a file. The same text always gives the same one.
pub fn parse_xml(text: &str) -> WbResult<RobloxFile> {
    let mut source = Source::new(text);
    source.file()?;
    source.out.finish()
}

fn invalid(why: impl Into<String>) -> TypedFailure {
    TypedFailure::new(
        "RobloxXmlInvalid",
        why,
        "save the place or model again as .rbxlx or .rbxmx",
    )
}

// Reading the file.

/// An element inside a property value.
#[derive(Default)]
struct Element {
    tag: String,
    text: String,
    children: Vec<Element>,
    /// It has more in it than any value has, and that was left out.
    is_cut: bool,
}

/// What a property says.
enum Parsed {
    Value(Value),
    Null,
    /// The referent.
    Ref(String),
    Frame([f64; 12]),
    Omitted(Code),
}

struct Property {
    ty: String,
    parsed: Parsed,
}

struct Item {
    key: String,
    class: String,
    referent: Option<String>,
    occurrence: usize,
    /// The index of the item it is in, which is always a smaller one.
    parent: Option<usize>,
    ordinal: usize,
    children: usize,
    properties: BTreeMap<String, Property>,
}

/// What a file says, in whichever format it is.
#[derive(Default)]
struct Asset {
    version: String,
    items: Vec<Item>,
    top: usize,
    keys: Keys,
    /// The items with each referent.
    referents: HashMap<String, Vec<usize>>,
    meta: BTreeMap<String, Property>,
    /// What the graph calls each shared string, by what the file calls it.
    shared: HashMap<String, String>,
    diagnostics: Diagnostics<Code>,
}

impl Asset {
    /// Adds an item after those before it in the file, and the one it is in.
    fn add(
        &mut self,
        class: String,
        referent: Option<String>,
        parent: Option<usize>,
    ) -> WbResult<usize> {
        let at = self.items.len();
        // The document is a node too.
        if at + 1 >= registry::MAX_NODES {
            return Err(too_many_items());
        }
        let (key, occurrence) = match &referent {
            Some(referent) => {
                let same = self.referents.entry(referent.clone()).or_default();
                same.push(at);
                self.keys.take(format!("item:{}", escaped(referent)))
            }
            None => {
                let key = format!("index:{}", at + 1);
                self.diagnostics.add(
                    Code::MissingReferent,
                    key.clone(),
                    "the item has no referent, so its key is its place in the file",
                );
                (key, 1)
            }
        };
        let siblings = match parent {
            Some(parent) => &mut self.items[parent].children,
            None => &mut self.top,
        };
        let ordinal = *siblings;
        *siblings += 1;
        self.items.push(Item {
            key,
            class,
            referent,
            occurrence,
            parent,
            ordinal,
            children: 0,
            properties: BTreeMap::new(),
        });
        Ok(at)
    }

    fn set(&mut self, at: usize, name: String, property: Property) {
        let item = &mut self.items[at];
        let subject = format!("{}.{name}", item.key);
        if item.properties.insert(name, property).is_some() {
            self.diagnostics.add(
                Code::DuplicateProperty,
                subject,
                "the item has this property more than once; the last one is kept",
            );
        }
    }

    fn set_meta(&mut self, name: String, text: String) {
        let property = Property {
            ty: "Meta".into(),
            parsed: Parsed::Value(text.into()),
        };
        let subject = format!("{DOCUMENT_KEY}.{name}");
        if self.meta.insert(name, property).is_some() {
            self.diagnostics.add(
                Code::DuplicateProperty,
                subject,
                "the file has this entry more than once; the last one is kept",
            );
        }
    }

    fn unexpected(&mut self, subject: &str) {
        self.diagnostics.add(
            Code::UnexpectedContent,
            subject.into(),
            "something in this that the format does not have was left out",
        );
    }

    /// The graph, if the registry can have it.
    fn finish(self) -> WbResult<RobloxFile> {
        let has_workspace = self
            .items
            .iter()
            .any(|item| item.parent.is_none() && item.class == "Workspace");
        let version = self.version.clone();
        let graph = project(self);
        registry::check_graph(&graph.nodes, &graph.edges, &graph.diagnostics)?;
        Ok(RobloxFile {
            version,
            has_workspace,
            graph,
        })
    }
}

/// The identifiers of files depend on what wrote them, and can be all the same. The data does
/// not.
fn shared_name(data: &[u8]) -> String {
    format!("sha256:{}", sha256_hex(data))
}

fn too_many_items() -> TypedFailure {
    TypedFailure::new(
        "RegistryArtifactInvalid",
        format!(
            "the file makes more nodes than the limit of {}",
            registry::MAX_NODES
        ),
        "save a part of the place as a model and import that",
    )
}

struct Source<'a> {
    reader: Reader<&'a [u8]>,
    out: Asset,
}

impl<'a> Source<'a> {
    fn new(text: &'a str) -> Self {
        let mut reader = Reader::from_str(text.strip_prefix('\u{feff}').unwrap_or(text));
        reader.config_mut().expand_empty_elements = true;
        Self {
            reader,
            out: Asset::default(),
        }
    }

    /// A failure at the current place. It does not repeat the source, which is untrusted.
    fn bad(&self, why: &str) -> TypedFailure {
        invalid(format!(
            "{why}, near byte {}",
            self.reader.buffer_position()
        ))
    }

    fn next(&mut self) -> WbResult<Event<'a>> {
        match self.reader.read_event() {
            // Roblox has none, and one could define entities.
            Ok(Event::DocType(_)) => Err(self.bad("the file has a document type")),
            Ok(event) => Ok(event),
            Err(_) => Err(self.bad("the file is not well-formed XML")),
        }
    }

    /// The text of an event, or `None` if it has none. Comments and the like are not text.
    fn text(&self, event: &Event<'a>) -> WbResult<Option<String>> {
        Ok(Some(match event {
            Event::Text(text) => text.xml10_content().into_owned(),
            Event::CData(text) => text.xml10_content().into_owned(),
            Event::GeneralRef(entity) => {
                let unknown = || self.bad("the file has an unknown entity");
                match entity.resolve_char_ref().map_err(|_| unknown())? {
                    Some(char) => char.into(),
                    None => resolve_predefined_entity(entity)
                        .ok_or_else(unknown)?
                        .into(),
                }
            }
            Event::Eof => return Err(self.bad("the file ends too early")),
            _ => return Ok(None),
        }))
    }

    fn attribute(&self, element: &BytesStart, name: &str) -> WbResult<Option<String>> {
        let bad = || self.bad("an element has a malformed attribute");
        // All of them are read, since a repeated or malformed one can come after this one.
        let mut found = None;
        for (at, one) in element.attributes().enumerate() {
            let one = one.map_err(|_| bad())?;
            if at == MAX_ATTRIBUTES {
                return Err(self.bad("an element has too many attributes"));
            }
            if one.key.as_ref() == name {
                found = Some(one);
            }
        }
        let Some(found) = found else {
            return Ok(None);
        };
        let value = found
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|_| bad())?;
        self.short(&value).map(Some)
    }

    fn short(&self, name: &str) -> WbResult<String> {
        if name.len() > MAX_NAME_BYTES {
            return Err(self.bad(&format!("a name is longer than {MAX_NAME_BYTES} bytes")));
        }
        Ok(name.into())
    }

    fn skip(&mut self, element: &BytesStart) -> WbResult<()> {
        self.reader
            .read_to_end(element.name())
            .map(|_| ())
            .map_err(|_| self.bad("the file is not well-formed XML or ends too early"))
    }

    /// Reads to the next element, or to the end of the one it is in.
    fn child(&mut self, subject: &str) -> WbResult<Option<BytesStart<'a>>> {
        loop {
            match self.next()? {
                Event::Start(element) => return Ok(Some(element)),
                Event::End(_) => return Ok(None),
                event => {
                    if self.text(&event)?.is_some_and(|t| !t.trim().is_empty()) {
                        self.out.unexpected(subject);
                    }
                }
            }
        }
    }

    fn file(&mut self) -> WbResult<()> {
        let root = loop {
            match self.next()? {
                Event::Start(element) => break element,
                event => {
                    if self.text(&event)?.is_some_and(|t| !t.trim().is_empty()) {
                        return Err(self.bad("the file has text before its root"));
                    }
                }
            }
        };
        if root.name().as_ref() != "roblox" {
            return Err(self.bad("the root of the file is not `roblox`"));
        }
        self.out.version = self.attribute(&root, "version")?.unwrap_or_default();
        if self.out.version != "4" {
            return Err(self.bad("the file is not of version 4 of the format"));
        }
        self.items()?;
        loop {
            match self.next()? {
                Event::Eof => return Ok(()),
                Event::Start(_) => return Err(self.bad("the file has more than one root")),
                event => {
                    if self.text(&event)?.is_some_and(|t| !t.trim().is_empty()) {
                        return Err(self.bad("the file has text after its root"));
                    }
                }
            }
        }
    }

    /// Reads all of the root. Items can be in each other to any depth, so this does not recurse.
    fn items(&mut self) -> WbResult<()> {
        let mut open: Vec<usize> = Vec::new();
        loop {
            let parent = open.last().copied();
            let subject = match parent {
                Some(at) => self.out.items[at].key.clone(),
                None => DOCUMENT_KEY.into(),
            };
            let Some(element) = self.child(&subject)? else {
                if open.pop().is_none() {
                    return Ok(());
                }
                continue;
            };
            match (element.name().as_ref(), parent) {
                ("Item", _) => {
                    let at = self.item(&element, parent)?;
                    open.push(at);
                }
                ("Properties", Some(at)) => self.properties(at)?,
                ("Meta", None) => self.meta(&element)?,
                ("SharedStrings", None) => self.shared_strings()?,
                // Every file has these two lines, which say nothing about the asset.
                ("External", None) => self.skip(&element)?,
                _ => {
                    self.out.unexpected(&subject);
                    self.skip(&element)?;
                }
            }
        }
    }

    fn item(&mut self, element: &BytesStart, parent: Option<usize>) -> WbResult<usize> {
        let class = self
            .attribute(element, "class")?
            .filter(|class| !class.trim().is_empty())
            .ok_or_else(|| self.bad("an item has no class"))?;
        let referent = self
            .attribute(element, "referent")?
            .filter(|referent| !referent.trim().is_empty());
        self.out.add(class, referent, parent)
    }

    fn properties(&mut self, at: usize) -> WbResult<()> {
        let key = self.out.items[at].key.clone();
        while let Some(element) = self.child(&key)? {
            let ty = self.short(element.name().as_ref())?;
            if ty == "Item" {
                return Err(self.bad("an item is among the properties of another"));
            }
            let name = self.attribute(&element, "name")?;
            let Some(name) = name.filter(|name| !name.trim().is_empty()) else {
                self.out.unexpected(&key);
                self.skip(&element)?;
                continue;
            };
            let parsed = if is_known(&ty) {
                let value = self.element(ty.clone(), 0)?;
                parse_value(&value).unwrap_or_else(Parsed::Omitted)
            } else {
                self.skip(&element)?;
                Parsed::Omitted(Code::UnsupportedType)
            };
            self.out.set(at, name, Property { ty, parsed });
        }
        Ok(())
    }

    fn meta(&mut self, element: &BytesStart) -> WbResult<()> {
        let name = self.attribute(element, "name")?;
        let value = self.element("Meta".into(), 0)?;
        let Some(name) = name.filter(|name| !name.trim().is_empty()) else {
            self.out.unexpected(DOCUMENT_KEY);
            return Ok(());
        };
        self.out.set_meta(name, value.text);
        Ok(())
    }

    fn shared_strings(&mut self) -> WbResult<()> {
        while let Some(element) = self.child(DOCUMENT_KEY)? {
            // The name is from when it was an MD5. It is only an identifier.
            let id = self.attribute(&element, "md5")?;
            if element.name().as_ref() != "SharedString" {
                self.skip(&element)?;
                self.out.unexpected(DOCUMENT_KEY);
                continue;
            }
            let mut text = self.element(String::new(), 0)?.text;
            text.retain(|c| !c.is_ascii_whitespace());
            let Some((id, data)) = id.zip(STANDARD.decode(text).ok()) else {
                self.out.unexpected(DOCUMENT_KEY);
                continue;
            };
            let name = shared_name(&data);
            let known = self.out.shared.entry(id.trim().into());
            if *known.or_insert_with(|| name.clone()) != name {
                self.out.unexpected(DOCUMENT_KEY);
            }
        }
        Ok(())
    }

    /// Reads the rest of an element that has begun.
    fn element(&mut self, tag: String, depth: usize) -> WbResult<Element> {
        let mut out = Element {
            tag,
            ..Element::default()
        };
        loop {
            match self.next()? {
                Event::Start(element) => {
                    if depth == MAX_VALUE_DEPTH || out.children.len() == MAX_VALUE_CHILDREN {
                        out.is_cut = true;
                        self.skip(&element)?;
                        continue;
                    }
                    let tag = self.short(element.name().as_ref())?;
                    let child = self.element(tag, depth + 1)?;
                    out.is_cut |= child.is_cut;
                    out.children.push(child);
                }
                Event::End(_) => return Ok(out),
                event => {
                    if let Some(text) = self.text(&event)? {
                        out.text.push_str(&text);
                    }
                }
            }
        }
    }
}

// Reading values.

fn is_known(ty: &str) -> bool {
    matches!(
        ty,
        "string"
            | "ProtectedString"
            | "BinaryString"
            | "SharedString"
            | "UniqueId"
            | "SecurityCapabilities"
            | "bool"
            | "int"
            | "int64"
            | "token"
            | "BrickColor"
            | "float"
            | "double"
            | "Ref"
            | "Content"
            | "ContentId"
            | "Font"
            | "CoordinateFrame"
            | "OptionalCoordinateFrame"
            | "Vector3"
            | "Vector2"
            | "Vector3int16"
            | "Vector2int16"
            | "UDim"
            | "UDim2"
            | "Rect2D"
            | "Ray"
            | "Faces"
            | "Axes"
            | "Color3"
            | "Color3uint8"
            | "NumberRange"
            | "NumberSequence"
            | "ColorSequence"
            | "PhysicalProperties"
    )
}

fn parse_value(e: &Element) -> Result<Parsed, Code> {
    if e.is_cut {
        return Err(Code::MalformedProperty);
    }
    let value = match e.tag.as_str() {
        "string" | "ProtectedString" => json!(leaf(e)?),
        "BinaryString" => {
            let text: String = leaf(e)?.split_ascii_whitespace().collect();
            json!(text)
        }
        "SharedString" | "UniqueId" | "SecurityCapabilities" => json!(leaf(e)?.trim()),
        "bool" => boolean(e)?,
        "int" | "int64" | "token" | "BrickColor" => integer(e)?,
        "float" | "double" => float(e)?,
        "Ref" => return reference(e),
        "Content" | "ContentId" => return content(e),
        "Font" => font(e)?,
        "CoordinateFrame" => return frame(e),
        "OptionalCoordinateFrame" => {
            return match e.children.as_slice() {
                [] => Ok(Parsed::Null),
                [inner] if inner.tag == "CFrame" => frame(inner),
                _ => Err(Code::MalformedProperty),
            };
        }
        "Vector3" => fields(e, &["X", "Y", "Z"], float)?,
        "Vector2" => fields(e, &["X", "Y"], float)?,
        "Vector3int16" => fields(e, &["X", "Y", "Z"], integer)?,
        "Vector2int16" => fields(e, &["X", "Y"], integer)?,
        "UDim" => fields(e, &["S", "O"], scale_or_offset)?,
        "UDim2" => fields(e, &["XS", "XO", "YS", "YO"], scale_or_offset)?,
        "Rect2D" => fields(e, &["min", "max"], |e| fields(e, &["X", "Y"], float))?,
        "Ray" => fields(e, &["origin", "direction"], |e| {
            fields(e, &["X", "Y", "Z"], float)
        })?,
        "Faces" => fields(e, &["faces"], integer)?,
        "Axes" => fields(e, &["axes"], integer)?,
        "Color3" if !e.children.is_empty() => fields(e, &["R", "G", "B"], float)?,
        "Color3" => {
            let [r, g, b] = packed(e)?.map(|channel| f64::from(f32::from(channel) / 255.0));
            json!({"R": r, "G": g, "B": b})
        }
        "Color3uint8" => {
            let [r, g, b] = packed(e)?;
            json!({"R": r, "G": g, "B": b})
        }
        "NumberRange" => list(e, 2, true)?,
        "NumberSequence" => list(e, 3, false)?,
        "ColorSequence" => list(e, 5, false)?,
        "PhysicalProperties" => physics(e)?,
        _ => return Err(Code::UnsupportedType),
    };
    Ok(Parsed::Value(value))
}

fn leaf(e: &Element) -> Result<&str, Code> {
    if e.children.is_empty() {
        return Ok(&e.text);
    }
    Err(Code::MalformedProperty)
}

fn boolean(e: &Element) -> Result<Value, Code> {
    match leaf(e)?.trim() {
        "true" => Ok(true.into()),
        "false" => Ok(false.into()),
        _ => Err(Code::MalformedProperty),
    }
}

fn integer(e: &Element) -> Result<Value, Code> {
    let number: Result<i64, _> = leaf(e)?.trim().parse();
    number.map(Value::from).map_err(|_| Code::MalformedProperty)
}

/// A number that Roblox has in 32 bits, whatever digits it is written with.
fn number(text: &str) -> Result<f64, Code> {
    let number: Result<f32, _> = text.parse();
    number.map(f64::from).map_err(|_| Code::MalformedProperty)
}

fn number_value(number: f64) -> Value {
    if number.is_nan() {
        "NAN".into()
    } else if number.is_infinite() {
        if number > 0.0 { "INF" } else { "-INF" }.into()
    } else {
        number.into()
    }
}

fn float(e: &Element) -> Result<Value, Code> {
    let text = leaf(e)?.trim();
    let number = match e.tag.as_str() {
        "double" => text.parse().map_err(|_| Code::MalformedProperty),
        _ => number(text),
    };
    number.map(number_value)
}

fn scale_or_offset(e: &Element) -> Result<Value, Code> {
    if e.tag.ends_with('S') {
        float(e)
    } else {
        integer(e)
    }
}

/// An element with exactly these in it, in any order.
fn fields(
    e: &Element,
    names: &[&str],
    read: impl Fn(&Element) -> Result<Value, Code>,
) -> Result<Value, Code> {
    if e.children.len() != names.len() {
        return Err(Code::MalformedProperty);
    }
    let mut out = Map::new();
    for name in names {
        let child = e.children.iter().find(|child| child.tag == *name);
        let child = child.ok_or(Code::MalformedProperty)?;
        out.insert((*name).into(), read(child)?);
    }
    Ok(out.into())
}

/// A color as `0xAARRGGBB`.
fn packed(e: &Element) -> Result<[u8; 3], Code> {
    let color: Result<u32, _> = leaf(e)?.trim().parse();
    let [_, r, g, b] = color.map_err(|_| Code::MalformedProperty)?.to_be_bytes();
    Ok([r, g, b])
}

/// Numbers with spaces between them: one group of `size`, or several.
fn list(e: &Element, size: usize, is_single: bool) -> Result<Value, Code> {
    let text = leaf(e)?;
    if text.len() > MAX_LIST_BYTES {
        return Err(Code::MalformedProperty);
    }
    let numbers = text
        .split_ascii_whitespace()
        .map(|text| number(text).map(number_value))
        .collect::<Result<Vec<_>, _>>()?;
    let groups = numbers.len() / size;
    if numbers.len() % size != 0 || groups == 0 || (is_single && groups != 1) {
        return Err(Code::MalformedProperty);
    }
    Ok(numbers.into())
}

fn physics(e: &Element) -> Result<Value, Code> {
    let mut out = Map::new();
    for child in &e.children {
        let value = match child.tag.as_str() {
            "CustomPhysics" => boolean(child)?,
            _ => float(child)?,
        };
        if out.insert(child.tag.clone(), value).is_some() {
            return Err(Code::MalformedProperty);
        }
    }
    if !out.contains_key("CustomPhysics") {
        return Err(Code::MalformedProperty);
    }
    Ok(out.into())
}

fn reference(e: &Element) -> Result<Parsed, Code> {
    Ok(match leaf(e)?.trim() {
        "null" | "" => Parsed::Null,
        // No item can have such a referent.
        long if long.len() > MAX_NAME_BYTES => return Err(Code::MalformedProperty),
        referent => Parsed::Ref(referent.into()),
    })
}

fn content(e: &Element) -> Result<Parsed, Code> {
    match e.children.as_slice() {
        [] if e.text.trim().is_empty() => Ok(Parsed::Null),
        [one] => match one.tag.as_str() {
            "null" => Ok(Parsed::Null),
            "url" | "uri" => Ok(Parsed::Value(leaf(one)?.into())),
            "Ref" => reference(one),
            _ => Err(Code::MalformedProperty),
        },
        _ => Err(Code::MalformedProperty),
    }
}

fn font(e: &Element) -> Result<Value, Code> {
    let mut out = Map::new();
    for child in &e.children {
        let value = match child.tag.as_str() {
            "Family" | "CachedFaceId" => match content(child)? {
                Parsed::Value(value) => value,
                Parsed::Null => continue,
                _ => return Err(Code::MalformedProperty),
            },
            "Weight" => integer(child)?,
            "Style" => leaf(child)?.trim().into(),
            _ => return Err(Code::MalformedProperty),
        };
        if out.insert(child.tag.clone(), value).is_some() {
            return Err(Code::MalformedProperty);
        }
    }
    Ok(out.into())
}

/// `R01` is the first row and second column, and `X`, `Y`, and `Z` the translation.
fn frame(e: &Element) -> Result<Parsed, Code> {
    const NAMES: [&str; 12] = [
        "R00", "R01", "R02", "X", "R10", "R11", "R12", "Y", "R20", "R21", "R22", "Z",
    ];
    if e.children.len() != NAMES.len() {
        return Err(Code::MalformedProperty);
    }
    let mut out = [0.0; 12];
    for (value, name) in out.iter_mut().zip(NAMES) {
        let child = e.children.iter().find(|child| child.tag == name);
        *value = number(leaf(child.ok_or(Code::MalformedProperty)?)?.trim())?;
    }
    if out.iter().any(|value| !value.is_finite()) {
        return Err(Code::TransformNotFinite);
    }
    Ok(Parsed::Frame(out))
}

// Transforms.

type Matrix = [f64; 12];

/// The transform that does `b` first and then `a`.
fn product(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|at| {
        let (row, column) = (at / 4 * 4, at % 4);
        let sum: f64 = (0..3).map(|i| a[row + i] * b[i * 4 + column]).sum();
        if column == 3 { sum + a[row + 3] } else { sum }
    })
}

/// A rotation in a file is rounded, and one can be damaged, so this does not take the transpose
/// for the inverse.
fn inverse(m: &Matrix) -> Option<Matrix> {
    let at = |row: usize, column: usize| m[row % 3 * 4 + column % 3];
    let cofactor = |row: usize, column: usize| {
        at(row + 1, column + 1) * at(row + 2, column + 2)
            - at(row + 1, column + 2) * at(row + 2, column + 1)
    };
    let determinant: f64 = (0..3).map(|i| at(0, i) * cofactor(0, i)).sum();
    // That of a rotation is 1.
    if !determinant.is_finite() || determinant.abs() < 1e-9 {
        return None;
    }
    let mut out = [0.0; 12];
    for row in 0..3 {
        for column in 0..3 {
            out[row * 4 + column] = cofactor(column, row) / determinant;
        }
        out[row * 4 + 3] = -(0..3).map(|i| out[row * 4 + i] * m[i * 4 + 3]).sum::<f64>();
    }
    Some(out)
}

fn is_finite(matrix: &Matrix) -> bool {
    matrix.iter().all(|value| value.is_finite())
}

/// What the `CFrame` of the item is relative to.
enum Frame {
    /// The world, and what is inside the item moves with it.
    Part,
    Camera,
    /// What the item is in.
    Attachment,
    Other,
}

impl Frame {
    fn of(class: &str) -> Self {
        match class {
            "Camera" => Self::Camera,
            "Attachment" | "Bone" => Self::Attachment,
            class if PARTS.contains(&class) => Self::Part,
            _ => Self::Other,
        }
    }
}

// Making the graph.

fn project(asset: Asset) -> Projection {
    let Asset {
        items,
        keys,
        referents,
        meta,
        shared,
        mut diagnostics,
        ..
    } = asset;
    let mut nodes = Vec::with_capacity(items.len() + 1);
    let mut edges = Vec::with_capacity(items.len());

    let mut properties = BTreeMap::new();
    // A binary file can have some that nothing uses, which the same XML does not have.
    let used: HashSet<&str> = items
        .iter()
        .flat_map(|item| item.properties.values())
        .filter(|property| property.ty == "SharedString")
        .filter_map(|property| match &property.parsed {
            Parsed::Value(Value::String(id)) => Some(id.as_str()),
            _ => None,
        })
        .filter_map(|id| shared.get(id).map(String::as_str))
        .collect();
    if !used.is_empty() {
        properties.insert("shared_strings".into(), json!(used.len()));
        diagnostics.add(
            Code::SharedStringsOmitted,
            DOCUMENT_KEY.into(),
            "the graph has the hashes of shared strings, not their data",
        );
    }
    let mut listed = BTreeMap::new();
    for (name, property) in meta {
        let Parsed::Value(value) = property.parsed else {
            continue;
        };
        let value = value_entry(&property.ty, value, DOCUMENT_KEY, &name, &mut diagnostics);
        listed.insert(name, value);
    }
    fit(&mut listed, DOCUMENT_KEY, &mut diagnostics);
    add_listed(&mut properties, listed);
    nodes.push(Node {
        key: DOCUMENT_KEY.into(),
        class: "roblox_document".into(),
        name: String::new(),
        transforms: Vec::new(),
        properties,
    });
    for (key, count) in keys.repeated() {
        diagnostics.repeated(Code::DuplicateReferent, &key, count);
    }

    let item_keys: Vec<String> = items.iter().map(|item| item.key.clone()).collect();
    // Where the nearest part, attachment, or bone is in the world, from the item itself upward.
    let mut frames: Vec<Option<Matrix>> = Vec::with_capacity(items.len());
    for item in items {
        let above = item.parent.and_then(|parent| frames[parent]);
        let mut frame = above;
        let transforms = transforms(&item, above, &mut frame, &mut diagnostics);
        frames.push(frame);

        edges.push(Edge {
            from: item
                .parent
                .map_or(DOCUMENT_KEY, |parent| item_keys[parent].as_str())
                .into(),
            kind: "contains".into(),
            to: item.key.clone(),
            ordinal: ordinal(item.ordinal),
        });

        // Bytes that are not text are no name, and are listed as what they are.
        let own_name = item.properties.get("Name");
        let own_name = own_name.filter(|name| name.ty != "BinaryString");
        let name = match own_name.map(|name| &name.parsed) {
            Some(Parsed::Value(Value::String(name))) if name.len() <= registry::MAX_TEXT_BYTES => {
                name.clone()
            }
            _ => item.class.clone(),
        };
        let mut listed = BTreeMap::new();
        let mut references = 0;
        for (property, Property { ty, parsed }) in item.properties {
            let subject = || format!("{}.{property}", item.key);
            let entry = match parsed {
                // The transforms and the name of the node have these.
                Parsed::Frame(_) => continue,
                Parsed::Value(Value::String(text))
                    if property == "Name" && ty != "BinaryString" && text == name =>
                {
                    continue;
                }
                Parsed::Value(mut value) => {
                    if ty == "SharedString" {
                        match value.as_str().and_then(|id| shared.get(id)) {
                            Some(name) => value = name.as_str().into(),
                            None => diagnostics.add(
                                Code::UnresolvedSharedString,
                                subject(),
                                "the file does not have this shared string",
                            ),
                        }
                    }
                    value_entry(&ty, value, &item.key, &property, &mut diagnostics)
                }
                Parsed::Null => json!({"type": ty, "null": true}),
                Parsed::Omitted(code) => {
                    diagnostics.add(code, subject(), code.message());
                    json!({"type": ty, "omitted": code.as_str()})
                }
                Parsed::Ref(referent) => {
                    let mut entry = json!({"type": ty, "value": referent});
                    match referents.get(&referent).map_or(&[][..], Vec::as_slice) {
                        [target] => {
                            entry["target"] = json!(item_keys[*target]);
                            entry["ordinal"] = json!(references);
                            edges.push(Edge {
                                from: item.key.clone(),
                                kind: "references".into(),
                                to: item_keys[*target].clone(),
                                ordinal: ordinal(references),
                            });
                            references += 1;
                        }
                        [] => {
                            entry["resolution"] = json!("unresolved");
                            diagnostics.add(
                                Code::UnresolvedReference,
                                subject(),
                                "the file has no item with this referent",
                            );
                        }
                        several => {
                            entry["resolution"] = json!("ambiguous");
                            diagnostics.add(
                                Code::AmbiguousReference,
                                subject(),
                                format!("{} items have this referent", several.len()),
                            );
                        }
                    }
                    entry
                }
            };
            listed.insert(property, entry);
        }
        fit(&mut listed, &item.key, &mut diagnostics);

        let mut properties = BTreeMap::new();
        if let Some(referent) = item.referent {
            properties.insert("referent".into(), json!(referent));
        }
        if item.occurrence > 1 {
            properties.insert("occurrence".into(), json!(item.occurrence));
        }
        add_listed(&mut properties, listed);
        nodes.push(Node {
            key: item.key,
            class: item.class,
            name,
            transforms,
            properties,
        });
    }
    Projection {
        nodes,
        edges,
        diagnostics: diagnostics.finish(),
    }
}

fn ordinal(at: usize) -> u32 {
    u32::try_from(at).unwrap_or(u32::MAX)
}

fn add_listed(properties: &mut BTreeMap<String, Value>, listed: BTreeMap<String, Value>) {
    if !listed.is_empty() {
        let listed: Map<String, Value> = listed.into_iter().collect();
        properties.insert("properties".into(), listed.into());
    }
}

/// The transforms of an item. `frame` becomes where it is in the world, if it is something that
/// others are relative to.
fn transforms(
    item: &Item,
    above: Option<Matrix>,
    frame: &mut Option<Matrix>,
    diagnostics: &mut Diagnostics<Code>,
) -> Vec<Transform> {
    let mut out = Vec::new();
    let mut add = |name: &str, space, matrix| {
        out.push(Transform {
            name: name.into(),
            space,
            matrix,
        });
    };
    let kind = Frame::of(&item.class);
    let mut others = 0;
    for (name, property) in &item.properties {
        let Parsed::Frame(own) = property.parsed else {
            continue;
        };
        let subject = || format!("{}.{name}", item.key);
        match (&kind, name.as_str()) {
            (Frame::Part | Frame::Camera, "CFrame") => {
                add("CFrame.world", Space::World, own);
                let relative = match &above {
                    Some(above) => inverse(above).map(|inverse| product(&inverse, &own)),
                    None => Some(own),
                };
                match relative.filter(is_finite) {
                    Some(relative) => add("CFrame", Space::Parent, relative),
                    None => diagnostics.add(
                        Code::TransformNotRelative,
                        subject(),
                        "what the item is in has a transform without an inverse, so only the one in world space is given",
                    ),
                }
                if matches!(kind, Frame::Part) {
                    *frame = Some(own);
                }
            }
            (Frame::Attachment, "CFrame") => {
                add("CFrame", Space::Parent, own);
                let world = above.map_or(own, |above| product(&above, &own));
                *frame = Some(world).filter(is_finite).or(above);
            }
            // Two are kept for the item itself.
            _ if others + 2 == registry::MAX_NODE_TRANSFORMS => diagnostics.add(
                Code::TransformLimit,
                subject(),
                "the item has more transforms than a node can have, and this one was left out",
            ),
            (_, name) => {
                others += 1;
                let space = match (&kind, name) {
                    (_, "WorldPivotData") | (Frame::Camera, "CoordinateFrame" | "Focus") => {
                        Space::World
                    }
                    _ => Space::Unknown,
                };
                if name == "CFrame" {
                    diagnostics.add(
                        Code::TransformSpaceUnknown,
                        subject(),
                        "it is not known what the CFrame of this class is relative to",
                    );
                }
                add(name, space, own);
            }
        }
    }
    out
}

/// A value as it is listed. One with a text that the registry does not take has its digest.
fn value_entry(
    ty: &str,
    value: Value,
    key: &str,
    name: &str,
    diagnostics: &mut Diagnostics<Code>,
) -> Value {
    let is_long = |value: &&Value| {
        let text = value.as_str();
        text.is_some_and(|text| text.len() > registry::MAX_TEXT_BYTES)
    };
    let long = match &value {
        Value::Object(map) => map.values().find(is_long),
        value => Some(value).filter(is_long),
    };
    let Some(text) = long.and_then(Value::as_str) else {
        return json!({"type": ty, "value": value});
    };
    let code = Code::TextTooLong;
    diagnostics.add(code, format!("{key}.{name}"), code.message());
    json!({
        "type": ty,
        "omitted": code.as_str(),
        "bytes": text.len(),
        "sha256": sha256_hex(text.as_bytes()),
    })
}

/// Leaves out the largest values until the rest fits into a node. If even that is not enough,
/// the registry refuses the graph.
fn fit(listed: &mut BTreeMap<String, Value>, key: &str, diagnostics: &mut Diagnostics<Code>) {
    // With the quotes, the colon, and the comma.
    let size =
        |name: &String, value: &Value| json!(name).to_string().len() + value.to_string().len() + 2;
    let mut total: usize = listed.iter().map(|(name, value)| size(name, value)).sum();
    if total <= MAX_ITEM_PROPERTY_BYTES {
        return;
    }
    let mut largest: Vec<(usize, String)> = listed
        .iter()
        .filter(|(_, value)| value.get("value").is_some() && value.get("target").is_none())
        .map(|(name, value)| (size(name, value), name.clone()))
        .collect();
    largest.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (before, name) in largest {
        if total <= MAX_ITEM_PROPERTY_BYTES {
            break;
        }
        let code = Code::NodeLimit;
        let value = json!({"type": listed[&name]["type"], "omitted": code.as_str()});
        let after = size(&name, &value);
        if after >= before {
            continue;
        }
        total = total - before + after;
        diagnostics.add(code, format!("{key}.{name}"), code.message());
        listed.insert(name, value);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Code {
    DuplicateReferent,
    MissingReferent,
    DuplicateProperty,
    MalformedProperty,
    UnsupportedType,
    UnexpectedContent,
    TextTooLong,
    NodeLimit,
    AmbiguousReference,
    UnresolvedReference,
    UnresolvedSharedString,
    SharedStringsOmitted,
    TransformNotFinite,
    TransformNotRelative,
    TransformSpaceUnknown,
    TransformLimit,
}

impl Code {
    /// Why a value was left out.
    fn message(self) -> &'static str {
        match self {
            Self::UnsupportedType => "the value is of a type that is not read",
            Self::TextTooLong => "the text is too long for the registry, which has its digest",
            Self::NodeLimit => "the item has more property data than a node can have",
            Self::TransformNotFinite => "the transform has a number that is not finite",
            _ => "the value is not as its type is written",
        }
    }
}

impl DiagnosticCode for Code {
    fn as_str(self) -> &'static str {
        match self {
            Self::DuplicateReferent => "duplicate_referent",
            Self::MissingReferent => "missing_referent",
            Self::DuplicateProperty => "duplicate_property",
            Self::MalformedProperty => "malformed_property",
            Self::UnsupportedType => "unsupported_type",
            Self::UnexpectedContent => "unexpected_content",
            Self::TextTooLong => "text_too_long",
            Self::NodeLimit => "node_limit",
            Self::AmbiguousReference => "ambiguous_reference",
            Self::UnresolvedReference => "unresolved_reference",
            Self::UnresolvedSharedString => "unresolved_shared_string",
            Self::SharedStringsOmitted => "shared_strings_omitted",
            Self::TransformNotFinite => "transform_not_finite",
            Self::TransformNotRelative => "transform_not_relative",
            Self::TransformSpaceUnknown => "transform_space_unknown",
            Self::TransformLimit => "transform_limit",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::TextTooLong | Self::SharedStringsOmitted => Severity::Info,
            _ => Severity::Warning,
        }
    }
}
