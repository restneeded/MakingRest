//! Which joint of a new model is which joint of the old one.
//!
//! A rig is any node with `bone` edges, whose ordinals are the places in its bone array, and a
//! Unity `SkinnedMeshRenderer` also without them. Nothing else here depends on the engine. A
//! graph without such edges has no topology to compare, and then no joint follows.
//!
//! - A joint is found by the names from the root of its hierarchy down to it, or, if nothing has
//!   those, by a name of its own that no other joint of the rig has. Then its parent, the
//!   transforms between the two, and its side must have the same names too.
//! - What is found must not contradict the old joint: the rest pose of it and of the transforms
//!   that connect it to the next bone above, their lengths, and its bind pose in the mesh.
//! - The place in the array is no proof. A joint with another place or path needs its rest pose
//!   and bind pose from both builds. One where neither changed can lack what both builds lack.
//! - An empty place keeps its number, since the array of the running game has it as well.
//! - No role says which renderer it was made from. So every old one that can be it must lead to
//!   the same new places.

use super::graphs::{ArtifactGraph, Index, flag, number};
use crate::registry::{Edge, Node};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// No hierarchy is this deep, so a longer one is a loop.
const MAX_DEPTH: usize = 256;
/// How far two numbers of a rotation and scale can be apart, and two offsets by their length.
const TOLERANCE: f64 = 1e-4;
/// How far apart two offsets can be whatever their length.
const LEAST_DISTANCE: f64 = 1e-6;
/// The most differences that are listed.
const MAX_DIFFERENCES: usize = 32;

/// The rigs of one build.
#[derive(Debug, Default)]
pub(super) struct Rigs {
    all: Vec<Rig>,
    /// A model was only read in part, so a rig or another form of one can be missing.
    partial: bool,
}

#[derive(Debug)]
struct Rig {
    class: String,
    name: String,
    /// The names down to the object that the renderer is on, or only its own.
    path: Vec<String>,
    /// Its bones cannot be told.
    broken: bool,
    slots: Vec<Slot>,
}

/// A place in the bone array of a rig.
#[derive(Debug)]
enum Slot {
    Null,
    /// It has a bone that was not read.
    Unknown,
    Bone(Bone),
}

#[derive(Debug)]
struct Bone {
    /// The first place with this bone, which tells two with the same names apart.
    id: usize,
    /// From the root of the hierarchy to the bone.
    chain: Vec<Step>,
    /// How many of the last steps are below the next bone above, or `None` if there is none.
    below: Option<usize>,
    /// The hash of the bind pose that its mesh has for this place.
    bind: Option<String>,
}

#[derive(Debug)]
struct Step {
    name: String,
    rest: Option<[f64; 12]>,
}

impl Bone {
    fn name(&self) -> &str {
        self.chain.last().map_or("?", |step| &step.name)
    }

    fn path(&self) -> impl Iterator<Item = &str> {
        self.chain.iter().map(|step| step.name.as_str())
    }

