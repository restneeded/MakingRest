//! The visual-data recipe of a binary: which stored facts locate the view matrix, the entity
//! list, and what is read of each entity.
//!
//! A role is a `binding` fact with the key `visual::<role>`. It names the fact that locates
//! its data and copies no address, so it is checked against the current facts every time.

use crate::facts::{FactRecord, FactWrite, facts_for, find_fact, record_facts};
use crate::projection;
use makingrest_wbcore::address::{AddressRef, PointerPath, static_path_module};
use makingrest_wbcore::ids::unhex;
use makingrest_wbcore::{Confidence, FactStatus, Source, TypedFailure, ValueType};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::str::FromStr;

const KIND: &str = "binding";
pub(crate) const PREFIX: &str = "visual::";
/// No field is this far into an entity, and no list entry is this large.
const MAX_OFFSET: u64 = 0x10_0000;
const MAX_PATH: usize = 16;
const MAX_LINKS: usize = 512;
const MAX_BONE: u32 = 4095;
/// Older visibility than this says nothing about what can be seen now.
const MAX_AGE_MS: u64 = 1000;

const INTEGERS: &[&str] = &["u8", "u16", "u32", "u64", "i8", "i16", "i32", "i64"];
const NUMBERS: &[&str] = &[
    "u8", "u16", "u32", "u64", "i8", "i16", "i32", "i64", "f32", "f64",
];
const VECTORS: &[&str] = &["f32[3]", "f64[3]"];
/// The types of `visibility`. Any value but 0 is visible.
pub const FLAGS: &[&str] = &["bool", "u8", "u16", "u32", "u64", "i8", "i16", "i32", "i64"];
/// The types of `bone_visibility`. A number has a bit for each bone index, and an array has a
/// byte for each.
pub const BONE_FLAGS: &[&str] = &["u32", "u64", "i32", "i64", "ptr", "inline"];
const ANGLES: &[&str] = &["f32[2]", "f32[3]", "f64[2]", "f64[3]"];
/// The entity under the crosshair as an index or a pointer, or a place on the screen.
const CROSSHAIRS: &[&str] = &["u32", "i32", "ptr", "f32[2]"];
/// Source2 world bones have a position at the start of each 32-byte record.
pub const SOURCE2_BONES: &str = "source2_bones";
pub const ROBRUN_RIG: &str = "robrun_rig";
const BONE_ARRAYS: &[&str] = &["ptr", "inline", SOURCE2_BONES, ROBRUN_RIG];
/// A Unity camera behind its managed object, with separate view and projection matrices.
pub const UNITY_CAMERA: &str = "unity_camera";
/// An IL2CPP `Dictionary<Int32, entity>` with 24-byte sparse entries.
pub const IL2CPP_DICTIONARY: &str = "il2cpp_dictionary_i32";
/// Exact ROB RUN scene roots behind UnityEntry.
pub const ROBRUN_CAMERA: &str = "robrun_camera";
pub const ROBRUN_ENTITIES: &str = "robrun_entities";
pub const ROBRUN_LOCAL_PLAYER: &str = "robrun_local_player";
/// The type of an `entity_list` whose place holds a pointer to a Source 2 `CGameEntitySystem`,
/// which has its entities in pages. Such a list needs a `list_stride` too, but does not use it.
pub const SOURCE2_PAGED: &str = "source2_paged";
const ENTITY_LISTS: &[&str] = &[
    "ptr",
    "inline",
    SOURCE2_PAGED,
    IL2CPP_DICTIONARY,
    ROBRUN_ENTITIES,
];
const CAMERAS: &[&str] = &["f32[16]", "f64[16]", UNITY_CAMERA, ROBRUN_CAMERA];
const LOCAL_PLAYERS: &[&str] = &["ptr", ROBRUN_LOCAL_PLAYER];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shape {
    /// One place in a module.
    Global,
    /// An offset into every entity.
    Entity,
    /// The bytes from one entry of the entity list to the next.
    Stride,
    /// Pairs of bone indexes to join.
    Links,
    /// One bone index.
    Bone,
}

/// What a recipe is for. Each one needs the roles of those before it too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    Overlay,
    /// Needs what can be seen of each entity, and how fresh that is.
    Chams,
    Aim,
}

const FEATURES: [Feature; 3] = [Feature::Overlay, Feature::Chams, Feature::Aim];

impl fmt::Display for Feature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Feature::Overlay => "overlay",
            Feature::Chams => "chams",
            Feature::Aim => "aim",
        })
    }
}

impl FromStr for Feature {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        FEATURES
            .into_iter()
            .find(|f| f.to_string() == text)
            .ok_or_else(|| format!("`{text}` is not overlay, chams, or aim"))
    }
}

pub(crate) struct Role {
    pub(crate) name: &'static str,
    pub(crate) shape: Shape,
    types: &'static [&'static str],
    /// A game can do without it, which is stored as `absent`.
    optional: bool,
    /// The first feature that needs it.
    feature: Feature,
}

impl Role {
    const fn of(self, feature: Feature) -> Role {
        Role { feature, ..self }
    }
}

const fn role(
    name: &'static str,
    shape: Shape,
    types: &'static [&'static str],
    optional: bool,
) -> Role {
    Role {
        name,
        shape,
        types,
        optional,
        feature: Feature::Overlay,
    }
}

