//! The identity of artifacts: their slot, their content hash, and how they are asked for.

use crate::Error;
use makingrest_bindb::restmemory::{ArtifactEnvelope, ArtifactRole, Readiness, RestMemoryError};
use ring::digest::{SHA256, digest};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cmp::Ordering;
use std::fmt;

/// Parses exactly `N` bytes of lowercase hex.
pub(crate) fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    unhex_all(text)?.try_into().ok()
}

/// The bytes of lowercase hex of any even length.
pub(crate) fn unhex_all(text: &str) -> Option<Vec<u8>> {
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    let byte = |pair: &[u8; 2]| Some(digit(pair[0])? << 4 | digit(pair[1])?);
    match rest {
        [] => pairs.iter().map(byte).collect(),
        _ => None,
    }
}

/// The SHA-256 of the canonical JSON of an artifact.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    /// Parses exactly 64 lowercase hex characters.
    pub fn parse(text: &str) -> Option<Self> {
        unhex(text).map(Self)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl Serialize for ContentHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ContentHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| D::Error::custom("not a content hash"))
    }
}

/// What the revisions of one artifact have in common.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ArtifactSlot {
    pub game_slug: String,
    pub binary_sha256: String,
    pub module_name: String,
    pub arch: String,
    pub artifact_role: ArtifactRole,
    pub artifact_key: String,
}

impl ArtifactSlot {
    pub fn of(artifact: &ArtifactEnvelope) -> Self {
        Self {
            game_slug: artifact.game_slug.clone(),
            binary_sha256: artifact.binary_sha256.clone(),
            module_name: artifact.module_name.clone(),
            arch: artifact.arch.clone(),
            artifact_role: artifact.artifact_role,
            artifact_key: artifact.artifact_key.clone(),
        }
    }

    pub(crate) fn parts(&self) -> [&str; 6] {
        [
            &self.game_slug,
            &self.binary_sha256,
            &self.module_name,
            &self.arch,
            self.artifact_role.as_str(),
            &self.artifact_key,
        ]
    }
}

/// By the text of the fields, in the order of the contract. Results are in this order.
impl Ord for ArtifactSlot {
    fn cmp(&self, other: &Self) -> Ordering {
        self.parts().cmp(&other.parts())
    }
}

impl PartialOrd for ArtifactSlot {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A valid artifact with its content hash. It cannot be changed, so the two always agree.
#[derive(Debug, Clone, PartialEq)]
pub struct SealedArtifact {
    envelope: ArtifactEnvelope,
    hash: ContentHash,
}

impl SealedArtifact {
    /// Validates the artifact and hashes it. The hash is never taken from outside.
    pub fn seal(envelope: ArtifactEnvelope) -> Result<Self, RestMemoryError> {
        envelope.validate()?;
        let digest = digest(&SHA256, canonical_json(&envelope).as_bytes());
        let hash = digest.as_ref().try_into().expect("SHA-256 has 32 bytes");
        Ok(Self {
            envelope,
            hash: ContentHash(hash),
        })
    }

    pub fn envelope(&self) -> &ArtifactEnvelope {
        &self.envelope
    }

    pub fn hash(&self) -> ContentHash {
        self.hash
    }

    pub fn slot(&self) -> ArtifactSlot {
        ArtifactSlot::of(&self.envelope)
    }

    pub fn canonical_json(&self) -> String {
        canonical_json(&self.envelope)
    }

    pub(crate) fn is_retraction(&self) -> bool {
        self.envelope.readiness == Readiness::Retracted
    }
}

/// Compact JSON with the fields in the order in which the contract's types declare them.
fn canonical_json(envelope: &ArtifactEnvelope) -> String {
    serde_json::to_string(envelope).expect("an artifact has only JSON types")
}

/// Asks for the artifacts of exactly one binary, of one role or of all of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactQuery {
    binary_sha256: String,
    role: Option<ArtifactRole>,
}

impl ArtifactQuery {
    /// A malformed hash is an error, so that it does not look like an unknown binary.
    pub fn new(binary_sha256: &str, role: Option<ArtifactRole>) -> Result<Self, Error> {
        ContentHash::parse(binary_sha256).ok_or(Error::InvalidQuery)?;
        Ok(Self {
            binary_sha256: binary_sha256.into(),
            role,
        })
    }

    pub fn binary_sha256(&self) -> &str {
        &self.binary_sha256
    }

    pub fn role(&self) -> Option<ArtifactRole> {
        self.role
    }

    pub fn matches(&self, slot: &ArtifactSlot) -> bool {
        slot.binary_sha256 == self.binary_sha256
            && self.role.is_none_or(|role| slot.artifact_role == role)
    }
}

/// What the caller needs an artifact for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Only validated artifacts.
    LiveSupport,
    /// Also those that are implemented but not verified live. Such a result is no live
    /// support: the readiness of each artifact says which it is.
    Implementation,
}

/// Whether a current revision serves `purpose`. It must not be asked of an older revision.
pub(crate) fn eligible(
    head: &SealedArtifact,
    query: &ArtifactQuery,
    purpose: Purpose,
    now: i64,
) -> bool {
    let artifact = head.envelope();
    let live = artifact.check_live_support(&query.binary_sha256, now);
    live.is_ok()
        || purpose == Purpose::Implementation
            && artifact.readiness == Readiness::ImplementedButLiveUnverified
            && artifact.check_validity(now).is_ok()
}