    /// The last side that a name of the path has.
    fn side(&self) -> Option<Side> {
        self.chain.iter().rev().find_map(|step| side(&step.name))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

/// The side in names such as `LeftArm`, `hand_l`, or `Bip01 R Hand`.
fn side(name: &str) -> Option<Side> {
    let mut words: Vec<String> = vec![String::new()];
    let mut lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() || (c.is_uppercase() && lower) {
            words.push(String::new());
        }
        lower = c.is_lowercase() || c.is_numeric();
        if c.is_alphanumeric()
            && let Some(word) = words.last_mut()
        {
            word.extend(c.to_lowercase());
        }
    }
    words.iter().find_map(|word| match word.as_str() {
        "l" => Some(Side::Left),
        "r" => Some(Side::Right),
        word if word.starts_with("left") => Some(Side::Left),
        word if word.starts_with("right") => Some(Side::Right),
        _ => None,
    })
}

impl Rigs {
    pub fn add(&mut self, graph: &ArtifactGraph, nodes: &HashMap<&str, &Node>) {
        self.partial |= graph.nodes.iter().any(|n| {
            n.class == "unity_document"
                && ["partial", "failed_files", "skipped_files"]
                    .iter()
                    .any(|name| flag(n, name))
        });
        let mut up: HashMap<&str, &str> = HashMap::new();
        let mut bones: HashMap<&str, Vec<&Edge>> = HashMap::new();
        let mut meshes: HashMap<&str, &str> = HashMap::new();
        let mut places: HashMap<&str, &str> = HashMap::new();
        for edge in &graph.edges {
            match edge.kind.as_str() {
                "child" => {
                    up.insert(&edge.to, &edge.from);
                }
                "bone" => bones.entry(&edge.from).or_default().push(edge),
                "mesh" => {
                    meshes.insert(&edge.from, &edge.to);
                }
                "transform" => {
                    places.insert(&edge.from, &edge.to);
                }
                _ => {}
            }
        }
        // The keys from the one given up to the root. A damaged file can have a loop.
        let line = |key: &str| {
            let (mut keys, mut at) = (Vec::new(), nodes.get_key_value(key).map(|(key, _)| *key));
            while let Some(key) = at.filter(|_| keys.len() < MAX_DEPTH) {
                keys.push(key);
                at = up.get(key).copied();
            }
            keys
        };
        let name = |key: &str| nodes.get(key).map_or("?", |n| n.name.as_str()).to_string();
        for node in &graph.nodes {
            let edges = bones.remove(node.key.as_str()).unwrap_or_default();
            if edges.is_empty() && node.class != "SkinnedMeshRenderer" {
                continue;
            }
            let at: BTreeMap<usize, &str> = edges
                .iter()
                .map(|e| (e.ordinal as usize, e.to.as_str()))
                .collect();
            let end = at.keys().next_back().map_or(0, |last| last + 1);
            // A count far over the edges is of a damaged file, and need not be filled up.
            let count = number(node, "bones").map_or(end, |n| {
                usize::try_from(n).unwrap_or(usize::MAX).min(1 << 16)
            });
            let listed: BTreeMap<usize, &str> = node
                .properties
                .get("unresolved_bones")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|b| {
                    let ordinal = usize::try_from(b["ordinal"].as_u64()?).ok()?;
                    Some((ordinal, b["resolution"].as_str()?))
                })
                .collect();
            let binds = meshes
                .get(node.key.as_str())
                .and_then(|mesh| nodes.get(mesh))
                .and_then(|mesh| mesh.properties.get("bind_pose_hashes"))
                .and_then(Value::as_array)
                .filter(|binds| binds.len() == count);
            let mut first: HashMap<&str, usize> = HashMap::new();
            let mut unresolved = 0;
            let slots: Vec<Slot> = (0..count)
                .map(|n| {
                    let why = listed.get(&n).copied();
                    let bone = at.get(&n).filter(|key| {
                        why.is_none() && nodes.get(*key).is_some_and(|n| !flag(n, "undecoded"))
                    });
                    let Some(key) = bone else {
                        unresolved += 1;
                        return match why {
                            Some("null") => Slot::Null,
                            _ => Slot::Unknown,
                        };
                    };
                    let line = line(key);
                    let is_bone = |key: &&str| at.values().any(|bone| bone == key);
                    Slot::Bone(Bone {
                        id: *first.entry(key).or_insert(n),
                        below: line.iter().skip(1).position(is_bone).map(|n| n + 1),
                        chain: line
                            .iter()
                            .rev()
                            .map(|key| Step {
                                name: name(key),
                                rest: nodes.get(key).and_then(|n| {
                                    let local = n.transforms.iter().find(|t| t.name == "local");
                                    local.map(|t| t.matrix)
                                }),
                            })
                            .collect(),
                        bind: binds
                            .and_then(|binds| binds[n].as_str())
                            .filter(|hash| !hash.is_empty())
                            .map(str::to_string),
                    })
                })
                .collect();
            let path = match places.get(node.key.as_str()) {
                Some(place) => line(place).iter().rev().map(|key| name(key)).collect(),
                None => vec![node.name.clone()],
            };
            let said = number(node, "unresolved_bone_count").unwrap_or(0);
            self.all.push(Rig {
                class: node.class.clone(),
                name: node.name.clone(),
                path,
                broken: flag(node, "invalid")
                    || flag(node, "undecoded")
                    || end > count
                    || said > unresolved,
                slots,
            });
        }
    }
}