/// Every role, in the order they are reported.
pub(crate) const ROLES: [Role; 18] = [
    role("view_matrix", Shape::Global, CAMERAS, false),
    role("entity_list", Shape::Global, ENTITY_LISTS, false),
    role("list_stride", Shape::Stride, &[], false),
    role("local_player", Shape::Global, LOCAL_PLAYERS, false),
    role("world_position", Shape::Entity, VECTORS, false),
    role("head_position", Shape::Entity, VECTORS, true),
    role("health", Shape::Entity, NUMBERS, true),
    role("armor", Shape::Entity, NUMBERS, true),
    role("team", Shape::Entity, INTEGERS, true),
    role("name", Shape::Entity, &["cstr", "wstr", "ptr"], true),
    role("skeleton_root", Shape::Entity, BONE_ARRAYS, true),
    role("bone_links", Shape::Links, &[], true),
    role("visibility", Shape::Entity, FLAGS, false).of(Feature::Chams),
    role("bone_visibility", Shape::Entity, BONE_FLAGS, true).of(Feature::Chams),
    role("visibility_generation", Shape::Entity, NUMBERS, false).of(Feature::Chams),
    role("hitbox_bone", Shape::Bone, &[], false).of(Feature::Aim),
    role("view_angles", Shape::Global, ANGLES, false).of(Feature::Aim),
    role("crosshair", Shape::Global, CROSSHAIRS, true).of(Feature::Aim),
];

fn role_named(name: &str) -> Option<&'static Role> {
    let name = match name {
        // The position of an entity is where its feet are.
        "feet" => "world_position",
        // A time and a counter both change with every update.
        "visibility_timestamp" => "visibility_generation",
        name => name,
    };
    ROLES.iter().find(|r| r.name == name)
}

/// The fact that locates a role's data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactKey {
    pub kind: String,
    pub key: String,
}

/// What is stored for a role.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoleBinding {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<FactKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ty: Option<String>,
    /// Where in a signature's bytes the instruction has its displacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operand: Option<u64>,
    /// The size of that displacement, 4 unless it is 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operand_size: Option<u64>,
    /// Where in the signature the next instruction starts. A RIP-relative displacement
    /// counts from there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<u64>,
    /// The offsets from an entity through its components to the field, whose own offset is the
    /// last one. Empty when the field is in the entity itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stride: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<(u32, u32)>>,
    /// Unity names chosen for the semantic joints, in `SemanticJoint` order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joint_names: Vec<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bone: Option<u32>,
    /// How long the visibility of an entity can be used after its generation last changed.
    /// Then it is unknown, which is not visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_ms: Option<u64>,
    /// The entity list has empty entries between its entities, so a null does not end it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sparse: bool,
    /// The game has no such data.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub absent: bool,
    #[serde(default)]
    pub evidence: Vec<String>,
}

/// Where a role's data is, or the constant itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "form", rename_all = "snake_case")]
pub enum Location {
    Address {
        address: AddressRef,
    },
    PointerPath {
        path: PointerPath,
    },
    Offset {
        offset: u64,
    },
    /// Every offset but the last is of a pointer to the next component, the first one in the
    /// entity. The last is of the field.
    ComponentPath {
        offsets: Vec<u64>,
    },
    /// The address is `next` plus the i32 at `operand`.
    AddressOperand {
        operand: AddressRef,
        next: AddressRef,
    },
    /// The offset is the signed integer of `size` bytes at `operand`.
    OffsetOperand {
        operand: AddressRef,
        size: u64,
    },
    Stride {
        stride: u64,
    },
    Links {
        links: Vec<(u32, u32)>,
        /// Unity names chosen for the semantic joints, in `SemanticJoint` order.
        joint_names: Vec<Option<String>>,
    },
    Bone {
        bone: u32,
    },
    Absent,
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Location::Address { address } => write!(f, "{address}"),
            Location::PointerPath { path } => {
                write!(f, "[{}]", path.base)?;
                path.offsets
                    .iter()
                    .try_for_each(|o| write!(f, " -> +0x{o:x}"))
            }
            Location::Offset { offset } => write!(f, "+0x{offset:x}"),
            Location::ComponentPath { offsets } => {
                let offsets: Vec<String> = offsets.iter().map(|o| format!("+0x{o:x}")).collect();
                f.write_str(&offsets.join(" -> "))
            }
            Location::AddressOperand { operand, next } => write!(f, "{next} + i32[{operand}]"),
            Location::OffsetOperand { operand, size } => write!(f, "+i{}[{operand}]", size * 8),
            Location::Stride { stride } => write!(f, "0x{stride:x}"),
            Location::Links { links, .. } => {
                let links: Vec<String> = links.iter().map(|(a, b)| format!("{a}-{b}")).collect();
                f.write_str(&links.join(" "))
            }
            Location::Bone { bone } => write!(f, "bone {bone}"),
            Location::Absent => f.write_str("absent in this game"),
        }
    }
}

/// A role whose data can be read now.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReadyRole {
    pub role: &'static str,
    /// The location as text, such as `game.exe+0x10` or `+0x18`.
    pub at: String,
    pub location: Location,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ty: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// The visibility is unknown when this has not changed for so long.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_age_ms: Option<u64>,
    /// A null entry of the entity list is skipped and does not end it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sparse: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceFact>,
    pub status: FactStatus,
    /// The binary the role was carried from by its signature.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub carried_from: Option<String>,
}

impl fmt::Display for ReadyRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} = {}", self.role, self.at)?;
        if let Some(ty) = &self.ty {
            write!(f, " {ty}")?;
        }
        if let Some(min) = self.min {
            write!(f, " min {min}")?;
        }
        if let Some(max) = self.max {
            write!(f, " max {max}")?;
        }
        if let Some(age) = self.max_age_ms {
            write!(f, " unknown after {age} ms without a change")?;
        }
        if self.sparse {
            f.write_str(" sparse")?;
        }
        if let Some(source) = &self.source {
            write!(f, " | {} `{}`", source.kind, source.key)?;
        }
        if let Some(from) = &self.carried_from {
            write!(f, " [carried from {}]", from.get(..16).unwrap_or(from))?;
        }
        Ok(())
    }
}

