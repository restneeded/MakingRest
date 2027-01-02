//! Reads the chunks of a binary place or model into what the XML reader makes of the same
//! content. Nothing is allocated for a count or length of the file before it is known that the
//! file has that much or that it is within the limits. What is damaged is refused as a whole.
//!
//! The format does not tell a text from a `BinaryString`, a `ContentId`, or a `ProtectedString`,
//! so those types come from the names of the properties that Roblox has them in. A text of any
//! other property that is not UTF-8 is a `BinaryString` too.

use super::{
    Asset, Code, MAX_LIST_BYTES, MAX_NAME_BYTES, Parsed, Property, RobloxFile, is_finite,
    number_value, shared_name, too_many_items,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use makingrest_bindb::registry;
use makingrest_wbcore::{TypedFailure, WbResult};
use ruzstd::decoding::StreamingDecoder;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io::Read;
use std::ops::Range;
use std::rc::Rc;

const MAGIC: &[u8] = b"<roblox!\x89\xff\r\n\x1a\n";
/// There is one for each property of each class.
const MAX_CHUNKS: usize = 65_536;
/// What all chunks together can be when they are decompressed.
const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;
/// How many properties all instances have together, and how long their names are.
const MAX_PROPERTIES: usize = 2_000_000;
const MAX_PROPERTY_NAME_BYTES: usize = 64 * 1024 * 1024;
/// How deep instances can be in each other.
const MAX_DEPTH: usize = 4096;
/// The window that every Zstandard decoder should have at least, by RFC 8878.
const MIN_ZSTD_WINDOW: usize = 8 * 1024 * 1024;

/// Properties that are a `ContentId`, in any class.
const CONTENT_IDS: [&str; 50] = [
    "ActivatedCursorIcon",
    "AnimationId",
    "Asset",
    "AssetId",
    "BottomImage",
    "CageMeshId",
    "CameraButtonIcon",
    "ColorMap",
    "CursorIcon",
    "FallbackImage",
    "Graphic",
    "HSRAssetId",
    "HoverImage",
    "Icon",
    "Image",
    "LinkedSource",
    "MeshId",
    "MetalnessMap",
    "MidImage",
    "MoonTextureId",
    "MouseIcon",
    "NormalMap",
    "PackageId",
    "PantsTemplate",
    "PressedImage",
    "ReferenceMeshId",
    "RoughnessMap",
    "ShirtTemplate",
    "SkyboxBk",
    "SkyboxDn",
    "SkyboxFt",
    "SkyboxLf",
    "SkyboxRt",
    "SkyboxUp",
    "SoundId",
    "SunTextureId",
    "TemporaryCageMeshId",
    "TemporaryReferenceId",
    "Texture",
    "TextureID",
    "TextureId",
    "TexturePack",
    "TopImage",
    "Video",
    // Of classes that are no longer there.
    "BaseTextureId",
    "LinkedScript",
    "OverlayTextureId",
    "PreviewImage",
    "ThumbnailImage",
    "VideoId",
];

/// Properties that are a `BinaryString`, in any class. Tags and attributes are too in XML.
const BINARY_STRINGS: [&str; 41] = [
    "AngleAttenuation",
    "AttributesSerialize",
    "AuroraScriptBindingsSerialize",
    "ChildData",
    "CollisionGroupData",
    "ConditionsSerialize",
    "Data",
    "DistanceAttenuation",
    "FirstBinaryString",
    "Generic",
    "GuidBinaryString",
    "HSRData",
    "HSRMeshIdData",
    "HiddenServices",
    "ImageData",
    "InputPinData",
    "InternalOverrideFACSData",
    "MaterialColors",
    "MergeSessionBlob",
    "MeshData",
    "ParametersSerialize",
    "PhysicsData",
    "PhysicsGrid",
    "PropertiesSerialize",
    "PropertyTransitionsSerialize",
    "RawJoinData",
    "SecondBinaryString",
    "SerializedDefaultAttributes",
    "SerializedEmulatedPolicyInfo",
    "SerializedOverrides",
    "SmoothGrid",
    "StateSchema",
    "Tags",
    "ThirdBinaryString",
    "ValuesAndTimes",
    "VisibleServices",
    "WaveformData",
    "label",
    "postTransform",
    "preTransform",
    "transform",
];

/// Makes the graph of a binary file. The same bytes always give the same one.
pub fn parse_binary(bytes: &[u8]) -> WbResult<RobloxFile> {
    let mut source = Source::default();
    let mut chunk = 0;
    source.file(bytes, &mut chunk).map_err(|refused| {
        let at = if chunk == 0 {
            "the header".into()
        } else {
            format!("chunk {chunk}")
        };
        refused.failure(&at)
    })?;
    source
        .asset()
        .map_err(|refused| refused.failure("the tree of instances"))?
        .finish()
}

/// Why a file is refused. It does not repeat the file, which is untrusted.
enum Refused {
    Malformed(&'static str),
    TooLarge(&'static str, usize),
    Registry(TypedFailure),
}

impl Refused {
    fn failure(self, at: &str) -> TypedFailure {
        match self {
            Self::Malformed(why) => TypedFailure::new(
                "RobloxBinaryInvalid",
                format!("{why}, in {at}"),
                "save the place or model again as .rbxl or .rbxm",
            ),
            Self::TooLarge(what, limit) => TypedFailure::new(
                "RobloxBinaryTooLarge",
                format!("the file has more {what} than the limit of {limit}, in {at}"),
                "save a part of the place as a model and import that",
            ),
            Self::Registry(failure) => failure,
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

    fn u32(&mut self) -> Found<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn size(&mut self) -> Found<usize> {
        let size = usize::try_from(self.u32()?);
        size.map_err(|_| "a size is too large".into())
    }

    fn f32(&mut self) -> Found<f32> {
        self.array().map(f32::from_le_bytes)
    }

    fn f32s<const N: usize>(&mut self) -> Found<[f32; N]> {
        let mut out = [0.0; N];
        for value in &mut out {
            *value = self.f32()?;
        }
        Ok(out)
    }

    fn string(&mut self) -> Found<&'a [u8]> {
        let size = self.size()?;
        self.take(size)
    }

    fn text(&mut self) -> Found<&'a str> {
        std::str::from_utf8(self.string()?).map_err(|_| "a text is not UTF-8".into())
    }

    /// The name of a class or property.
    fn name(&mut self) -> Found<&'a str> {
        let name = self.text()?;
        if name.len() > MAX_NAME_BYTES {
            return Err("a name is too long".into());
        }
        if name.trim().is_empty() {
            return Err("a name is empty".into());
        }
        Ok(name)
    }

    /// Big-endian numbers: the first bytes of all of them, then the second ones, and so on.
    fn planes<const N: usize>(&mut self, count: usize) -> Found<Vec<[u8; N]>> {
        let size = count.checked_mul(N).ok_or("a size is too large")?;
        let planes = self.take(size)?;
        Ok((0..count)
            .map(|at| std::array::from_fn(|plane| planes[plane * count + at]))
            .collect())
    }

    fn u32_planes(&mut self, count: usize) -> Found<Vec<u32>> {
        let planes = self.planes(count)?;
        Ok(planes.into_iter().map(u32::from_be_bytes).collect())
    }

    /// The sign is the lowest bit.
    fn i32_planes(&mut self, count: usize) -> Found<Vec<i32>> {
        let numbers = self.u32_planes(count)?.into_iter();
        Ok(numbers
            .map(|n| (n >> 1) as i32 ^ -((n & 1) as i32))
            .collect())
    }

    fn i64_planes(&mut self, count: usize) -> Found<Vec<i64>> {
        let planes = self.planes(count)?.into_iter().map(u64::from_be_bytes);
        Ok(planes
            .map(|n| (n >> 1) as i64 ^ -((n & 1) as i64))
            .collect())
    }

    /// The sign is the lowest bit.
    fn f32_planes(&mut self, count: usize) -> Found<Vec<f32>> {
        let numbers = self.u32_planes(count)?.into_iter();
        Ok(numbers.map(|n| f32::from_bits(n.rotate_right(1))).collect())
    }

    /// `N` lists of numbers, as the numbers of each instance.
    fn vectors<const N: usize>(&mut self, count: usize) -> Found<Vec<[f32; N]>> {
        let mut out = vec![[0.0; N]; count.min(self.0.len())];
        for axis in 0..N {
            for (vector, value) in out.iter_mut().zip(self.f32_planes(count)?) {
                vector[axis] = value;
            }
        }
        Ok(out)
    }

    /// Each one is the difference from the one before.
    fn referents(&mut self, count: usize) -> Found<Vec<i32>> {
        let mut last = 0_i32;
        let mut out = self.i32_planes(count)?;
        for one in &mut out {
            last = last.wrapping_add(*one);
            *one = last;
        }
        Ok(out)
    }

    /// Rotations by rows, and translations.
    fn frames(&mut self, count: usize) -> Found<Vec<[f64; 12]>> {
        let mut out = Vec::new();
        for _ in 0..count {
            let rotation = match self.u8()? {
                0 => self.f32s()?,
                id => basic_rotation(id).ok_or("a rotation is not one that the format has")?,
            };
            out.push(std::array::from_fn(|at| match at % 4 {
                3 => 0.0,
                column => f64::from(rotation[at / 4 * 3 + column]),
            }));
        }
        for (frame, at) in out.iter_mut().zip(self.vectors::<3>(count)?) {
            for (row, value) in at.into_iter().enumerate() {
                frame[row * 4 + 3] = value.into();
            }
        }
        Ok(out)
    }
}

/// A rotation by quarter turns. Its number says which way the first and second column go, and
/// the third is their cross product.
fn basic_rotation(id: u8) -> Option<[f32; 9]> {
    let id = usize::from(id.checked_sub(1)?);
    let (x, y) = (id / 6, id % 6);
    if x >= 6 || x % 3 == y % 3 {
        return None;
    }
    let column = |way: usize| {
        let mut out = [0.0; 3];
        out[way % 3] = if way < 3 { 1.0 } else { -1.0 };
        out
    };
    let (x, y): ([f32; 3], [f32; 3]) = (column(x), column(y));
    Some(std::array::from_fn(|at| {
        let row = at / 3;
        let (next, last) = ((row + 1) % 3, (row + 2) % 3);
        match at % 3 {
            0 => x[row],
            1 => y[row],
            // Adding zero makes a negative zero a positive one.
            _ => x[next] * y[last] - x[last] * y[next] + 0.0,
        }
    }))
}

fn decompress(data: &[u8], size: usize) -> Found<Vec<u8>> {
    let bad = || Refused::from("the compressed data is damaged or not of the size it says");
    if !data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        // No byte of LZ4 stands for more than 255.
        if size / 256 > data.len() {
            return Err(bad());
        }
        let mut out = vec![0; size];
        let found = lz4_flex::block::decompress_into(data, &mut out);
        return match found {
            Ok(found) if found == size => Ok(out),
            _ => Err(bad()),
        };
    }
    let mut rest = data;
    let window = size.max(MIN_ZSTD_WINDOW) as u64;
    let mut decoder =
        StreamingDecoder::new_with_max_window_size(&mut rest, window).map_err(|_| bad())?;
    let mut out = Vec::new();
    (&mut decoder)
        .take(size as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| bad())?;
    let frame = decoder.into_frame_decoder();
    let sum = frame.get_checksum_from_data();
    if out.len() != size
        || !frame.is_finished()
        || (sum.is_some() && sum != frame.get_calculated_checksum())
        || !rest.is_empty()
    {
        return Err(bad());
    }
    Ok(out)
}

// Reading the file.

struct Class {
    name: Rc<str>,
    /// Which instances are of it.
    instances: Range<usize>,
}

struct Instance {
    class: Rc<str>,
    referent: i32,
    properties: Vec<(Rc<str>, Property)>,
}

#[derive(Default)]
struct Source {
    out: Asset,
    classes: HashMap<u32, Class>,
    instances: Vec<Instance>,
    referents: HashMap<i32, usize>,
    /// What the graph calls the shared strings.
    shared: Option<Vec<String>>,
    /// The instances at the top and in each instance, in order.
    top: Vec<usize>,
    children: Vec<Vec<usize>>,
    has_tree: bool,
    property_count: usize,
    property_name_bytes: usize,
}

impl Source {
    /// `at` becomes the number of the chunk that is read.
    fn file(&mut self, bytes: &[u8], at: &mut usize) -> Found<()> {
        let mut file = Bytes(bytes);
        if file.take(MAGIC.len())? != MAGIC {
            return Err("the file does not begin as a binary Roblox file does".into());
        }
        if file.array()? != [0, 0] {
            return Err("the file is not of version 0 of the format".into());
        }
        self.out.version = "0".into();
        let (classes, instances) = (file.size()?, file.size()?);
        if file.array()? != [0; 8] {
            return Err("the reserved bytes are not zero".into());
        }
        if instances + 1 > registry::MAX_NODES {
            return Err(Refused::Registry(too_many_items()));
        }

        let mut total = 0;
        loop {
            *at += 1;
            if *at > MAX_CHUNKS {
                return Err(Refused::TooLarge("chunks", MAX_CHUNKS));
            }
            let name: [u8; 4] = file.array()?;
            let (compressed, size) = (file.size()?, file.size()?);
            if file.array()? != [0; 4] {
                return Err("the reserved bytes are not zero".into());
            }
            let data = file.take(if compressed == 0 { size } else { compressed })?;
            if !matches!(
                &name,
                b"META" | b"SSTR" | b"INST" | b"PROP" | b"PRNT" | b"END\0"
            ) {
                self.out.unexpected(super::DOCUMENT_KEY);
                continue;
            }
            if size > MAX_TOTAL_BYTES - total {
                return Err(Refused::TooLarge("decompressed bytes", MAX_TOTAL_BYTES));
            }
            total += size;
            let decompressed;
            let mut chunk = Bytes(if compressed == 0 {
                data
            } else {
                decompressed = decompress(data, size)?;
                &decompressed
            });
            match &name {
                b"META" => self.meta(&mut chunk)?,
                b"SSTR" => self.shared_strings(&mut chunk)?,
                b"INST" => self.class(&mut chunk)?,
                b"PROP" => self.property(&mut chunk)?,
                b"PRNT" => self.tree(&mut chunk)?,
                _ => {
                    if chunk.take(chunk.0.len())? != b"</roblox>" {
                        return Err("the last chunk is not as it should be".into());
                    }
                    file.end()?;
                    break;
                }
            }
            chunk.end()?;
        }
        if classes != self.classes.len() || instances != self.instances.len() {
            return Err("the file does not have as many classes or instances as it says".into());
        }
        if !self.has_tree && instances != 0 {
            return Err("the file does not say what its instances are in".into());
        }
        Ok(())
    }

    fn meta(&mut self, chunk: &mut Bytes) -> Found<()> {
        for _ in 0..chunk.u32()? {
            let name = chunk.name()?.into();
            self.out.set_meta(name, chunk.text()?.into());
        }
        Ok(())
    }

    fn shared_strings(&mut self, chunk: &mut Bytes) -> Found<()> {
        if self.shared.is_some() {
            return Err("the file has shared strings twice".into());
        }
        if chunk.u32()? != 0 {
            return Err("the shared strings are of an unknown version".into());
        }
        let mut ids = Vec::new();
        for _ in 0..chunk.u32()? {
            // The hash that is before the data is all zero from some programs.
            chunk.array::<16>()?;
            let id = shared_name(chunk.string()?);
            self.out.shared.insert(id.clone(), id.clone());
            ids.push(id);
        }
        self.shared = Some(ids);
        Ok(())
    }

    fn class(&mut self, chunk: &mut Bytes) -> Found<()> {
        let id = chunk.u32()?;
        let name: Rc<str> = chunk.name()?.into();
        let format = chunk.u8()?;
        let count = chunk.size()?;
        let first = self.instances.len();
        if count >= registry::MAX_NODES - first {
            return Err(Refused::Registry(too_many_items()));
        }
        for referent in chunk.referents(count)? {
            if referent == -1 {
                return Err("an instance has the referent that stands for none".into());
            }
            let at = self.instances.len();
            if self.referents.insert(referent, at).is_some() {
                return Err("two instances have the same referent".into());
            }
            self.instances.push(Instance {
                class: name.clone(),
                referent,
                properties: Vec::new(),
            });
        }
        match format {
            0 => {}
            // Whether each one is a service, which its class says too.
            1 => drop(chunk.take(count)?),
            _ => return Err("a class is of an unknown format".into()),
        }
        let class = Class {
            name,
            instances: first..first + count,
        };
        if self.classes.insert(id, class).is_some() {
            return Err("two classes have the same number".into());
        }
        Ok(())
    }

    fn tree(&mut self, chunk: &mut Bytes) -> Found<()> {
        if std::mem::replace(&mut self.has_tree, true) {
            return Err("the file says twice what its instances are in".into());
        }
        if chunk.u8()? != 0 {
            return Err("the tree of instances is of an unknown version".into());
        }
        let count = chunk.size()?;
        if count != self.instances.len() {
            return Err("the tree does not have every instance once".into());
        }
        let children = chunk.referents(count)?;
        let parents = chunk.referents(count)?;
        self.children = vec![Vec::new(); count];
        let mut is_placed = vec![false; count];
        for (child, parent) in children.into_iter().zip(parents) {
            let find = |referent| {
                let found = self.referents.get(&referent).copied();
                found.ok_or("the tree has an instance that the file does not have")
            };
            let child = find(child)?;
            if std::mem::replace(&mut is_placed[child], true) {
                return Err("the tree does not have every instance once".into());
            }
            match parent {
                -1 => self.top.push(child),
                parent => self.children[find(parent)?].push(child),
            }
        }
        Ok(())
    }

    fn property(&mut self, chunk: &mut Bytes) -> Found<()> {
        let id = chunk.u32()?;
        let name: Rc<str> = chunk.name()?.into();
        let class = self.classes.get(&id);
        let class = class.ok_or("a property is of a class that the file does not have before")?;
        if chunk.0.is_empty() {
            // Roblox ignores a property without a type.
            self.out.unexpected(super::DOCUMENT_KEY);
            return Ok(());
        }
        let count = class.instances.len();
        self.property_count += count;
        if self.property_count > MAX_PROPERTIES {
            return Err(Refused::TooLarge("properties", MAX_PROPERTIES));
        }
        self.property_name_bytes += count * name.len();
        if self.property_name_bytes > MAX_PROPERTY_NAME_BYTES {
            return Err(Refused::TooLarge(
                "bytes of property names",
                MAX_PROPERTY_NAME_BYTES,
            ));
        }
        let shared = self.shared.as_deref().unwrap_or_default();
        let values = values(chunk, count, &class.name, &name, shared)?;
        debug_assert_eq!(values.len(), count);
        let instances = &mut self.instances[class.instances.clone()];
        for (instance, value) in instances.iter_mut().zip(values) {
            instance.properties.push((name.clone(), value));
        }
        Ok(())
    }

    /// Puts the instances in the order that XML has them in, each one before those in it.
    fn asset(self) -> Found<Asset> {
        let mut out = self.out;
        let mut instances: Vec<Option<Instance>> = self.instances.into_iter().map(Some).collect();
        let mut open: Vec<(usize, Option<usize>, usize)> =
            self.top.iter().rev().map(|at| (*at, None, 1)).collect();
        while let Some((at, parent, depth)) = open.pop() {
            if depth > MAX_DEPTH {
                return Err(Refused::TooLarge("levels of instances", MAX_DEPTH));
            }
            let Some(instance) = instances[at].take() else {
                continue;
            };
            let new = out
                .add(
                    instance.class.as_ref().into(),
                    Some(instance.referent.to_string()),
                    parent,
                )
                .map_err(Refused::Registry)?;
            for (name, property) in instance.properties {
                out.set(new, name.as_ref().into(), property);
            }
            let inside = self.children[at].iter().rev();
            open.extend(inside.map(|child| (*child, Some(new), depth + 1)));
        }
        // Each one is in one other, so only a circle is not reached from the top.
        if instances.iter().any(Option::is_some) {
            return Err("some instances are inside themselves".into());
        }
        Ok(out)
    }
}

// Reading values.

fn float(value: f32) -> Value {
    number_value(value.into())
}

fn floats<const N: usize>(names: [&str; N], values: [f32; N]) -> Value {
    let all = names.into_iter().zip(values);
    let all: Map<String, Value> = all.map(|(name, n)| (name.into(), float(n))).collect();
    all.into()
}

fn xyz(values: [f32; 3]) -> Value {
    floats(["X", "Y", "Z"], values)
}

fn xy(x: f32, y: f32) -> Value {
    floats(["X", "Y"], [x, y])
}

fn string_type(class: &str, name: &str) -> &'static str {
    match name {
        "Source" if matches!(class, "Script" | "LocalScript" | "ModuleScript") => "ProtectedString",
        "Value" if class == "BinaryStringValue" => "BinaryString",
        name if BINARY_STRINGS.contains(&name) => "BinaryString",
        name if CONTENT_IDS.contains(&name) => "ContentId",
        _ => "string",
    }
}

