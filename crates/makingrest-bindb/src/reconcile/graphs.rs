//! What the artifact graphs of one build say: fields with their offsets, classes with what they
//! derive from, named addresses, and the bones of Unity renderers.

use crate::registry::{Edge, Node};
use makingrest_wbcore::TypedFailure;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The semantic graph of one artifact file of a build.
#[derive(Debug, Clone, Default)]
pub struct ArtifactGraph {
    /// The file, for messages.
    pub name: String,
    pub kind: String,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

#[derive(Debug, Clone)]
pub(super) struct Field {
    file: usize,
    pub kind: String,
    /// `None` if the source names the field but does not know where it is.
    pub offset: Option<u64>,
    pub ty: Option<String>,
    pub size: Option<u64>,
    pub bit: Option<Value>,
    pub is_static: bool,
    pub static_address: Option<Value>,
    pub static_path: Option<Value>,
}

#[derive(Debug, Clone)]
pub(super) struct Class {
    file: usize,
    pub kind: String,
    pub parents: BTreeSet<String>,
    pub size: Option<u64>,
}

#[derive(Debug, Clone)]
struct Place {
    file: usize,
    rva: u64,
}

/// A skinned renderer with its bones in the order of `m_Bones`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rig {
    name: String,
    complete: bool,
    bones: Vec<Bone>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Bone {
    index: u32,
    name: String,
    /// The names from the root of the hierarchy to the bone.
    path: String,
}

#[derive(Debug, Default)]
pub(super) struct Index {
    pub classes: BTreeMap<String, Vec<Class>>,
    /// By the names of the class and the field.
    pub fields: BTreeMap<(String, String), Vec<Field>>,
    places: BTreeMap<String, Vec<Place>>,
    by_rva: BTreeMap<u64, BTreeSet<String>>,
    rigs: Vec<Rig>,
    rigs_incomplete: bool,
}

/// What a name leads to in the graphs of a build.
pub(super) enum Found<'a, T> {
    Nothing,
    /// One file has the name more than once.
    Several,
    One(&'a T),
}

fn number(node: &Node, name: &str) -> Option<u64> {
    node.properties.get(name).and_then(Value::as_u64)
}

fn text<'a>(node: &'a Node, name: &str) -> Option<&'a str> {
    node.properties.get(name).and_then(Value::as_str)
}

fn flag(node: &Node, name: &str) -> bool {
    !matches!(
        node.properties.get(name),
        None | Some(Value::Null | Value::Bool(false))
    )
}

fn unescaped(text: &str) -> String {
    text.replace("%2F", "/")
        .replace("%23", "#")
        .replace("%25", "%")
}