/// Why joints do not follow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Miss {
    /// One of those of [`Joints::status`].
    pub status: &'static str,
    pub why: String,
}

fn miss<T>(status: &'static str, why: impl Into<String>) -> Result<T, Miss> {
    Err(Miss {
        status,
        why: why.into(),
    })
}

/// The joints that something counts on.
#[derive(Debug, Clone, Default)]
pub(super) struct Wanted {
    /// Their places in the bone array.
    pub places: BTreeSet<u32>,
    /// Those that are looked up by name in the running game. Their places do not matter.
    pub names: BTreeSet<String>,
    /// Nothing says which ones they are, so every joint must be where it was.
    pub whole: bool,
}

/// What a joint is now.
struct Now {
    place: u32,
    /// It has the same place and path as before.
    still: bool,
}

/// How the skeletons of the two builds compare, for the joints the visual roles use.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Joints {
    /// - `unchanged`: every place that a role has is still that of the same joint.
    /// - `mapped`: every joint was found, but not all in the same place.
    /// - `changed`: one is gone or is another joint now.
    /// - `ambiguous`: one can be several.
    /// - `unproven`: one moved, and the models do not have what would prove that it is the same.
    /// - `incomplete`: a model was not read in full.
    /// - `not_checked`: a build has no skeleton to compare.
    pub status: &'static str,
    /// The names of joints that the old `bone_links` role has.
    pub bound: Vec<String>,
    pub old_renderers: usize,
    pub new_renderers: usize,
    /// The old and new place of each joint that the roles use and that has another one.
    pub moved: Vec<(u32, u32)>,
    /// What differs, or what is missing for a comparison.
    pub differences: Vec<String>,
}

impl Joints {
    pub(super) fn new(old: &Index, new: &Index, bound: Vec<String>) -> Self {
        Self {
            status: "unchanged",
            bound,
            old_renderers: old.rigs.all.len(),
            new_renderers: new.rigs.all.len(),
            ..Self::default()
        }
    }

    /// Takes in what became of the joints of one role. The first reason decides the status.
    pub(super) fn add(&mut self, found: &Result<BTreeMap<u32, u32>, Miss>) {
        match found {
            Ok(map) => {
                for (&was, &is) in map.iter().filter(|(was, is)| was != is) {
                    if !self.moved.contains(&(was, is)) {
                        self.moved.push((was, is));
                    }
                    if self.status == "unchanged" {
                        self.status = "mapped";
                    }
                }
            }
            Err(miss) => {
                if matches!(self.status, "unchanged" | "mapped") {
                    self.status = miss.status;
                }
                if !self.differences.contains(&miss.why) && self.differences.len() < MAX_DIFFERENCES
                {
                    self.differences.push(miss.why.clone());
                }
            }
        }
    }
}