/// The current fact behind a role.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SourceFact {
    pub fact_id: i64,
    pub kind: String,
    pub key: String,
    pub status: FactStatus,
    pub confidence: Confidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InvalidRole {
    pub role: &'static str,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FeatureStatus {
    pub feature: Feature,
    pub status: &'static str,
    /// The roles it needs that are missing or invalid.
    pub lacks: Vec<&'static str>,
}

/// Whether a binary has everything a visual feature reads, and what it lacks if not.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VisualStatus {
    /// `READY`, `VISIBILITY_MISSING` when only visibility roles are missing or invalid, or
    /// `INCOMPLETE`.
    pub status: &'static str,
    /// What `status` and `missing` are for: the feature that was asked for, or a later one
    /// that the recipe has a role of.
    pub feature: Feature,
    /// `READY` or `VISIBILITY_MISSING`, whatever else is missing.
    pub visibility: &'static str,
    pub features: Vec<FeatureStatus>,
    pub missing: Vec<&'static str>,
    pub invalid: Vec<InvalidRole>,
    pub roles: Vec<ReadyRole>,
}

impl VisualStatus {
    pub fn ready(&self) -> bool {
        self.missing.is_empty() && self.invalid.is_empty()
    }

    /// `READY` with where each role is, or only the roles that are missing or invalid.
    /// Without `details` it has no locations and no reasons.
    pub(crate) fn brief(&self, details: bool) -> String {
        let mut text = format!("Visual data: {} for {}", self.status, self.feature);
        let others: Vec<String> = self
            .features
            .iter()
            .filter(|f| self.ready() && f.feature > self.feature)
            .map(|f| format!("{} {}", f.feature, f.status))
            .collect();
        if !others.is_empty() {
            text.push_str(&format!(" only; {}", others.join(", ")));
        }
        if !self.missing.is_empty() {
            text.push_str(&format!("; missing {}", self.missing.join(", ")));
        }
        if !self.invalid.is_empty() {
            let invalid: Vec<String> = self
                .invalid
                .iter()
                .map(|r| match details {
                    true => format!("{} ({})", r.role, r.reason),
                    false => r.role.to_string(),
                })
                .collect();
            text.push_str(&format!("; invalid {}", invalid.join(", ")));
        }
        if details && self.ready() {
            text.push('\n');
            for role in &self.roles {
                text.push_str(&format!("- {role}\n"));
            }
        } else {
            text.push_str(" (`goal visual-status` has the details)\n");
        }
        text
    }
}

/// A role as it is stored, or as a batch would store it.
#[derive(Clone)]
pub(crate) struct Stored {
    pub(crate) binding: Result<RoleBinding, String>,
    pub(crate) status: FactStatus,
    pub(crate) carried_from: Option<String>,
}

pub(crate) type Stores = BTreeMap<&'static str, Stored>;

/// Whether `fact` stores a visual role.
pub fn is_role(fact: &FactRecord) -> bool {
    stored_role(fact).is_some()
}

fn stored_role(fact: &FactRecord) -> Option<&'static Role> {
    let name = fact.key.strip_prefix(PREFIX)?;
    (fact.kind == KIND && fact.value.get("role").is_some())
        .then(|| ROLES.iter().find(|r| r.name == name))
        .flatten()
}

/// The role that the fact binds.
pub(crate) fn role_name(fact: &FactRecord) -> Option<&'static str> {
    stored_role(fact).map(|role| role.name)
}

/// Whether the role is valid with these facts, apart from the other roles it needs.
pub(crate) fn accepts(name: &str, facts: &[FactRecord]) -> bool {
    stores(facts).iter().all(|(role, stored)| {
        let binding = stored.binding.as_ref();
        role_named(role)
            .zip(binding.ok())
            .is_some_and(|(role, binding)| check(role, binding, stored, facts).is_ok())
    }) && role_named(name).is_some()
}

pub(crate) fn stores(facts: &[FactRecord]) -> Stores {
    facts
        .iter()
        .filter_map(|fact| {
            let binding = match unusable(fact) {
                Some(why) => Err(format!("the role is {why}")),
                None => serde_json::from_value(fact.value.clone())
                    .map_err(|e| format!("the stored role cannot be read: {e}")),
            };
            Some((
                stored_role(fact)?.name,
                Stored {
                    binding,
                    status: fact.status,
                    carried_from: fact.carried_from.clone(),
                },
            ))
        })
        .collect()
}

fn unusable(fact: &FactRecord) -> Option<String> {
    if fact.stale {
        let reason = fact.stale_reason.as_deref();
        Some(format!("stale: {}", reason.unwrap_or("needs confirmation")))
    } else if fact.status == FactStatus::Refuted {
        Some("refuted".into())
    } else {
        None
    }
}

/// The recipe of a binary checked against its current facts, for `feature` at least.
pub fn visual_status(
    conn: &Connection,
    binary_id: &str,
    feature: Feature,
) -> Result<VisualStatus, TypedFailure> {
    let facts = projection::facts(conn, binary_id, None)?;
    Ok(evaluate(&stores(&facts), &facts, feature))
}

/// The same from the binary's current facts, for the features the recipe has roles of.
pub fn status_of(facts: &[FactRecord]) -> VisualStatus {
    evaluate(&stores(facts), facts, Feature::Overlay)
}

