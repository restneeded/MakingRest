//! Signed snapshot manifests, and what a client accepts of them.

use crate::Error;
use crate::artifact::{
    ArtifactQuery, ArtifactSlot, ContentHash, Purpose, SealedArtifact, eligible, unhex,
};
use makingrest_bindb::restmemory::ArtifactEnvelope;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fmt;

/// The version of the manifest, which has nothing to do with that of the artifacts it names.
const MANIFEST_SCHEMA_VERSION: u32 = 1;
/// The largest manifest that is signed or parsed, which is over 200,000 hashes.
pub const MAX_MANIFEST_BYTES: usize = 16 * 1024 * 1024;

/// Why a snapshot was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotError {
    TooLarge,
    InvalidSignature,
    /// Signed, but not a canonical manifest of this schema version.
    Malformed,
    /// A duplicate or an older snapshot.
    NotNewer {
        last: u64,
        found: u64,
    },
    /// The manifest names an artifact that was not supplied.
    MissingArtifact(ContentHash),
    /// A retraction is listed as an artifact, or the other way around.
    WrongList(ContentHash),
    /// A list has two revisions of one slot.
    RepeatedSlot(ContentHash),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "manifest is over {MAX_MANIFEST_BYTES} bytes"),
            Self::InvalidSignature => f.write_str("invalid snapshot signature"),
            Self::Malformed => f.write_str("malformed snapshot manifest"),
            Self::NotNewer { last, found } => {
                write!(f, "snapshot {found} is not newer than {last}")
            }
            Self::MissingArtifact(hash) => write!(f, "artifact {hash} is missing"),
            Self::WrongList(hash) => write!(f, "artifact {hash} is in the wrong list"),
            Self::RepeatedSlot(hash) => write!(f, "artifact {hash} repeats a slot"),
        }
    }
}

impl std::error::Error for SnapshotError {}

/// The content of a snapshot. Both lists go up strictly by hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotManifest {
    pub schema_version: u32,
    pub snapshot_sequence: u64,
    pub created_at: i64,
    pub artifacts: Vec<ContentHash>,
    /// The latest retraction of every slot that was ever retracted. Nothing at or below its
    /// revision may be used, also when a newer revision of the slot is in `artifacts`.
    pub retractions: Vec<ContentHash>,
}

impl SnapshotManifest {
    pub(crate) fn new(
        snapshot_sequence: u64,
        created_at: i64,
        artifacts: &[SealedArtifact],
        retractions: &[SealedArtifact],
    ) -> Self {
        let hashes = |of: &[SealedArtifact]| {
            let mut hashes: Vec<_> = of.iter().map(SealedArtifact::hash).collect();
            hashes.sort_unstable();
            hashes
        };
        Self {
            schema_version: MANIFEST_SCHEMA_VERSION,
            snapshot_sequence,
            created_at,
            artifacts: hashes(artifacts),
            retractions: hashes(retractions),
        }
    }

    fn canonical_json(&self) -> String {
        serde_json::to_string(self).expect("a manifest has only JSON types")
    }

    fn is_valid(&self) -> bool {
        let ordered = |hashes: &[ContentHash]| hashes.is_sorted_by(|a, b| a < b);
        self.schema_version == MANIFEST_SCHEMA_VERSION
            && self.snapshot_sequence > 0
            && ordered(&self.artifacts)
            && ordered(&self.retractions)
    }
}

/// An Ed25519 public key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicKey(pub [u8; 32]);

/// The key that signs snapshots. Its debug output does not have the secret.
#[derive(Debug)]
pub struct SnapshotSigner(Ed25519KeyPair);

impl SnapshotSigner {
    /// `seed` is the secret key and has to come from a secure random source.
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self(Ed25519KeyPair::from_seed_unchecked(seed).expect("a seed has 32 bytes"))
    }

    /// [`Self::from_seed`] with the seed as exactly 64 lowercase hex characters.
    pub fn from_hex_seed(text: &str) -> Option<Self> {
        Some(Self::from_seed(&unhex(text)?))
    }

    pub fn public_key(&self) -> PublicKey {
        let key = self.0.public_key().as_ref();
        PublicKey(key.try_into().expect("an Ed25519 public key has 32 bytes"))
    }

    pub fn sign(&self, manifest: &SnapshotManifest) -> Result<SignedSnapshot, SnapshotError> {
        if !manifest.is_valid() {
            return Err(SnapshotError::Malformed);
        }
        let manifest = manifest.canonical_json();
        if manifest.len() > MAX_MANIFEST_BYTES {
            return Err(SnapshotError::TooLarge);
        }
        let signature = self.0.sign(manifest.as_bytes()).as_ref().try_into();
        Ok(SignedSnapshot {
            signature: signature.expect("an Ed25519 signature has 64 bytes"),
            manifest,
        })
    }
}