fn string(ty: &str, bytes: &[u8]) -> Property {
    let (ty, parsed) = match std::str::from_utf8(bytes) {
        Ok(text) if ty == "ContentId" && text.trim().is_empty() => (ty, Parsed::Null),
        Ok(text) if ty != "BinaryString" => (ty, Parsed::Value(text.into())),
        _ => ("BinaryString", Parsed::Value(STANDARD.encode(bytes).into())),
    };
    Property {
        ty: ty.into(),
        parsed,
    }
}

fn frame(frame: [f64; 12]) -> Parsed {
    if is_finite(&frame) {
        Parsed::Frame(frame)
    } else {
        Parsed::Omitted(Code::TransformNotFinite)
    }
}

fn reference(referent: i32) -> Parsed {
    match referent {
        -1 => Parsed::Null,
        referent => Parsed::Ref(referent.to_string()),
    }
}

/// Points of `size` numbers each.
fn sequence(chunk: &mut Bytes, size: usize) -> Found<Parsed> {
    let count = chunk.size()?;
    let count = count.checked_mul(size).ok_or("a size is too large")?;
    let data = chunk.take(count.checked_mul(4).ok_or("a size is too large")?)?;
    // XML has a digit and a space at least for each.
    if count == 0 || count > MAX_LIST_BYTES / 2 {
        return Ok(Parsed::Omitted(Code::MalformedProperty));
    }
    let mut data = Bytes(data);
    let numbers = (0..count).map(|_| data.f32().map(float));
    Ok(Parsed::Value(numbers.collect::<Found<Vec<_>>>()?.into()))
}