/// The key without the `#2` of a repeated name.
fn base_key(key: &str) -> &str {
    match key.rsplit_once('#') {
        Some((base, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => key,
    }
}

/// Whether two names are of one module. Some sources leave out the extension.
pub(super) fn same_module(a: &str, b: &str) -> bool {
    let stem = |name: &str| {
        let name = name.to_ascii_lowercase();
        name.strip_suffix(".dll")
            .map(str::to_string)
            .unwrap_or(name)
    };
    stem(a) == stem(b)
}

/// Whether the node is of the reconciled module, as far as it says so.
fn in_module(node: &Node, module: &str) -> bool {
    let of_key = node
        .key
        .strip_prefix("module:")
        .and_then(|rest| rest.split('/').next())
        .map(unescaped);
    of_key
        .as_deref()
        .into_iter()
        .chain(text(node, "module"))
        .all(|name| same_module(name, module))
}

fn conflict(side: &str, what: &str, graphs: &[ArtifactGraph], a: usize, b: usize) -> TypedFailure {
    TypedFailure::new(
        "ArtifactSourceConflict",
        format!(
            "{} and {} of the {side} build disagree about {what}",
            graphs[a].name, graphs[b].name
        ),
        "keep only dumps of this exact build in the directory, then run it again",
    )
}

impl Index {
    /// Joins the graphs of one build. Two files that give one name different places are refused,
    /// since one of them is of another build.
    pub fn new(side: &str, graphs: &[ArtifactGraph], module: &str) -> Result<Self, TypedFailure> {
        let mut index = Index::default();
        for (file, graph) in graphs.iter().enumerate() {
            index.add(file, graph, module);
        }
        for ((class, field), found) in &index.fields {
            let known = |f: &&Field| f.offset.is_some();
            if let Some(first) = found.iter().find(known)
                && let Some(other) = found.iter().filter(known).find(|f| {
                    f.file != first.file
                        && f.is_static == first.is_static
                        && f.offset != first.offset
                })
            {
                let what = format!("the offset of {class}::{field}");
                return Err(conflict(side, &what, graphs, first.file, other.file));
            }
        }
        for (key, found) in &index.places {
            if let Some(other) = found
                .iter()
                .find(|p| p.file != found[0].file && p.rva != found[0].rva)
            {
                let what = format!("the address of {key}");
                return Err(conflict(side, &what, graphs, found[0].file, other.file));
            }
        }
        Ok(index)
    }

    fn add(&mut self, file: usize, graph: &ArtifactGraph, module: &str) {
        let nodes: HashMap<&str, &Node> = graph.nodes.iter().map(|n| (n.key.as_str(), n)).collect();
        let mut parents: HashMap<&str, BTreeSet<String>> = HashMap::new();
        for edge in graph.edges.iter().filter(|e| e.kind == "inherits") {
            if let Some(parent) = nodes.get(edge.to.as_str()) {
                let of = parents.entry(edge.from.as_str()).or_default();
                of.insert(parent.name.clone());
            }
        }
        for node in graph.nodes.iter().filter(|n| in_module(n, module)) {
            if let Some(rva) = number(node, "rva") {
                let key = base_key(&node.key).to_string();
                self.by_rva.entry(rva).or_default().insert(key.clone());
                self.places
                    .entry(key)
                    .or_default()
                    .push(Place { file, rva });
            }
            let (owner, leaf) = match node.key.rsplit_once('/') {
                Some((owner, leaf)) => (Some(owner), leaf),
                None => (None, node.key.as_str()),
            };
            match (owner, leaf.split_once(':').map(|(label, _)| label)) {
                (Some(owner), Some("field" | "property" | "member")) => {
                    let owner = match nodes.get(owner) {
                        Some(owner) => owner.name.clone(),
                        None => unescaped(owner.rsplit('/').next().unwrap_or(owner)),
                    };
                    let (address, path) = (
                        node.properties.get("static_address").cloned(),
                        node.properties.get("static_path").cloned(),
                    );
                    let offset = number(node, "offset");
                    // Adapters give a field without a known place the offset 0.
                    let unknown = offset == Some(0) && text(node, "confidence") == Some("low");
                    let field = Field {
                        file,
                        kind: graph.kind.clone(),
                        offset: offset.filter(|_| !unknown),
                        ty: text(node, "type")
                            .map(|t| t.chars().filter(|c| !c.is_whitespace()).collect()),
                        size: number(node, "type_size").or_else(|| number(node, "size")),
                        bit: node.properties.get("bit").cloned(),
                        is_static: flag(node, "static") || address.is_some() || path.is_some(),
                        static_address: address,
                        static_path: path,
                    };
                    let name = (owner, node.name.clone());
                    self.fields.entry(name).or_default().push(field);
                }
                (_, label) => {
                    let of = parents.remove(node.key.as_str());
                    if of.is_some() || matches!(label, Some("class" | "type")) {
                        let named = || text(node, "parent").map(str::to_string);
                        self.classes
                            .entry(node.name.clone())
                            .or_default()
                            .push(Class {
                                file,
                                kind: graph.kind.clone(),
                                parents: of.unwrap_or_else(|| named().into_iter().collect()),
                                size: number(node, "size"),
                            });
                    }
                }
            }
        }
        self.add_rigs(graph, &nodes);
    }

    fn add_rigs(&mut self, graph: &ArtifactGraph, nodes: &HashMap<&str, &Node>) {
        self.rigs_incomplete |= graph.nodes.iter().any(|n| {
            n.class == "unity_document"
                && ["partial", "failed_files", "skipped_files"]
                    .iter()
                    .any(|name| flag(n, name))
        });
        let mut up: HashMap<&str, &str> = HashMap::new();
        let mut bones: HashMap<&str, Vec<&Edge>> = HashMap::new();
        for edge in &graph.edges {
            match edge.kind.as_str() {
                "child" => {
                    up.insert(&edge.to, &edge.from);
                }
                "bone" => bones.entry(&edge.from).or_default().push(edge),
                _ => {}
            }
        }
        let path = |key: &str| {
            let (mut names, mut at) = (Vec::new(), Some(key));
            // A damaged file can have a loop.
            while let Some(key) = at.filter(|_| names.len() < 256) {
                names.push(nodes.get(key).map_or("?", |n| n.name.as_str()));
                at = up.get(key).copied();
            }
            names.reverse();
            names.join("/")
        };
        for node in graph
            .nodes
            .iter()
            .filter(|n| n.class == "SkinnedMeshRenderer")
        {
            let mut edges = bones.remove(node.key.as_str()).unwrap_or_default();
            edges.sort_by_key(|e| e.ordinal);
            let complete = !["unresolved_bone_count", "invalid", "undecoded"]
                .iter()
                .any(|name| flag(node, name))
                && number(node, "bones").is_none_or(|n| n == edges.len() as u64);
            self.rigs.push(Rig {
                name: node.name.clone(),
                complete,
                bones: edges
                    .iter()
                    .map(|e| Bone {
                        index: e.ordinal,
                        name: nodes.get(e.to.as_str()).map_or("?", |n| &n.name).into(),
                        path: path(&e.to),
                    })
                    .collect(),
            });
        }
    }

    pub fn has_schema(&self) -> bool {
        !self.fields.is_empty() || !self.classes.is_empty()
    }

    /// The field, from a source of `kind` if there is one, else from one that knows its place.
    pub fn field(&self, class: &str, name: &str, kind: Option<&str>) -> Found<'_, Field> {
        let Some(found) = self.fields.get(&(class.to_string(), name.to_string())) else {
            return Found::Nothing;
        };
        let mut files = BTreeSet::new();
        if !found.iter().all(|f| files.insert(f.file)) {
            return Found::Several;
        }
        let rank = |f: &&Field| {
            let known = f.offset.is_some() || f.is_static;
            (known, kind == Some(f.kind.as_str()), f.ty.is_some())
        };
        found
            .iter()
            .max_by_key(rank)
            .map_or(Found::Nothing, Found::One)
    }

    pub fn class(&self, name: &str, kind: Option<&str>) -> Found<'_, Class> {
        let Some(found) = self.classes.get(name) else {
            return Found::Nothing;
        };
        let mut files = BTreeSet::new();
        if !found.iter().all(|c| files.insert(c.file)) {
            return Found::Several;
        }
        found
            .iter()
            .max_by_key(|c| (kind == Some(c.kind.as_str()), c.size.is_some()))
            .map_or(Found::Nothing, Found::One)
    }

    /// Every class that `name` derives from.
    pub fn ancestors(&self, name: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut open = vec![name.to_string()];
        while let Some(name) = open.pop() {
            for parent in self
                .classes
                .get(&name)
                .into_iter()
                .flatten()
                .flat_map(|c| &c.parents)
            {
                if seen.insert(parent.clone()) {
                    open.push(parent.clone());
                }
            }
        }
        seen
    }

    /// The new addresses of what the old graphs name at `rva`. More than one cannot be told apart.
    pub fn moved(&self, new: &Index, rva: u64) -> BTreeSet<u64> {
        self.by_rva
            .get(&rva)
            .into_iter()
            .flatten()
            .filter_map(|key| new.places.get(key))
            .flatten()
            .map(|place| place.rva)
            .collect()
    }
}