fn status_text(lacks: &[&'static str]) -> &'static str {
    let visibility = |name: &&str| {
        ROLES
            .iter()
            .any(|r| r.name == *name && r.feature == Feature::Chams)
    };
    if lacks.is_empty() {
        "READY"
    } else if lacks.iter().all(visibility) {
        "VISIBILITY_MISSING"
    } else {
        "INCOMPLETE"
    }
}

pub(crate) fn evaluate(stores: &Stores, facts: &[FactRecord], asked: Feature) -> VisualStatus {
    let mut roles: Vec<ReadyRole> = Vec::new();
    let mut missing = Vec::new();
    let mut invalid = Vec::new();
    let mut places: BTreeMap<String, &'static str> = BTreeMap::new();
    for role in &ROLES {
        // `ROLES` has the role that another one depends on before it.
        let find = |name: &str| roles.iter().find(|r| r.role == name);
        let Some(stored) = stores.get(role.name) else {
            let no_bones = matches!(role.name, "bone_links" | "bone_visibility")
                && find("skeleton_root").is_some_and(|r| r.location == Location::Absent);
            if !no_bones {
                missing.push(role.name);
            }
            continue;
        };
        let checked = stored.binding.clone().and_then(|binding| {
            let parent = match role.name {
                _ if binding.absent => None,
                "list_stride" => Some("entity_list"),
                "bone_links" | "bone_visibility" | "hitbox_bone" => Some("skeleton_root"),
                "visibility_generation" => Some("visibility"),
                _ => None,
            };
            if let Some(parent) = parent
                && find(parent).is_none_or(|r| r.location == Location::Absent)
            {
                return Err(format!("it needs a valid {parent}"));
            }
            let (ready, place) = check(role, &binding, stored, facts)?;
            if let Location::Bone { bone } = ready.location {
                let bits = match find("bone_visibility").and_then(|r| r.ty.as_deref()) {
                    Some("u32" | "i32") => 32,
                    Some("u64" | "i64") => 64,
                    _ => u32::MAX,
                };
                if bone >= bits {
                    return Err(format!(
                        "bone {bone} is not one of the {bits} bits of bone_visibility"
                    ));
                }
            }
            if let Some(place) = place
                && let Some(other) = places.insert(place, role.name)
            {
                return Err(format!("it is at the same place as {other}"));
            }
            Ok(ready)
        });
        match checked {
            Ok(ready) => roles.push(ready),
            Err(reason) => invalid.push(InvalidRole {
                role: role.name,
                reason,
            }),
        }
    }
    // A recipe with one role of a feature is for that feature, also when the role went stale.
    let feature = ROLES
        .iter()
        .filter(|role| {
            stores
                .get(role.name)
                .is_some_and(|s| !s.binding.as_ref().is_ok_and(|b| b.absent))
        })
        .map(|role| role.feature)
        .fold(asked, Feature::max);
    let lacks = |needed: &dyn Fn(Feature) -> bool| -> Vec<&'static str> {
        ROLES
            .iter()
            .filter(|role| needed(role.feature))
            .map(|role| role.name)
            .filter(|name| missing.contains(name) || invalid.iter().any(|r| r.role == *name))
            .collect()
    };
    let features = FEATURES.map(|feature| {
        let lacks = lacks(&|needed| needed <= feature);
        FeatureStatus {
            feature,
            status: status_text(&lacks),
            lacks,
        }
    });
    let status = status_text(&lacks(&|needed| needed <= feature));
    let visibility = status_text(&lacks(&|needed| needed == Feature::Chams));
    let needed = |name: &&str| {
        ROLES
            .iter()
            .any(|r| r.name == *name && r.feature <= feature)
    };
    VisualStatus {
        status,
        feature,
        visibility,
        features: features.into(),
        missing: missing.iter().copied().filter(needed).collect(),
        invalid,
        roles,
    }
}

/// Checks one role on its own. The text identifies the place, for the roles that must not
/// share one.
fn check(
    role: &'static Role,
    binding: &RoleBinding,
    stored: &Stored,
    facts: &[FactRecord],
) -> Result<(ReadyRole, Option<String>), String> {
    only_its_own_settings(role, binding)?;
    let mut ready = ReadyRole {
        role: role.name,
        at: String::new(),
        location: Location::Absent,
        ty: None,
        min: binding.min,
        max: binding.max,
        max_age_ms: binding.max_age_ms,
        sparse: binding.sparse,
        source: None,
        status: stored.status,
        carried_from: stored.carried_from.clone(),
    };
    let mut place = None;
    if !binding.absent {
        ready.location = match role.shape {
            Shape::Stride => Location::Stride {
                stride: stride(binding)?,
            },
            Shape::Links => {
                if !binding.joint_names.is_empty() && binding.joint_names.len() != 22 {
                    return Err("joint_names must have one entry for each semantic joint".into());
                }
                Location::Links {
                    links: links(binding)?,
                    joint_names: binding.joint_names.clone(),
                }
            }
            Shape::Bone => Location::Bone {
                bone: binding
                    .bone
                    .filter(|bone| *bone <= MAX_BONE)
                    .ok_or_else(|| format!("it needs a bone from 0 to {MAX_BONE}"))?,
            },
            Shape::Global | Shape::Entity => {
                let source = binding
                    .source
                    .as_ref()
                    .ok_or("it needs the kind and key of the fact that locates it")?;
                let fact = facts
                    .iter()
                    .find(|f| f.kind == source.kind && f.key == source.key)
                    .ok_or_else(|| {
                        format!("this binary has no {} fact `{}`", source.kind, source.key)
                    })?;
                if let Some(why) = unusable(fact) {
                    return Err(format!("{} `{}` is {why}", fact.kind, fact.key));
                }
                let ty = role_type(role, binding, fact)?;
                range(binding, &ty)?;
                if role.name == "visibility_generation"
                    && !binding
                        .max_age_ms
                        .is_some_and(|age| (1..=MAX_AGE_MS).contains(&age))
                {
                    return Err(format!(
                        "it needs max_age_ms from 1 to {MAX_AGE_MS}, after which the visibility is unknown"
                    ));
                }
                let mut location = locate(role, binding, fact)?;
                if !binding.path.is_empty() {
                    location = component_path(&binding.path, &location)?;
                }
                if role.name != "local_player"
                    && !matches!(ty.as_str(), ROBRUN_CAMERA | ROBRUN_ENTITIES)
                {
                    // The local player can be the first entry of the list. An offset is only
                    // the same place within one class, also as a path of one offset. A longer
                    // path starts at the entity, whatever the class of its field.
                    let in_class = match &location {
                        Location::Offset { .. } => true,
                        Location::ComponentPath { offsets } => offsets.len() == 1,
                        _ => false,
                    };
                    let class = match fact.key.rsplit_once("::") {
                        _ if !in_class => "",
                        Some((class, _)) => class,
                        None => fact.key.as_str(),
                    };
                    place = Some(format!("{class} {location}"));
                }
                ready.ty = Some(ty);
                ready.source = Some(SourceFact {
                    fact_id: fact.id,
                    kind: fact.kind.clone(),
                    key: fact.key.clone(),
                    status: fact.status,
                    confidence: fact.confidence,
                });
                location
            }
        };
    }
    ready.at = ready.location.to_string();
    Ok((ready, place))
}

/// Refuses settings that would be ignored.
fn only_its_own_settings(role: &Role, binding: &RoleBinding) -> Result<(), String> {
    let located = matches!(role.shape, Shape::Global | Shape::Entity) && !binding.absent;
    let ranged = located && matches!(role.name, "health" | "armor" | "team");
    let settings = [
        ("kind and key", binding.source.is_some(), located),
        ("ty", binding.ty.is_some(), located),
        ("operand", binding.operand.is_some(), located),
        ("operand_size", binding.operand_size.is_some(), located),
        ("next", binding.next.is_some(), located),
        (
            "path",
            !binding.path.is_empty(),
            role.shape == Shape::Entity && !binding.absent,
        ),
        ("min", binding.min.is_some(), ranged),
        ("max", binding.max.is_some(), ranged),
        (
            "stride",
            binding.stride.is_some(),
            role.shape == Shape::Stride && !binding.absent,
        ),
        (
            "links",
            binding.links.is_some(),
            role.shape == Shape::Links && !binding.absent,
        ),
        ("bone", binding.bone.is_some(), role.shape == Shape::Bone),
        (
            "max_age_ms",
            binding.max_age_ms.is_some(),
            role.name == "visibility_generation",
        ),
        ("sparse", binding.sparse, role.name == "entity_list"),
    ];
    if binding.absent && !role.optional {
        return Err("it cannot be absent".into());
    }
    match settings.iter().find(|(_, given, used)| *given && !used) {
        Some((name, ..)) if binding.absent => Err(format!("it is absent, so it takes no {name}")),
        Some((name, ..)) => Err(format!("it takes no {name}")),
        None => Ok(()),
    }
}

fn stride(binding: &RoleBinding) -> Result<u64, String> {
    let stride = binding.stride.ok_or("it needs a stride")?;
    if stride == 0 || stride > MAX_OFFSET {
        return Err(format!("stride {stride} is not from 1 to {MAX_OFFSET}"));
    }
    Ok(stride)
}

fn links(binding: &RoleBinding) -> Result<Vec<(u32, u32)>, String> {
    let links = binding.links.clone().ok_or("it needs links")?;
    if links.is_empty() || links.len() > MAX_LINKS {
        return Err(format!("it needs from 1 to {MAX_LINKS} links"));
    }
    let mut seen = HashSet::new();
    for &(a, b) in &links {
        if a == b {
            return Err(format!("link {a}-{b} joins a bone to itself"));
        }
        if a.max(b) > MAX_BONE {
            return Err(format!("link {a}-{b} has a bone index over {MAX_BONE}"));
        }
        if !seen.insert((a.min(b), a.max(b))) {
            return Err(format!("link {a}-{b} is there twice"));
        }
    }
    Ok(links)
}

/// `float[3]` as `f32[3]`; `None` for a type that is not one of the workbench's.
fn canonical(ty: &str) -> Option<String> {
    let ty = ty.trim();
    if matches!(
        ty,
        "inline"
            | SOURCE2_PAGED
            | SOURCE2_BONES
            | ROBRUN_RIG
            | UNITY_CAMERA
            | IL2CPP_DICTIONARY
            | ROBRUN_CAMERA
            | ROBRUN_ENTITIES
            | ROBRUN_LOCAL_PLAYER
    ) {
        return Some(ty.into());
    }
    let (element, count) = match ty.split_once('[') {
        Some((element, count)) => {
            let count: usize = count.strip_suffix(']')?.trim().parse().ok()?;
            (element, format!("[{count}]"))
        }
        None => (ty, String::new()),
    };
    let element: ValueType = element.parse().ok()?;
    Some(format!("{element}{count}"))
}

/// The role's type, which must be one it can have and must agree with the fact's own.
fn role_type(role: &Role, binding: &RoleBinding, fact: &FactRecord) -> Result<String, String> {
    let known = ["ty", "type"]
        .iter()
        .find_map(|name| fact.value.get(name).and_then(Value::as_str))
        .and_then(canonical);
    let allowed = role.types.join(", ");
    let ty = match &binding.ty {
        Some(ty) => canonical(ty).filter(|ty| role.types.contains(&ty.as_str())),
        None => known.clone().filter(|ty| role.types.contains(&ty.as_str())),
    }
    .ok_or_else(|| match &binding.ty {
        Some(ty) => format!("type `{ty}` is not one of {allowed}"),
        None => format!("it needs a ty, one of {allowed}"),
    })?;
    // A vector is often stored as its first number, and a pointer as an integer.
    let element = |ty: &str| ty.split('[').next().unwrap_or_default().to_string();
    if let Some(known) = known
        && ty != "inline"
        && element(&known) != element(&ty)
        && !matches!(
            (ty.as_str(), known.as_str()),
            (
                "ptr"
                    | SOURCE2_PAGED
                    | SOURCE2_BONES
                    | ROBRUN_RIG
                    | UNITY_CAMERA
                    | IL2CPP_DICTIONARY
                    | ROBRUN_CAMERA
                    | ROBRUN_ENTITIES
                    | ROBRUN_LOCAL_PLAYER,
                "u64"
            ) | (
                SOURCE2_PAGED
                    | SOURCE2_BONES
                    | ROBRUN_RIG
                    | UNITY_CAMERA
                    | IL2CPP_DICTIONARY
                    | ROBRUN_CAMERA
                    | ROBRUN_ENTITIES
                    | ROBRUN_LOCAL_PLAYER,
                "ptr"
            )
        )
    {
        return Err(format!(
            "type `{ty}` does not agree with `{known}` of {} `{}`",
            fact.kind, fact.key
        ));
    }
    Ok(ty)
}

fn range(binding: &RoleBinding, ty: &str) -> Result<(), String> {
    let (low, high) = match ty {
        "u8" => (0.0, u8::MAX as f64),
        "u16" => (0.0, u16::MAX as f64),
        "u32" => (0.0, u32::MAX as f64),
        "u64" => (0.0, u64::MAX as f64),
        "i8" => (i8::MIN as f64, i8::MAX as f64),
        "i16" => (i16::MIN as f64, i16::MAX as f64),
        "i32" => (i32::MIN as f64, i32::MAX as f64),
        "i64" => (i64::MIN as f64, i64::MAX as f64),
        "f32" => (f32::MIN as f64, f32::MAX as f64),
        _ => (f64::MIN, f64::MAX),
    };
    for value in [binding.min, binding.max].into_iter().flatten() {
        if !(low..=high).contains(&value) {
            return Err(format!("{value} does not fit in {ty}"));
        }
    }
    if let (Some(min), Some(max)) = (binding.min, binding.max)
        && min >= max
    {
        return Err(format!("min {min} is not below max {max}"));
    }
    Ok(())
}

fn locate(role: &Role, binding: &RoleBinding, fact: &FactRecord) -> Result<Location, String> {
    if fact.kind == "signature" {
        return locate_signature(role, binding, fact);
    }
    if binding.operand.is_some() || binding.operand_size.is_some() || binding.next.is_some() {
        return Err("operand, operand_size and next are only for a signature".into());
    }
    let named = format!("{} `{}`", fact.kind, fact.key);
    if role.shape == Shape::Entity {
        if !["field", "binding"].contains(&fact.kind.as_str()) {
            return Err(format!(
                "{named} is one address, not an offset into every entity; use a field, a binding of a known field, or a signature"
            ));
        }
        let offset = fact
            .value
            .get("offset")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("{named} has no offset"))?;
        return Ok(Location::Offset {
            offset: entity_offset(offset as i128)?,
        });
    }
    let in_module = |address: &AddressRef| match address {
        // `mem ptr` names an address outside every module this way.
        AddressRef::ModuleRva { module, .. } if module == "abs" => false,
        AddressRef::ModuleRva { rva, .. } => (1..=u32::MAX as u64).contains(rva),
        AddressRef::Absolute { .. } => false,
    };
    let lasting = |address: AddressRef| {
        if in_module(&address) {
            Ok(address)
        } else {
            Err(format!(
                "{named} is not in a module, so it does not last past this launch"
            ))
        }
    };
    let parsed = |value: &Value| serde_json::from_value::<AddressRef>(value.clone()).ok();
    match fact.kind.as_str() {
        "binding" => {
            let address = fact
                .value
                .get("address")
                .and_then(parsed)
                .ok_or_else(|| format!("{named} has no address"))?;
            Ok(Location::Address {
                address: lasting(address)?,
            })
        }
        "finding" => match fact.value.get("pointer_path") {
            Some(path) => {
                let path: PointerPath = serde_json::from_value(path.clone())
                    .map_err(|e| format!("{named} has a pointer path that cannot be read: {e}"))?;
                lasting(path.base.clone())?;
                Ok(Location::PointerPath { path })
            }
            None => {
                let address = AddressRef::parse_loose(&fact.key, None)
                    .map_err(|_| format!("{named} has no address"))?;
                Ok(Location::Address {
                    address: lasting(address)?,
                })
            }
        },
        "field" if fact.value.get("static_path").is_some() => {
            let path = static_path(&fact.value["static_path"])
                .map_err(|why| format!("{named} has a static path that cannot be read: {why}"))?;
            lasting(path.base.clone())?;
            Ok(Location::PointerPath { path })
        }
        _ => Err(format!(
            "{named} does not locate it; use a binding, a finding, or a signature"
        )),
    }
}

