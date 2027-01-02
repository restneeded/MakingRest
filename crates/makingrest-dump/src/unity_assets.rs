//! Makes the semantic graph of the GameObjects, Transforms, and skinned renderers of a Unity bundle
//! or serialized file. `scripts/unitypy/unity_assets.py` decodes the file with UnityPy in a process
//! of its own, and [`parse`] takes the JSON it writes. What the JSON means is decided here. Nothing
//! is stored, and nothing is known of a running game: an asset is what objects are made from.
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
//! | `SkinnedMeshRenderer` | `FILE/object:PATH_ID` | `path_id`, `active`, `bones`, `typetree`, `game_object`, `transform`, `mesh`, `root_bone`, `unresolved_bones`, `unresolved_bone_count`, `invalid`, `bind_poses` |
//! | `Mesh` | `FILE/object:PATH_ID` | `path_id`, `bind_poses`, `bind_pose_hashes`, `bone_name_hashes`, `skin_sha256`, `typetree` |
//! | `renderer_variant` | `FILE/object:PATH_ID/variant:SHA256` | `file_sha256`, `renderer_path_id`, `mesh`, `mesh_file_sha256`, `skin_sha256`, `avatar`, `bones` |
//! | `Avatar` | `FILE/object:PATH_ID` | bounded HumanDescription skeleton/human mappings and generic status |
//! | `Animator` | `FILE/object:PATH_ID` | GameObject, Transform, and Avatar links |
//! | `AnimationClip` | `FILE/object:PATH_ID` | `path_id`, `paths`, `path_list`, `linked_paths`, `unlinked_paths`, `typetree` |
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
//! - The name of a renderer is that of its GameObject too. Its `game_object`, `mesh`, and
//!   `root_bone` are like `parent` above, and can also be `null`. `transform` is there if not
//!   exactly one Transform is of the GameObject, and is `missing` or `ambiguous`.
//! - `bones` is the length of `m_Bones`. A place in it without a `bone` edge has no node to go to.
//!   The first of those, and of the bones that were not read, are in `unresolved_bones`, and
//!   `unresolved_bone_count` says how many there are.
//! - A renderer with another number of bones than its mesh has `bind_poses` is `invalid`. It has no
//!   `bone` edges and no variant. This cannot be told if the mesh was not read.
//! - `bind_poses` and `bone_name_hashes` are counts, as all of them need not fit into a node.
//!   `skin_sha256` is of their values, and `bind_pose_hashes` has the start of the SHA-256 of each
//!   bind pose, or an empty text for one that is not finite. It is left out if there are too many.
//!   The name and the vertices of a Mesh are not read.
//! - A `renderer_variant` is one way to put a mesh on bones. The hash in its key is of the
//!   serialized file, the path ID of the renderer, the pointer to the mesh, the file and skin of
//!   the mesh if they are known, and all bone pointers in their order.
//! - `human_heads` of an Avatar are the ordinals that its HumanDescription has `Head` at. The
//!   `human_bone` edge with that ordinal goes to the Transform, if there is exactly one.
//! - `paths` is how many different paths an AnimationClip has bindings for, and `path_list` has the
//!   first of them, as many as fit. Unity stores the CRC-32 of a path, which is its `hash`. `path`
//!   is there if the clip, a Transform, or an Avatar has the text. `classes` are those the path is
//!   bound for. The samples, the muscle data, and the events of a clip are not read.
//! - A path without an `animation_path` edge has a `resolution`, and `unlinked_paths` counts them:
//!   `empty` is the Animator itself, `no_hierarchy` if no Animator of the import has a Transform,
//!   `unmatched`, `ambiguous` if more than one Transform has the path, `other_file` if the only one
//!   is not in the file of the clip, or `limit`.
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
//!
//! A renderer has `game_object`, `transform`, `mesh`, and `root_bone` edges, one `variant` edge, and
//! a `bone` edge for each bone that is a node, with its place in `m_Bones` as the ordinal.
//!
//! `animation_path` goes from an AnimationClip to the only Transform whose whole path, from the
//! Transform of an Animator down, is one that the clip has. The ordinal is the place of the path in
//! the clip. It only says that the clip can move this Transform. Nothing says that the Animator
//! plays the clip, or that the Transform is a certain bone.