fn physics(chunk: &mut Bytes) -> Found<Value> {
    const NAMES: [&str; 5] = [
        "Density",
        "Friction",
        "Elasticity",
        "FrictionWeight",
        "ElasticityWeight",
    ];
    let kind = chunk.u8()?;
    if kind > 3 {
        return Err("physical properties are of an unknown kind".into());
    }
    let is_custom = kind & 1 == 1;
    let mut out = if is_custom {
        floats(NAMES, chunk.f32s()?)
    } else {
        json!({})
    };
    out["CustomPhysics"] = is_custom.into();
    if kind == 3 {
        out["AcousticAbsorption"] = float(chunk.f32()?);
    }
    Ok(out)
}

fn font(chunk: &mut Bytes) -> Found<Parsed> {
    let family = chunk.text()?;
    let weight = u16::from_le_bytes(chunk.array()?);
    let style = chunk.u8()?;
    let face = chunk.text()?;
    let style = match style {
        0 => "Normal",
        1 => "Italic",
        _ => return Ok(Parsed::Omitted(Code::MalformedProperty)),
    };
    let mut out = Map::from_iter([
        ("Weight".to_string(), json!(weight)),
        ("Style".to_string(), json!(style)),
    ]);
    for (name, value) in [("Family", family), ("CachedFaceId", face)] {
        if !value.trim().is_empty() {
            out.insert(name.into(), value.into());
        }
    }
    Ok(Parsed::Value(out.into()))
}

