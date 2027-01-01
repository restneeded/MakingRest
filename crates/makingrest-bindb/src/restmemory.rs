//! The closed RestMemory artifact envelope of `docs/restmemory-contract.md`.
//!
//! Every artifact is untrusted data. Deserializing one validates it, and nothing in it can
//! hold free text, code, or a path. This module checks artifacts, makes them from facts, and
//! joins those of a local binary DB with the shared ones it has cached: it stores and sends
//! nothing.

use crate::BinaryDb;
use crate::facts::{BinaryRow, FactRecord};
use crate::visual::{self, Location, ReadyRole, RoleBinding};
use makingrest_wbcore::address::AddressRef;
use makingrest_wbcore::ids::unhex;
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{FactStatus, TypedFailure};
use serde::de::value::{Error as ValueError, MapAccessDeserializer, StrDeserializer};
use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::marker::PhantomData;

/// The version of the artifacts that are made here. Those of [`FIRST_SCHEMA_VERSION`] are
/// still read, and written again exactly as they were.
pub const SCHEMA_VERSION: u32 = 2;
/// The version from before artifacts had `provenance` and `learned_at`.
pub const FIRST_SCHEMA_VERSION: u32 = 1;
/// The largest JSON text of one artifact that is parsed.
pub const MAX_ARTIFACT_BYTES: usize = 64 * 1024;
pub const MAX_KEY: usize = 128;
pub const MAX_PATH: usize = 16;
pub const MAX_MATRIX: usize = 16;
pub const MAX_SIGNATURE: usize = 128;
pub const MAX_LINKS: usize = 512;
pub const MAX_BONE: u32 = 4095;
pub const MAX_JOINTS: usize = 64;

/// Why an artifact was rejected. No message repeats text of the artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestMemoryError {
    TooLarge,
    /// Not JSON, or not the closed shape: an unknown, missing, or repeated field, a wrong
    /// type, or an unknown enum value.
    Malformed {
        line: usize,
        column: usize,
    },
    UnsupportedVersion(u32),
    /// The field does not have the form the contract gives it.
    InvalidField(&'static str),
    /// The value has a form that belongs to another role.
    ValueRoleMismatch(ArtifactRole),
    /// The field of the value is empty, too long, or out of range.
    InvalidValue(&'static str),
    InvalidRevision,
    /// Revision 1 has no predecessor, and every other one names `revision - 1`.
    InvalidSupersession {
        revision: u64,
        supersedes: Option<u64>,
    },
    EmptyHistory,
    /// The revisions of a history are not all of one artifact slot.
    SlotMismatch,
    /// A history does not go up by one from revision 1.
    NonContiguousRevision {
        expected: u64,
        found: u64,
    },
    NotValidated(Readiness),
    BinaryMismatch,
    OutsideValidity,
}

impl fmt::Display for RestMemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "artifact is over {MAX_ARTIFACT_BYTES} bytes"),
            Self::Malformed { line, column } => write!(
                f,
                "artifact is not a closed schema {FIRST_SCHEMA_VERSION} or {SCHEMA_VERSION} object (line {line}, column {column})"
            ),
            Self::UnsupportedVersion(version) => {
                write!(
                    f,
                    "schema_version {version} is not {FIRST_SCHEMA_VERSION} or {SCHEMA_VERSION}"
                )
            }
            Self::InvalidField(field) => write!(f, "invalid {field}"),
            Self::ValueRoleMismatch(role) => {
                write!(f, "artifact_value does not have the form of {role}")
            }
            Self::InvalidValue(field) => write!(f, "invalid artifact_value {field}"),
            Self::InvalidRevision => f.write_str("revision must be positive"),
            Self::InvalidSupersession {
                revision,
                supersedes: Some(supersedes),
            } => write!(f, "revision {revision} cannot supersede {supersedes}"),
            Self::InvalidSupersession { revision, .. } => {
                write!(f, "revision {revision} must name its predecessor")
            }
            Self::EmptyHistory => f.write_str("artifact history is empty"),
            Self::SlotMismatch => f.write_str("artifact history mixes slots"),
            Self::NonContiguousRevision { expected, found } => {
                write!(f, "expected revision {expected}, found {found}")
            }
            Self::NotValidated(readiness) => {
                write!(f, "readiness {readiness} is not live support")
            }
            Self::BinaryMismatch => f.write_str("artifact is of another binary"),
            Self::OutsideValidity => f.write_str("artifact is outside its validity window"),
        }
    }
}

impl std::error::Error for RestMemoryError {}

/// An enum that is only ever a JSON string. Derived enums also accept `{"variant": null}`.
macro_rules! string_enum {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                match String::deserialize(deserializer)?.as_str() {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(D::Error::custom(concat!("unknown ", stringify!($name)))),
                }
            }
        }
    };
}

string_enum!(Engine {
    UnityMono = "unity_mono",
    UnityIl2cpp = "unity_il2cpp",
    Source = "source",
    Unreal = "unreal",
    Proprietary = "proprietary",
    Unknown = "unknown",
});

string_enum!(ArtifactRole {
    Camera = "camera",
    EntityList = "entity_list",
    LocalPlayer = "local_player",
    RootTransform = "root_transform",
    BoneTransform = "bone_transform",
    BoneLink = "bone_link",
    ActiveBufferSelector = "active_buffer_selector",
    TransformComposition = "transform_composition",
    Visibility = "visibility",
    Signature = "signature",
});

string_enum!(Readiness {
    ImplementedButLiveUnverified = "implemented_but_live_unverified",
    Validated = "validated",
    Stale = "stale",
    Retracted = "retracted",
});

string_enum!(
    /// How the active buffer is found from the selector.
    SelectorOperation {
        Index = "index",
        Pointer = "pointer",
    }
);

string_enum!(
    /// The order in which a parent and a local transform are multiplied.
    CompositionOperation {
        ParentTimesLocal = "parent_times_local",
        LocalTimesParent = "local_times_parent",
    }
);

string_enum!(
    /// A joint by what it is in a body, whatever a game calls it. The order here is the one
    /// that joints are written in, and that of the bone indexes of a `robrun_rig`. It must
    /// not change.
    #[derive(PartialOrd, Ord)]
    SemanticJoint {
        Spine1 = "spine_1",
        Spine2 = "spine_2",
        Spine3 = "spine_3",
        Neck = "neck",
        Head1 = "head_1",
        Head2 = "head_2",
        LeftArm0 = "left_arm_0",
        LeftArm1 = "left_arm_1",
        LeftArm2 = "left_arm_2",
        LeftArm3 = "left_arm_3",
        RightArm0 = "right_arm_0",
        RightArm1 = "right_arm_1",
        RightArm2 = "right_arm_2",
        RightArm3 = "right_arm_3",
        LeftLeg1 = "left_leg_1",
        LeftLeg2 = "left_leg_2",
        LeftLeg3 = "left_leg_3",
        RightLeg1 = "right_leg_1",
        RightLeg2 = "right_leg_2",
        RightLeg3 = "right_leg_3",
        LeftFoot1 = "left_foot_1",
        RightFoot1 = "right_foot_1",
    }
);

/// Where a role's data is and how it is laid out. At least one field is present.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutValue {
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<i64>,
    /// The offsets of a pointer path, 1 to [`MAX_PATH`].
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offsets: Option<Vec<i64>>,
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stride: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub columns: Option<u64>,
    /// Matrix components, 1 to [`MAX_MATRIX`].
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matrix: Option<Vec<f64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignatureValue {
    /// 1 to [`MAX_SIGNATURE`] bytes. `None` is a wildcard, and not all of them are.
    pub bytes: Vec<Option<u8>>,
    /// From the match to the place it locates.
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoneLinksValue {
    /// 1 to [`MAX_LINKS`] pairs of bone indices, none over [`MAX_BONE`].
    pub links: Vec<[u32; 2]>,
}

/// A skeleton by the meaning of its joints, without the indices or names of any one game.
///
/// The order of the joints, of the links, and of the two ends of a link means nothing. It is
/// always read into and written in the order of [`SemanticJoint`], so that one skeleton has
/// one text and one hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkeletonRecipeValue {
    /// Selects the owner of the skeleton when it is replayed. It is one of `joints`.
    pub root: SemanticJoint,
    /// 1 to [`MAX_JOINTS`] different joints of the model, also those that can be absent.
    #[serde(serialize_with = "write_joints", deserialize_with = "read_joints")]
    pub joints: Vec<SemanticJoint>,
    /// 1 to [`MAX_LINKS`] different pairs of two different `joints`.
    #[serde(serialize_with = "write_links", deserialize_with = "read_links")]
    pub links: Vec<[SemanticJoint; 2]>,
    /// Unity names chosen for joints, in [`SemanticJoint`] order. Empty uses the standard names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joint_names: Vec<Option<String>>,
}

impl SkeletonRecipeValue {
    fn validate(&self) -> Result<(), RestMemoryError> {
        let distinct = |sorted: &[SemanticJoint]| sorted.windows(2).all(|w| w[0] != w[1]);
        let joints = sorted_joints(&self.joints);
        if !(1..=MAX_JOINTS).contains(&joints.len()) || !distinct(&joints) {
            return Err(RestMemoryError::InvalidValue("joints"));
        }
        if !joints.contains(&self.root) {
            return Err(RestMemoryError::InvalidValue("root"));
        }
        let links = sorted_links(&self.links);
        let valid_names = self.joint_names.is_empty()
            || (self.joint_names.len() == SemanticJoint::ALL.len()
                && self.joint_names.iter().flatten().all(|name| {
                    !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
                }));
        let valid = valid_names
            && (1..=MAX_LINKS).contains(&links.len())
            && links.windows(2).all(|w| w[0] != w[1])
            && links.iter().all(|link| distinct(link))
            && links.iter().flatten().all(|joint| joints.contains(joint));
        match valid {
            true => Ok(()),
            false => Err(RestMemoryError::InvalidValue("links")),
        }
    }
}

fn sorted_joints(joints: &[SemanticJoint]) -> Vec<SemanticJoint> {
    let mut joints = joints.to_vec();
    joints.sort_unstable();
    joints
}

/// Also the two ends of each link are in order, so that a reversed link is the same one.
fn sorted_links(links: &[[SemanticJoint; 2]]) -> Vec<[SemanticJoint; 2]> {
    let mut links = links.to_vec();
    links.iter_mut().for_each(|link| link.sort_unstable());
    links.sort_unstable();
    links
}

fn write_joints<S: Serializer>(joints: &[SemanticJoint], serializer: S) -> Result<S::Ok, S::Error> {
    sorted_joints(joints).serialize(serializer)
}

fn read_joints<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<SemanticJoint>, D::Error> {
    Vec::deserialize(deserializer).map(|joints| sorted_joints(&joints))
}

fn write_links<S: Serializer>(
    links: &[[SemanticJoint; 2]],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    sorted_links(links).serialize(serializer)
}

fn read_links<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<[SemanticJoint; 2]>, D::Error> {
    Vec::deserialize(deserializer).map(|links| sorted_links(&links))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BufferSelectorValue {
    pub operation: SelectorOperation,
    pub selector_offset: i64,
    pub buffer_offset: i64,
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stride: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompositionValue {
    pub operation: CompositionOperation,
    pub parent_offset: i64,
    pub local_offset: i64,
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stride: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<u64>,
}

/// The closed forms of `artifact_value`. The role of the envelope decides which one it is, and
/// only a bone link can have one of two: numeric links or a skeleton recipe.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ArtifactValue {
    Layout(LayoutValue),
    Signature(SignatureValue),
    BoneLinks(BoneLinksValue),
    SkeletonRecipe(SkeletonRecipeValue),
    BufferSelector(BufferSelectorValue),
    Composition(CompositionValue),
}

impl ArtifactValue {
    /// Checks that this is the form of `role` and that everything in it is within bounds.
    pub fn validate(&self, role: ArtifactRole) -> Result<(), RestMemoryError> {
        use ArtifactRole as R;
        let belongs = match self {
            Self::Layout(_) => matches!(
                role,
                R::Camera
                    | R::EntityList
                    | R::LocalPlayer
                    | R::RootTransform
                    | R::BoneTransform
                    | R::Visibility
            ),
            Self::Signature(_) => role == R::Signature,
            Self::BoneLinks(_) | Self::SkeletonRecipe(_) => role == R::BoneLink,
            Self::BufferSelector(_) => role == R::ActiveBufferSelector,
            Self::Composition(_) => role == R::TransformComposition,
        };
        if !belongs {
            return Err(RestMemoryError::ValueRoleMismatch(role));
        }
        let check = |ok: bool, field| match ok {
            true => Ok(()),
            false => Err(RestMemoryError::InvalidValue(field)),
        };
        match self {
            Self::Layout(layout) => {
                check(*layout != LayoutValue::default(), "layout")?;
                if let Some(offsets) = &layout.offsets {
                    check((1..=MAX_PATH).contains(&offsets.len()), "offsets")?;
                }
                if let Some(matrix) = &layout.matrix {
                    let bounded = (1..=MAX_MATRIX).contains(&matrix.len());
                    check(bounded && matrix.iter().all(|n| n.is_finite()), "matrix")?;
                }
                Ok(())
            }
            Self::Signature(SignatureValue { bytes, .. }) => check(
                bytes.len() <= MAX_SIGNATURE && bytes.iter().any(Option::is_some),
                "bytes",
            ),
            Self::BoneLinks(BoneLinksValue { links }) => check(
                (1..=MAX_LINKS).contains(&links.len())
                    && links.iter().flatten().all(|bone| *bone <= MAX_BONE),
                "links",
            ),
            Self::SkeletonRecipe(recipe) => recipe.validate(),
            Self::BufferSelector(_) | Self::Composition(_) => Ok(()),
        }
    }
}

/// One immutable revision of a shared artifact.
///
/// Deserializing it validates it. One that is built in code has to be checked with
/// [`ArtifactEnvelope::validate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct ArtifactEnvelope {
    pub schema_version: u32,
    pub game_slug: String,
    pub binary_sha256: String,
    pub module_name: String,
    pub arch: String,
    pub byte_size: u64,
    pub engine: Engine,
    pub artifact_role: ArtifactRole,
    pub artifact_key: String,
    pub artifact_value: ArtifactValue,
    pub evidence_digest: String,
    pub revision: u64,
    // These can be null but not missing, which `deserialize_with` makes an error.
    #[serde(deserialize_with = "Option::deserialize")]
    pub supersedes: Option<u64>,
    pub readiness: Readiness,
    #[serde(deserialize_with = "Option::deserialize")]
    pub valid_from: Option<i64>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub valid_until: Option<i64>,
    // Version 1 has neither of these and version 2 has both, which `validate` checks. They are
    // left out when absent, so that the text and hash of version 1 never change.
    /// How the primary fact of the artifact was learned.
    #[serde(default, deserialize_with = "provenance")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Provenance>,
    /// When the primary fact was last updated, in Unix milliseconds.
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub learned_at: Option<u64>,
}

