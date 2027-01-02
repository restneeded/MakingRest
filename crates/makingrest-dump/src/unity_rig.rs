//! Says which Transforms of a running game are the bones of an imported skinned renderer, from the
//! graph that [`crate::unity_assets`] makes and what the caller has read of the game. It reads
//! nothing itself, stores nothing, and binds no role: every [`Partition`] is only a proposal, and
//! the checks of the scene evaluator for poses, entities, and hierarchies still have to pass.
//!
//! # How a candidate is matched
//!
//! - Only whole paths are compared, from the topmost Transform of the imported hierarchy down. The
//!   topmost one is the `model_root` of the candidate, whose name can also have the `(Clone)` that
//!   Unity adds to an instance. No part of a path and no name alone ever decides.
//! - The path of the renderer has to be that of exactly one `renderer_variant`. If there are more,
//!   the caller can say which one it is, and is not given a guess if it does not.
//! - Every bone that the renderer has in the asset must be there once, and so must each Transform
//!   that is needed to connect them. Null and external places of `m_Bones` stay in `slots`.
//! - The entity is always the one of the caller. The root bone of a renderer is only in the
//!   provenance, and the root motion bone of an Avatar is not used.
//! - There is a head only if the HumanDescription of the Avatar has one `Head` that is one
//!   Transform of this rig. Otherwise `head` says why there is none.
//!
//! Each candidate gets a partition of its own, or a rejection. Two are never merged.

use crate::registry::Projection;
use makingrest_bindb::registry::Node;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// No hierarchy is this deep, so a longer one is a loop.
const MAX_DEPTH: usize = 1024;
/// What Unity adds to the name of an instance.
const CLONE: &str = "(Clone)";

/// A Transform of the running game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveTransform {
    /// What it is told apart by, such as its native address. It is not 0.
    pub id: u64,
    /// The names from the root of the scene down to its own. A name can have a `/`.
    pub path: Vec<String>,
}

/// One skinned renderer of one entity in the running game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    /// Which life of which entity it is. It must change with a respawn, as addresses are reused.
    pub instance: String,
    /// The Transform of the entity, which is the model root or above it.
    pub entity: LiveTransform,
    /// The Transform that is the topmost one of the imported hierarchy.
    pub model_root: LiveTransform,
    /// The Transform of the renderer.
    pub renderer: LiveTransform,
    /// The mesh object that the renderer has.
    pub mesh: u64,
    /// The skeleton object, which renderers can share.
    pub skeleton: u64,
    /// The key of the `renderer_variant`, if other evidence says which one it is. Its path must
    /// still match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// The Transforms of this model in any order. Those outside of `model_root` are not used.
    pub joints: Vec<LiveTransform>,
}