/// The path to a static field, stored as
/// `{"module": "Game.exe", "base_rva": "0x5000", "offsets": ["0xb8", "0x8"]}`. An IL2CPP one
/// has no module.
fn static_path(value: &Value) -> Result<PointerPath, String> {
    let hex = |value: &Value| {
        value
            .as_str()
            .and_then(|text| text.strip_prefix("0x"))
            .filter(|digits| digits.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|digits| u64::from_str_radix(digits, 16).ok())
            .ok_or_else(|| format!("{value} is not a hexadecimal number"))
    };
    let base = hex(value.get("base_rva").ok_or("it has no base_rva")?)?;
    let offsets = value
        .get("offsets")
        .and_then(Value::as_array)
        .ok_or("it has no list of offsets")?
        .iter()
        .map(hex)
        .collect::<Result<_, _>>()?;
    Ok(PointerPath::new(
        AddressRef::module_rva(static_path_module(value)?, base),
        offsets,
    ))
}

/// A signature marks code. Its instruction has the offset of a field, or the distance to a
/// global.
fn locate_signature(
    role: &Role,
    binding: &RoleBinding,
    fact: &FactRecord,
) -> Result<Location, String> {
    let named = format!("signature `{}`", fact.key);
    let text = |name: &str| fact.value.get(name).and_then(Value::as_str);
    let bytes = unhex(text("bytes").unwrap_or_default()).unwrap_or_default();
    let mask = unhex(text("mask").unwrap_or_default()).unwrap_or_default();
    let anchor = fact.value.get("anchor_rva").and_then(Value::as_u64);
    let (Some(anchor), Some(module)) = (anchor, text("module_hint").filter(|m| !m.is_empty()))
    else {
        return Err(format!("{named} has no module or RVA"));
    };
    if bytes.is_empty() || bytes.len() != mask.len() || !(1..=u32::MAX as u64).contains(&anchor) {
        return Err(format!("{named} is not a usable signature"));
    }
    let operand = binding
        .operand
        .ok_or_else(|| format!("{named} marks code, so it needs the operand to read"))?;
    let size = binding.operand_size.unwrap_or(4);
    if size != 4 && size != 1 {
        return Err(format!("operand_size {size} is not 1 or 4"));
    }
    let end = operand
        .checked_add(size)
        .filter(|end| *end <= bytes.len() as u64)
        .ok_or_else(|| {
            format!(
                "operand {operand} of {size} bytes is not within the {} bytes of {named}",
                bytes.len()
            )
        })?;
    let span = operand as usize..end as usize;
    // A carried signature can have the old binary's bytes where its mask matches anything.
    let known = (fact.carried_from.is_none() || mask[span.clone()].iter().all(|m| *m == 0xFF))
        .then(|| match &bytes[span] {
            [a, b, c, d] => i32::from_le_bytes([*a, *b, *c, *d]) as i128,
            byte => byte[0] as i8 as i128,
        });
    let operand = AddressRef::module_rva(module, anchor + operand);
    if role.shape == Shape::Entity {
        if binding.next.is_some() {
            return Err("next is only for a place in a module".into());
        }
        return Ok(match known {
            Some(offset) => Location::Offset {
                offset: entity_offset(offset)?,
            },
            None => Location::OffsetOperand { operand, size },
        });
    }
    if size != 4 {
        return Err("a place in a module needs an operand of 4 bytes".into());
    }
    // At most an immediate of 4 bytes follows the displacement.
    let next = binding
        .next
        .filter(|next| (end..=end + 4).contains(next))
        .ok_or_else(|| {
            format!(
                "it needs next, where the instruction after the operand starts, from {end} to {}",
                end + 4
            )
        })?;
    let next = anchor + next;
    Ok(match known {
        Some(distance) => {
            let rva = u32::try_from(next as i128 + distance)
                .ok()
                .filter(|rva| *rva != 0)
                .ok_or_else(|| format!("the operand of {named} points out of the module"))?;
            Location::Address {
                address: AddressRef::module_rva(module, rva as u64),
            }
        }
        None => Location::AddressOperand {
            operand,
            next: AddressRef::module_rva(module, next),
        },
    })
}

