//! Makes the semantic graph of the GameObjects and Transforms of a Unity bundle or serialized
//! file. `scripts/unitypy/unity_assets.py` decodes the file with UnityPy in a process of its own,
//! and [`parse`] takes the JSON it writes. What the JSON means is decided here. Nothing is stored,
//! and nothing is known of a running game: an asset is what objects are made from.
//!
//! # Nodes
//!
//! | class | key | properties |
//! |---|---|---|
//! | `unity_document` | `document` | `container`, `partial`, `failed_files`, `skipped_files`, and for a bundle `signature`, `archive_format`, `player_version`, `engine_version` |
//! | `unity_serialized_file` | `file:SHA256` | `cab`, `bytes`, `format`, `big_endian`, `unity_version`, `effective_version`, `version_source`, `platform`, `platform_name`, `has_typetrees`, `objects`, `classes` |
//! | `unity_external` | `FILE/external:N` | `path`, `guid`, `type`, `resolution` |
//! | `GameObject` | `FILE/object:PATH_ID` | `path_id`, `active`, `layer`, `tag`, `components`, `typetree` |
//! | `Transform`, `RectTransform` | `FILE/object:PATH_ID` | `path_id`, `position`, `rotation`, `scale`, `active`, `children`, `typetree`, `parent`, `game_object`, `unresolved_children` |
//!
//! The hash in a key is that of the serialized file as it is unpacked. So a key stays the same
//! when a bundle is renamed or packed in another way, and changes with any content. A second file
//! of a bundle with the same content gets `#2`.
//!
//! - `unity_version` is as in the file, and `effective_version` is the one it was read with, from
//!   the file or its bundle as `version_source` says. It is left out if neither has one.
//! - `typetree` is `embedded` if the file says how the class is laid out, or `tpk` if that is from
//!   the database of UnityPy.
//! - An object that could not be read is a node with `undecoded` and the reason. `stripped` is set
//!   if the file says that it is a stripped one.
//! - The name of a Transform is that of its GameObject. Names are hints, and need not be unique.
//!   `active` is the own flag of the GameObject, not whether its parents are active too.
//! - `parent` and `game_object` are only there if the reference is not simply one to a node. They
//!   have its `file_id`, `path_id`, and `resolution`: `missing`, `external`, `wrong_class`,
//!   `invalid`, `stripped`, `undecoded`, or `loop`. A Transform whose parent is none at all has
//!   `root`.
//!
//! The transform `local` is the serialized one, in the left-handed space of the parent with Y up.
//! The layout of a RectTransform also depends on its anchors, which are not in the graph.
//!
//! # Edges
//!
//! `contains` goes from the document to its files, `root` from a file to its Transforms without a
//! parent, `child` from a Transform to those in it, `game_object` from a Transform to what it is
//! of, `external` from a file to what it refers to, and `resolves_to` from there to a file of the
//! same bundle. `m_Father` of the child decides who the parent is, and `m_Children` of the parent
//! only the order.

use crate::registry::{DiagnosticCode, Diagnostics, Keys, Projection};
use makingrest_bindb::registry::{self, Adapter, Edge, Node, Severity, Space, Transform};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

const SCHEMA: u32 = 1;
const DOCUMENT_KEY: &str = "document";
const GAME_OBJECT: i32 = 1;
const TRANSFORM: i32 = 4;
const RECT_TRANSFORM: i32 = 224;
/// How many unresolved children of one Transform are listed, and classes of one file counted.
const MAX_LISTED: usize = 64;

/// What the file is, with its graph.
#[derive(Debug, Clone, PartialEq)]
pub struct UnityAssets {
    pub is_bundle: bool,
    /// The version of Unity that the first file was read with, if it is known.
    pub version: Option<String>,
    pub adapter: Adapter,
    pub graph: Projection,
}

/// Whether the file begins like a Unity bundle.
pub fn is_bundle(bytes: &[u8]) -> bool {
    [
        &b"UnityFS\0"[..],
        b"UnityWeb\0",
        b"UnityRaw\0",
        b"UnityArchive\0",
    ]
    .iter()
    .any(|magic| bytes.starts_with(magic))
}