/// What makes a rig another one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct PartitionKey {
    pub shared_skeleton: u64,
    /// The key of the `renderer_variant`.
    pub mesh_variant: String,
    /// The keys of the imported Transforms that the renderer has as bones.
    pub used_bone_subset: BTreeSet<String>,
    pub instance: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JointRole {
    /// The renderer has it as a bone.
    Bone,
    /// It only connects bones.
    Ancestor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Joint {
    /// The `id` of the Transform in the running game.
    pub transform: u64,
    pub role: JointRole,
    /// The key of the imported Transform.
    pub imported: String,
    /// The whole path of the imported Transform, with the name of its root.
    pub path: Vec<String>,
}

/// A place of `m_Bones`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "slot", rename_all = "snake_case")]
pub enum Slot {
    /// An index into `joints`.
    Joint {
        joint: u32,
    },
    Null,
    /// The bone is in a file that was not imported.
    External {
        file_id: i64,
        path_id: i64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoHead {
    /// No single Avatar is known for the renderer.
    NoAvatar,
    /// The Avatar has no human bones.
    Generic,
    /// The HumanDescription has no `Head`, or more than one.
    NotMapped,
    /// The `Head` is not exactly one imported Transform.
    Unresolved,
    /// The `Head` is not a joint of this rig.
    NotInRig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Head {
    /// The position of this joint can be proposed as the `head_position`.
    Proposed {
        /// An index into `joints`.
        joint: u32,
        /// The key of the Avatar that says so.
        avatar: String,
    },
    None {
        why: NoHead,
    },
}

/// What a proposal was made from. All are keys of nodes, apart from the hashes and `mesh_instance`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Provenance {
    pub renderer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mesh: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// What the asset has as the root bone. It is not the root of the entity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root_bone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skin_sha256: Option<String>,
    /// The `mesh` of the candidate.
    pub mesh_instance: u64,
}

/// The proposal for one candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Partition {
    pub key: PartitionKey,
    /// The index of the candidate.
    pub candidate: usize,
    /// The `id` of the entity of the candidate.
    pub entity: u64,
    /// The `id` of the renderer of the candidate.
    pub renderer: u64,
    /// The bones in the order of their first place in `m_Bones`, and then the ancestors that
    /// connect them.
    pub joints: Vec<Joint>,
    /// Every place of `m_Bones` in its order.
    pub slots: Vec<Slot>,
    /// Pairs of a parent and its child as indexes into `joints`, like the `links` of a
    /// `bone_links` role. They only fit an array of bones that has the order of `joints`.
    pub bone_links: Vec<(u32, u32)>,
    pub head: Head,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Imported,
    Candidate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum Reason {
    /// An identity is 0 or empty, or a path has no names.
    InvalidIdentity,
    /// One Transform has two paths.
    IdentityConflict {
        transform: u64,
    },
    /// The entity is not the model root and not above it.
    EntityNotAboveModel,
    /// No variant has the path of the renderer, or the one that was asked for has another.
    NoVariant,
    AmbiguousVariant {
        variants: Vec<String>,
    },
    /// The asset has a bone that is not there and is not simply null or external.
    UnresolvedBone {
        slot: usize,
        resolution: String,
    },
    /// The path of an imported Transform is not known up to its root.
    IncompletePath {
        imported: String,
    },
    /// More than one Transform has a path that the rig needs.
    DuplicatePath {
        side: Side,
        path: Vec<String>,
    },
    /// The candidate lacks a Transform that the rig needs.
    MissingBone {
        path: Vec<String>,
    },
    /// The bones and the renderer are not all in one imported hierarchy.
    Disconnected,
    /// The renderer has no bone in the import.
    NoBones,
    /// Other candidates have the same key, and nothing says which one is right.
    DuplicatePartition {
        candidates: Vec<usize>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rejection {
    /// The index of the candidate.
    pub candidate: usize,
    pub reason: Reason,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Annotations {
    /// In the order of their keys.
    pub partitions: Vec<Partition>,
    /// In the order of the candidates.
    pub rejected: Vec<Rejection>,
}

/// Matches each candidate with the imported renderers on its own. The order of nodes, edges, and
/// joints does not matter.
pub fn annotate(graph: &Projection, candidates: &[Candidate]) -> Annotations {
    let rigs = Rigs::new(graph);
    let mut out = Annotations::default();
    let mut found: BTreeMap<PartitionKey, Vec<Partition>> = BTreeMap::new();
    for (at, candidate) in candidates.iter().enumerate() {
        match rigs.partition(at, candidate) {
            Ok(one) => found.entry(one.key.clone()).or_default().push(one),
            Err(reason) => out.rejected.push(Rejection {
                candidate: at,
                reason,
            }),
        }
    }
    for mut same in found.into_values() {
        if same.len() == 1 {
            out.partitions.append(&mut same);
            continue;
        }
        let all: Vec<_> = same.iter().map(|one| one.candidate).collect();
        out.rejected.extend(all.iter().map(|at| Rejection {
            candidate: *at,
            reason: Reason::DuplicatePartition {
                candidates: all.clone(),
            },
        }));
    }
    out.rejected.sort_by_key(|one| one.candidate);
    out
}

/// An imported Transform with its name.
type Named<'a> = (&'a Node, &'a str);

struct Variant<'a> {
    node: &'a Node,
    renderer: &'a Node,
    /// The topmost Transform above the renderer.
    root: &'a str,
}

struct Rigs<'a> {
    nodes: HashMap<&'a str, &'a Node>,
    /// The ends and ordinals of the edges of a kind from a node.
    edges: HashMap<(&'a str, &'a str), Vec<(u32, &'a str)>>,
    parents: HashMap<&'a str, Vec<&'a str>>,
    /// How many children of a Transform have a name.
    siblings: HashMap<(&'a str, &'a str), usize>,
    /// By the whole path of the renderer.
    variants: HashMap<Vec<&'a str>, Vec<Variant<'a>>>,
}

impl<'a> Rigs<'a> {
    fn new(graph: &'a Projection) -> Self {
        let mut out = Self {
            nodes: graph.nodes.iter().map(|one| (&*one.key, one)).collect(),
            edges: HashMap::new(),
            parents: HashMap::new(),
            siblings: HashMap::new(),
            variants: HashMap::new(),
        };
        for edge in &graph.edges {
            match &*edge.kind {
                "child" => out.parents.entry(&edge.to).or_default().push(&edge.from),
                "animation_path" | "contains" | "root" | "external" | "resolves_to" => {}
                kind => {
                    let to = (edge.ordinal, &*edge.to);
                    out.edges.entry((&edge.from, kind)).or_default().push(to);
                }
            }
        }
        for to in out.edges.values_mut() {
            to.sort_unstable();
        }
        let mut siblings = HashMap::new();
        for (child, parents) in &out.parents {
            if let Some(name) = out.nodes.get(child).and_then(|child| out.name(child)) {
                for parent in parents {
                    *siblings.entry((*parent, name)).or_default() += 1;
                }
            }
        }
        out.siblings = siblings;

        let mut variants: HashMap<Vec<&str>, Vec<Variant>> = HashMap::new();
        let renderers = graph.nodes.iter();
        for renderer in renderers.filter(|one| one.class == "SkinnedMeshRenderer") {
            let Some(transform) = out.only(&renderer.key, "transform") else {
                continue;
            };
            let Ok(chain) = out.chain(transform) else {
                continue;
            };
            let path: Vec<_> = chain.iter().map(|one| one.1).collect();
            for (_, key) in out.to(&renderer.key, "variant") {
                let Some(node) = out.nodes.get(key) else {
                    continue;
                };
                variants.entry(path.clone()).or_default().push(Variant {
                    node,
                    renderer,
                    root: &chain[0].0.key,
                });
            }
        }
        out.variants = variants;
        out
    }

    fn to<'b>(&'b self, from: &'b str, kind: &'b str) -> &'b [(u32, &'a str)] {
        self.edges.get(&(from, kind)).map_or(&[], Vec::as_slice)
    }

    /// The end of the edge, if there is exactly one of the kind.
    fn only(&self, from: &str, kind: &str) -> Option<&'a str> {
        match self.to(from, kind) {
            [(_, one)] => Some(one),
            _ => None,
        }
    }

    /// The name of a Transform, if it is known and was not changed by the decoder.
    fn name(&self, transform: &Node) -> Option<&'a str> {
        let owner = *self.nodes.get(self.only(&transform.key, "game_object")?)?;
        let whole = !["undecoded", "name_note"]
            .iter()
            .any(|note| owner.properties.contains_key(*note));
        whole.then_some(&*owner.name)
    }

    /// The Transforms from the topmost one down to this one.
    fn chain(&self, key: &str) -> Result<Vec<Named<'a>>, Reason> {
        let incomplete = || Reason::IncompletePath {
            imported: key.into(),
        };
        let (mut chain, mut at) = (Vec::new(), key);
        loop {
            let node = *self.nodes.get(at).ok_or_else(incomplete)?;
            chain.push((node, self.name(node).ok_or_else(incomplete)?));
            let is_root = node.properties.get("root").is_some_and(|root| root == true);
            match self.parents.get(at).map_or(&[][..], Vec::as_slice) {
                [] if is_root => break,
                [parent] if !is_root && chain.len() < MAX_DEPTH => at = parent,
                _ => return Err(incomplete()),
            }
        }
        chain.reverse();
        Ok(chain)
    }

    fn variant<'b>(&'b self, candidate: &'b Candidate) -> Result<&'b Variant<'a>, Reason> {
        let root = &candidate.model_root.path;
        let below = candidate.renderer.path.strip_prefix(root.as_slice());
        let (Some(below), Some(name)) = (below, root.last()) else {
            return Err(Reason::NoVariant);
        };
        let names = [Some(name.as_str()), name.strip_suffix(CLONE)];
        let mut found: Vec<_> = names
            .into_iter()
            .flatten()
            .filter_map(|name| {
                let below = below.iter().map(String::as_str);
                let path: Vec<_> = std::iter::once(name).chain(below).collect();
                self.variants.get(&path)
            })
            .flatten()
            .filter(|one| {
                let wanted = candidate.variant.as_ref();
                wanted.is_none_or(|wanted| *wanted == one.node.key)
            })
            .collect();
        match found.as_slice() {
            [] => Err(Reason::NoVariant),
            [one] => Ok(one),
            _ => {
                found.sort_by_key(|one| &one.node.key);
                let variants = found.iter().map(|one| one.node.key.clone()).collect();
                Err(Reason::AmbiguousVariant { variants })
            }
        }
    }

    /// The bones of a renderer by their place, where the error is the place itself.
    fn slots(&self, renderer: &Node) -> Result<Vec<Result<&'a str, Slot>>, Reason> {
        let count = renderer.properties.get("bones").and_then(|n| n.as_u64());
        let count = usize::try_from(count.unwrap_or(0)).unwrap_or(usize::MAX);
        let edges: HashMap<usize, &str> = self
            .to(&renderer.key, "bone")
            .iter()
            .map(|(ordinal, to)| (*ordinal as usize, *to))
            .collect();
        let others = renderer.properties.get("unresolved_bones");
        let others: HashMap<u64, _> = others
            .and_then(|list| list.as_array())
            .into_iter()
            .flatten()
            .filter_map(|one| Some((one["ordinal"].as_u64()?, one)))
            .collect();
        let mut slots = Vec::new();
        for slot in 0..count {
            let other = others.get(&(slot as u64));
            let why = other.and_then(|one| one["resolution"].as_str());
            let id = |name: &str| other.and_then(|one| one[name].as_i64()).unwrap_or(0);
            slots.push(match (edges.get(&slot), why) {
                (Some(bone), None) => Ok(*bone),
                (None, Some("null")) => Err(Slot::Null),
                (None, Some("external")) => Err(Slot::External {
                    file_id: id("file_id"),
                    path_id: id("path_id"),
                }),
                // The graph lists only the first of those without a node.
                (_, why) => {
                    return Err(Reason::UnresolvedBone {
                        slot,
                        resolution: why.unwrap_or("not_listed").into(),
                    });
                }
            });
        }
        Ok(slots)
    }

    fn partition(&self, at: usize, candidate: &Candidate) -> Result<Partition, Reason> {
        let live = Live::new(candidate)?;
        let variant = self.variant(candidate)?;
        let places = self.slots(variant.renderer)?;

        let mut bones = Vec::new();
        let mut seen = HashSet::new();
        for bone in places.iter().flatten() {
            if seen.insert(*bone) {
                bones.push(*bone);
            }
        }
        let chains = bones.iter().map(|bone| self.chain(bone));
        let chains: Vec<_> = chains.collect::<Result<_, _>>()?;
        let first = chains.first().ok_or(Reason::NoBones)?;
        if chains.iter().any(|chain| chain[0].0.key != variant.root) {
            return Err(Reason::Disconnected);
        }
        // The place in every chain of the lowest Transform that all bones are in or below.
        let top = chains.iter().map(|chain| {
            let pairs = chain.iter().zip(first);
            pairs.take_while(|(a, b)| a.0.key == b.0.key).count() - 1
        });
        let top = top.min().unwrap_or(0);

        let mut joints = Vec::new();
        let mut indexes: HashMap<&str, u32> = HashMap::new();
        let mut parents = HashMap::new();
        let mut checked = HashSet::new();
        // The bones come first, so that their order is that of the renderer.
        let ends = chains.iter().map(|chain| (chain, chain.len() - 1));
        let all = chains
            .iter()
            .flat_map(|chain| (0..chain.len()).map(move |depth| (chain, depth)));
        for (chain, depth) in ends.chain(all) {
            let (node, name) = chain[depth];
            if !checked.insert(&*node.key) {
                continue;
            }
            let path = || {
                chain[..=depth]
                    .iter()
                    .map(|one| one.1.to_string())
                    .collect()
            };
            if depth > 0 {
                let parent = &*chain[depth - 1].0.key;
                if self.siblings.get(&(parent, name)).is_some_and(|n| *n > 1) {
                    let side = Side::Imported;
                    return Err(Reason::DuplicatePath { side, path: path() });
                }
                if depth > top {
                    parents.insert(&*node.key, parent);
                }
            }
            let below: Vec<_> = chain[1..=depth].iter().map(|one| one.1).collect();
            let transform = match live.0.get(&below).map_or(&[][..], Vec::as_slice) {
                [one] => *one,
                // It is above all joints.
                [] if depth < top => continue,
                [] => return Err(Reason::MissingBone { path: path() }),
                _ => {
                    let side = Side::Candidate;
                    return Err(Reason::DuplicatePath { side, path: path() });
                }
            };
            if depth < top {
                continue;
            }
            indexes.insert(&node.key, joints.len() as u32);
            joints.push(Joint {
                transform,
                role: if seen.contains(&*node.key) {
                    JointRole::Bone
                } else {
                    JointRole::Ancestor
                },
                imported: node.key.clone(),
                path: path(),
            });
        }
        let bone_links = joints.iter().filter_map(|joint| {
            let parent = parents.get(&*joint.imported)?;
            Some((indexes[parent], indexes[&*joint.imported]))
        });
        let bone_links = bone_links.collect();
        let slots = places.into_iter().map(|place| match place {
            Ok(bone) => Slot::Joint {
                joint: indexes[bone],
            },
            Err(slot) => slot,
        });

        let text = |name: &str| {
            let value = variant.node.properties.get(name)?;
            value.as_str().map(str::to_string)
        };
        let of = |kind: &str| self.only(&variant.renderer.key, kind).map(str::to_string);
        Ok(Partition {
            key: PartitionKey {
                shared_skeleton: candidate.skeleton,
                mesh_variant: variant.node.key.clone(),
                used_bone_subset: bones.iter().map(|bone| bone.to_string()).collect(),
                instance: candidate.instance.clone(),
            },
            candidate: at,
            entity: candidate.entity.id,
            renderer: candidate.renderer.id,
            slots: slots.collect(),
            bone_links,
            head: self.head(variant.node, &indexes),
            joints,
            provenance: Provenance {
                renderer: variant.renderer.key.clone(),
                mesh: of("mesh"),
                avatar: self.only(&variant.node.key, "avatar").map(str::to_string),
                root_bone: of("root_bone"),
                file_sha256: text("file_sha256"),
                skin_sha256: text("skin_sha256"),
                mesh_instance: candidate.mesh,
            },
        })
    }

    fn head(&self, variant: &Node, joints: &HashMap<&str, u32>) -> Head {
        let find = || {
            let avatar = self.only(&variant.key, "avatar");
            let avatar = avatar.and_then(|key| self.nodes.get(key));
            let avatar = avatar.ok_or(NoHead::NoAvatar)?;
            if avatar.properties.contains_key("undecoded") {
                return Err(NoHead::NoAvatar);
            }
            if avatar
                .properties
                .get("generic")
                .is_none_or(|it| it != false)
            {
                return Err(NoHead::Generic);
            }
            let heads = avatar.properties.get("human_heads");
            let ordinal = match heads.and_then(|list| list.as_array()).map(Vec::as_slice) {
                Some([one]) => one.as_u64().ok_or(NoHead::NotMapped)?,
                _ => return Err(NoHead::NotMapped),
            };
            let mut targets = self
                .to(&avatar.key, "human_bone")
                .iter()
                .filter(|(at, _)| u64::from(*at) == ordinal);
            let (Some((_, target)), None) = (targets.next(), targets.next()) else {
                return Err(NoHead::Unresolved);
            };
            let joint = *joints.get(target).ok_or(NoHead::NotInRig)?;
            Ok((joint, avatar.key.clone()))
        };
        match find() {
            Ok((joint, avatar)) => Head::Proposed { joint, avatar },
            Err(why) => Head::None { why },
        }
    }
}