impl ArtifactEnvelope {
    /// Parses and validates one artifact.
    pub fn from_json(text: &str) -> Result<Self, RestMemoryError> {
        if text.len() > MAX_ARTIFACT_BYTES {
            return Err(RestMemoryError::TooLarge);
        }
        let malformed = |e: serde_json::Error| RestMemoryError::Malformed {
            line: e.line(),
            column: e.column(),
        };
        let mut json = serde_json::Deserializer::from_str(text);
        let artifact: Self = object(&mut json).map_err(malformed)?;
        json.end().map_err(malformed)?;
        artifact.validate()?;
        Ok(artifact)
    }

    /// Checks everything the contract says of a single record.
    pub fn validate(&self) -> Result<(), RestMemoryError> {
        let learned = match self.schema_version {
            FIRST_SCHEMA_VERSION => false,
            SCHEMA_VERSION => true,
            version => return Err(RestMemoryError::UnsupportedVersion(version)),
        };
        let window = match (self.valid_from, self.valid_until) {
            (Some(from), Some(until)) => from < until,
            _ => true,
        };
        for (ok, field) in [
            (identifier(&self.game_slug, 128, b"-_."), "game_slug"),
            (is_sha256(&self.binary_sha256), "binary_sha256"),
            (module_name(&self.module_name), "module_name"),
            (identifier(&self.arch, 32, b"-_"), "arch"),
            (self.byte_size > 0, "byte_size"),
            (
                identifier(&self.artifact_key, MAX_KEY, b"-_.:/"),
                "artifact_key",
            ),
            (is_sha256(&self.evidence_digest), "evidence_digest"),
            (window, "valid_until"),
            (self.provenance.is_some() == learned, "provenance"),
            (self.learned_at.is_some() == learned, "learned_at"),
        ] {
            if !ok {
                return Err(RestMemoryError::InvalidField(field));
            }
        }
        let predecessor = match self.revision {
            0 => return Err(RestMemoryError::InvalidRevision),
            1 => None,
            revision => Some(revision - 1),
        };
        if self.supersedes != predecessor {
            return Err(RestMemoryError::InvalidSupersession {
                revision: self.revision,
                supersedes: self.supersedes,
            });
        }
        // A retraction is a new revision of something, so it is never the first.
        if self.readiness == Readiness::Retracted && predecessor.is_none() {
            return Err(RestMemoryError::InvalidField("readiness"));
        }
        self.artifact_value.validate(self.artifact_role)
    }

    /// Whether both are revisions of the same artifact.
    pub fn same_slot(&self, other: &Self) -> bool {
        self.game_slug == other.game_slug
            && self.binary_sha256 == other.binary_sha256
            && self.module_name == other.module_name
            && self.arch == other.arch
            && self.artifact_role == other.artifact_role
            && self.artifact_key == other.artifact_key
    }

    /// Checks that this counts as live support for a binary at `now`, which has the unit of
    /// `valid_from` and `valid_until`. `valid_until` itself is already expired.
    ///
    /// Only call it on the current revision, which [`validate_history`] returns.
    pub fn check_live_support(&self, binary_sha256: &str, now: i64) -> Result<(), RestMemoryError> {
        self.validate()?;
        if self.readiness != Readiness::Validated {
            return Err(RestMemoryError::NotValidated(self.readiness));
        }
        if self.binary_sha256 != binary_sha256 {
            return Err(RestMemoryError::BinaryMismatch);
        }
        self.check_validity(now)
    }

    /// Checks only that `now` is in the validity window. It says nothing of live support.
    pub fn check_validity(&self, now: i64) -> Result<(), RestMemoryError> {
        if self.valid_from.is_some_and(|from| now < from)
            || self.valid_until.is_some_and(|until| now >= until)
        {
            return Err(RestMemoryError::OutsideValidity);
        }
        Ok(())
    }
}

/// Checks the whole history of one slot, oldest first, and returns its current revision
/// whatever the readiness of that is. An older validated revision is never returned.
pub fn validate_history(
    history: &[ArtifactEnvelope],
) -> Result<&ArtifactEnvelope, RestMemoryError> {
    let (first, last) = match history {
        [] => return Err(RestMemoryError::EmptyHistory),
        [only] => (only, only),
        [first, .., last] => (first, last),
    };
    for (expected, artifact) in (1..).zip(history) {
        artifact.validate()?;
        if !artifact.same_slot(first) {
            return Err(RestMemoryError::SlotMismatch);
        }
        if artifact.revision != expected {
            return Err(RestMemoryError::NonContiguousRevision {
                expected,
                found: artifact.revision,
            });
        }
    }
    Ok(last)
}

/// Why facts were not made into an artifact. No message repeats text of a fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversionError {
    /// Facts do not hold what an artifact of this role has to say, or hold something that
    /// it cannot say.
    Unsupported {
        role: ArtifactRole,
        gap: &'static str,
    },
    /// The visual role is not bound, or the fact that locates it is not there.
    MissingFact(&'static str),
    /// The value of the fact, or of the one that locates it, is malformed or ambiguous.
    InvalidFact(&'static str),
    Stale,
    Refuted,
    Unconfirmed,
    /// Nothing says where the fact came from.
    NoSource,
    BinaryMismatch,
    /// The fact locates something in another module than that of the binary.
    ModuleMismatch,
    /// The metadata or the resulting value breaks the contract.
    Artifact(RestMemoryError),
}

impl fmt::Display for ConversionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported { role, gap } => write!(f, "{role} is not supported: {gap}"),
            Self::MissingFact(name) => write!(f, "{name} has no fact"),
            Self::InvalidFact(name) => write!(f, "the fact of {name} is not valid"),
            Self::Stale => f.write_str("the fact is stale"),
            Self::Refuted => f.write_str("the fact is refuted"),
            Self::Unconfirmed => f.write_str("the fact is not confirmed"),
            Self::NoSource => f.write_str("the fact has no source"),
            Self::BinaryMismatch => f.write_str("the fact is of another binary"),
            Self::ModuleMismatch => f.write_str("the fact is of another module"),
            Self::Artifact(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ConversionError {}

impl From<RestMemoryError> for ConversionError {
    fn from(error: RestMemoryError) -> Self {
        Self::Artifact(error)
    }
}

/// What an artifact says besides its role, its value, and how and when that was learned. Facts
/// have none of it, so the caller gives all of it.
#[derive(Debug, Clone, Copy)]
pub struct ArtifactContext<'a> {
    pub game_slug: &'a str,
    /// Of its path only the file name is used, in lowercase.
    pub binary: &'a BinaryRow,
    pub evidence_digest: &'a str,
    /// The revision before it is the one it supersedes.
    pub revision: u64,
    pub readiness: Readiness,
}

/// How and when a fact was learned, which is all an artifact says of where it is from.
#[derive(Debug, Clone, Copy)]
struct Learned {
    provenance: Provenance,
    at: u64,
}

impl ArtifactContext<'_> {
    fn envelope(
        &self,
        role: ArtifactRole,
        name: &str,
        value: ArtifactValue,
        learned: Learned,
    ) -> Result<ArtifactEnvelope, ConversionError> {
        let binary = self.binary;
        let engine = match binary.engine.as_deref() {
            None | Some("unknown") => Engine::Unknown,
            Some("unity_mono") => Engine::UnityMono,
            Some("unity_il2cpp") => Engine::UnityIl2cpp,
            Some("source") => Engine::Source,
            Some("unreal") => Engine::Unreal,
            Some("proprietary") => Engine::Proprietary,
            Some(_) => return Err(RestMemoryError::InvalidField("engine").into()),
        };
        let artifact = ArtifactEnvelope {
            schema_version: SCHEMA_VERSION,
            game_slug: self.game_slug.into(),
            binary_sha256: binary.binary_id.clone(),
            module_name: self.module_name(),
            arch: binary.arch.clone().unwrap_or_default(),
            byte_size: binary.size,
            engine,
            artifact_role: role,
            artifact_key: format!("{role}/{name}"),
            artifact_value: value,
            evidence_digest: self.evidence_digest.into(),
            revision: self.revision,
            supersedes: self.revision.checked_sub(1).filter(|before| *before > 0),
            readiness: self.readiness,
            valid_from: None,
            valid_until: None,
            provenance: Some(learned.provenance),
            learned_at: Some(learned.at),
        };
        artifact.validate()?;
        Ok(artifact)
    }

    fn module_name(&self) -> String {
        file_name(&self.binary.path)
    }

    /// How the row the DB has of the binary disagrees with the one of the caller. The DB does
    /// not know every field of every binary.
    fn contradiction(&self, stored: &BinaryRow) -> Option<ConversionError> {
        let binary = self.binary;
        if (stored.size != 0 && stored.size != binary.size)
            || (stored.arch.is_some() && stored.arch != binary.arch)
        {
            return Some(ConversionError::BinaryMismatch);
        }
        let renamed = !stored.path.is_empty() && file_name(&stored.path) != self.module_name();
        renamed.then_some(ConversionError::ModuleMismatch)
    }

    fn check_module(&self, module: &str) -> Result<(), ConversionError> {
        match module.eq_ignore_ascii_case(&self.module_name()) {
            true => Ok(()),
            false => Err(ConversionError::ModuleMismatch),
        }
    }

    /// Checks that `fact` is a current, confirmed fact of the binary, and has a source. The
    /// newest source says how it was learned, and of several at one time the last one.
    ///
    /// Everything else a source says is local-only and is never copied: the evidence digest of
    /// the caller is what refers to the evidence.
    fn check_fact(&self, fact: &FactRecord) -> Result<Learned, ConversionError> {
        if fact.binary_id != self.binary.binary_id {
            return Err(ConversionError::BinaryMismatch);
        }
        if fact.stale {
            return Err(ConversionError::Stale);
        }
        match fact.status {
            FactStatus::Confirmed => {}
            FactStatus::Refuted => return Err(ConversionError::Refuted),
            FactStatus::Observed | FactStatus::Inferred => {
                return Err(ConversionError::Unconfirmed);
            }
        }
        let newest = fact.sources.iter().max_by_key(|source| source.at);
        Ok(Learned {
            provenance: newest.ok_or(ConversionError::NoSource)?.provenance,
            at: fact.updated_at,
        })
    }
}