use crate::registry::{DiagnosticCode, Diagnostics, Keys, Projection};
use makingrest_bindb::registry::{self, Adapter, Edge, Node, Severity, Space, Transform};
use makingrest_wbcore::menu::sha256_hex;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

const SCHEMA: u32 = 1;
const DOCUMENT_KEY: &str = "document";
const GAME_OBJECT: i32 = 1;
const TRANSFORM: i32 = 4;
const MESH: i32 = 43;
const SKINNED_MESH_RENDERER: i32 = 137;
const RECT_TRANSFORM: i32 = 224;
const AVATAR: i32 = 90;
const ANIMATOR: i32 = 95;
const ANIMATION_CLIP: i32 = 74;
/// How many unresolved children of one Transform or bones of one renderer are listed, and classes
/// of one file counted.
const MAX_LISTED: usize = 64;
/// The most bind poses whose hashes fit into a node, at 19 bytes each.
const MAX_BIND_HASHES: usize = 768;
/// What `path_list` of one clip and of all clips can take as JSON. The registry has limits for the
/// properties of a node and of all nodes, and clips must not make it refuse the rest.
const MAX_PATH_LIST: usize = 8 * 1024;
const MAX_PATH_LISTS: usize = 16 * 1024 * 1024;
/// The most `animation_path` edges, which leaves most of [`registry::MAX_EDGES`] to the others.
const MAX_ANIMATION_EDGES: usize = 250_000;
/// The bytes of names that are hashed for the paths of Transforms. Each Animator above a Transform
/// gives it another path.
const MAX_HASHED: usize = 64 * 1024 * 1024;
/// The longest path that is written out.
const MAX_PATH_TEXT: usize = 1000;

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
    renderers: Vec<Renderer>,
    meshes: Vec<Mesh>,
    avatars: Vec<Avatar>,
    animators: Vec<Animator>,
    clips: Vec<Clip>,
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
#[derive(Deserialize, Serialize, Clone, Copy)]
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
struct Renderer {
    path_id: i64,
    class_id: i32,
    stripped: bool,
    typetree: String,
    game_object: Pointer,
    mesh: Pointer,
    root_bone: Pointer,
    /// Every place of `m_Bones`, also those with a null pointer.
    bones: Vec<Pointer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mesh {
    path_id: i64,
    class_id: i32,
    stripped: bool,
    typetree: String,
    /// The rows of each matrix, or nothing for one with a number that is not finite.
    bind_poses: Vec<Option<[f64; 16]>>,
    bone_name_hashes: Vec<u32>,
}

impl Mesh {
    fn skin_sha256(&self) -> String {
        let skin = json!([self.bind_poses, self.bone_name_hashes]);
        sha256_hex(skin.to_string().as_bytes())
    }