/// The Transforms of a candidate by their path below the model root.
struct Live<'a>(HashMap<Vec<&'a str>, Vec<u64>>);

impl<'a> Live<'a> {
    fn new(candidate: &'a Candidate) -> Result<Self, Reason> {
        let Candidate {
            entity,
            model_root,
            renderer,
            ..
        } = candidate;
        if candidate.instance.is_empty() || candidate.mesh == 0 || candidate.skeleton == 0 {
            return Err(Reason::InvalidIdentity);
        }
        let mut paths: HashMap<u64, &[String]> = HashMap::new();
        let mut below: HashMap<Vec<&str>, Vec<u64>> = HashMap::new();
        for one in [entity, model_root, renderer]
            .into_iter()
            .chain(&candidate.joints)
        {
            if one.id == 0 || one.path.is_empty() {
                return Err(Reason::InvalidIdentity);
            }
            match paths.insert(one.id, &one.path) {
                Some(path) if path == one.path => continue,
                Some(_) => return Err(Reason::IdentityConflict { transform: one.id }),
                None => {}
            }
            if let Some(path) = one.path.strip_prefix(model_root.path.as_slice()) {
                let path = path.iter().map(String::as_str).collect();
                below.entry(path).or_default().push(one.id);
            }
        }
        if !model_root.path.starts_with(&entity.path) {
            return Err(Reason::EntityNotAboveModel);
        }
        Ok(Self(below))
    }
}