/// Which kind each one is, then all addresses, then all instances.
fn contents(chunk: &mut Bytes, count: usize) -> Found<Vec<Parsed>> {
    let kinds = chunk.i32_planes(count)?;
    let mut addresses = Vec::new();
    for _ in 0..chunk.u32()? {
        addresses.push(chunk.text()?);
    }
    let objects = chunk.size()?;
    let objects = chunk.referents(objects)?;
    // Instances outside of the file, which nothing in it means.
    let outside = chunk.size()?;
    chunk.referents(outside)?;

    let (mut addresses, mut objects) = (addresses.into_iter(), objects.into_iter());
    let few = "a content has no value";
    let out = kinds
        .into_iter()
        .map(|kind| {
            Ok(match kind {
                0 => Parsed::Null,
                1 => Parsed::Value(addresses.next().ok_or(few)?.into()),
                2 => reference(objects.next().ok_or(few)?),
                _ => return Err("a content is of an unknown kind".into()),
            })
        })
        .collect::<Found<Vec<_>>>()?;
    if addresses.next().is_some() || objects.next().is_some() {
        return Err("there are more values than contents".into());
    }
    Ok(out)
}

/// Reads the value of each of `count` instances.
fn values(
    chunk: &mut Bytes,
    count: usize,
    class: &str,
    name: &str,
    shared: &[String],
) -> Found<Vec<Property>> {
    // For those that are one after the other.
    fn each<T>(count: usize, read: impl FnMut(usize) -> Found<T>) -> Found<Vec<T>> {
        (0..count).map(read).collect()
    }
    fn all<T>(values: Vec<T>, make: impl FnMut(T) -> Value) -> Vec<Parsed> {
        values.into_iter().map(make).map(Parsed::Value).collect()
    }

    let (ty, parsed) = match chunk.u8()? {
        0x01 => {
            let ty = string_type(class, name);
            return each(count, |_| Ok(string(ty, chunk.string()?)));
        }
        0x02 => (
            "bool",
            all(chunk.take(count)?.to_vec(), |b| (b != 0).into()),
        ),
        0x03 => ("int", all(chunk.i32_planes(count)?, Value::from)),
        0x04 => ("float", all(chunk.f32_planes(count)?, float)),
        0x05 => (
            "double",
            all(each(count, |_| chunk.array())?, |bytes| {
                number_value(f64::from_le_bytes(bytes))
            }),
        ),
        0x06 => {
            let scales = chunk.f32_planes(count)?.into_iter();
            let both = scales.zip(chunk.i32_planes(count)?).collect();
            ("UDim", all(both, |(s, o)| json!({"S": float(s), "O": o})))
        }
        0x07 => {
            let scales = chunk.vectors::<2>(count)?.into_iter();
            let x = chunk.i32_planes(count)?;
            let y = chunk.i32_planes(count)?;
            let both = scales.zip(x.into_iter().zip(y)).collect();
            let make = |([xs, ys], (xo, yo)): ([f32; 2], (i32, i32))| json!({"XS": float(xs), "XO": xo, "YS": float(ys), "YO": yo});
            ("UDim2", all(both, make))
        }
        0x08 => {
            let rays = each(count, |_| Ok((chunk.f32s()?, chunk.f32s()?)))?;
            let make = |(from, to)| json!({"origin": xyz(from), "direction": xyz(to)});
            ("Ray", all(rays, make))
        }
        0x09 => (
            "Faces",
            all(chunk.take(count)?.to_vec(), |bits| json!({"faces": bits})),
        ),
        0x0a => (
            "Axes",
            all(chunk.take(count)?.to_vec(), |bits| json!({"axes": bits})),
        ),
        0x0b => ("int", all(chunk.u32_planes(count)?, Value::from)),
        0x0c => {
            let make = |color| floats(["R", "G", "B"], color);
            ("Color3", all(chunk.vectors(count)?, make))
        }
        0x0d => ("Vector2", all(chunk.vectors(count)?, |[x, y]| xy(x, y))),
        0x0e => ("Vector3", all(chunk.vectors(count)?, xyz)),
        0x10 => {
            let frames = chunk.frames(count)?.into_iter().map(frame);
            ("CoordinateFrame", frames.collect())
        }
        0x12 => ("token", all(chunk.u32_planes(count)?, Value::from)),
        0x13 => {
            let referents = chunk.referents(count)?.into_iter().map(reference);
            ("Ref", referents.collect())
        }
        0x14 => {
            let vectors = each(count, |_| {
                let mut axis = || chunk.array().map(i16::from_le_bytes);
                Ok(json!({"X": axis()?, "Y": axis()?, "Z": axis()?}))
            })?;
            ("Vector3int16", all(vectors, |vector| vector))
        }
        0x15 => ("NumberSequence", each(count, |_| sequence(chunk, 3))?),
        0x16 => ("ColorSequence", each(count, |_| sequence(chunk, 5))?),
        0x17 => {
            let ranges = each(count, |_| chunk.f32s::<2>())?;
            let make = |range: [f32; 2]| range.map(float).to_vec().into();
            ("NumberRange", all(ranges, make))
        }
        0x18 => {
            let make =
                |[x, y, to_x, to_y]: [f32; 4]| json!({"min": xy(x, y), "max": xy(to_x, to_y)});
            ("Rect2D", all(chunk.vectors(count)?, make))
        }
        0x19 => {
            let physics = each(count, |_| physics(chunk))?;
            ("PhysicalProperties", all(physics, |one| one))
        }
        0x1a => {
            let make = |[r, g, b]: [u8; 3]| json!({"R": r, "G": g, "B": b});
            ("Color3uint8", all(chunk.planes(count)?, make))
        }
        0x1b => ("int64", all(chunk.i64_planes(count)?, Value::from)),
        0x1c => {
            let ids = chunk.u32_planes(count)?.into_iter().map(|at| {
                let id = usize::try_from(at).ok().and_then(|at| shared.get(at));
                let id = id.ok_or("a property has a shared string that the file does not have")?;
                Ok(Parsed::Value(id.as_str().into()))
            });
            ("SharedString", ids.collect::<Found<_>>()?)
        }
        0x1e => {
            if chunk.u8()? != 0x10 {
                return Err("an optional transform is of another type".into());
            }
            let frames = chunk.frames(count)?;
            if chunk.u8()? != 0x02 {
                return Err("an optional transform does not say whether it is there".into());
            }
            let all = frames.into_iter().zip(chunk.take(count)?);
            let all = all.map(|(one, is_there)| match is_there {
                0 => Parsed::Null,
                _ => frame(one),
            });
            ("OptionalCoordinateFrame", all.collect())
        }
        0x1f => {
            let make = |id: [u8; 16]| {
                let id = u128::from_be_bytes(id);
                let (index, time) = ((id >> 96) as u32, (id >> 64) as u32);
                let random = (id as u64).rotate_right(1);
                format!("{random:016x}{time:08x}{index:08x}").into()
            };
            ("UniqueId", all(chunk.planes(count)?, make))
        }
        0x20 => ("Font", each(count, |_| font(chunk))?),
        0x21 => {
            let make = |bits: i64| (bits as u64).to_string().into();
            ("SecurityCapabilities", all(chunk.i64_planes(count)?, make))
        }
        0x22 => ("Content", contents(chunk, count)?),
        unknown => {
            // Where one value ends is not known.
            chunk.0 = &[];
            let ty = match unknown {
                0x23 => "AssetContentMap".into(),
                unknown => format!("binary:{unknown:#04x}"),
            };
            return each(count, |_| {
                Ok(Property {
                    ty: ty.clone(),
                    parsed: Parsed::Omitted(Code::UnsupportedType),
                })
            });
        }
    };
    let property = |parsed| Property {
        ty: ty.into(),
        parsed,
    };
    Ok(parsed.into_iter().map(property).collect())
}
