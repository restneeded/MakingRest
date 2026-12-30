//! The closed RestMemory artifact envelope of `docs/restmemory-contract.md`.
//!
//! Every artifact is untrusted data. Deserializing one validates it, and nothing in it can
//! hold free text, code, or a path. This module only checks: it stores and sends nothing.

use serde::de::value::MapAccessDeserializer;
use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::marker::PhantomData;

pub const SCHEMA_VERSION: u32 = 1;
/// The largest JSON text of one artifact that is parsed.
pub const MAX_ARTIFACT_BYTES: usize = 64 * 1024;
pub const MAX_KEY: usize = 128;
pub const MAX_PATH: usize = 16;
pub const MAX_MATRIX: usize = 16;
pub const MAX_SIGNATURE: usize = 128;
pub const MAX_LINKS: usize = 512;
pub const MAX_BONE: u32 = 4095;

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
                "artifact is not a closed schema {SCHEMA_VERSION} object (line {line}, column {column})"
            ),
            Self::UnsupportedVersion(version) => {
                write!(f, "schema_version {version} is not {SCHEMA_VERSION}")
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

/// The closed forms of `artifact_value`. The role of the envelope decides which one it is.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ArtifactValue {
    Layout(LayoutValue),
    Signature(SignatureValue),
    BoneLinks(BoneLinksValue),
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
            Self::BoneLinks(_) => role == R::BoneLink,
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
        if self.schema_version != SCHEMA_VERSION {
            return Err(RestMemoryError::UnsupportedVersion(self.schema_version));
        }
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

fn is_sha256(text: &str) -> bool {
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
            BufferSelector(BufferSelectorValue),
            Composition(CompositionValue),
        }
        Ok(match Form::deserialize(MapAccessDeserializer::new(map))? {
            Form::Layout(value) => Self::Layout(value),
            Form::Signature(value) => Self::Signature(value),
            Form::BoneLinks(value) => Self::BoneLinks(value),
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
        for version in [0, 2] {
            assert_eq!(
                parse(&with(json!({"schema_version": version}))),
                Err(RestMemoryError::UnsupportedVersion(version))
            );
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
}