    /// A short hash of each bind pose, so that one can be told after the bones were reordered.
    fn bind_pose_hashes(&self) -> Option<Vec<String>> {
        let hash = |pose: &Option<_>| match pose {
            Some(_) => sha256_hex(json!(pose).to_string().as_bytes())[..16].to_string(),
            None => String::new(),
        };
        let count = self.bind_poses.len();
        (1..=MAX_BIND_HASHES)
            .contains(&count)
            .then(|| self.bind_poses.iter().map(hash).collect())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Avatar {
    path_id: i64,
    class_id: i32,
    stripped: bool,
    typetree: String,
    name: String,
    tos: Vec<(u32, String)>,
    human: Vec<HumanBone>,
    skeleton: Vec<SkeletonBone>,
    root_motion_bone_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HumanBone {
    bone_name: String,
    human_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkeletonBone {
    name: String,
    parent_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Animator {
    path_id: i64,
    class_id: i32,
    stripped: bool,
    typetree: String,
    game_object: Pointer,
    avatar: Pointer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clip {
    path_id: i64,
    class_id: i32,
    stripped: bool,
    typetree: String,
    name: String,
    paths: Vec<ClipPath>,
}

/// The CRC-32 of a path, the classes it is bound for, and its text if the clip has it.
#[derive(Deserialize)]
struct ClipPath(u32, Vec<i32>, Option<String>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FailedObject {
    path_id: i64,
    class_id: i32,
    stripped: bool,
    code: String,
    message: String,
}

impl FailedObject {
    /// The resolution of a pointer to it.
    fn why(&self) -> &'static str {
        if self.stripped {
            "stripped"
        } else {
            "undecoded"
        }
    }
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
            version: format!("6+{}", output.decoder),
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
    Renderer(&'a Renderer),
    Mesh(&'a Mesh),
    Avatar(&'a Avatar),
    Animator(&'a Animator),
    Clip(&'a Clip),
    Failed(&'a FailedObject),
}

impl Object<'_> {
    fn class_id(self) -> i32 {
        match self {
            Self::Game(one) => one.class_id,
            Self::Transform(one) => one.class_id,
            Self::Renderer(one) => one.class_id,
            Self::Mesh(one) => one.class_id,
            Self::Avatar(one) => one.class_id,
            Self::Animator(one) => one.class_id,
            Self::Clip(one) => one.class_id,
            Self::Failed(one) => one.class_id,
        }
    }
}

/// An object by the index of its file and its path ID.
type Id = (usize, i64);

/// What a pointer that is not null means.
#[derive(PartialEq, Eq)]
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
            let all = file.renderers.iter().map(|one| {
                let object = Object::Renderer(one);
                ((at, one.path_id), object)
            });
            objects.extend(all);
            let all = file.meshes.iter().map(|one| {
                let object = Object::Mesh(one);
                ((at, one.path_id), object)
            });
            objects.extend(all);
            let all = file.avatars.iter().map(|one| {
                let object = Object::Avatar(one);
                ((at, one.path_id), object)
            });
            objects.extend(all);
            let all = file.animators.iter().map(|one| {
                let object = Object::Animator(one);
                ((at, one.path_id), object)
            });
            objects.extend(all);
            let all = file.clips.iter().map(|one| {
                let object = Object::Clip(one);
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

/// The Transforms of each GameObject. There is only one, unless the file is damaged.
fn owned(files: &Files) -> HashMap<Id, Vec<Id>> {
    let mut owned: HashMap<Id, Vec<Id>> = HashMap::new();
    for (at, file) in files.files.iter().enumerate() {
        for one in &file.transforms {
            if !one.game_object.is_null()
                && let Target::Node(owner) = files.find(at, one.game_object, &[GAME_OBJECT])
            {
                owned.entry(owner).or_default().push((at, one.path_id));
            }
        }
    }
    owned
}

fn object_transform(
    files: &Files,
    at: usize,
    pointer: Pointer,
    owned: &HashMap<Id, Vec<Id>>,
) -> Option<Id> {
    let Target::Node(owner) = files.find(at, pointer, &[GAME_OBJECT]) else {
        return None;
    };
    match owned.get(&owner).map_or(&[][..], Vec::as_slice) {
        [only] => Some(*only),
        _ => None,
    }
}

fn renderer_avatar(
    files: &Files,
    at: usize,
    renderer: &Renderer,
    owned: &HashMap<Id, Vec<Id>>,
    parents: &HashMap<Id, Id>,
) -> Option<Id> {
    let mut transform = object_transform(files, at, renderer.game_object, owned)?;
    let mut found = None;
    loop {
        for (file_at, file) in files.files.iter().enumerate() {
            for animator in &file.animators {
                if object_transform(files, file_at, animator.game_object, owned) != Some(transform)
                {
                    continue;
                }
                let Target::Node(avatar) = files.find(file_at, animator.avatar, &[AVATAR]) else {
                    continue;
                };
                if found.is_some_and(|old| old != avatar) {
                    return None;
                }
                found = Some(avatar);
            }
        }
        match parents.get(&transform) {
            Some(parent) => transform = *parent,
            None => return found,
        }
    }
}

/// The CRC-32 that Unity has of a path, of `text` after what `before` is the one of.
fn crc32(before: u32, text: &str) -> u32 {
    let crc = text.bytes().fold(!before, |crc, byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    });
    !crc
}

/// The whole name of a Transform, as paths have it.
fn path_name<'a>(files: &Files<'a>, id: Id) -> Option<&'a str> {
    let Object::Transform(one) = files.objects.get(&id)? else {
        return None;
    };
    let Target::Node(owner) = files.find(id.0, one.game_object, &[GAME_OBJECT]) else {
        return None;
    };
    match files.objects[&owner] {
        Object::Game(owner) if owner.name_note.is_none() => Some(&owner.name),
        _ => None,
    }
}

/// The path from `root` down to a Transform below it, unless it is too long.
fn path_text(files: &Files, parents: &HashMap<Id, Id>, root: Id, mut id: Id) -> Option<String> {
    let (mut names, mut size) = (Vec::new(), 0);
    while id != root {
        let name = path_name(files, id)?;
        size += name.len() + 1;
        if size > MAX_PATH_TEXT + 1 {
            return None;
        }
        names.push(name);
        id = *parents.get(&id)?;
    }
    names.reverse();
    Some(names.join("/"))
}

/// The Transforms below an Animator that have a path which a clip has too.
#[derive(Default)]
struct AnimationPaths {
    /// Why no path can be linked.
    unusable: Option<&'static str>,
    transforms: HashMap<u32, Vec<Id>>,
    texts: HashMap<u32, String>,
}

impl AnimationPaths {
    fn new(files: &Files, owned: &HashMap<Id, Vec<Id>>, parents: &HashMap<Id, Id>) -> Self {
        let mut out = Self::default();
        let clips = files.files.iter().flat_map(|file| &file.clips);
        let wanted: HashSet<u32> = clips
            .flat_map(|clip| clip.paths.iter().map(|path| path.0))
            .collect();
        if wanted.is_empty() {
            return out;
        }
        for (hash, text) in files
            .files
            .iter()
            .flat_map(|file| file.avatars.iter().flat_map(|avatar| &avatar.tos))
        {
            if wanted.contains(hash) && crc32(0, text) == *hash {
                out.texts.entry(*hash).or_insert_with(|| text.clone());
            }
        }

        let mut roots = BTreeSet::new();
        for (at, file) in files.files.iter().enumerate() {
            let all = file.animators.iter();
            roots.extend(all.filter_map(|one| object_transform(files, at, one.game_object, owned)));
        }
        if roots.is_empty() {
            out.unusable = Some("no_hierarchy");
            return out;
        }
        let mut children: HashMap<Id, Vec<Id>> = HashMap::new();
        for (child, parent) in parents {
            children.entry(*parent).or_default().push(*child);
        }
        let mut left = MAX_HASHED;
        for root in roots {
            let mut open = vec![(root, None)];
            while let Some((parent, before)) = open.pop() {
                for child in children.get(&parent).map_or(&[][..], Vec::as_slice) {
                    // Without its name, no path through it is known.
                    let Some(name) = path_name(files, *child) else {
                        continue;
                    };
                    let Some(rest) = left.checked_sub(name.len() + 1) else {
                        // One that was not reached could have the same path as another.
                        out.transforms.clear();
                        out.unusable = Some("limit");
                        return out;
                    };
                    left = rest;
                    let hash = crc32(before.map_or(0, |before| crc32(before, "/")), name);
                    if wanted.contains(&hash) {
                        out.transforms.entry(hash).or_default().push(*child);
                        if !out.texts.contains_key(&hash)
                            && let Some(text) = path_text(files, parents, root, *child)
                        {
                            out.texts.insert(hash, text);
                        }
                    }
                    open.push((*child, Some(hash)));
                }
            }
        }
        for found in out.transforms.values_mut() {
            found.sort_unstable();
            found.dedup();
        }
        out
    }

    /// The only Transform that a path of a clip in the file `at` can mean, or why there is none.
    fn find(&self, at: usize, hash: u32) -> Result<Id, &'static str> {
        // The CRC-32 of no text.
        if hash == 0 {
            return Err("empty");
        }
        if let Some(why) = self.unusable {
            return Err(why);
        }
        match self.transforms.get(&hash).map_or(&[][..], Vec::as_slice) {
            [] => Err("unmatched"),
            [only] if only.0 == at => Ok(*only),
            [_] => Err("other_file"),
            _ => Err("ambiguous"),
        }
    }
}

#[derive(Default)]
struct Builder {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    diagnostics: Diagnostics<Code>,
    animation_edges: usize,
    path_lists: usize,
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
    let owned = owned(&files);
    let paths = AnimationPaths::new(&files, &owned, &parents);
    for at in 0..files.files.len() {
        out.file(&files, at);
        out.objects(&files, at, &parents, &loops);
        out.meshes(&files, at);
        out.avatars(&files, at, &owned, &parents);
        for one in &files.files[at].animators {
            out.animator(&files, at, one, &owned);
        }
        for one in &files.files[at].clips {
            out.clip(&files, at, one, &paths);
        }
        for one in &files.files[at].renderers {
            out.renderer(&files, at, one, &owned, &parents);
        }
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

    fn meshes(&mut self, files: &Files, at: usize) {
        for one in &files.files[at].meshes {
            let key = files.key((at, one.path_id));
            if one.bind_poses.iter().any(Option::is_none) {
                self.diagnostics.add(
                    Code::TransformInvalid,
                    key.clone(),
                    "a bind pose has a number that is not finite",
                );
            }
            self.node(
                &key,
                class_name(one.class_id),
                "",
                json!({
                    "path_id": one.path_id,
                    "bind_poses": one.bind_poses.len(),
                    "bind_pose_hashes": one.bind_pose_hashes(),
                    "bone_name_hashes": one.bone_name_hashes.len(),
                    "skin_sha256": one.skin_sha256(),
                    "typetree": one.typetree,
                    "stripped": one.stripped.then_some(true),
                }),
            );
        }
    }

    fn avatars(
        &mut self,
        files: &Files,
        at: usize,
        owned: &HashMap<Id, Vec<Id>>,
        parents: &HashMap<Id, Id>,
    ) {
        for one in &files.files[at].avatars {
            let id = (at, one.path_id);
            let key = files.key(id);
            let heads = one.human.iter().enumerate();
            let heads = heads.filter(|(_, human)| human.human_name == "Head");
            let heads: Vec<_> = heads.map(|(at, _)| at).take(MAX_LISTED).collect();
            self.node(
                &key,
                "Avatar",
                &one.name,
                json!({
                    "path_id": one.path_id,
                    "human_bones": one.human.len(),
                    "human_heads": (!heads.is_empty()).then_some(heads),
                    "skeleton_bones": one.skeleton.len(),
                    "skeleton": one.skeleton.iter().take(MAX_LISTED).map(|bone| json!({"name": bone.name, "parent_name": bone.parent_name})).collect::<Vec<_>>(),
                    "tos_entries": one.tos.len(),
                    "generic": one.human.is_empty(),
                    "root_motion_bone_name": one.root_motion_bone_name,
                    "typetree": one.typetree,
                    "stripped": one.stripped.then_some(true),
                }),
            );
            for (ordinal, human) in one.human.iter().enumerate() {
                let mut matches = Vec::new();
                for (file_at, file) in files.files.iter().enumerate() {
                    for animator in &file.animators {
                        if files.find(file_at, animator.avatar, &[AVATAR]) != Target::Node(id) {
                            continue;
                        }
                        let Some(root) =
                            object_transform(files, file_at, animator.game_object, owned)
                        else {
                            continue;
                        };
                        for (transform_at, transform_file) in files.files.iter().enumerate() {
                            for transform in &transform_file.transforms {
                                let transform_id = (transform_at, transform.path_id);
                                let Target::Node(game) =
                                    files.find(transform_at, transform.game_object, &[GAME_OBJECT])
                                else {
                                    continue;
                                };
                                let Object::Game(game) = files.objects[&game] else {
                                    continue;
                                };
                                if game.name != human.bone_name {
                                    continue;
                                }
                                let mut ancestor = Some(transform_id);
                                while let Some(current) = ancestor {
                                    if current == root {
                                        matches.push(transform_id);
                                        break;
                                    }
                                    ancestor = parents.get(&current).copied();
                                }
                            }
                        }
                    }
                }
                matches.sort_unstable();
                matches.dedup();
                if let [target] = matches.as_slice() {
                    self.edge(&key, "human_bone", &files.key(*target), ordinal);
                } else {
                    self.diagnostics.add(
                        Code::UnresolvedReference,
                        key.clone(),
                        format!(
                            "human bone {} has {} matching Transforms",
                            human.human_name,
                            matches.len()
                        ),
                    );
                }
            }
        }
    }

    fn animator(&mut self, files: &Files, at: usize, one: &Animator, owned: &HashMap<Id, Vec<Id>>) {
        let key = files.key((at, one.path_id));
        let (_, game_object) = self.link(
            files,
            at,
            &key,
            ("game_object", "GameObject"),
            one.game_object,
            &[GAME_OBJECT],
        );
        let (_, avatar) = self.link(files, at, &key, ("avatar", "Avatar"), one.avatar, &[AVATAR]);
        self.node(
            &key,
            "Animator",
            "",
            json!({
                "path_id": one.path_id,
                "game_object": game_object,
                "avatar": avatar,
                "transform_linked": object_transform(files, at, one.game_object, owned).is_some(),
                "typetree": one.typetree,
                "stripped": one.stripped.then_some(true),
            }),
        );
    }

    fn clip(&mut self, files: &Files, at: usize, one: &Clip, paths: &AnimationPaths) {
        let key = files.key((at, one.path_id));
        let (mut list, mut size, mut full) = (Vec::new(), 0, false);
        let mut linked = 0;
        // How many there are of each reason, and the first.
        let mut unlinked: BTreeMap<&str, (usize, String)> = BTreeMap::new();
        for (n, ClipPath(hash, classes, text)) in one.paths.iter().enumerate() {
            let mut found = paths.find(at, *hash);
            if found.is_ok() && self.animation_edges == MAX_ANIMATION_EDGES {
                found = Err("limit");
            }
            let text = text.as_ref().or_else(|| paths.texts.get(hash));
            if let Ok(target) = found {
                self.edge(&key, "animation_path", &files.key(target), n);
                self.animation_edges += 1;
                linked += 1;
            } else if let Err(why) = found {
                let first = || match text {
                    Some(text) => (0, format!("{hash:#010x} {text:?}")),
                    None => (0, format!("{hash:#010x}")),
                };
                unlinked.entry(why).or_insert_with(first).0 += 1;
            }
            if full || list.len() == MAX_LISTED {
                continue;
            }
            let mut entry = json!({
                "hash": hash,
                "classes": classes.iter().take(MAX_LISTED).collect::<Vec<_>>(),
            });
            if let Some(text) = text {
                entry["path"] = json!(text);
            }
            if let Err(why) = found {
                entry["resolution"] = json!(why);
            }
            let with = size + entry.to_string().len() + 1;
            full = with > MAX_PATH_LIST || self.path_lists + with > MAX_PATH_LISTS;
            if !full {
                size = with;
                list.push(entry);
            }
        }
        self.path_lists += size;
        for (why, (count, first)) in &unlinked {
            // The text of a diagnostic has a limit too.
            let first: String = first.chars().take(200).collect();
            self.diagnostics.add(
                Code::AnimationPathUnlinked,
                key.clone(),
                format!("{count} paths of the clip are {why}, the first is {first}"),
            );
        }
        let unlinked: BTreeMap<_, _> = unlinked.iter().map(|(why, one)| (*why, one.0)).collect();
        self.node(
            &key,
            class_name(one.class_id),
            &one.name,
            json!({
                "path_id": one.path_id,
                "paths": one.paths.len(),
                "path_list": list,
                "linked_paths": linked,
                "unlinked_paths": (!unlinked.is_empty()).then_some(unlinked),
                "typetree": one.typetree,
                "stripped": one.stripped.then_some(true),
            }),
        );
    }

    fn renderer(
        &mut self,
        files: &Files,
        at: usize,
        one: &Renderer,
        owned: &HashMap<Id, Vec<Id>>,
        parents: &HashMap<Id, Id>,
    ) {
        let key = files.key((at, one.path_id));
        let (mut name, mut active, mut transform) = ("", None, None);
        let (owner, game_object) = self.link(
            files,
            at,
            &key,
            ("game_object", "GameObject"),
            one.game_object,
            &[GAME_OBJECT],
        );
        if let Some(owner) = owner {
            if let Object::Game(owner) = files.objects[&owner] {
                (name, active) = (&owner.name, Some(owner.active));
            }
            let why = match owned.get(&owner).map_or(&[][..], Vec::as_slice) {
                [only] => {
                    self.edge(&key, "transform", &files.key(*only), 0);
                    None
                }
                [] => Some("missing"),
                _ => Some("ambiguous"),
            };
            if let Some(why) = why {
                self.diagnostics.add(
                    Code::UnresolvedReference,
                    key.clone(),
                    format!("the Transform of the GameObject: {why}"),
                );
                transform = Some(json!({ "resolution": why }));
            }
        }
        let (mesh_id, mesh) = self.link(files, at, &key, ("mesh", "mesh"), one.mesh, &[MESH]);
        let (_, root_bone) = self.link(
            files,
            at,
            &key,
            ("root_bone", "root bone"),
            one.root_bone,
            &[TRANSFORM, RECT_TRANSFORM],
        );

        let skin = mesh_id.and_then(|id| match files.objects[&id] {
            Object::Mesh(mesh) => Some(mesh),
            _ => None,
        });
        let wrong_count = skin
            .map(|mesh| mesh.bind_poses.len())
            .filter(|count| *count != one.bones.len());
        let mut unresolved = Vec::new();
        if let Some(count) = wrong_count {
            self.diagnostics.add(
                Code::BindPoseMismatch,
                key.clone(),
                format!(
                    "the renderer has {} bones, and its mesh has {count} bind poses",
                    one.bones.len()
                ),
            );
        } else {
            unresolved = self.bones(files, at, &key, &one.bones);
        }
        let unresolved_count = unresolved.len();
        unresolved.truncate(MAX_LISTED);
        self.node(
            &key,
            class_name(one.class_id),
            name,
            json!({
                "path_id": one.path_id,
                "active": active,
                "bones": one.bones.len(),
                "typetree": one.typetree,
                "stripped": one.stripped.then_some(true),
                "game_object": game_object,
                "transform": transform,
                "mesh": mesh,
                "root_bone": root_bone,
                "unresolved_bones": (unresolved_count > 0).then_some(unresolved),
                "unresolved_bone_count": (unresolved_count > 0).then_some(unresolved_count),
                "invalid": wrong_count.map(|_| "bind_pose_count"),
                "bind_poses": wrong_count,
            }),
        );
        if wrong_count.is_some() {
            return;
        }

        let file_sha256 = &files.files[at].sha256;
        let avatar = renderer_avatar(files, at, one, owned, parents);
        if let Some(avatar) = avatar {
            self.edge(&key, "avatar", &files.key(avatar), 0);
        }
        let mesh_file = mesh_id.map(|(file, _)| &files.files[file].sha256);
        let skin_sha256 = skin.map(Mesh::skin_sha256);
        let identity = json!([
            file_sha256,
            one.path_id,
            one.mesh,
            mesh_file,
            skin_sha256,
            one.bones,
            avatar,
        ]);
        let variant = format!(
            "{key}/variant:{}",
            sha256_hex(identity.to_string().as_bytes())
        );
        self.node(
            &variant,
            "renderer_variant",
            name,
            json!({
                "file_sha256": file_sha256,
                "renderer_path_id": one.path_id,
                "mesh": {"file_id": one.mesh.0, "path_id": one.mesh.1},
                "mesh_file_sha256": mesh_file,
                "skin_sha256": skin_sha256,
                "avatar": avatar.map(|id| files.key(id)),
                "bones": one.bones.len(),
            }),
        );
        self.edge(&key, "variant", &variant, 0);
        if let Some(avatar) = avatar {
            self.edge(&variant, "avatar", &files.key(avatar), 0);
        }
    }

    /// Adds the edges of the bones that are nodes, and returns what to say about the others.
    fn bones(&mut self, files: &Files, at: usize, key: &str, bones: &[Pointer]) -> Vec<Value> {
        let mut unresolved = Vec::new();
        for (n, pointer) in bones.iter().enumerate() {
            let why = match files.find(at, *pointer, &[TRANSFORM, RECT_TRANSFORM]) {
                Target::Node(id) => {
                    self.edge(key, "bone", &files.key(id), n);
                    match files.objects[&id] {
                        // The object has its own diagnostic.
                        Object::Failed(one) => one.why(),
                        _ => continue,
                    }
                }
                Target::Not(why) => {
                    let why = if pointer.is_null() { "null" } else { why };
                    self.diagnostics.add(
                        Code::UnresolvedBone,
                        key.into(),
                        format!("bone {n} is file {} path {}: {why}", pointer.0, pointer.1),
                    );
                    why
                }
            };
            let mut entry = reference(*pointer, why);
            entry["ordinal"] = json!(n);
            unresolved.push(entry);
        }
        unresolved
    }

    /// Adds an edge if the pointer is one to a node, and returns that node and what to say about a
    /// pointer that is not simply one to an object that was read.
    fn link(
        &mut self,
        files: &Files,
        at: usize,
        key: &str,
        (kind, what): (&str, &str),
        pointer: Pointer,
        classes: &[i32],
    ) -> (Option<Id>, Option<Value>) {
        let found = if pointer.is_null() {
            Target::Not("null")
        } else {
            files.find(at, pointer, classes)
        };
        let note = self.unresolved(files, key, what, pointer, &found);
        match found {
            Target::Node(id) => {
                self.edge(key, kind, &files.key(id), 0);
                (Some(id), note)
            }
            Target::Not(_) => (None, note),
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
                Object::Failed(one) => return Some(reference(pointer, one.why())),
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
        SKINNED_MESH_RENDERER => "SkinnedMeshRenderer",
        MESH => "Mesh",
        AVATAR => "Avatar",
        ANIMATOR => "Animator",
        ANIMATION_CLIP => "AnimationClip",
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
    UnresolvedBone,
    BindPoseMismatch,
    ChildMismatch,
    ChildNotListed,
    TransformInvalid,
    NameChanged,
    ExternalFile,
    AnimationPathUnlinked,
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
            Self::UnresolvedBone => "unresolved_bone",
            Self::BindPoseMismatch => "bind_pose_mismatch",
            Self::ChildMismatch => "child_mismatch",
            Self::ChildNotListed => "child_not_listed",
            Self::TransformInvalid => "transform_invalid",
            Self::NameChanged => "name_changed",
            Self::ExternalFile => "external_file",
            Self::AnimationPathUnlinked => "animation_path_unlinked",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::FileUndecoded | Self::ObjectUndecoded => Severity::Error,
            Self::ExternalFile | Self::AnimationPathUnlinked => Severity::Info,
            _ => Severity::Warning,
        }
    }
}