/// Whether the header is that of a serialized file. There is no magic, but the header has the size
/// of the file. Formats before 9 have no such header and are not detected.
pub fn is_serialized_file(bytes: &[u8]) -> bool {
    let u32_at = |at: usize| {
        let four = bytes.get(at..at + 4)?;
        Some(u64::from(u32::from_be_bytes(four.try_into().ok()?)))
    };
    let u64_at = |at: usize| {
        let eight = bytes.get(at..at + 8)?;
        Some(u64::from_be_bytes(eight.try_into().ok()?))
    };
    let Some(format @ 9..=99) = u32_at(8) else {
        return false;
    };
    let (size, data) = if format >= 22 {
        (u64_at(24), u64_at(32))
    } else {
        (u32_at(4), u32_at(12))
    };
    matches!(bytes.get(16..20), Some([0 | 1, 0, 0, 0]))
        && size == Some(bytes.len() as u64)
        && data.is_some_and(|data| data >= 20 && data <= bytes.len() as u64)
}

// What unity_assets.py writes.

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    schema: u32,
    decoder: String,
    result: Option<Decoded>,
    error: Option<Problem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Problem {
    code: String,
    message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decoded {
    bundle: Option<Bundle>,
    files: Vec<File>,
    failed_files: Vec<FailedFile>,
    skipped_files: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    signature: String,
    format: u32,
    player_version: String,
    engine_version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FailedFile {
    name: String,
    code: String,
    message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    name: String,
    sha256: String,
    bytes: u64,
    format: u32,
    big_endian: bool,
    unity_version: String,
    effective_version: Option<String>,
    version_source: String,
    platform: i32,
    platform_name: String,
    has_typetrees: bool,
    objects: usize,
    classes: BTreeMap<String, usize>,
    externals: Vec<External>,
    game_objects: Vec<GameObject>,
    transforms: Vec<TransformObject>,
    failed: Vec<FailedObject>,
    /// The class of each object that a pointer of any file could mean.
    targets: Vec<(i64, i32)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct External {
    path: String,
    guid: Option<String>,
    #[serde(rename = "type")]
    ty: Option<i32>,
}

/// The index of a file, where 0 is the own one and N the external N-1, and a path ID in it.
#[derive(Deserialize, Clone, Copy)]
struct Pointer(i64, i64);

impl Pointer {
    fn is_null(self) -> bool {
        self.1 == 0
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GameObject {
    path_id: i64,
    class_id: i32,
    stripped: bool,
    typetree: String,
    name: String,
    name_note: Option<String>,
    active: bool,
    layer: i64,
    tag: i64,
    components: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransformObject {
    path_id: i64,
    class_id: i32,
    stripped: bool,
    typetree: String,
    game_object: Pointer,
    father: Pointer,
    children: Vec<Pointer>,
    position: Option<[f64; 3]>,
    rotation: Option<[f64; 4]>,
    scale: Option<[f64; 3]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FailedObject {
    path_id: i64,
    class_id: i32,
    stripped: bool,
    code: String,
    message: String,
}

/// Makes the graph from the output of `unity_assets.py`. The same output always gives the same
/// one. A file that was refused as a whole fails with the reason.
pub fn parse(output: &[u8]) -> WbResult<UnityAssets> {
    let broken = |why: String| {
        TypedFailure::new(
            "UnityDecoderFailed",
            format!("the output of the Unity decoder cannot be used: {why}"),
            "reinstall MakingRest, so that the decoder is the one of this version",
        )
    };
    let output: Output = serde_json::from_slice(output).map_err(|e| broken(e.to_string()))?;
    if output.schema != SCHEMA {
        return Err(broken(format!(
            "it has the schema {}, not {SCHEMA}",
            output.schema
        )));
    }
    let decoded = match (output.result, output.error) {
        (Some(decoded), None) => decoded,
        (None, Some(problem)) => return Err(refused(&problem)),
        _ => return Err(broken("it has no single result".into())),
    };
    let is_bundle = decoded.bundle.is_some();
    let version = decoded
        .files
        .iter()
        .find_map(|file| file.effective_version.clone());
    let graph = project(decoded);
    registry::check_graph(&graph.nodes, &graph.edges, &graph.diagnostics)?;
    Ok(UnityAssets {
        is_bundle,
        version,
        adapter: Adapter {
            name: "unity-assets".into(),
            // The first number changes whenever the same output gives another graph.
            version: format!("1+{}", output.decoder),
        },
        graph,
    })
}

fn refused(problem: &Problem) -> TypedFailure {
    let (code, fix) = match problem.code.as_str() {
        "not_unity" => (
            "UnityAssetsInvalid",
            "pass an AssetBundle, or a serialized file such as sharedassets0.assets or level0",
        ),
        "unsupported" => (
            "UnityAssetsUnsupported",
            "pass an AssetBundle or serialized file of Unity 5 or later that is not encrypted",
        ),
        "version_missing" => (
            "UnityVersionMissing",
            "the version was removed from the file, and none is guessed; pass a file that has it",
        ),
        "limit" => (
            "UnityAssetsTooLarge",
            "import a smaller bundle, or one serialized file of it at a time",
        ),
        _ => (
            "UnityAssetsMalformed",
            "copy the file again from the game, and pass the whole file",
        ),
    };
    TypedFailure::new(code, problem.message.clone(), fix)
}

// Making the graph.

#[derive(Clone, Copy)]
enum Object<'a> {
    Game(&'a GameObject),
    Transform(&'a TransformObject),
    Failed(&'a FailedObject),
}

impl Object<'_> {
    fn class_id(self) -> i32 {
        match self {
            Self::Game(one) => one.class_id,
            Self::Transform(one) => one.class_id,
            Self::Failed(one) => one.class_id,
        }
    }
}

/// An object by the index of its file and its path ID.
type Id = (usize, i64);

/// What a pointer that is not null means.
enum Target {
    /// It is a node, even if it was not read.
    Node(Id),
    Not(&'static str),
}

struct Files<'a> {
    files: &'a [File],
    keys: Vec<String>,
    objects: HashMap<Id, Object<'a>>,
    /// The classes of objects that are not nodes.
    others: HashMap<Id, i32>,
    /// The file of the bundle that each external of each file is.
    externals: Vec<Vec<Option<usize>>>,
}

impl<'a> Files<'a> {
    fn new(files: &'a [File], keys: Vec<String>) -> Self {
        let mut objects = HashMap::new();
        let mut others = HashMap::new();
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (at, file) in files.iter().enumerate() {
            by_name
                .entry(file.name.to_ascii_lowercase())
                .or_default()
                .push(at);
            others.extend(file.targets.iter().map(|&(id, class)| ((at, id), class)));
            let all = file.game_objects.iter().map(|one| {
                let object = Object::Game(one);
                ((at, one.path_id), object)
            });
            objects.extend(all);
            let all = file.transforms.iter().map(|one| {
                let object = Object::Transform(one);
                ((at, one.path_id), object)
            });
            objects.extend(all);
            let all = file.failed.iter().map(|one| {
                let object = Object::Failed(one);
                ((at, one.path_id), object)
            });
            objects.extend(all);
        }
        let externals = files.iter().map(|file| {
            let found = file.externals.iter().map(|external| {
                // `archive:/CAB-.../CAB-...`, or just the name.
                let name = external.path.rsplit(['/', '\\']).next()?;
                match by_name.get(&name.to_ascii_lowercase())?.as_slice() {
                    [one] => Some(*one),
                    _ => None,
                }
            });
            found.collect()
        });
        Self {
            externals: externals.collect(),
            files,
            keys,
            objects,
            others,
        }
    }

    fn key(&self, (file, path_id): Id) -> String {
        format!("{}/object:{path_id}", self.keys[file])
    }

    fn find(&self, from: usize, pointer: Pointer, classes: &[i32]) -> Target {
        let file = match usize::try_from(pointer.0) {
            Ok(0) => from,
            Ok(one) => match self.externals[from].get(one - 1) {
                Some(Some(file)) => *file,
                Some(None) => return Target::Not("external"),
                None => return Target::Not("invalid"),
            },
            Err(_) => return Target::Not("invalid"),
        };
        let id = (file, pointer.1);
        match self.objects.get(&id) {
            Some(object) if classes.contains(&object.class_id()) => Target::Node(id),
            Some(_) => Target::Not("wrong_class"),
            None if self.others.contains_key(&id) => Target::Not("wrong_class"),
            None => Target::Not("missing"),
        }
    }
}

/// The parent of every Transform that has one which is a node, without those that are inside of
/// themselves. Those are returned too.
fn parents(files: &Files) -> (HashMap<Id, Id>, Vec<Id>) {
    let mut parents = HashMap::new();
    let mut order = Vec::new();
    for (at, file) in files.files.iter().enumerate() {
        for one in &file.transforms {
            if !one.father.is_null()
                && let Target::Node(parent) =
                    files.find(at, one.father, &[TRANSFORM, RECT_TRANSFORM])
            {
                parents.insert((at, one.path_id), parent);
                order.push((at, one.path_id));
            }
        }
    }
    // Each is visited by one walk only. A walk that meets itself has found a loop.
    let mut walks: HashMap<Id, usize> = HashMap::new();
    let mut loops = Vec::new();
    for (walk, start) in order.iter().enumerate() {
        let mut at = *start;
        while !walks.contains_key(&at) {
            walks.insert(at, walk);
            match parents.get(&at) {
                Some(parent) => at = *parent,
                None => break,
            }
        }
        if walks[&at] == walk && parents.contains_key(&at) {
            let first = at;
            loop {
                loops.push(at);
                at = parents[&at];
                if at == first {
                    break;
                }
            }
        }
    }
    for id in &loops {
        parents.remove(id);
    }
    loops.sort_unstable();
    (parents, loops)
}

#[derive(Default)]
struct Builder {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    diagnostics: Diagnostics<Code>,
}

impl Builder {
    fn node(&mut self, key: &str, class: &str, name: &str, properties: Value) -> &mut Node {
        let Value::Object(properties) = properties else {
            unreachable!("properties are written as an object");
        };
        self.nodes.push(Node {
            key: key.into(),
            class: class.into(),
            name: name.into(),
            transforms: Vec::new(),
            // What is not known is left out.
            properties: properties
                .into_iter()
                .filter(|(_, value)| !value.is_null())
                .collect(),
        });
        self.nodes.last_mut().expect("it was just added")
    }

    fn edge(&mut self, from: &str, kind: &str, to: &str, ordinal: usize) {
        self.edges.push(Edge {
            from: from.into(),
            kind: kind.into(),
            to: to.into(),
            ordinal: u32::try_from(ordinal).unwrap_or(u32::MAX),
        });
    }
}

fn project(decoded: Decoded) -> Projection {
    let mut out = Builder::default();
    let bundle = decoded.bundle.as_ref();
    let failed_objects = decoded.files.iter().any(|file| !file.failed.is_empty());
    out.node(
        DOCUMENT_KEY,
        "unity_document",
        "",
        json!({
            "container": if bundle.is_some() { "bundle" } else { "serialized_file" },
            "partial": (failed_objects || !decoded.failed_files.is_empty()).then_some(true),
            "failed_files": (!decoded.failed_files.is_empty()).then_some(decoded.failed_files.len()),
            "skipped_files": (!decoded.skipped_files.is_empty()).then_some(decoded.skipped_files.len()),
            "signature": bundle.map(|one| &one.signature),
            "archive_format": bundle.map(|one| one.format),
            "player_version": bundle.map(|one| &one.player_version),
            "engine_version": bundle.map(|one| &one.engine_version),
        }),
    );
    for file in &decoded.failed_files {
        let subject = Some(&file.name).filter(|name| !name.is_empty());
        out.diagnostics.add(
            Code::FileUndecoded,
            subject.map_or(DOCUMENT_KEY, String::as_str).into(),
            format!("{}: {}", file.code, file.message),
        );
    }

    let mut taken = Keys::default();
    let keys = decoded.files.iter();
    let keys = keys.map(|file| taken.take(format!("file:{}", file.sha256)).0);
    let keys = keys.collect();
    for (key, count) in taken.repeated() {
        out.diagnostics.repeated(Code::DuplicateFile, &key, count);
    }
    let files = Files::new(&decoded.files, keys);
    let (parents, loops) = parents(&files);
    for id in &loops {
        out.diagnostics.add(
            Code::AncestryLoop,
            files.key(*id),
            "the Transform is inside of itself, so its parent was left out",
        );
    }
    for at in 0..files.files.len() {
        out.file(&files, at);
        out.objects(&files, at, &parents, &loops);
    }
    out.children(&files, &parents);
    Projection {
        nodes: out.nodes,
        edges: out.edges,
        diagnostics: out.diagnostics.finish(),
    }
}

impl Builder {
    fn file(&mut self, files: &Files, at: usize) {
        let (file, key) = (&files.files[at], &files.keys[at]);
        let classes: BTreeMap<_, _> = file.classes.iter().take(MAX_LISTED * 4).collect();
        self.node(
            key,
            "unity_serialized_file",
            &file.name,
            json!({
                "cab": Some(&file.name).filter(|name| !name.is_empty()),
                "bytes": file.bytes,
                "format": file.format,
                "big_endian": file.big_endian.then_some(true),
                "unity_version": file.unity_version,
                "effective_version": file.effective_version,
                "version_source": file.version_source,
                "platform": file.platform,
                "platform_name": file.platform_name,
                "has_typetrees": file.has_typetrees,
                "objects": file.objects,
                "classes": classes,
            }),
        );
        self.edge(DOCUMENT_KEY, "contains", key, at);
        for (n, external) in file.externals.iter().enumerate() {
            let found = files.externals[at][n];
            let own = format!("{key}/external:{}", n + 1);
            self.node(
                &own,
                "unity_external",
                &external.path,
                json!({
                    "path": external.path,
                    "guid": external.guid,
                    "type": external.ty,
                    "resolution": if found.is_some() { "bundle" } else { "external" },
                }),
            );
            self.edge(key, "external", &own, n);
            match found {
                Some(found) => self.edge(&own, "resolves_to", &files.keys[found], 0),
                None => self.diagnostics.add(
                    Code::ExternalFile,
                    own,
                    "the file refers to one that is not in this import",
                ),
            }
        }
    }

    fn objects(&mut self, files: &Files, at: usize, parents: &HashMap<Id, Id>, loops: &[Id]) {
        let file = &files.files[at];
        for one in &file.game_objects {
            let key = files.key((at, one.path_id));
            if let Some(note) = &one.name_note {
                let message = format!("the name was changed to fit: {note}");
                self.diagnostics
                    .add(Code::NameChanged, key.clone(), message);
            }
            self.node(
                &key,
                "GameObject",
                &one.name,
                json!({
                    "path_id": one.path_id,
                    "active": one.active,
                    "layer": one.layer,
                    "tag": one.tag,
                    "components": one.components,
                    "typetree": one.typetree,
                    "stripped": one.stripped.then_some(true),
                    "name_note": one.name_note,
                }),
            );
        }
        for one in &file.failed {
            let key = files.key((at, one.path_id));
            let code = if one.stripped {
                Code::ObjectStripped
            } else {
                Code::ObjectUndecoded
            };
            let message = format!("{}: {}", one.code, one.message);
            self.diagnostics.add(code, key.clone(), message);
            self.node(
                &key,
                class_name(one.class_id),
                "",
                json!({
                    "path_id": one.path_id,
                    "undecoded": one.code,
                    "stripped": one.stripped.then_some(true),
                }),
            );
        }
        let mut roots = 0;
        for one in &file.transforms {
            let id = (at, one.path_id);
            let key = files.key(id);
            let is_root = one.father.is_null();
            let parent = if is_root {
                None
            } else if loops.binary_search(&id).is_ok() {
                // It has its own diagnostic.
                Some(reference(one.father, "loop"))
            } else {
                let found = files.find(at, one.father, &[TRANSFORM, RECT_TRANSFORM]);
                debug_assert_eq!(matches!(found, Target::Node(_)), parents.contains_key(&id));
                self.unresolved(files, &key, "parent", one.father, &found)
            };
            let (mut name, mut active, mut owner) = ("", None, None);
            if !one.game_object.is_null() {
                let found = files.find(at, one.game_object, &[GAME_OBJECT]);
                if let Target::Node(target) = found {
                    self.edge(&key, "game_object", &files.key(target), 0);
                    if let Object::Game(target) = files.objects[&target] {
                        (name, active) = (&target.name, Some(target.active));
                    }
                }
                owner = self.unresolved(files, &key, "GameObject", one.game_object, &found);
            }
            if is_root {
                self.edge(&files.keys[at], "root", &key, roots);
                roots += 1;
            }
            let matrix = local(one);
            if matrix.is_none() {
                self.diagnostics.add(
                    Code::TransformInvalid,
                    key.clone(),
                    "the position, rotation, or scale is not a usable number",
                );
            }
            let node = self.node(
                &key,
                class_name(one.class_id),
                name,
                json!({
                    "path_id": one.path_id,
                    "active": active,
                    "children": one.children.len(),
                    "typetree": one.typetree,
                    "stripped": one.stripped.then_some(true),
                    "position": one.position,
                    "rotation": one.rotation,
                    "scale": one.scale,
                    "root": is_root.then_some(true),
                    "parent": parent,
                    "game_object": owner,
                }),
            );
            node.transforms.extend(matrix.map(|matrix| Transform {
                name: "local".into(),
                space: Space::Parent,
                matrix,
            }));
        }
    }

    /// What to say about a pointer that is not simply one to an object that was read.
    fn unresolved(
        &mut self,
        files: &Files,
        key: &str,
        what: &str,
        pointer: Pointer,
        found: &Target,
    ) -> Option<Value> {
        let resolution = match found {
            Target::Not(why) => *why,
            Target::Node(id) => match files.objects[id] {
                // The object has its own diagnostic.
                Object::Failed(one) => {
                    let why = if one.stripped {
                        "stripped"
                    } else {
                        "undecoded"
                    };
                    return Some(reference(pointer, why));
                }
                _ => return None,
            },
        };
        self.diagnostics.add(
            Code::UnresolvedReference,
            key.into(),
            format!(
                "the {what} is file {} path {}: {resolution}",
                pointer.0, pointer.1
            ),
        );
        Some(reference(pointer, resolution))
    }

    /// Adds `child` edges in the order of `m_Children`. Those that the parent does not list come
    /// after the others, by path ID.
    fn children(&mut self, files: &Files, parents: &HashMap<Id, Id>) {
        let mut ordinals: HashMap<Id, usize> = HashMap::new();
        let mut unresolved: HashMap<String, Value> = HashMap::new();
        for (at, file) in files.files.iter().enumerate() {
            for one in &file.transforms {
                let id = (at, one.path_id);
                let key = files.key(id);
                let mut missing = Vec::new();
                for (n, pointer) in one.children.iter().enumerate() {
                    let found = files.find(at, *pointer, &[TRANSFORM, RECT_TRANSFORM]);
                    let why = match found {
                        Target::Not(_) if pointer.is_null() => "null",
                        Target::Not(why) => why,
                        Target::Node(child) => match files.objects[&child] {
                            _ if ordinals.contains_key(&child)
                                && parents.get(&child) == Some(&id) =>
                            {
                                "repeated"
                            }
                            // Only the parent says so, as the child cannot be read.
                            Object::Failed(_) if !ordinals.contains_key(&child) => {
                                ordinals.insert(child, n);
                                self.edge(&key, "child", &files.key(child), n);
                                continue;
                            }
                            _ if parents.get(&child) == Some(&id) => {
                                ordinals.insert(child, n);
                                continue;
                            }
                            _ => "other_parent",
                        },
                    };
                    self.diagnostics.add(
                        Code::ChildMismatch,
                        key.clone(),
                        format!("child {n} is file {} path {}: {why}", pointer.0, pointer.1),
                    );
                    let mut entry = reference(*pointer, why);
                    entry["ordinal"] = json!(n);
                    missing.push(entry);
                }
                if !missing.is_empty() {
                    missing.truncate(MAX_LISTED);
                    unresolved.insert(key, missing.into());
                }
            }
        }
        let mut after: HashMap<Id, usize> = HashMap::new();
        for (at, file) in files.files.iter().enumerate() {
            for one in &file.transforms {
                let id = (at, one.path_id);
                let Some(parent) = parents.get(&id) else {
                    continue;
                };
                let ordinal = ordinals.get(&id).copied().unwrap_or_else(|| {
                    let listed = match files.objects[parent] {
                        Object::Transform(parent) => {
                            self.diagnostics.add(
                                Code::ChildNotListed,
                                files.key(id),
                                "the parent does not list this child, so its place is not known",
                            );
                            parent.children.len()
                        }
                        // It could not be read, so the order is not known.
                        _ => 0,
                    };
                    let next = after.entry(*parent).or_insert(listed);
                    *next += 1;
                    *next - 1
                });
                self.edge(&files.key(*parent), "child", &files.key(id), ordinal);
            }
        }
        for node in &mut self.nodes {
            if let Some(missing) = unresolved.remove(&node.key) {
                node.properties
                    .insert("unresolved_children".into(), missing);
            }
        }
    }
}

fn reference(pointer: Pointer, resolution: &str) -> Value {
    json!({"file_id": pointer.0, "path_id": pointer.1, "resolution": resolution})
}

fn class_name(class_id: i32) -> &'static str {
    match class_id {
        GAME_OBJECT => "GameObject",
        RECT_TRANSFORM => "RectTransform",
        _ => "Transform",
    }
}

/// Translation, rotation, and scale as a matrix for column vectors. The rotation is used as if its
/// length were 1, which it is only nearly.
fn local(one: &TransformObject) -> Option<[f64; 12]> {
    let ([px, py, pz], [x, y, z, w], [sx, sy, sz]) = (one.position?, one.rotation?, one.scale?);
    let length = x * x + y * y + z * z + w * w;
    if length < 1e-12 {
        return None;
    }
    let s = 2.0 / length;
    let matrix = [
        (1.0 - s * (y * y + z * z)) * sx,
        s * (x * y - z * w) * sy,
        s * (x * z + y * w) * sz,
        px,
        s * (x * y + z * w) * sx,
        (1.0 - s * (x * x + z * z)) * sy,
        s * (y * z - x * w) * sz,
        py,
        s * (x * z - y * w) * sx,
        s * (y * z + x * w) * sy,
        (1.0 - s * (x * x + y * y)) * sz,
        pz,
    ];
    matrix
        .iter()
        .all(|value| value.is_finite())
        .then_some(matrix)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Code {
    FileUndecoded,
    ObjectUndecoded,
    ObjectStripped,
    DuplicateFile,
    AncestryLoop,
    UnresolvedReference,
    ChildMismatch,
    ChildNotListed,
    TransformInvalid,
    NameChanged,
    ExternalFile,
}

impl DiagnosticCode for Code {
    fn as_str(self) -> &'static str {
        match self {
            Self::FileUndecoded => "file_undecoded",
            Self::ObjectUndecoded => "object_undecoded",
            Self::ObjectStripped => "object_stripped",
            Self::DuplicateFile => "duplicate_file",
            Self::AncestryLoop => "ancestry_loop",
            Self::UnresolvedReference => "unresolved_reference",
            Self::ChildMismatch => "child_mismatch",
            Self::ChildNotListed => "child_not_listed",
            Self::TransformInvalid => "transform_invalid",
            Self::NameChanged => "name_changed",
            Self::ExternalFile => "external_file",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::FileUndecoded | Self::ObjectUndecoded => Severity::Error,
            Self::ExternalFile => Severity::Info,
            _ => Severity::Warning,
        }
    }
}