/// The new place of each of the wanted places, if every wanted joint is there. `bound` has the
/// names that the rig of the roles must have.
pub(super) fn follow(
    old: &Index,
    new: &Index,
    bound: &[String],
    wanted: &Wanted,
) -> Result<BTreeMap<u32, u32>, Miss> {
    let lacks: Vec<String> = [("old", old), ("new", new)]
        .iter()
        .filter(|(_, index)| index.rigs.all.is_empty())
        .map(|(side, _)| {
            format!("no model of the {side} build has a skeleton that can be compared")
        })
        .collect();
    if !lacks.is_empty() {
        return miss("not_checked", lacks.join(", and "));
    }
    if old.rigs.partial || new.rigs.partial {
        return miss("incomplete", "a model file was only read in part");
    }
    let whole = wanted.whole || (wanted.places.is_empty() && wanted.names.is_empty());
    let mut map: BTreeMap<u32, u32> = BTreeMap::new();
    let mut seen = false;
    'rigs: for rig in &old.rigs.all {
        let mut named = BTreeSet::new();
        for name in bound {
            let mut found = rig.bones().filter(|(_, bone)| bone.name() == name);
            let Some((place, first)) = found.next() else {
                // The role was made from a rig with all of them.
                continue 'rigs;
            };
            if wanted.names.contains(name) {
                if found.any(|(_, bone)| bone.id != first.id) {
                    let why = format!("joint `{name}` of `{}` is not a unique name", rig.name);
                    return miss("ambiguous", why);
                }
                named.insert(place);
            }
        }
        if rig.broken {
            let why = format!("the bones of old renderer `{}` are not known", rig.name);
            return miss("incomplete", why);
        }
        for place in &wanted.places {
            match rig.slots.get(*place as usize) {
                Some(Slot::Bone(_)) => {}
                Some(Slot::Unknown) => {
                    let why = format!("bone {place} of old renderer `{}` was not read", rig.name);
                    return miss("incomplete", why);
                }
                // Nothing can be read there, so the role is not of this one.
                Some(Slot::Null) | None => continue 'rigs,
            }
        }
        seen = true;
        let needed: BTreeSet<u32> = if whole {
            rig.bones().map(|(place, _)| place).collect()
        } else {
            wanted.places.union(&named).copied().collect()
        };
        for now in rig.successors(&new.rigs)? {
            for name in &wanted.names {
                if now.places(|bone| bone.name() == name).len() > 1 {
                    let why = format!("joint `{name}` of new `{}` is not a unique name", now.name);
                    return miss("ambiguous", why);
                }
            }
            for &place in &needed {
                let found = rig.find(place, now)?;
                if whole && !found.still {
                    let why = format!(
                        "bone {place} of `{}` moved, and no role says which ones are used",
                        rig.name
                    );
                    return miss("changed", why);
                }
                if !wanted.places.contains(&place) {
                    continue;
                }
                if *map.entry(place).or_insert(found.place) != found.place {
                    let why = format!(
                        "bone {place} leads to {} and {}, as several renderers can be the one",
                        map[&place], found.place
                    );
                    return miss("ambiguous", why);
                }
            }
        }
    }
    if !seen {
        return miss("incomplete", "no old renderer has all of the joints");
    }
    if map.values().collect::<BTreeSet<_>>().len() != map.len() {
        return miss("ambiguous", "two of the joints lead to the same bone");
    }
    Ok(map)
}

impl Rig {
    fn bones(&self) -> impl Iterator<Item = (u32, &Bone)> {
        self.slots.iter().enumerate().filter_map(|(n, slot)| {
            let Slot::Bone(bone) = slot else { return None };
            Some((n as u32, bone))
        })
    }

    /// The places of each bone that `test` holds for.
    fn places(&self, test: impl Fn(&Bone) -> bool) -> Vec<Vec<u32>> {
        let mut out: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
        for (place, bone) in self.bones().filter(|(_, bone)| test(bone)) {
            out.entry(bone.id).or_default().push(place);
        }
        out.into_values().collect()
    }

    /// The new rigs that this one can be now: those on the same path, or else of the same name.
    fn successors<'a>(&self, new: &'a Rigs) -> Result<Vec<&'a Rig>, Miss> {
        let of = |test: &dyn Fn(&Rig) -> bool| -> Vec<&'a Rig> {
            let all = new.all.iter().filter(|r| r.class == self.class);
            all.filter(|r| test(r)).collect()
        };
        let mut found = of(&|r| r.path == self.path);
        if found.is_empty() {
            found = of(&|r| r.name == self.name);
        }
        if found.is_empty() {
            return miss("changed", format!("renderer `{}` is gone", self.name));
        }
        if found.iter().any(|r| r.broken) {
            let why = format!("the bones of new renderer `{}` are not known", self.name);
            return miss("incomplete", why);
        }
        Ok(found)
    }

    /// The one bone of the new rig that the bone at `place` is now.
    fn find(&self, place: u32, new: &Rig) -> Result<Now, Miss> {
        let Some(Slot::Bone(was)) = self.slots.get(place as usize) else {
            return miss("incomplete", format!("bone {place} was not read"));
        };
        let label = format!("joint `{}` of `{}`", was.name(), self.name);
        let several = |what: &str| miss("ambiguous", format!("{label} {what}"));
        let on_path = |bone: &Bone| bone.path().eq(was.path());
        let has_name = |bone: &Bone| bone.name() == was.name();

        let [own] = &self.places(on_path)[..] else {
            return several("has the same path as another old joint");
        };
        let mut found = new.places(on_path);
        let exact = !found.is_empty();
        if !exact {
            if self.places(has_name).len() > 1 {
                return several("has another path, and its name is not unique");
            }
            found = new.places(has_name);
        }
        let places = match &found[..] {
            [places] => places,
            [] if new.slots.iter().any(|s| matches!(s, Slot::Unknown)) => {
                let why = format!("{label} was not found, but not all new bones were read");
                return miss("incomplete", why);
            }
            [] => return miss("changed", format!("{label} is gone")),
            _ => return several("can be several new joints"),
        };
        let now = match &places[..] {
            [only] if own.len() == 1 => *only,
            _ if places == own => place,
            _ => return several("is in the bone array more than once"),
        };
        let Some(Slot::Bone(is)) = new.slots.get(now as usize) else {
            return several("has no bone");
        };
        let still = exact && now == place;
        was.check(is, exact, still, &label)?;
        Ok(Now { place: now, still })
    }
}