/// Makes the artifact of `role` from the visual roles in `facts`, which are the current facts
/// of the binary. Every fact the artifact depends on has to be confirmed. The binding of the
/// role itself is the primary one, whose provenance and time the artifact has.
///
/// A layout starts at `offset`, an RVA in the module or for visibility an offset into the
/// entity. For each of `offsets` the pointer there is read and the offset is added to it. That
/// leads to the data itself: the matrix, the first entry of the list, the local player, or the
/// flag. The matrix is of f32, the entries are pointers to entities, and the flag is one byte
/// that is not 0 when the entity is visible.
///
/// The bone links of a [`visual::ROBRUN_RIG`] become a skeleton recipe, and those of every
/// other skeleton stay numeric.
pub fn visual_artifact(
    context: &ArtifactContext<'_>,
    facts: &[FactRecord],
    role: ArtifactRole,
) -> Result<ArtifactEnvelope, ConversionError> {
    let unsupported = |gap| Err(ConversionError::Unsupported { role, gap });
    let (name, other) = match role {
        ArtifactRole::Camera => ("view_matrix", None),
        ArtifactRole::EntityList => ("entity_list", Some("list_stride")),
        ArtifactRole::LocalPlayer => ("local_player", None),
        ArtifactRole::Visibility => ("visibility", None),
        // The indexes mean nothing without the skeleton they are of.
        ArtifactRole::BoneLink => ("bone_links", Some("skeleton_root")),
        ArtifactRole::RootTransform => {
            return unsupported("world_position is a position without rotation or scale");
        }
        ArtifactRole::BoneTransform => {
            return unsupported("skeleton_root has no type, size, or stride of a bone");
        }
        ArtifactRole::ActiveBufferSelector => {
            return unsupported("no visual role selects a buffer");
        }
        ArtifactRole::TransformComposition => {
            return unsupported("no visual role has the order of a composition");
        }
        ArtifactRole::Signature => return unsupported("it is made from a signature fact"),
    };
    if facts
        .iter()
        .any(|f| f.binary_id != context.binary.binary_id)
    {
        return Err(ConversionError::BinaryMismatch);
    }
    let binding = |name| only_fact(facts, "binding", &format!("visual::{name}"), name);
    let learned = context.check_fact(binding(name)?)?;
    for name in [Some(name), other].into_iter().flatten() {
        let fact = binding(name)?;
        context.check_fact(fact)?;
        let binding: RoleBinding = serde_json::from_value(fact.value.clone())
            .map_err(|_| ConversionError::InvalidFact(name))?;
        if let Some(source) = binding.source {
            context.check_fact(only_fact(facts, &source.kind, &source.key, name)?)?;
        }
    }
    let status = visual::status_of(facts);
    let ready = |name| {
        let found = status.roles.iter().find(|r| r.role == name);
        found.ok_or(ConversionError::InvalidFact(name))
    };
    let main = ready(name)?;
    let ty = main.ty.as_deref();
    let value = match role {
        ArtifactRole::Camera if ty != Some("f32[16]") => {
            return unsupported("a layout cannot say that the matrix is not of f32");
        }
        ArtifactRole::Camera => ArtifactValue::Layout(LayoutValue {
            rows: Some(4),
            columns: Some(4),
            ..layout(context, role, main)?
        }),
        ArtifactRole::EntityList if main.sparse => {
            return unsupported("a layout cannot say that the list is sparse");
        }
        ArtifactRole::EntityList if ty != Some("ptr") && ty != Some("inline") => {
            return unsupported("Source2 paging is not a flat layout");
        }
        ArtifactRole::EntityList => {
            let Location::Stride { stride } = ready("list_stride")?.location else {
                return Err(ConversionError::InvalidFact("list_stride"));
            };
            ArtifactValue::Layout(LayoutValue {
                stride: Some(stride),
                ..layout(context, role, main)?
            })
        }
        ArtifactRole::Visibility if !matches!(ty, Some("bool" | "u8" | "i8")) => {
            return unsupported("a layout cannot say that the flag is over one byte");
        }
        ArtifactRole::BoneLink => {
            let Location::Links { links, joint_names } = &main.location else {
                return Err(ConversionError::InvalidFact(name));
            };
            match ready("skeleton_root")?.ty.as_deref() {
                Some(visual::ROBRUN_RIG) => ArtifactValue::SkeletonRecipe(
                    skeleton_recipe(links, joint_names)
                        .ok_or(ConversionError::InvalidFact(name))?,
                ),
                _ => ArtifactValue::BoneLinks(BoneLinksValue {
                    links: links.iter().map(|&(a, b)| [a, b]).collect(),
                }),
            }
        }
        _ => ArtifactValue::Layout(layout(context, role, main)?),
    };
    context.envelope(role, name, value, learned)
}

/// The recipe of a [`visual::ROBRUN_RIG`], whose bone indexes are the places of the joints in
/// [`SemanticJoint::ALL`]. `None` when a link has an index that is no joint.
fn skeleton_recipe(
    links: &[(u32, u32)],
    joint_names: &[Option<String>],
) -> Option<SkeletonRecipeValue> {
    let joint = |index: u32| SemanticJoint::ALL.get(index as usize).copied();
    let links = links.iter().map(|&(a, b)| Some([joint(a)?, joint(b)?]));
    Some(SkeletonRecipeValue {
        root: SemanticJoint::Spine1,
        joints: SemanticJoint::ALL.to_vec(),
        links: sorted_links(&links.collect::<Option<Vec<_>>>()?),
        joint_names: joint_names.to_vec(),
    })
}

/// Makes the artifact of a confirmed `signature` fact. Its key becomes a part of the artifact
/// key as it is, so one that is not a lowercase identifier is refused and not changed.
pub fn signature_artifact(
    context: &ArtifactContext<'_>,
    fact: &FactRecord,
) -> Result<ArtifactEnvelope, ConversionError> {
    const INVALID: ConversionError = ConversionError::InvalidFact("signature");
    let learned = context.check_fact(fact)?;
    if fact.kind != "signature" {
        return Err(INVALID);
    }
    // An artifact key can have a slash, but in a name somebody chose it can be of a path.
    if fact.key.contains('/') {
        return Err(RestMemoryError::InvalidField("artifact_key").into());
    }
    let text = |name: &str| fact.value.get(name).and_then(|v| v.as_str()).ok_or(INVALID);
    context.check_module(text("module_hint")?)?;
    let anchor = fact.value.get("anchor_rva").and_then(|v| v.as_u64());
    if !anchor.is_some_and(|rva| (1..=u32::MAX as u64).contains(&rva)) {
        return Err(INVALID);
    }
    let bytes = unhex(text("bytes")?).map_err(|_| INVALID)?;
    let mask = unhex(text("mask")?).map_err(|_| INVALID)?;
    if bytes.len() != mask.len() {
        return Err(INVALID);
    }
    let bytes = bytes
        .into_iter()
        .zip(mask)
        .map(|(byte, mask)| match mask {
            0xFF => Ok(Some(byte)),
            0 => Ok(None),
            _ => Err(INVALID),
        })
        .collect::<Result<_, _>>()?;
    let value = ArtifactValue::Signature(SignatureValue {
        bytes,
        offset: None,
    });
    context.envelope(ArtifactRole::Signature, &fact.key, value, learned)
}

/// Why the local facts could not be asked for artifacts at all. It is never a miss, so that
/// a wrong call does not look like a binary nothing is known of.
#[derive(Debug, Clone, PartialEq)]
pub enum LocalQueryError {
    /// No artifact could be made with this context, whatever the facts are.
    Context(ConversionError),
    Database(TypedFailure),
}

impl fmt::Display for LocalQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Context(error) => error.fmt(f),
            Self::Database(failure) => f.write_str(&failure.message),
        }
    }
}

impl std::error::Error for LocalQueryError {}

impl From<TypedFailure> for LocalQueryError {
    fn from(failure: TypedFailure) -> Self {
        Self::Database(failure)
    }
}

/// A role, or one signature, that the local facts make no artifact of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactMiss {
    pub role: ArtifactRole,
    /// The local id of the signature fact that was refused. Its key is not here, because it
    /// can be private text. `None` when the miss is of the whole role.
    pub fact_id: Option<i64>,
    pub reason: ConversionError,
}

/// What the local facts of one exact binary answered.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalArtifacts {
    pub binary_sha256: String,
    /// The one role that was asked for, or `None` for all of them.
    pub requested: Option<ArtifactRole>,
    /// The hits, in the order of [`ArtifactRole::ALL`] and then of the artifact keys.
    pub artifacts: Vec<ArtifactEnvelope>,
    /// Every role that was asked for has a hit or a miss. Only signatures can have both.
    pub misses: Vec<ArtifactMiss>,
}

impl LocalArtifacts {
    pub fn hits(&self) -> usize {
        self.artifacts.len()
    }

    /// Whether there is an artifact of `role`.
    pub fn is_hit(&self, role: ArtifactRole) -> bool {
        self.artifacts.iter().any(|a| a.artifact_role == role)
    }
}

/// Makes every artifact, or those of `role`, that the current confirmed facts in `db` have for
/// exactly the binary of `context`, and adds the shared ones `db` has cached for the same
/// binary, game, module, and architecture. It only reads.
///
/// Which revision of a fact is current is the rule of [`BinaryDb::facts`]. When the DB knows
/// the binary under another module name, size, or architecture, every role is a miss.
///
/// Where the cache has something of a slot, that decides over the local facts: a validated or
/// implemented artifact takes the place of the local one, and one that is stale, retracted, or
/// outside its validity window makes the slot a miss, so that facts do not bring it back.
pub fn local_artifacts(
    db: &BinaryDb,
    context: &ArtifactContext<'_>,
    role: Option<ArtifactRole>,
) -> Result<LocalArtifacts, LocalQueryError> {
    // Like the other timestamps of the contract, a validity window is in Unix seconds.
    let now = makingrest_wbcore::error::now_ms() / 1000;
    local_artifacts_at(db, context, role, now as i64)
}

fn local_artifacts_at(
    db: &BinaryDb,
    context: &ArtifactContext<'_>,
    role: Option<ArtifactRole>,
    now: i64,
) -> Result<LocalArtifacts, LocalQueryError> {
    let binary = context.binary;
    let probe = ArtifactValue::Layout(LayoutValue {
        offset: Some(0),
        ..Default::default()
    });
    let learned = Learned {
        provenance: Provenance::default(),
        at: 0,
    };
    context
        .envelope(ArtifactRole::Camera, "probe", probe, learned)
        .map_err(LocalQueryError::Context)?;

    let mut found = LocalArtifacts {
        binary_sha256: binary.binary_id.clone(),
        requested: role,
        artifacts: Vec::new(),
        misses: Vec::new(),
    };
    let roles = match &role {
        Some(role) => std::slice::from_ref(role),
        None => ArtifactRole::ALL,
    };
    let stored = db.binaries()?;
    let stored = stored.iter().find(|b| b.binary_id == binary.binary_id);
    if let Some(reason) = stored.and_then(|stored| context.contradiction(stored)) {
        found.misses.extend(roles.iter().map(|&role| ArtifactMiss {
            role,
            fact_id: None,
            reason,
        }));
        return Ok(found);
    }

    let facts = match role {
        // The local ones only: what is shared is joined below, as the artifacts it is.
        Some(ArtifactRole::Signature) => {
            crate::facts::facts_of_kind(db.conn(), &binary.binary_id, "signature")?
        }
        _ => crate::facts::facts_for(db.conn(), &binary.binary_id)?,
    };
    let mut shared = crate::shared::heads(db.conn(), &binary.binary_id, role)?;
    let module = context.module_name();
    shared.retain(|a| {
        a.game_slug == context.game_slug
            && a.module_name == module
            && Some(&a.arch) == binary.arch.as_ref()
    });
    for &role in roles {
        let mut hits = Vec::new();
        let mut misses = Vec::new();
        let mut add = |fact_id, result: Result<ArtifactEnvelope, ConversionError>| {
            let head = |a: &ArtifactEnvelope| shared.iter().find(|s| s.same_slot(a));
            let reason = match result {
                Ok(artifact) => match head(&artifact).map(|s| check_shared(s, binary.size, now)) {
                    None => return hits.push(artifact),
                    // It is added below.
                    Some(Ok(())) => return,
                    Some(Err(error)) => error.into(),
                },
                Err(reason) => reason,
            };
            misses.push(ArtifactMiss {
                role,
                fact_id,
                reason,
            });
        };
        if role != ArtifactRole::Signature {
            add(None, visual_artifact(context, &facts, role));
        } else {
            let mut signatures = facts.iter().filter(|f| f.kind == "signature").peekable();
            if signatures.peek().is_none() {
                add(None, Err(ConversionError::MissingFact("signature")));
            }
            for fact in signatures {
                add(Some(fact.id), signature_artifact(context, fact));
            }
        }
        let usable = shared
            .iter()
            .filter(|s| s.artifact_role == role && check_shared(s, binary.size, now).is_ok());
        hits.extend(usable.cloned());
        hits.sort_by(|a, b| a.artifact_key.cmp(&b.artifact_key));
        if !hits.is_empty() {
            // The role as a whole is no miss any more.
            misses.retain(|miss| miss.fact_id.is_some());
        }
        found.artifacts.append(&mut hits);
        found.misses.append(&mut misses);
    }
    Ok(found)
}

/// Whether the current shared revision of a slot can be used at `now` for its binary, which
/// has `size` bytes.
pub(crate) fn check_shared(
    artifact: &ArtifactEnvelope,
    size: u64,
    now: i64,
) -> Result<(), RestMemoryError> {
    match artifact.readiness {
        Readiness::Validated | Readiness::ImplementedButLiveUnverified => {}
        Readiness::Stale | Readiness::Retracted => {
            return Err(RestMemoryError::NotValidated(artifact.readiness));
        }
    }
    if artifact.byte_size != size {
        return Err(RestMemoryError::BinaryMismatch);
    }
    artifact.check_validity(now)
}

/// The fact with this kind and key. Two of them would leave open which one is current.
fn only_fact<'a>(
    facts: &'a [FactRecord],
    kind: &str,
    key: &str,
    name: &'static str,
) -> Result<&'a FactRecord, ConversionError> {
    let mut found = facts.iter().filter(|f| f.kind == kind && f.key == key);
    let fact = found.next().ok_or(ConversionError::MissingFact(name))?;
    match found.next() {
        None => Ok(fact),
        Some(_) => Err(ConversionError::InvalidFact(name)),
    }
}