fn entity_offset(offset: i128) -> Result<u64, String> {
    u64::try_from(offset)
        .ok()
        .filter(|offset| *offset <= MAX_OFFSET)
        .ok_or_else(|| format!("offset {offset} is not from 0 to {MAX_OFFSET}"))
}

/// The path to a field that `field` locates in its own component.
fn component_path(path: &[u64], field: &Location) -> Result<Location, String> {
    if path.len() > MAX_PATH {
        return Err(format!("it needs a path of 1 to {MAX_PATH} offsets"));
    }
    for offset in path {
        entity_offset(*offset as i128).map_err(|why| format!("path {why}"))?;
    }
    let Location::Offset { offset } = field else {
        return Err(format!(
            "its path cannot be checked, because the offset of the field is not known: {field}"
        ));
    };
    match path.last() {
        Some(last) if last == offset => Ok(Location::ComponentPath {
            offsets: path.to_vec(),
        }),
        last => Err(format!(
            "its path ends at +0x{:x}, but the field is at +0x{offset:x}",
            last.copied().unwrap_or_default()
        )),
    }
}

/// Stores every role in one transaction, or none when one is not valid together with the
/// roles and facts the binary has. `confirm` has the roles a person or a second read
/// confirmed. Returns the stored facts and the recipe with them.
pub fn bind_roles(
    conn: &mut Connection,
    binary_id: &str,
    bindings: Vec<(RoleBinding, bool)>,
    source: &Source,
) -> Result<(Vec<FactRecord>, VisualStatus), TypedFailure> {
    let refuse = |at: usize, name: &str, reason: &str| {
        TypedFailure::invalid_argument(
            format!("batch entry {at}: {name}: {reason}"),
            "see `makingrest-wb goal visual-status` and `makingrest-wb db find` for the facts of this binary",
        )
    };
    let facts = projection::facts(conn, binary_id, None)?;
    let before = stores(&facts);
    let mut after = before.clone();
    let mut writes = Vec::with_capacity(bindings.len());
    let mut entries: BTreeMap<&'static str, usize> = BTreeMap::new();
    for (at, (mut binding, confirm)) in bindings.into_iter().enumerate() {
        let Some(role) = role_named(&binding.role) else {
            let names: Vec<&str> = ROLES.iter().map(|r| r.name).collect();
            let reason = format!("it is not one of {}", names.join(", "));
            return Err(refuse(at, &binding.role, &reason));
        };
        if let Some(first) = entries.insert(role.name, at) {
            return Err(refuse(
                at,
                role.name,
                &format!("entry {first} binds it too"),
            ));
        }
        binding.role = role.name.to_string();
        if let (Some(source), None) = (&binding.source, &binding.ty) {
            // The type a fact has now is stored, so that a later change of it is noticed.
            binding.ty = facts
                .iter()
                .find(|f| f.kind == source.kind && f.key == source.key)
                .and_then(|fact| role_type(role, &binding, fact).ok());
        } else if let Some(ty) = binding.ty.as_deref().and_then(canonical) {
            binding.ty = Some(ty);
        }
        let status = if confirm {
            FactStatus::Confirmed
        } else {
            FactStatus::Observed
        };
        // The confirmed revision would stay the current one.
        if !confirm
            && let Some(Stored {
                binding: Ok(old),
                status: FactStatus::Confirmed,
                ..
            }) = before.get(role.name)
            && (RoleBinding {
                evidence: Vec::new(),
                ..old.clone()
            }) != (RoleBinding {
                evidence: Vec::new(),
                ..binding.clone()
            })
        {
            let reason = "it is confirmed; two evidence items or confirm are needed to change it";
            return Err(refuse(at, role.name, reason));
        }
        let confidence = if confirm {
            Confidence::High
        } else {
            Confidence::Medium
        };
        writes.push(role_write(
            binary_id, role, &binding, status, confidence, source,
        )?);
        after.insert(
            role.name,
            Stored {
                binding: Ok(binding),
                status,
                carried_from: None,
            },
        );
    }
    let was = evaluate(&before, &facts, Feature::Overlay);
    for InvalidRole { role, reason } in evaluate(&after, &facts, Feature::Overlay).invalid {
        if let Some(at) = entries.get(role) {
            return Err(refuse(*at, role, &reason));
        }
        if was.roles.iter().any(|r| r.role == role) {
            return Err(TypedFailure::invalid_argument(
                format!("the batch would make {role} invalid: {reason}"),
                format!("bind {role} in the same batch"),
            ));
        }
    }
    let written = record_facts(conn, &writes)?;
    Ok((written, visual_status(conn, binary_id, Feature::Overlay)?))
}