impl Bone {
    /// Refuses a new bone that contradicts this one, or that moved without all of the evidence.
    fn check(&self, is: &Bone, exact: bool, still: bool, label: &str) -> Result<(), Miss> {
        let changed = |what: &str| miss("changed", format!("{label} {what}"));
        let steps = self.below.unwrap_or(1);
        if !exact {
            // With the bone above, if there is one.
            let named = steps + usize::from(self.below.is_some());
            let tail = |bone: &Bone| -> Vec<String> {
                let names = bone.chain.iter().rev().take(named);
                names.map(|step| step.name.clone()).collect()
            };
            if tail(self) != tail(is) {
                return changed("has another parent");
            }
            if self.side() != is.side() {
                return changed("is on another side");
            }
        }
        let mut lacking = Vec::new();
        let pairs = self.chain.iter().rev().zip(is.chain.iter().rev());
        for (was, is) in pairs.take(steps) {
            match (&was.rest, &is.rest) {
                (Some(a), Some(b)) => {
                    if let Some(what) = pose_differs(a, b) {
                        let of = if was.name == self.name() {
                            String::new()
                        } else {
                            format!(" at `{}` above it", was.name)
                        };
                        return changed(&format!("has another {what}{of}"));
                    }
                }
                (None, None) if still => {}
                _ => lacking.push("rest pose"),
            }
        }
        match (&self.bind, &is.bind) {
            (Some(a), Some(b)) if a != b => return changed("has another bind pose"),
            (Some(_), Some(_)) => {}
            (None, None) if still => {}
            _ => lacking.push("bind pose"),
        }
        lacking.dedup();
        if lacking.is_empty() {
            return Ok(());
        }
        let what = if still { "cannot be checked" } else { "moved" };
        let why = format!(
            "{label} {what}, and its {} is not known in both builds",
            lacking.join(" and ")
        );
        miss("unproven", why)
    }
}

/// What differs between two local transforms.
fn pose_differs(a: &[f64; 12], b: &[f64; 12]) -> Option<&'static str> {
    const OFFSET: [usize; 3] = [3, 7, 11];
    let length = |m: &[f64; 12]| OFFSET.iter().map(|n| m[*n] * m[*n]).sum::<f64>().sqrt();
    let near = (length(a).max(length(b)) * TOLERANCE).max(LEAST_DISTANCE);
    if (length(a) - length(b)).abs() > near {
        return Some("length");
    }
    (0..12)
        .any(|n| {
            let most = if OFFSET.contains(&n) { near } else { TOLERANCE };
            (a[n] - b[n]).abs() > most
        })
        .then_some("rest pose")
}

#[cfg(test)]
mod tests {
    use super::{Side, side};

    #[test]
    fn a_side_is_a_word_of_the_name() {
        for name in [
            "LeftArm",
            "hand_l",
            "Bip01 L Hand",
            "HandL",
            "mixamorig:LeftHand",
        ] {
            assert_eq!(side(name), Some(Side::Left), "{name}");
        }
        for name in ["Right_Leg", "foot.R", "rightFoot"] {
            assert_eq!(side(name), Some(Side::Right), "{name}");
        }
        for name in ["Spine", "upright", "Root", "pelvis"] {
            assert_eq!(side(name), None, "{name}");
        }
    }
}