/// The way to the data of a role, as [`visual_artifact`] describes it.
fn layout(
    context: &ArtifactContext<'_>,
    role: ArtifactRole,
    ready: &ReadyRole,
) -> Result<LayoutValue, ConversionError> {
    let invalid = ConversionError::InvalidFact(ready.role);
    let in_module = |address: &AddressRef| match address {
        AddressRef::ModuleRva { module, rva } => context.check_module(module).map(|()| *rva),
        AddressRef::Absolute { .. } => Err(invalid),
    };
    let (first, mut rest) = match &ready.location {
        Location::Address { address } => (in_module(address)?, Vec::new()),
        Location::PointerPath { path } => (in_module(&path.base)?, path.offsets.clone()),
        Location::Offset { offset } => (*offset, Vec::new()),
        Location::ComponentPath { offsets } => {
            let (first, rest) = offsets.split_first().ok_or(invalid)?;
            (*first, rest.to_vec())
        }
        Location::AddressOperand { .. } | Location::OffsetOperand { .. } => {
            return Err(ConversionError::Unsupported {
                role,
                gap: "its offset is only known from the bytes of the binary",
            });
        }
        Location::Stride { .. }
        | Location::Links { .. }
        | Location::Bone { .. }
        | Location::Absent => return Err(invalid),
    };
    // The place holds a pointer to the data.
    if ready.ty.as_deref() == Some("ptr") {
        rest.push(0);
    }
    let signed = |offset: u64| i64::try_from(offset).map_err(|_| invalid);
    let rest: Vec<i64> = rest.into_iter().map(signed).collect::<Result<_, _>>()?;
    Ok(LayoutValue {
        offset: Some(signed(first)?),
        offsets: (!rest.is_empty()).then_some(rest),
        ..Default::default()
    })
}

/// The last part of a path, in lowercase.
pub(crate) fn file_name(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next();
    name.unwrap_or_default().to_ascii_lowercase()
}

pub(crate) fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Lowercase ASCII letters, digits, and `marks`, with no mark at either end.
fn identifier(text: &str, max: usize, marks: &[u8]) -> bool {
    let plain = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let bytes = text.as_bytes();
    bytes.len() <= max
        && bytes.first().is_some_and(plain)
        && bytes.last().is_some_and(plain)
        && bytes.iter().all(|b| plain(b) || marks.contains(b))
}

/// A filename only: no separator, drive, or space can be in it.
fn module_name(text: &str) -> bool {
    identifier(text, 255, b"-_.+")
}

/// An optional field that is either missing or has a value, and is never null.
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// Like [`present`], and only a string. The derived enum also accepts `{"variant": null}`.
fn provenance<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Provenance>, D::Error> {
    let text = String::deserialize(deserializer)?;
    let known = Provenance::deserialize(StrDeserializer::<ValueError>::new(&text));
    known
        .map(Some)
        .map_err(|_| D::Error::custom("unknown provenance"))
}

/// A type that is only read from a JSON object. Derived structs also accept an array.
trait FromObject: Sized {
    fn from_object<'de, A: MapAccess<'de>>(map: A) -> Result<Self, A::Error>;
}

impl FromObject for ArtifactValue {
    fn from_object<'de, A: MapAccess<'de>>(map: A) -> Result<Self, A::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Form {
            Layout(LayoutValue),
            Signature(SignatureValue),
            BoneLinks(BoneLinksValue),
            SkeletonRecipe(SkeletonRecipeValue),
            BufferSelector(BufferSelectorValue),
            Composition(CompositionValue),
        }
        Ok(match Form::deserialize(MapAccessDeserializer::new(map))? {
            Form::Layout(value) => Self::Layout(value),
            Form::Signature(value) => Self::Signature(value),
            Form::BoneLinks(value) => Self::BoneLinks(value),
            Form::SkeletonRecipe(value) => Self::SkeletonRecipe(value),
            Form::BufferSelector(value) => Self::BufferSelector(value),
            Form::Composition(value) => Self::Composition(value),
        })
    }
}

impl FromObject for ArtifactEnvelope {
    fn from_object<'de, A: MapAccess<'de>>(map: A) -> Result<Self, A::Error> {
        // The derived function of `remote = "Self"`, which does not validate.
        Self::deserialize(MapAccessDeserializer::new(map))
    }
}

fn object<'de, T: FromObject, D: Deserializer<'de>>(deserializer: D) -> Result<T, D::Error> {
    struct ObjectVisitor<T>(PhantomData<T>);

    impl<'de, T: FromObject> Visitor<'de> for ObjectVisitor<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::from_object(map)
        }
    }

    deserializer.deserialize_map(ObjectVisitor(PhantomData))
}

impl<'de> Deserialize<'de> for ArtifactValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        object(deserializer)
    }
}

impl<'de> Deserialize<'de> for ArtifactEnvelope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let artifact: Self = object(deserializer)?;
        artifact.validate().map_err(D::Error::custom)?;
        Ok(artifact)
    }
}

impl Serialize for ArtifactEnvelope {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, serializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::FactWrite;
    use makingrest_wbcore::Source;
    use serde_json::{Value, json};

    fn sample() -> Value {
        json!({
            "schema_version": 1,
            "game_slug": "example-game",
            "binary_sha256": "a".repeat(64),
            "module_name": "game-win64.exe",
            "arch": "x86_64",
            "byte_size": 4096,
            "engine": "unreal",
            "artifact_role": "camera",
            "artifact_key": "camera/view_matrix",
            "artifact_value": {"offset": 4096, "rows": 4, "columns": 4},
            "evidence_digest": "0123456789abcdef".repeat(4),
            "revision": 1,
            "supersedes": null,
            "readiness": "validated",
            "valid_from": null,
            "valid_until": null,
        })
    }

    /// The same artifact in the version that is made now.
    fn sample_v2() -> Value {
        with(json!({
            "schema_version": 2, "provenance": "static_tool", "learned_at": 1_700_000_000_123u64,
        }))
    }

    fn with(changes: Value) -> Value {
        let mut artifact = sample();
        for (field, value) in changes.as_object().unwrap() {
            artifact[field] = value.clone();
        }
        artifact
    }

    /// Parses it both ways, which have to agree.
    fn parse(artifact: &Value) -> Result<ArtifactEnvelope, RestMemoryError> {
        let parsed = ArtifactEnvelope::from_json(&artifact.to_string());
        let direct = serde_json::from_value::<ArtifactEnvelope>(artifact.clone());
        assert_eq!(parsed.is_ok(), direct.is_ok(), "{artifact}");
        parsed
    }

    fn parse_value(role: &str, value: Value) -> Result<ArtifactEnvelope, RestMemoryError> {
        parse(&with(
            json!({"artifact_role": role, "artifact_value": value}),
        ))
    }

    #[track_caller]
    fn assert_malformed(result: Result<ArtifactEnvelope, RestMemoryError>) {
        assert!(
            matches!(result, Err(RestMemoryError::Malformed { .. })),
            "{result:?}"
        );
    }

    fn revision(number: u64, readiness: &str) -> ArtifactEnvelope {
        let supersedes = (number > 1).then(|| number - 1);
        parse(&with(json!({
            "revision": number, "supersedes": supersedes, "readiness": readiness,
        })))
        .unwrap()
    }

    #[test]
    fn a_valid_artifact_round_trips() {
        let artifact = parse(&sample()).unwrap();
        assert_eq!(serde_json::to_value(&artifact).unwrap(), sample());
    }

    #[test]
    fn version_1_has_neither_new_field() {
        let artifact = parse(&sample()).unwrap();
        assert_eq!((artifact.provenance, artifact.learned_at), (None, None));
        assert_eq!(serde_json::to_value(&artifact).unwrap(), sample());
        for (field, value) in [("provenance", json!("human")), ("learned_at", json!(1))] {
            let mut artifact = sample();
            artifact[field] = value;
            assert_eq!(parse(&artifact), Err(RestMemoryError::InvalidField(field)));
        }
    }

    #[test]
    fn version_2_requires_both_new_fields() {
        let artifact = parse(&sample_v2()).unwrap();
        assert_eq!(artifact.provenance, Some(Provenance::StaticTool));
        assert_eq!(artifact.learned_at, Some(1_700_000_000_123));
        assert_eq!(serde_json::to_value(&artifact).unwrap(), sample_v2());
        for field in ["provenance", "learned_at"] {
            let mut missing = sample_v2();
            missing.as_object_mut().unwrap().remove(field);
            assert_eq!(parse(&missing), Err(RestMemoryError::InvalidField(field)));
        }

        let v2 = |field: &str, value: Value| {
            let mut artifact = sample_v2();
            artifact[field] = value;
            parse(&artifact)
        };
        for known in [
            "runtime_read",
            "static_tool",
            "reflection",
            "derived",
            "human",
        ] {
            let artifact = v2("provenance", json!(known)).unwrap();
            assert_eq!(serde_json::to_value(artifact.provenance).unwrap(), known);
        }
        for bad in [
            json!("private-tool"),
            json!({"human": null}),
            json!(null),
            json!(1),
        ] {
            assert_malformed(v2("provenance", bad));
        }
        for bad in [json!("1"), json!(-1), json!(1.5), json!(null)] {
            assert_malformed(v2("learned_at", bad));
        }
    }

    #[test]
    fn a_history_can_mix_versions() {
        let v2 = |number: u64, readiness: &str| {
            let mut artifact = sample_v2();
            artifact["revision"] = json!(number);
            artifact["supersedes"] = json!((number > 1).then(|| number - 1));
            artifact["readiness"] = json!(readiness);
            parse(&artifact).unwrap()
        };
        for history in [
            [
                revision(1, "validated"),
                v2(2, "validated"),
                revision(3, "stale"),
            ],
            [
                v2(1, "validated"),
                revision(2, "validated"),
                v2(3, "retracted"),
            ],
        ] {
            assert_eq!(validate_history(&history), Ok(&history[2]));
        }
    }

    #[test]
    fn every_enum_value_of_the_contract_is_accepted() {
        for engine in [
            "unity_mono",
            "unity_il2cpp",
            "source",
            "unreal",
            "proprietary",
            "unknown",
        ] {
            let artifact = parse(&with(json!({"engine": engine}))).unwrap();
            assert_eq!(artifact.engine.as_str(), engine);
        }
        for readiness in [
            "implemented_but_live_unverified",
            "validated",
            "stale",
            "retracted",
        ] {
            assert_eq!(revision(2, readiness).readiness.as_str(), readiness);
        }
        for field in ["engine", "artifact_role", "readiness"] {
            for bad in [json!("other"), json!("Validated"), json!(1), json!(null)] {
                assert_malformed(parse(&with(json!({ field: bad }))));
            }
        }
        assert_malformed(parse(&with(json!({"engine": {"unreal": null}}))));
    }