pub(crate) fn role_write(
    binary_id: &str,
    role: &Role,
    binding: &RoleBinding,
    status: FactStatus,
    confidence: Confidence,
    source: &Source,
) -> Result<FactWrite, TypedFailure> {
    Ok(FactWrite {
        binary_id: binary_id.to_string(),
        kind: KIND.into(),
        key: format!("{PREFIX}{}", role.name),
        value: serde_json::to_value(binding).map_err(|e| {
            TypedFailure::invalid_argument(
                format!("could not encode {}: {e}", role.name),
                "use finite numbers",
            )
        })?,
        status,
        confidence,
        source: source.clone(),
        evidence: Some(binding.evidence.join(", ")),
        carried_from: None,
    })
}

/// Brings the roles of `from` that its carried signatures locate to `to`, with the stride,
/// links or bone that belong to them and the roles the game does without. A role `to` has in any
/// state is left alone, and one that is not valid there stays missing. Returns their names.
pub(crate) fn carry_roles(
    conn: &mut Connection,
    from: &str,
    to: &str,
    source: &Source,
) -> Result<Vec<String>, TypedFailure> {
    // A shared role is of `from` only, and must not hide the local one that can follow. One
    // that was withdrawn does not follow.
    let mut old = stores(&facts_for(conn, from)?);
    for fact in projection::facts(conn, from, Some(KIND))? {
        if let Some(name) = role_name(&fact)
            && projection::is_withdrawn(&fact)
        {
            old.remove(name);
        }
    }
    if old.is_empty() {
        return Ok(Vec::new());
    }
    let facts = projection::facts(conn, to, None)?;
    let mut merged = stores(&facts);
    let mut candidates: Vec<(&'static Role, RoleBinding)> = Vec::new();
    for role in &ROLES {
        if merged.contains_key(role.name) {
            continue;
        }
        let Some(Stored {
            binding: Ok(binding),
            ..
        }) = old.get(role.name)
        else {
            continue;
        };
        let has = |name: &str| candidates.iter().any(|(r, _)| r.name == name);
        let follows = binding.absent
            || match role.shape {
                Shape::Stride => has("entity_list"),
                Shape::Links | Shape::Bone => has("skeleton_root"),
                Shape::Global | Shape::Entity => match &binding.source {
                    Some(key) if key.kind == "signature" => {
                        same_signature(conn, from, to, &key.key)?
                    }
                    _ => false,
                },
            };
        if follows {
            merged.insert(
                role.name,
                Stored {
                    binding: Ok(binding.clone()),
                    status: FactStatus::Inferred,
                    carried_from: Some(from.to_string()),
                },
            );
            candidates.push((role, binding.clone()));
        }
    }
    let valid = evaluate(&merged, &facts, Feature::Overlay).roles;
    let mut writes = Vec::new();
    let mut names = Vec::new();
    for (role, binding) in candidates {
        if valid.iter().any(|r| r.role == role.name) {
            let mut write = role_write(
                to,
                role,
                &binding,
                FactStatus::Inferred,
                Confidence::Medium,
                source,
            )?;
            write.evidence = Some(format!("carried_from:{from}"));
            write.carried_from = Some(from.to_string());
            writes.push(write);
            names.push(role.name.to_string());
        }
    }
    record_facts(conn, &writes)?;
    Ok(names)
}

/// Whether both binaries have the same bytes and mask under this name. A signature made anew
/// on the new binary can mark another instruction, where the operand means nothing.
fn same_signature(
    conn: &Connection,
    from: &str,
    to: &str,
    key: &str,
) -> Result<bool, TypedFailure> {
    let (Some(old), Some(new)) = (
        find_fact(conn, from, "signature", key)?,
        find_fact(conn, to, "signature", key)?,
    ) else {
        return Ok(false);
    };
    Ok(old.status != FactStatus::Refuted
        && ["bytes", "mask"]
            .iter()
            .all(|name| old.value.get(name) == new.value.get(name)))
}