/// How the Unity hierarchies of the two builds compare, for the joints the visual roles use.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Joints {
    /// `not_checked`, `incomplete`, `changed`, or `unchanged`.
    pub status: &'static str,
    /// The Unity names the old `bone_links` role has.
    pub bound: Vec<String>,
    pub old_renderers: usize,
    pub new_renderers: usize,
    /// What differs, or what is missing for a comparison.
    pub differences: Vec<String>,
}

pub(super) fn joints(old: &Index, new: &Index, bound: Vec<String>) -> Joints {
    const MOST: usize = 32;
    let mut out = Joints {
        status: "not_checked",
        bound,
        old_renderers: old.rigs.len(),
        new_renderers: new.rigs.len(),
        differences: Vec::new(),
    };
    for (side, index) in [("old", old), ("new", new)] {
        if index.rigs.is_empty() {
            let why = format!("no Unity file of the {side} build has a skinned renderer");
            out.differences.push(why);
        }
    }
    if !out.differences.is_empty() {
        return out;
    }
    // Only renderers with every bound joint can be what the role was made from.
    let bound = &out.bound;
    let fits = |rig: &&Rig| {
        bound
            .iter()
            .all(|name| rig.bones.iter().any(|b| b.name == *name))
    };
    let rigs: Vec<&Rig> = old.rigs.iter().filter(fits).collect();
    let mut notes = Vec::new();
    let mut incomplete = old.rigs_incomplete || new.rigs_incomplete;
    if incomplete {
        notes.push("a Unity file was only read in part".to_string());
    }
    if rigs.is_empty() {
        notes.push("no old renderer has all bound joints".into());
        incomplete = true;
    }
    let mut changed = false;
    for rig in rigs {
        let named = |index: &'_ Index| -> Vec<Rig> {
            let found = index.rigs.iter().filter(|r| r.name == rig.name);
            let mut out: Vec<Rig> = Vec::new();
            for rig in found {
                if !out.contains(rig) {
                    out.push(rig.clone());
                }
            }
            out
        };
        let found = named(new);
        let [now] = found.as_slice() else {
            changed = true;
            notes.push(if found.is_empty() {
                format!("renderer `{}` is gone", rig.name)
            } else {
                format!("renderer `{}` is there in several forms", rig.name)
            });
            continue;
        };
        if named(old).len() > 1 {
            changed = true;
            notes.push(format!("old renderer `{}` has several forms", rig.name));
            continue;
        }
        if !rig.complete || !now.complete {
            incomplete = true;
            notes.push(format!("renderer `{}` has unresolved bones", rig.name));
            continue;
        }
        let of = |rig: &Rig, name: &str| -> Vec<Bone> {
            let bones = rig.bones.iter().filter(|b| b.name == name);
            bones.cloned().collect()
        };
        let names: BTreeSet<&String> = if bound.is_empty() {
            rig.bones
                .iter()
                .chain(&now.bones)
                .map(|b| &b.name)
                .collect()
        } else {
            bound.iter().collect()
        };
        for name in names {
            let (was, is) = (of(rig, name), of(now, name));
            let what = if !bound.is_empty() && (was.len() > 1 || is.len() > 1) {
                "is not a unique name"
            } else if is.is_empty() {
                "is gone"
            } else if was.is_empty() {
                "is new"
            } else if was.iter().map(|b| b.index).ne(is.iter().map(|b| b.index)) {
                "has another index"
            } else if was != is {
                "has another parent"
            } else {
                continue;
            };
            changed = true;
            notes.push(format!("joint `{name}` of `{}` {what}", rig.name));
        }
    }
    out.status = match (incomplete, changed) {
        (_, true) => "changed",
        (true, false) => "incomplete",
        _ => "unchanged",
    };
    if notes.len() > MOST {
        let more = notes.len() - MOST;
        notes.truncate(MOST);
        notes.push(format!("and {more} more"));
    }
    out.differences = notes;
    out
}