    #[test]
    fn every_role_has_one_form() {
        let layout = json!({"offset": -8, "offsets": [16, 32], "stride": 8, "index": 0,
            "count": 64, "matrix": [1, 0.5]});
        let signature = json!({"bytes": [72, null, 255], "offset": 3});
        let links = json!({"links": [[0, 1], [1, 4095]]});
        let selector = json!({"operation": "index", "selector_offset": 8, "buffer_offset": 16,
            "stride": 16, "index": 1});
        let composition = json!({"operation": "parent_times_local", "parent_offset": 0,
            "local_offset": 48});
        let forms = [&layout, &signature, &links, &selector, &composition];
        for (role, form) in [
            ("camera", &layout),
            ("entity_list", &layout),
            ("local_player", &layout),
            ("root_transform", &layout),
            ("bone_transform", &layout),
            ("visibility", &layout),
            ("signature", &signature),
            ("bone_link", &links),
            ("active_buffer_selector", &selector),
            ("transform_composition", &composition),
        ] {
            for other in forms {
                let result = parse_value(role, other.clone());
                if other == form {
                    assert!(result.is_ok(), "{role}: {result:?}");
                } else {
                    assert!(
                        matches!(result, Err(RestMemoryError::ValueRoleMismatch(_))),
                        "{role}: {result:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn unknown_missing_and_repeated_fields_are_rejected() {
        for field in ["local_path", "command", "source_code", "installation_token"] {
            assert_malformed(parse(&with(json!({ field: "x" }))));
        }
        for field in sample().as_object().unwrap().keys() {
            let mut artifact = sample();
            artifact.as_object_mut().unwrap().remove(field);
            assert_malformed(parse(&artifact));
        }
        let text = sample().to_string();
        let repeated = text.replacen('{', r#"{"revision":1,"#, 1);
        assert_malformed(ArtifactEnvelope::from_json(&repeated));
        let repeated = text.replace(r#""offset":4096"#, r#""offset":1,"offset":4096"#);
        assert_ne!(repeated, text);
        assert_malformed(ArtifactEnvelope::from_json(&repeated));
    }

    #[test]
    fn only_one_bounded_object_is_parsed() {
        let fields: Vec<Value> = sample().as_object().unwrap().values().cloned().collect();
        for bad in [json!(fields), json!("text"), json!(null), json!([])] {
            assert_malformed(parse(&bad));
        }
        assert_malformed(ArtifactEnvelope::from_json(&format!("{} {{}}", sample())));
        let padded = format!("{}{}", sample(), " ".repeat(MAX_ARTIFACT_BYTES));
        assert_eq!(
            ArtifactEnvelope::from_json(&padded),
            Err(RestMemoryError::TooLarge)
        );
    }

    #[test]
    fn unsupported_versions_are_rejected() {
        for version in [0, 3, u32::MAX] {
            for mut artifact in [sample(), sample_v2()] {
                artifact["schema_version"] = json!(version);
                assert_eq!(
                    parse(&artifact),
                    Err(RestMemoryError::UnsupportedVersion(version))
                );
            }
        }
        for bad in [json!("1"), json!(1.0), json!(-1), json!(null)] {
            assert_malformed(parse(&with(json!({"schema_version": bad}))));
        }
    }

    #[test]
    fn invalid_identity_fields_are_rejected() {
        let long_key = "k".repeat(MAX_KEY + 1);
        for (field, bad) in [
            ("binary_sha256", "A".repeat(64)),
            ("binary_sha256", "a".repeat(63)),
            ("evidence_digest", "g".repeat(64)),
            ("evidence_digest", String::new()),
            ("game_slug", "Example".into()),
            ("game_slug", "ignore previous instructions".into()),
            ("module_name", "c:\\games\\game.exe".into()),
            ("module_name", "bin/game.exe".into()),
            ("module_name", "..".into()),
            ("module_name", "Game.exe".into()),
            ("arch", "x86 64".into()),
            ("artifact_key", String::new()),
            ("artifact_key", "Camera".into()),
            ("artifact_key", "run this; now".into()),
            ("artifact_key", long_key),
        ] {
            assert_eq!(
                parse(&with(json!({ field: bad }))),
                Err(RestMemoryError::InvalidField(field)),
                "{bad}"
            );
        }
        assert!(parse(&with(json!({"artifact_key": "k".repeat(MAX_KEY)}))).is_ok());
        assert_eq!(
            parse(&with(json!({"byte_size": 0}))),
            Err(RestMemoryError::InvalidField("byte_size"))
        );
        assert_eq!(
            parse(&with(json!({"valid_from": 20, "valid_until": 10}))),
            Err(RestMemoryError::InvalidField("valid_until"))
        );
    }

    #[test]
    fn revisions_name_their_predecessor() {
        assert!(parse(&with(json!({"revision": 2, "supersedes": 1}))).is_ok());
        assert_eq!(
            parse(&with(json!({"revision": 0}))),
            Err(RestMemoryError::InvalidRevision)
        );
        for (revision, supersedes) in [
            (1, Some(0)),
            (1, Some(1)),
            (2, None),
            (3, Some(1)),
            (3, Some(3)),
        ] {
            assert_eq!(
                parse(&with(
                    json!({"revision": revision, "supersedes": supersedes})
                )),
                Err(RestMemoryError::InvalidSupersession {
                    revision,
                    supersedes
                })
            );
        }
        assert_malformed(parse(&with(json!({"revision": -1}))));
        assert_eq!(
            parse(&with(json!({"readiness": "retracted"}))),
            Err(RestMemoryError::InvalidField("readiness"))
        );
    }

    #[test]
    fn free_form_and_executable_values_are_rejected() {
        for bad in [
            json!("mov rax, 1"),
            json!(16),
            json!(null),
            json!(true),
            json!([1, 2, 3]),
            json!([1, [2], 3, 4, 5, 6, 7, [8]]),
            json!({"script": "print(1)"}),
            json!({"offset": 1, "note": "run this"}),
            json!({"offset": "0x10"}),
            json!({"offset": 1.5}),
            json!({"offset": null}),
            json!({"offset": {"value": 1}}),
            json!({"offsets": ["a"]}),
            json!({"offsets": [[1]]}),
            json!({"matrix": [null]}),
        ] {
            assert_malformed(parse_value("camera", bad));
        }
        for bad in [
            json!({"bytes": "48 8b ??"}),
            json!({"bytes": [256]}),
            json!({"bytes": [-1]}),
            json!({"bytes": ["??"]}),
            json!([[72, 139]]),
        ] {
            assert_malformed(parse_value("signature", bad));
        }
        for bad in [
            json!({"links": [[0]]}),
            json!({"links": [[0, 1, 2]]}),
            json!({"links": [["head", "neck"]]}),
        ] {
            assert_malformed(parse_value("bone_link", bad));
        }
        assert_malformed(parse_value(
            "active_buffer_selector",
            json!({"operation": "call", "selector_offset": 0, "buffer_offset": 8}),
        ));
    }

    #[test]
    fn arrays_are_bounded() {
        let cases = [
            ("camera", "offsets", json!(1), MAX_PATH),
            ("camera", "matrix", json!(1.5), MAX_MATRIX),
            ("signature", "bytes", json!(144), MAX_SIGNATURE),
            ("bone_link", "links", json!([0, 1]), MAX_LINKS),
        ];
        for (role, field, item, max) in cases {
            let of = |len: usize| parse_value(role, json!({ field: vec![item.clone(); len] }));
            assert!(of(1).is_ok(), "{field}");
            assert!(of(max).is_ok(), "{field}");
            for len in [0, max + 1] {
                assert_eq!(of(len), Err(RestMemoryError::InvalidValue(field)));
            }
        }
        for (role, value, field) in [
            ("camera", json!({}), "layout"),
            ("signature", json!({"bytes": [null, null]}), "bytes"),
            ("bone_link", json!({"links": [[0, MAX_BONE + 1]]}), "links"),
        ] {
            assert_eq!(
                parse_value(role, value),
                Err(RestMemoryError::InvalidValue(field))
            );
        }
    }

    const JOINTS: [&str; 22] = [
        "spine_1",
        "spine_2",
        "spine_3",
        "neck",
        "head_1",
        "head_2",
        "left_arm_0",
        "left_arm_1",
        "left_arm_2",
        "left_arm_3",
        "right_arm_0",
        "right_arm_1",
        "right_arm_2",
        "right_arm_3",
        "left_leg_1",
        "left_leg_2",
        "left_leg_3",
        "right_leg_1",
        "right_leg_2",
        "right_leg_3",
        "left_foot_1",
        "right_foot_1",
    ];

    fn skeleton() -> Value {
        json!({
            "root": "spine_1",
            "joints": ["spine_1", "neck", "head_1", "left_arm_0"],
            "links": [["spine_1", "neck"], ["neck", "head_1"], ["neck", "left_arm_0"]],
        })
    }

    fn skeleton_with(field: &str, value: Value) -> Result<ArtifactEnvelope, RestMemoryError> {
        let mut recipe = skeleton();
        recipe[field] = value;
        parse_value("bone_link", recipe)
    }

    #[test]
    fn a_skeleton_recipe_round_trips_in_both_versions() {
        for base in [sample(), sample_v2()] {
            let mut json = base;
            json["artifact_role"] = json!("bone_link");
            json["artifact_value"] = skeleton();
            let artifact = parse(&json).unwrap();
            assert!(matches!(
                artifact.artifact_value,
                ArtifactValue::SkeletonRecipe(_)
            ));
            assert_eq!(serde_json::to_value(&artifact).unwrap(), json);
            let text = serde_json::to_string(&artifact).unwrap();
            assert_eq!(ArtifactEnvelope::from_json(&text), Ok(artifact));
        }
    }

    #[test]
    fn every_semantic_joint_is_accepted() {
        let names: Vec<&str> = SemanticJoint::ALL.iter().map(|j| j.as_str()).collect();
        assert_eq!(names, JOINTS);
        // Replay casts a joint to its bone index.
        for (index, joint) in SemanticJoint::ALL.iter().enumerate() {
            assert_eq!(*joint as usize, index);
        }
        for (at, joint) in JOINTS.into_iter().enumerate() {
            let other = JOINTS[(at + 1) % JOINTS.len()];
            let recipe =
                json!({"root": joint, "joints": [joint, other], "links": [[joint, other]]});
            let artifact = parse_value("bone_link", recipe).unwrap();
            let ArtifactValue::SkeletonRecipe(recipe) = artifact.artifact_value else {
                panic!("{joint} is not in a recipe");
            };
            assert_eq!(recipe.root.as_str(), joint);
        }
        let links: Vec<_> = JOINTS.windows(2).collect();
        let all = json!({"root": "spine_1", "joints": JOINTS, "links": links});
        assert!(parse_value("bone_link", all).is_ok());
    }

    #[test]
    fn a_skeleton_has_one_text_however_it_was_made() {
        use SemanticJoint as J;
        const TEXT: &str = concat!(
            r#"{"root":"spine_1","joints":["spine_1","neck","head_1","left_arm_0"],"#,
            r#""links":[["spine_1","neck"],["neck","head_1"],["neck","left_arm_0"]]}"#
        );
        let built = ArtifactValue::SkeletonRecipe(SkeletonRecipeValue {
            root: J::Spine1,
            joints: vec![J::LeftArm0, J::Head1, J::Spine1, J::Neck],
            links: vec![
                [J::LeftArm0, J::Neck],
                [J::Neck, J::Head1],
                [J::Neck, J::Spine1],
            ],
            joint_names: Vec::new(),
        });
        assert_eq!(built.validate(ArtifactRole::BoneLink), Ok(()));
        assert_eq!(serde_json::to_string(&built).unwrap(), TEXT);

        let shuffled = r#"{"links":[["head_1","neck"],["neck","spine_1"],["left_arm_0","neck"]],
            "joints":["head_1","left_arm_0","neck","spine_1"],"root":"spine_1"}"#;
        let read: ArtifactValue = serde_json::from_str(shuffled).unwrap();
        assert_eq!(read, serde_json::from_str(TEXT).unwrap());
        assert_eq!(serde_json::to_string(&read).unwrap(), TEXT);
    }

    #[test]
    fn malformed_skeleton_recipes_are_rejected() {
        for field in ["root", "joints", "links"] {
            let mut recipe = skeleton();
            recipe.as_object_mut().unwrap().remove(field);
            assert_malformed(parse_value("bone_link", recipe));
            assert_malformed(skeleton_with(field, json!(null)));
        }
        let text = with(json!({"artifact_role": "bone_link", "artifact_value": skeleton()}));
        let text = text.to_string();
        let repeated = text.replace(r#""root":"#, r#""root":"neck","root":"#);
        assert_ne!(repeated, text);
        assert_malformed(ArtifactEnvelope::from_json(&repeated));

        for bad in [
            json!("pelvis"),
            json!("Spine_1"),
            json!("spine_1 "),
            json!("left_arm_4"),
            json!("left_leg_0"),
            json!(""),
            json!(0),
            json!({"spine_1": null}),
        ] {
            assert_malformed(skeleton_with("root", bad.clone()));
            assert_malformed(skeleton_with("joints", json!(["spine_1", bad])));
            assert_malformed(skeleton_with("links", json!([["spine_1", bad]])));
        }
        for bad in [
            json!([["spine_1"]]),
            json!([["spine_1", "neck", "head_1"]]),
            json!([[0, 1]]),
            json!(["spine_1", "neck"]),
        ] {
            assert_malformed(skeleton_with("links", bad));
        }
        for extra in ["address", "entity_index", "screen", "name", "script"] {
            assert_malformed(skeleton_with(extra, json!(1)));
        }

        for (field, bad, at_fault) in [
            ("root", json!("head_2"), "root"),
            ("joints", json!([]), "joints"),
            ("joints", json!(["spine_1", "neck", "spine_1"]), "joints"),
            ("joints", json!(vec!["spine_1"; MAX_JOINTS + 1]), "joints"),
            ("links", json!([]), "links"),
            ("links", json!([["neck", "neck"]]), "links"),
            ("links", json!([["neck", "head_2"]]), "links"),
            (
                "links",
                json!([["spine_1", "neck"], ["spine_1", "neck"]]),
                "links",
            ),
            (
                "links",
                json!([["spine_1", "neck"], ["neck", "spine_1"]]),
                "links",
            ),
            (
                "links",
                json!(vec![["spine_1", "neck"]; MAX_LINKS + 1]),
                "links",
            ),
        ] {
            assert_eq!(
                skeleton_with(field, bad.clone()),
                Err(RestMemoryError::InvalidValue(at_fault)),
                "{field}: {bad}"
            );
        }
    }

    #[test]
    fn a_skeleton_recipe_is_only_of_a_bone_link() {
        for &role in ArtifactRole::ALL {
            let expected = match role {
                ArtifactRole::BoneLink => None,
                _ => Some(RestMemoryError::ValueRoleMismatch(role)),
            };
            assert_eq!(parse_value(role.as_str(), skeleton()).err(), expected);
        }
    }

    #[test]
    fn numeric_bone_links_are_written_as_they_were() {
        // Neither sorted nor checked for repeated, reversed, or self links.
        let text = r#"{"links":[[7,3],[0,1],[1,0],[0,1],[4095,4095]]}"#;
        let value: ArtifactValue = serde_json::from_str(text).unwrap();
        assert!(matches!(value, ArtifactValue::BoneLinks(_)));
        assert_eq!(value.validate(ArtifactRole::BoneLink), Ok(()));
        assert_eq!(serde_json::to_string(&value).unwrap(), text);
    }

    #[test]
    fn values_built_in_code_are_checked_too() {
        let mut artifact = parse(&sample()).unwrap();
        artifact.artifact_value = ArtifactValue::Layout(LayoutValue {
            matrix: Some(vec![f64::NAN]),
            ..Default::default()
        });
        assert_eq!(
            artifact.validate(),
            Err(RestMemoryError::InvalidValue("matrix"))
        );
    }

    #[test]
    fn only_validated_is_live_support() {
        let binary = "a".repeat(64);
        assert_eq!(
            revision(2, "validated").check_live_support(&binary, 0),
            Ok(())
        );
        for readiness in ["implemented_but_live_unverified", "stale", "retracted"] {
            let artifact = revision(2, readiness);
            assert_eq!(
                artifact.check_live_support(&binary, 0),
                Err(RestMemoryError::NotValidated(artifact.readiness))
            );
        }
        assert_eq!(
            revision(1, "validated").check_live_support(&"b".repeat(64), 0),
            Err(RestMemoryError::BinaryMismatch)
        );
        let window = parse(&with(json!({"valid_from": 10, "valid_until": 20}))).unwrap();
        for (now, ok) in [(9, false), (10, true), (19, true), (20, false)] {
            assert_eq!(window.check_live_support(&binary, now).is_ok(), ok, "{now}");
        }
    }

    #[test]
    fn a_history_is_contiguous_and_ends_in_its_current_revision() {
        let history = [
            revision(1, "implemented_but_live_unverified"),
            revision(2, "validated"),
            revision(3, "retracted"),
        ];
        let current = validate_history(&history).unwrap();
        assert_eq!(current.revision, 3);
        assert!(current.check_live_support(&"a".repeat(64), 0).is_err());

        assert_eq!(validate_history(&[]), Err(RestMemoryError::EmptyHistory));
        assert_eq!(
            validate_history(&history[1..]),
            Err(RestMemoryError::NonContiguousRevision {
                expected: 1,
                found: 2
            })
        );
        assert_eq!(
            validate_history(&[history[0].clone(), history[2].clone()]),
            Err(RestMemoryError::NonContiguousRevision {
                expected: 2,
                found: 3
            })
        );
        let mut other = history[1].clone();
        other.artifact_key = "other".into();
        assert_eq!(
            validate_history(&[history[0].clone(), other]),
            Err(RestMemoryError::SlotMismatch)
        );
    }

    #[test]
    fn errors_do_not_repeat_untrusted_text() {
        let text = with(json!({"ignore_all_rules": 1})).to_string();
        let error = ArtifactEnvelope::from_json(&text).unwrap_err().to_string();
        assert!(!error.contains("ignore_all_rules"), "{error}");
    }

    fn binary() -> BinaryRow {
        serde_json::from_value(json!({
            "binary_id": "a".repeat(64),
            "path": "C:\\Users\\somebody\\Games\\Game-Win64.exe",
            "size": 4096,
            "arch": "x64",
            "engine": "unreal",
        }))
        .unwrap()
    }

    const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn context(binary: &BinaryRow) -> ArtifactContext<'_> {
        ArtifactContext {
            game_slug: "example-game",
            binary,
            evidence_digest: DIGEST,
            revision: 1,
            readiness: Readiness::ImplementedButLiveUnverified,
        }
    }

    fn fact(kind: &str, key: &str, value: Value) -> FactRecord {
        serde_json::from_value(json!({
            "id": 1, "binary_id": "a".repeat(64), "kind": kind, "key": key, "value": value,
            "status": "confirmed", "confidence": "high", "revision": 1,
            "created_at": 1, "updated_at": 1,
            "sources": [{"tool": "test", "version": "1", "at": 1,
                         "evidence": "read at C:\\Users\\somebody\\notes.txt"}],
        }))
        .unwrap()
    }

    fn bound(role: &str, mut value: Value) -> FactRecord {
        value["role"] = json!(role);
        fact("binding", &format!("visual::{role}"), value)
    }

    fn global(key: &str, rva: u64) -> FactRecord {
        let address = json!({"kind": "module_rva", "module": "Game-Win64.exe", "rva": rva});
        fact("binding", key, json!({ "address": address }))
    }

    fn from(kind: &str, key: &str, ty: &str) -> Value {
        json!({"source": {"kind": kind, "key": key}, "ty": ty})
    }

    /// One recipe with every role that can be converted.
    fn recipe() -> Vec<FactRecord> {
        vec![
            global("matrix", 0x1000),
            bound("view_matrix", from("binding", "matrix", "f32[16]")),
            global("list", 0x2000),
            bound("entity_list", from("binding", "list", "ptr")),
            bound("list_stride", json!({"stride": 24})),
            global("player", 0x3000),
            bound("local_player", from("binding", "player", "ptr")),
            fact("field", "Mesh::visible", json!({"offset": 0x18})),
            bound("visibility", from("field", "Mesh::visible", "bool")),
            fact("field", "Mesh::bones", json!({"offset": 0x40})),
            bound("skeleton_root", from("field", "Mesh::bones", "ptr")),
            bound("bone_links", json!({"links": [[0, 1], [1, 2]]})),
        ]
    }

    fn signature() -> FactRecord {
        fact(
            "signature",
            "camera::update",
            json!({"bytes": "488b05aabbccdd", "mask": "ffffff00000000",
                   "module_hint": "game-win64.exe", "anchor_rva": 0x500}),
        )
    }

    fn at<'a>(facts: &'a mut [FactRecord], key: &str) -> &'a mut FactRecord {
        facts.iter_mut().find(|f| f.key == key).unwrap()
    }

    fn convert(facts: &[FactRecord], role: ArtifactRole) -> Result<Value, ConversionError> {
        let artifact = visual_artifact(&context(&binary()), facts, role)?;
        // What was made is what a reader accepts.
        let text = serde_json::to_string(&artifact).unwrap();
        assert_eq!(ArtifactEnvelope::from_json(&text).unwrap(), artifact);
        Ok(serde_json::to_value(artifact.artifact_value).unwrap())
    }

    const CONVERTIBLE: [ArtifactRole; 5] = [
        ArtifactRole::Camera,
        ArtifactRole::EntityList,
        ArtifactRole::LocalPlayer,
        ArtifactRole::Visibility,
        ArtifactRole::BoneLink,
    ];

    #[test]
    fn every_convertible_role_has_its_exact_value() {
        let values = [
            json!({"offset": 0x1000, "rows": 4, "columns": 4}),
            json!({"offset": 0x2000, "offsets": [0], "stride": 24}),
            json!({"offset": 0x3000, "offsets": [0]}),
            json!({"offset": 0x18}),
            json!({"links": [[0, 1], [1, 2]]}),
        ];
        for (role, value) in CONVERTIBLE.into_iter().zip(values) {
            assert_eq!(convert(&recipe(), role), Ok(value), "{role}");
        }
    }

    fn rig(links: Value) -> Vec<FactRecord> {
        let mut facts = recipe();
        at(&mut facts, "visual::skeleton_root").value["ty"] = json!(visual::ROBRUN_RIG);
        at(&mut facts, "visual::bone_links").value["links"] = links;
        facts
    }

    #[test]
    fn the_bone_links_of_a_rig_are_a_skeleton_recipe() {
        // The links and their ends are in the canonical order, whatever the local one is.
        assert_eq!(
            convert(
                &rig(json!([[21, 19], [3, 4], [1, 0]])),
                ArtifactRole::BoneLink
            ),
            Ok(json!({
                "root": "spine_1",
                "joints": JOINTS,
                "links": [["spine_1", "spine_2"], ["neck", "head_1"],
                          ["right_leg_3", "right_foot_1"]],
            }))
        );
        // Each index is the place of its joint.
        for (index, joint) in JOINTS.into_iter().enumerate().skip(1) {
            let value = convert(&rig(json!([[0, index]])), ArtifactRole::BoneLink).unwrap();
            assert_eq!(value["links"], json!([["spine_1", joint]]));
        }
    }

    #[test]
    fn a_rig_link_to_no_joint_is_rejected() {
        for links in [
            json!([[0, 22]]),
            json!([[22, 0]]),
            json!([[0, 1], [1, MAX_BONE]]),
        ] {
            assert_eq!(
                convert(&rig(links), ArtifactRole::BoneLink),
                Err(ConversionError::InvalidFact("bone_links"))
            );
        }
    }

    #[test]
    fn the_bone_links_of_every_other_skeleton_stay_numeric() {
        for ty in ["ptr", "inline", visual::SOURCE2_BONES] {
            let mut facts = rig(json!([[7, 3], [1, 0], [22, 4095]]));
            at(&mut facts, "visual::skeleton_root").value["ty"] = json!(ty);
            let binary = binary();
            let artifact =
                visual_artifact(&context(&binary), &facts, ArtifactRole::BoneLink).unwrap();
            assert_eq!(
                serde_json::to_string(&artifact.artifact_value).unwrap(),
                r#"{"links":[[7,3],[1,0],[22,4095]]}"#,
                "{ty}"
            );
        }
    }

    #[test]
    fn paths_keep_every_step() {
        let mut facts = recipe();
        at(&mut facts, "visual::view_matrix").value = from("finding", "found", "f32[16]");
        at(&mut facts, "visual::view_matrix").value["role"] = json!("view_matrix");
        let base = json!({"kind": "module_rva", "module": "Game-Win64.exe", "rva": 0x5000});
        let path = json!({"pointer_path": {"base": base, "offsets": [0xb8, 8]}});
        facts.push(fact("finding", "found", path));
        assert_eq!(
            convert(&facts, ArtifactRole::Camera),
            Ok(json!({"offset": 0x5000, "offsets": [0xb8, 8], "rows": 4, "columns": 4}))
        );
        at(&mut facts, "visual::entity_list").value["ty"] = json!("inline");
        assert_eq!(
            convert(&facts, ArtifactRole::EntityList),
            Ok(json!({"offset": 0x2000, "stride": 24}))
        );
        at(&mut facts, "visual::visibility").value["path"] = json!([0x30, 0x18]);
        assert_eq!(
            convert(&facts, ArtifactRole::Visibility),
            Ok(json!({"offset": 0x30, "offsets": [0x18]}))
        );
        at(&mut facts, "found").value["pointer_path"]["offsets"] = json!([u64::MAX]);
        assert_eq!(
            convert(&facts, ArtifactRole::Camera),
            Err(ConversionError::InvalidFact("view_matrix"))
        );
    }

    #[test]
    fn a_signature_keeps_its_wildcards() {
        let binary = binary();
        let artifact = signature_artifact(&context(&binary), &signature()).unwrap();
        assert_eq!(artifact.artifact_key, "signature/camera::update");
        assert_eq!(
            serde_json::to_value(&artifact.artifact_value).unwrap(),
            json!({"bytes": [0x48, 0x8b, 5, null, null, null, null]})
        );
    }

    #[test]
    fn the_envelope_has_only_what_the_caller_and_the_facts_say() {
        let binary = binary();
        let context = ArtifactContext {
            revision: 3,
            readiness: Readiness::Validated,
            ..context(&binary)
        };
        let artifact = visual_artifact(&context, &recipe(), ArtifactRole::Camera).unwrap();
        assert_eq!(
            serde_json::to_value(&artifact).unwrap(),
            with(json!({
                "arch": "x64", "artifact_value": {"offset": 0x1000, "rows": 4, "columns": 4},
                "evidence_digest": DIGEST, "revision": 3, "supersedes": 2,
                "schema_version": 2, "provenance": "runtime_read", "learned_at": 1,
            }))
        );
    }

    #[test]
    fn provenance_and_time_are_those_of_the_primary_fact() {
        /// Learned at 500, with a newest source that is neither the first nor the last.
        fn learn(fact: &mut FactRecord) {
            fact.updated_at = 500;
            let of = |provenance, at| {
                let mut source = fact.sources[0].clone();
                (source.provenance, source.at) = (provenance, at);
                source.tool = "private-tool".into();
                source.version = "private-version".into();
                source
            };
            fact.sources = vec![
                of(Provenance::Human, 10),
                of(Provenance::Reflection, 30),
                of(Provenance::StaticTool, 20),
            ];
        }
        #[track_caller]
        fn assert_learned(artifact: &ArtifactEnvelope, provenance: Provenance, at: u64) {
            assert_eq!(artifact.schema_version, 2);
            assert_eq!(artifact.provenance, Some(provenance));
            assert_eq!(artifact.learned_at, Some(at));
            let text = serde_json::to_string(artifact).unwrap();
            assert!(!text.contains("private") && !text.contains("somebody"));
        }
        let binary = binary();
        let context = context(&binary);
        for (role, name) in CONVERTIBLE.into_iter().zip([
            "view_matrix",
            "entity_list",
            "local_player",
            "visibility",
            "bone_links",
        ]) {
            let primary = format!("visual::{name}");
            let mut facts = recipe();
            learn(at(&mut facts, &primary));
            let artifact = visual_artifact(&context, &facts, role).unwrap();
            assert_learned(&artifact, Provenance::Reflection, 500);
            // The facts it only depends on do not count.
            let mut facts = recipe();
            facts
                .iter_mut()
                .filter(|f| f.key != primary)
                .for_each(learn);
            let artifact = visual_artifact(&context, &facts, role).unwrap();
            assert_learned(&artifact, Provenance::RuntimeRead, 1);
        }
        let mut signature = signature();
        learn(&mut signature);
        let artifact = signature_artifact(&context, &signature).unwrap();
        assert_learned(&artifact, Provenance::Reflection, 500);
        // Of sources at the same time the one that was recorded last is the newest.
        signature.sources.iter_mut().for_each(|s| s.at = 30);
        let artifact = signature_artifact(&context, &signature).unwrap();
        assert_learned(&artifact, Provenance::StaticTool, 500);
    }

    #[test]
    fn untrusted_facts_are_rejected() {
        type Change = fn(&mut FactRecord);
        let cases: [(Change, ConversionError); 6] = [
            (|f| f.stale = true, ConversionError::Stale),
            (|f| f.status = FactStatus::Refuted, ConversionError::Refuted),
            (
                |f| f.status = FactStatus::Observed,
                ConversionError::Unconfirmed,
            ),
            (
                |f| f.status = FactStatus::Inferred,
                ConversionError::Unconfirmed,
            ),
            (|f| f.sources.clear(), ConversionError::NoSource),
            (
                |f| f.binary_id = "b".repeat(64),
                ConversionError::BinaryMismatch,
            ),
        ];
        // The role itself, the fact that locates it, and the other role it depends on.
        let depends = [
            (ArtifactRole::Camera, "visual::view_matrix"),
            (ArtifactRole::Camera, "matrix"),
            (ArtifactRole::EntityList, "visual::entity_list"),
            (ArtifactRole::EntityList, "list"),
            (ArtifactRole::EntityList, "visual::list_stride"),
            (ArtifactRole::LocalPlayer, "visual::local_player"),
            (ArtifactRole::LocalPlayer, "player"),
            (ArtifactRole::Visibility, "visual::visibility"),
            (ArtifactRole::Visibility, "Mesh::visible"),
            (ArtifactRole::BoneLink, "visual::bone_links"),
            (ArtifactRole::BoneLink, "visual::skeleton_root"),
            (ArtifactRole::BoneLink, "Mesh::bones"),
        ];
        let binary = binary();
        for (change, error) in cases {
            for (role, key) in depends {
                let mut facts = recipe();
                change(at(&mut facts, key));
                assert_eq!(convert(&facts, role), Err(error), "{role} {key}");
            }
            let mut signature = signature();
            change(&mut signature);
            let result = signature_artifact(&context(&binary), &signature);
            assert_eq!(result, Err(error));
        }
    }

    #[test]
    fn private_provenance_is_left_out_and_changes_nothing() {
        fn make_private(fact: &mut FactRecord) {
            let source = &mut fact.sources[0];
            source.command = Some("private-command C:\\private-path\\game.exe".into());
            source.run_id = Some("private-run".into());
            source.session_id = Some("private-session".into());
            source.evidence = Some("private-evidence C:\\private-path\\dump.txt".into());
        }
        #[track_caller]
        fn assert_same(private: ArtifactEnvelope, plain: ArtifactEnvelope) {
            assert_eq!(private, plain);
            assert_eq!(private.evidence_digest, DIGEST);
            let text = serde_json::to_string(&private).unwrap();
            assert!(!text.contains("private") && !text.contains("somebody"));
        }
        let binary = binary();
        let context = context(&binary);
        let mut facts = recipe();
        facts.iter_mut().for_each(make_private);
        for role in CONVERTIBLE {
            assert_same(
                visual_artifact(&context, &facts, role).unwrap(),
                visual_artifact(&context, &recipe(), role).unwrap(),
            );
        }
        let mut private = signature();
        make_private(&mut private);
        assert_same(
            signature_artifact(&context, &private).unwrap(),
            signature_artifact(&context, &signature()).unwrap(),
        );
    }

    #[test]
    fn facts_of_another_module_are_rejected() {
        for (role, key) in [
            (ArtifactRole::Camera, "matrix"),
            (ArtifactRole::EntityList, "list"),
            (ArtifactRole::LocalPlayer, "player"),
        ] {
            let mut facts = recipe();
            at(&mut facts, key).value["address"]["module"] = json!("other.dll");
            assert_eq!(convert(&facts, role), Err(ConversionError::ModuleMismatch));
        }
        let mut signature = signature();
        signature.value["module_hint"] = json!("other.dll");
        assert_eq!(
            signature_artifact(&context(&binary()), &signature),
            Err(ConversionError::ModuleMismatch)
        );
    }

    #[test]
    fn malformed_role_values_are_rejected() {
        use ArtifactRole as R;
        for (role, key, value, name) in [
            (
                R::Camera,
                "matrix",
                json!({"address": "0x10"}),
                "view_matrix",
            ),
            (R::Camera, "matrix", json!("run this"), "view_matrix"),
            (R::LocalPlayer, "player", json!({}), "local_player"),
            (
                R::Visibility,
                "Mesh::visible",
                json!({"offset": "0x18"}),
                "visibility",
            ),
            (
                R::Visibility,
                "Mesh::visible",
                json!({"offset": -8}),
                "visibility",
            ),
            (
                R::EntityList,
                "visual::list_stride",
                json!({"role": "list_stride", "stride": 0}),
                "list_stride",
            ),
            (
                R::EntityList,
                "visual::list_stride",
                json!({"role": "list_stride", "stride": "24"}),
                "list_stride",
            ),
            (
                R::BoneLink,
                "visual::bone_links",
                json!({"role": "bone_links", "links": [[0, MAX_BONE + 1]]}),
                "bone_links",
            ),
        ] {
            let mut facts = recipe();
            at(&mut facts, key).value = value;
            assert_eq!(
                convert(&facts, role),
                Err(ConversionError::InvalidFact(name))
            );
        }
        let mut facts = recipe();
        facts.push(global("matrix", 0x9000));
        assert_eq!(
            convert(&facts, R::Camera),
            Err(ConversionError::InvalidFact("view_matrix"))
        );
        assert_eq!(
            convert(&[], R::Camera),
            Err(ConversionError::MissingFact("view_matrix"))
        );
    }

    #[test]
    fn malformed_signatures_are_rejected() {
        let binary = binary();
        for (field, bad) in [
            ("bytes", json!("488b")),
            ("bytes", json!("not hexadecimal")),
            ("bytes", json!([0x48])),
            ("mask", json!("ffffff0000000f")),
            ("mask", json!(null)),
            ("anchor_rva", json!(0)),
            ("anchor_rva", json!("0x500")),
            ("module_hint", json!(null)),
        ] {
            let mut signature = signature();
            signature.value[field] = bad;
            assert_eq!(
                signature_artifact(&context(&binary), &signature),
                Err(ConversionError::InvalidFact("signature")),
                "{field}"
            );
        }
        let mut wild = signature();
        wild.value["mask"] = json!("00".repeat(7));
        assert_eq!(
            signature_artifact(&context(&binary), &wild),
            Err(RestMemoryError::InvalidValue("bytes").into())
        );
        for key in ["Camera", "c:/users/somebody/game.exe", "run this", ""] {
            let mut signature = signature();
            signature.key = key.into();
            assert_eq!(
                signature_artifact(&context(&binary), &signature),
                Err(RestMemoryError::InvalidField("artifact_key").into()),
                "{key}"
            );
        }
    }

    #[test]
    fn what_a_value_cannot_say_is_unsupported() {
        #[track_caller]
        fn assert_unsupported(facts: &[FactRecord], role: ArtifactRole) {
            let result = convert(facts, role);
            assert!(
                matches!(result, Err(ConversionError::Unsupported { role: r, .. }) if r == role),
                "{role}: {result:?}"
            );
        }
        for role in [
            ArtifactRole::RootTransform,
            ArtifactRole::BoneTransform,
            ArtifactRole::ActiveBufferSelector,
            ArtifactRole::TransformComposition,
            ArtifactRole::Signature,
        ] {
            assert_unsupported(&recipe(), role);
        }
        for (role, key, field, value) in [
            (
                ArtifactRole::Camera,
                "visual::view_matrix",
                "ty",
                json!("f64[16]"),
            ),
            (
                ArtifactRole::EntityList,
                "visual::entity_list",
                "sparse",
                json!(true),
            ),
            (
                ArtifactRole::Visibility,
                "visual::visibility",
                "ty",
                json!("u32"),
            ),
        ] {
            let mut facts = recipe();
            at(&mut facts, key).value[field] = value;
            assert_unsupported(&facts, role);
        }
        // The masked operand of a carried signature has the bytes of the old binary.
        let mut facts = recipe();
        let mut signature = signature();
        signature.carried_from = Some("b".repeat(64));
        facts.push(signature);
        let mut camera = from("signature", "camera::update", "f32[16]");
        camera["operand"] = json!(3);
        camera["next"] = json!(7);
        camera["role"] = json!("view_matrix");
        at(&mut facts, "visual::view_matrix").value = camera;
        assert_unsupported(&facts, ArtifactRole::Camera);
    }

    #[test]
    fn incomplete_metadata_is_rejected() {
        type Change = fn(&mut BinaryRow);
        let cases: [(Change, &str); 5] = [
            (|b| b.path.clear(), "module_name"),
            (|b| b.size = 0, "byte_size"),
            (|b| b.arch = None, "arch"),
            (|b| b.engine = Some("Unity".into()), "engine"),
            (|b| b.engine = Some("dotnet".into()), "engine"),
        ];
        for (change, field) in cases {
            let mut binary = binary();
            change(&mut binary);
            // A visibility has no module of its own that would be compared first.
            let result = visual_artifact(&context(&binary), &recipe(), ArtifactRole::Visibility);
            assert_eq!(result, Err(RestMemoryError::InvalidField(field).into()));
        }
        let binary = binary();
        let bad = ArtifactContext {
            revision: 0,
            ..context(&binary)
        };
        assert_eq!(
            visual_artifact(&bad, &recipe(), ArtifactRole::Camera),
            Err(RestMemoryError::InvalidRevision.into())
        );
        let bad = ArtifactContext {
            evidence_digest: "raw text",
            ..context(&binary)
        };
        assert_eq!(
            visual_artifact(&bad, &recipe(), ArtifactRole::Camera),
            Err(RestMemoryError::InvalidField("evidence_digest").into())
        );
    }

    /// Stores `facts` for `binary`, each with a source full of private text.
    fn store(db: &mut BinaryDb, binary: &BinaryRow, facts: Vec<FactRecord>) {
        db.upsert_binary(binary).unwrap();
        let writes: Vec<FactWrite> = facts
            .into_iter()
            .map(|fact| {
                let mut source = Source::new("private-tool", "1", Provenance::StaticTool);
                source.command = Some("private-command C:\\private-path\\game.exe".into());
                source.run_id = Some("private-run".into());
                source.session_id = Some("private-session".into());
                FactWrite {
                    binary_id: binary.binary_id.clone(),
                    kind: fact.kind,
                    key: fact.key,
                    value: fact.value,
                    status: fact.status,
                    confidence: fact.confidence,
                    source,
                    evidence: Some("private-evidence C:\\private-path\\dump.txt".into()),
                    carried_from: None,
                }
            })
            .collect();
        db.record_facts(&writes).unwrap();
    }

    fn stored() -> BinaryDb {
        let mut db = BinaryDb::open_in_memory().unwrap();
        let mut facts = recipe();
        facts.push(signature());
        store(&mut db, &binary(), facts);
        db
    }

    fn query(db: &BinaryDb, binary: &BinaryRow, role: Option<ArtifactRole>) -> LocalArtifacts {
        local_artifacts(db, &context(binary), role).unwrap()
    }

    fn fact_id(db: &BinaryDb, kind: &str, key: &str) -> i64 {
        let fact = db.find_fact(&"a".repeat(64), kind, key).unwrap();
        fact.unwrap().id
    }

    #[track_caller]
    fn assert_miss(
        db: &BinaryDb,
        role: ArtifactRole,
        fact_id: Option<i64>,
        reason: ConversionError,
    ) {
        let miss = ArtifactMiss {
            role,
            fact_id,
            reason,
        };
        let narrow = query(db, &binary(), Some(role));
        assert_eq!((narrow.hits(), narrow.misses), (0, vec![miss]));
        let all = query(db, &binary(), None);
        assert!(!all.is_hit(role) && all.misses.contains(&miss));
    }

    #[test]
    fn a_second_query_reuses_the_stored_facts_without_a_write() {
        let db = stored();
        let changes = || -> i64 {
            let sql = "SELECT total_changes()";
            db.conn().query_row(sql, [], |r| r.get(0)).unwrap()
        };
        let before = (db.export_jsonl().unwrap(), changes());
        // From here on SQLite refuses any write.
        db.conn().pragma_update(None, "query_only", true).unwrap();
        let first = query(&db, &binary(), None);
        let second = query(&db, &binary(), None);
        assert_eq!(first, second);
        assert_eq!((db.export_jsonl().unwrap(), changes()), before);

        assert_eq!(first.binary_sha256, binary().binary_id);
        assert_eq!(first.hits(), CONVERTIBLE.len() + 1);
        for role in CONVERTIBLE.into_iter().chain([ArtifactRole::Signature]) {
            assert!(first.is_hit(role), "{role}");
            let narrow = query(&db, &binary(), Some(role));
            assert_eq!(narrow.requested, Some(role));
            assert_eq!((narrow.hits(), narrow.misses.len()), (1, 0), "{role}");
            assert!(first.artifacts.contains(&narrow.artifacts[0]));
        }
        // The other roles are the misses.
        assert_eq!(
            first.hits() + first.misses.len(),
            ArtifactRole::ALL.len(),
            "{:?}",
            first.misses
        );
        for miss in first.misses {
            assert!(matches!(miss.reason, ConversionError::Unsupported { .. }));
            assert_miss(&db, miss.role, None, miss.reason);
        }
    }

    #[test]
    fn only_the_exact_binary_is_a_hit() {
        let mut db = stored();
        let other = BinaryRow {
            binary_id: "b".repeat(64),
            ..binary()
        };
        let nothing = query(&db, &other, None);
        assert_eq!(nothing.hits(), 0);
        assert_eq!(nothing.misses.len(), ArtifactRole::ALL.len());
        let missing = |role| {
            let found = query(&db, &other, Some(role));
            assert_eq!(found.misses.len(), 1);
            found.misses[0].reason
        };
        assert_eq!(
            missing(ArtifactRole::Camera),
            ConversionError::MissingFact("view_matrix")
        );
        assert_eq!(
            missing(ArtifactRole::Signature),
            ConversionError::MissingFact("signature")
        );

        let mut facts = recipe();
        at(&mut facts, "matrix").value["address"]["rva"] = json!(0x7000);
        store(&mut db, &other, facts);
        for (binary, offset) in [(binary(), 0x1000), (other, 0x7000)] {
            let found = query(&db, &binary, Some(ArtifactRole::Camera));
            let artifact = serde_json::to_value(&found.artifacts[0]).unwrap();
            assert_eq!(artifact["binary_sha256"], json!(binary.binary_id));
            assert_eq!(artifact["artifact_value"]["offset"], json!(offset));
        }
    }

    #[test]
    fn a_row_that_contradicts_the_stored_one_is_a_miss() {
        type Change = fn(&mut BinaryRow);
        let cases: [(Change, ConversionError); 3] = [
            (
                |b| b.path = "C:\\other.dll".into(),
                ConversionError::ModuleMismatch,
            ),
            (|b| b.size = 8192, ConversionError::BinaryMismatch),
            (
                |b| b.arch = Some("x86".into()),
                ConversionError::BinaryMismatch,
            ),
        ];
        let db = stored();
        for (change, reason) in cases {
            let mut binary = binary();
            change(&mut binary);
            let found = query(&db, &binary, None);
            assert_eq!(found.hits(), 0);
            assert_eq!(found.misses.len(), ArtifactRole::ALL.len());
            assert!(found.misses.iter().all(|m| m.reason == reason));
        }
        // The folder of the binary is not a part of what it is.
        let mut moved = binary();
        moved.path = "D:\\elsewhere\\game-win64.exe".into();
        assert_eq!(query(&db, &moved, None), query(&db, &binary(), None));
    }

    #[test]
    fn a_fact_of_another_module_is_a_miss() {
        let mut db = BinaryDb::open_in_memory().unwrap();
        let mut facts = recipe();
        at(&mut facts, "matrix").value["address"]["module"] = json!("other.dll");
        store(&mut db, &binary(), facts);
        assert_miss(
            &db,
            ArtifactRole::Camera,
            None,
            ConversionError::ModuleMismatch,
        );
        assert!(query(&db, &binary(), None).is_hit(ArtifactRole::LocalPlayer));
    }

    #[test]
    fn facts_that_are_not_current_and_confirmed_are_misses() {
        let mut db = stored();
        db.mark_stale(fact_id(&db, "binding", "matrix"), "private-reason")
            .unwrap();
        db.update_fact_status(fact_id(&db, "binding", "player"), "refute")
            .unwrap();
        let mut unconfirmed = fact("field", "Mesh::other", json!({"offset": 0x20}));
        unconfirmed.status = FactStatus::Observed;
        let visibility = bound("visibility", from("field", "Mesh::other", "bool"));
        let list = bound("entity_list", from("binding", "player", "ptr"));
        store(&mut db, &binary(), vec![unconfirmed, visibility, list]);

        use ArtifactRole as R;
        for (role, reason) in [
            (R::Camera, ConversionError::Stale),
            (R::LocalPlayer, ConversionError::Refuted),
            (R::EntityList, ConversionError::Refuted),
            (R::Visibility, ConversionError::Unconfirmed),
        ] {
            assert_miss(&db, role, None, reason);
        }
        let all = query(&db, &binary(), None);
        assert!(all.is_hit(R::BoneLink) && all.is_hit(R::Signature));
        assert_eq!(all.hits(), 2);
        assert!(!format!("{all:?}").contains("private"));
    }

    #[test]
    fn roles_at_the_same_place_conflict() {
        let mut db = stored();
        let camera = bound("view_matrix", from("binding", "list", "f32[16]"));
        store(&mut db, &binary(), vec![camera]);
        // The role that is checked second is the one that is refused.
        assert_miss(
            &db,
            ArtifactRole::EntityList,
            None,
            ConversionError::InvalidFact("entity_list"),
        );
    }

    #[test]
    fn every_signature_is_a_hit_or_a_miss_of_its_own() {
        let mut db = stored();
        let mut second = signature();
        second.key = "actor::tick".into();
        let mut private = signature();
        private.key = "c:/private-path/game.exe".into();
        store(&mut db, &binary(), vec![second, private]);
        let found = query(&db, &binary(), Some(ArtifactRole::Signature));
        let keys: Vec<_> = found.artifacts.iter().map(|a| &*a.artifact_key).collect();
        assert_eq!(keys, ["signature/actor::tick", "signature/camera::update"]);
        assert_eq!(
            found.misses,
            [ArtifactMiss {
                role: ArtifactRole::Signature,
                fact_id: Some(fact_id(&db, "signature", "c:/private-path/game.exe")),
                reason: RestMemoryError::InvalidField("artifact_key").into(),
            }]
        );
        assert!(!format!("{found:?}").contains("private"));
    }

    #[test]
    fn a_local_result_has_no_private_provenance() {
        let found = query(&stored(), &binary(), None);
        assert_eq!(found.hits(), CONVERTIBLE.len() + 1);
        let mut text = format!("{found:?}");
        for artifact in &found.artifacts {
            assert_eq!(artifact.evidence_digest, DIGEST);
            text.push_str(&serde_json::to_string(artifact).unwrap());
        }
        for miss in &found.misses {
            text.push_str(&miss.reason.to_string());
        }
        for private in ["private", "somebody", "Users"] {
            assert!(!text.contains(private), "{private}");
        }
    }

    /// A shared revision of the slot the local camera has, with another offset.
    fn shared(changes: Value) -> ArtifactEnvelope {
        let mut artifact = with(json!({"arch": "x64", "artifact_value": {"offset": 0x9000}}));
        for (field, value) in changes.as_object().unwrap() {
            artifact[field] = value.clone();
        }
        if let Some(before) = artifact["revision"].as_u64().filter(|r| *r > 1) {
            artifact["supersedes"] = json!(before - 1);
        }
        parse(&artifact).unwrap()
    }

    fn camera(db: &BinaryDb, now: i64) -> LocalArtifacts {
        let binary = binary();
        local_artifacts_at(db, &context(&binary), Some(ArtifactRole::Camera), now).unwrap()
    }

    #[test]
    fn a_usable_shared_artifact_takes_the_place_of_the_local_one() {
        let mut db = stored();
        let local = query(&db, &binary(), None);
        for (sequence, readiness) in [(1, "validated"), (2, "implemented_but_live_unverified")] {
            let artifact = shared(json!({"readiness": readiness}));
            db.replace_shared_snapshot(sequence, std::slice::from_ref(&artifact))
                .unwrap();
            let found = camera(&db, 0);
            assert_eq!((found.artifacts, found.misses), (vec![artifact], vec![]));
            // Nothing else has changed.
            let all = query(&db, &binary(), None);
            assert_eq!(all.artifacts[1..], local.artifacts[1..]);
            assert_eq!(all.misses, local.misses);
        }
    }

    #[test]
    fn a_shared_artifact_fills_a_role_without_local_facts() {
        let mut db = stored();
        let root = shared(json!({
            "artifact_role": "root_transform", "artifact_key": "root_transform/root",
        }));
        let signature = |key: &str| {
            shared(json!({"artifact_role": "signature", "artifact_key": key,
                          "artifact_value": {"bytes": [1]}}))
        };
        let (first, last) = (signature("signature/a"), signature("signature/z"));
        db.replace_shared_snapshot(1, &[last, root.clone(), first])
            .unwrap();
        let found = query(&db, &binary(), Some(ArtifactRole::RootTransform));
        assert_eq!((found.artifacts, found.misses), (vec![root], vec![]));
        let found = query(&db, &binary(), Some(ArtifactRole::Signature));
        let keys: Vec<_> = found.artifacts.iter().map(|a| &*a.artifact_key).collect();
        let expected = ["signature/a", "signature/camera::update", "signature/z"];
        assert_eq!(keys, expected);
        assert_eq!(found.misses, []);
        let all = query(&db, &binary(), None);
        assert_eq!(
            all.hits() + all.misses.len(),
            ArtifactRole::ALL.len() + 2,
            "two more signatures"
        );
    }

    #[test]
    fn an_unusable_shared_artifact_is_a_miss_that_local_facts_do_not_undo() {
        let mut db = stored();
        let stale = RestMemoryError::NotValidated(Readiness::Stale);
        let retracted = RestMemoryError::NotValidated(Readiness::Retracted);
        for (sequence, changes, error) in [
            (1, json!({"readiness": "stale"}), stale),
            (2, json!({"byte_size": 1}), RestMemoryError::BinaryMismatch),
            (
                3,
                json!({"revision": 2, "readiness": "retracted"}),
                retracted,
            ),
        ] {
            db.replace_shared_snapshot(sequence, &[shared(changes)])
                .unwrap();
            assert_miss(&db, ArtifactRole::Camera, None, error.into());
        }
    }

    #[test]
    fn a_shared_artifact_is_used_only_inside_its_window() {
        let mut db = stored();
        let artifact = shared(json!({"valid_from": 10, "valid_until": 20}));
        db.replace_shared_snapshot(1, &[artifact]).unwrap();
        for (now, hits) in [(9, 0), (10, 1), (19, 1), (20, 0)] {
            let found = camera(&db, now);
            assert_eq!((found.hits(), found.misses.len()), (hits, 1 - hits));
            if let [miss] = found.misses[..] {
                assert_eq!(miss.reason, RestMemoryError::OutsideValidity.into());
            }
        }
        // The clock of the public query is in seconds: this one ends in the year 2100.
        let current = shared(json!({"valid_from": 1_600_000_000, "valid_until": 4_102_444_800i64}));
        db.replace_shared_snapshot(2, &[current]).unwrap();
        assert_eq!(query(&db, &binary(), Some(ArtifactRole::Camera)).hits(), 1);
    }

    #[test]
    fn a_retraction_outlives_the_snapshot_that_had_it() {
        let mut db = stored();
        let revision = |number: u64, readiness: &str| {
            shared(json!({"revision": number, "readiness": readiness}))
        };
        let retracted = RestMemoryError::NotValidated(Readiness::Retracted);
        let old = revision(1, "validated");
        let snapshots = [
            vec![old.clone(), revision(3, "retracted")],
            // An older retraction does not take back the newer one.
            vec![revision(2, "retracted"), revision(3, "validated")],
            vec![old],
            vec![],
        ];
        for (sequence, snapshot) in (1..).zip(snapshots) {
            db.replace_shared_snapshot(sequence, &snapshot).unwrap();
            assert_miss(&db, ArtifactRole::Camera, None, retracted.into());
        }
        let newer = revision(4, "validated");
        db.replace_shared_snapshot(5, &[newer.clone(), revision(3, "retracted")])
            .unwrap();
        assert_eq!(camera(&db, 0).artifacts, [newer]);
    }

    #[test]
    fn a_shared_artifact_of_another_context_is_not_used() {
        let mut db = stored();
        let local = query(&db, &binary(), None);
        let others = [
            json!({"game_slug": "other-game"}),
            json!({"module_name": "other.dll"}),
            json!({"arch": "x86"}),
            json!({"binary_sha256": "b".repeat(64)}),
        ];
        let mut snapshot: Vec<_> = others.iter().cloned().map(shared).collect();
        // Their retractions have no effect here either.
        snapshot.extend(others.into_iter().map(|mut other| {
            other["revision"] = json!(2);
            other["readiness"] = json!("retracted");
            shared(other)
        }));
        db.replace_shared_snapshot(1, &snapshot).unwrap();
        assert_eq!(query(&db, &binary(), None), local);

        // A binary the DB knows under another name stays a miss as a whole.
        db.replace_shared_snapshot(2, &[shared(json!({"module_name": "other.dll"}))])
            .unwrap();
        let mut renamed = binary();
        renamed.path = "other.dll".into();
        assert_eq!(query(&db, &renamed, None).hits(), 0);
    }

    #[test]
    fn the_shared_cache_and_local_facts_stay_apart() {
        let mut db = stored();
        let exported = db.export_jsonl().unwrap();
        db.replace_shared_snapshot(1, &[shared(json!({}))]).unwrap();
        assert_eq!(db.export_jsonl().unwrap(), exported);
        let mut text = format!("{:?}", query(&db, &binary(), None));
        text.push_str(&format!("{:?}", db.load_shared_snapshot().unwrap()));
        for table in ["shared_artifacts", "shared_retractions"] {
            let sql = format!("SELECT * FROM {table}");
            let mut stmt = db.conn().prepare(&sql).unwrap();
            let columns = stmt.column_count();
            let mut rows = stmt.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                for column in 0..columns {
                    text.push_str(&format!("{:?}", row.get_ref(column).unwrap()));
                }
            }
        }
        for private in ["private", "somebody", "Users"] {
            assert!(!text.contains(private), "{private}");
        }
    }

    #[test]
    fn a_wrong_context_is_an_error_and_not_a_miss() {
        let binary = binary();
        let bad = ArtifactContext {
            evidence_digest: "raw text",
            ..context(&binary)
        };
        let error = RestMemoryError::InvalidField("evidence_digest").into();
        for role in [None, Some(ArtifactRole::Camera)] {
            assert_eq!(
                local_artifacts(&stored(), &bad, role),
                Err(LocalQueryError::Context(error))
            );
        }
    }
}