/// A manifest as it is stored and sent. It is untrusted until [`SignedSnapshot::verify`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedSnapshot {
    /// The canonical JSON that the signature covers.
    pub manifest: String,
    pub signature: [u8; 64],
}

impl SignedSnapshot {
    /// Checks the signature before anything of the manifest is parsed.
    pub fn verify(&self, key: &PublicKey) -> Result<SnapshotManifest, SnapshotError> {
        if self.manifest.len() > MAX_MANIFEST_BYTES {
            return Err(SnapshotError::TooLarge);
        }
        UnparsedPublicKey::new(&ED25519, key.0)
            .verify(self.manifest.as_bytes(), &self.signature)
            .map_err(|_| SnapshotError::InvalidSignature)?;
        let manifest: SnapshotManifest =
            serde_json::from_str(&self.manifest).map_err(|_| SnapshotError::Malformed)?;
        if !manifest.is_valid() || manifest.canonical_json() != self.manifest {
            return Err(SnapshotError::Malformed);
        }
        Ok(manifest)
    }
}

/// The revision of the latest retraction of each slot.
pub(crate) fn retracted_revisions(retractions: &[SealedArtifact]) -> BTreeMap<ArtifactSlot, u64> {
    let revisions = retractions.iter();
    revisions
        .map(|a| (a.slot(), a.envelope().revision))
        .collect()
}

pub(crate) fn is_retracted(
    retracted: &BTreeMap<ArtifactSlot, u64>,
    artifact: &SealedArtifact,
) -> bool {
    let revision = retracted.get(&artifact.slot());
    revision.is_some_and(|revision| artifact.envelope().revision <= *revision)
}

/// The snapshot a client uses, and what it must remember to reject older ones.
///
/// It is only in memory. A client that starts again from nothing accepts any signed snapshot
/// as its first, so one that keeps a cache has to keep all of this state with it.
#[derive(Debug, Clone)]
pub struct SnapshotClient {
    key: PublicKey,
    last_sequence: u64,
    /// Only ever goes up, whatever later snapshots leave out.
    retracted: BTreeMap<ArtifactSlot, u64>,
    artifacts: BTreeMap<ArtifactSlot, SealedArtifact>,
}

impl SnapshotClient {
    pub fn new(key: PublicKey) -> Self {
        Self {
            key,
            last_sequence: 0,
            retracted: BTreeMap::new(),
            artifacts: BTreeMap::new(),
        }
    }

    /// 0 when no snapshot was applied yet.
    pub fn last_sequence(&self) -> u64 {
        self.last_sequence
    }

    /// Replaces the current artifacts with those of a newer snapshot, retractions first.
    ///
    /// `contents` has to have every artifact and retraction the manifest names. Others in it
    /// are ignored. After an error nothing has changed.
    pub fn apply(
        &mut self,
        snapshot: &SignedSnapshot,
        contents: impl IntoIterator<Item = ArtifactEnvelope>,
    ) -> Result<(), Error> {
        let manifest = snapshot.verify(&self.key)?;
        if manifest.snapshot_sequence <= self.last_sequence {
            return Err(Error::Snapshot(SnapshotError::NotNewer {
                last: self.last_sequence,
                found: manifest.snapshot_sequence,
            }));
        }
        let mut supplied = HashMap::new();
        for envelope in contents {
            let artifact = SealedArtifact::seal(envelope)?;
            supplied.insert(artifact.hash(), artifact);
        }
        let resolve = |hashes: &[ContentHash], retractions: bool| {
            let mut slots = BTreeMap::new();
            for &hash in hashes {
                // A hash that is in both lists is wrong in one of them.
                let artifact = supplied.get(&hash).cloned();
                let artifact = artifact.ok_or(SnapshotError::MissingArtifact(hash))?;
                if artifact.is_retraction() != retractions {
                    return Err(SnapshotError::WrongList(hash));
                }
                if slots.insert(artifact.slot(), artifact).is_some() {
                    return Err(SnapshotError::RepeatedSlot(hash));
                }
            }
            Ok(slots)
        };
        let retractions = resolve(&manifest.retractions, true)?;
        let mut artifacts = resolve(&manifest.artifacts, false)?;

        for (slot, retraction) in retractions {
            let known = self.retracted.entry(slot).or_default();
            *known = (*known).max(retraction.envelope().revision);
        }
        artifacts.retain(|_, artifact| !is_retracted(&self.retracted, artifact));
        self.artifacts = artifacts;
        self.last_sequence = manifest.snapshot_sequence;
        Ok(())
    }

    /// The artifacts of the applied snapshot that serve `purpose` at `now`, in slot order.
    pub fn query(&self, query: &ArtifactQuery, purpose: Purpose, now: i64) -> Vec<&SealedArtifact> {
        let matching = self
            .artifacts
            .iter()
            .filter(|(slot, _)| query.matches(slot));
        matching
            .map(|(_, artifact)| artifact)
            .filter(|artifact| eligible(artifact, query, purpose, now))
            .collect()
    }
}
