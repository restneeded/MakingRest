//! The domain core of the central RestMemory of `docs/restmemory-contract.md`.
//!
//! It keeps append-only histories of artifacts and makes signed snapshots of them. Artifacts
//! are untrusted data, and what a valid one is stays the rule of
//! [`makingrest_bindb::restmemory`]. Storage is behind [`ArtifactBackend`]: in memory, or in
//! PostgreSQL with [`PostgresBackend`]. The HTTP server is in [`server`].
//!
//! [`RestMemory`] trusts its caller. Submissions from outside go through
//! [`InstallationRegistry::submit_json`], which first checks who sends them and how often, and
//! takes only unverified artifacts.
//!
//! Apart from all that, [`DiagnosticsMailbox`] lets an administrator ask an installation for
//! diagnostics, and [`ActiveRuns`] says which installations have a run right now.

mod artifact;
mod backend;
mod diagnostics;
mod installation;
mod portal;
mod postgres;
mod presence;
pub mod server;
mod snapshot;

pub use self::postgres::PostgresBackend;
pub use artifact::{ArtifactQuery, ArtifactSlot, ContentHash, Purpose, SealedArtifact};
pub use backend::{
    Append, AppendSnapshot, ArtifactBackend, BackendError, MemoryBackend, MemoryStore,
    SnapshotSource,
};
pub use diagnostics::{
    DIAGNOSTICS_RETENTION, DiagnosticsBackend, DiagnosticsBundle, DiagnosticsError,
    DiagnosticsMailbox, DiagnosticsRefusal, DiagnosticsRequest, DiagnosticsResponse,
    MAX_DIAGNOSTICS_BYTES, MAX_DIAGNOSTICS_TTL,
};
pub use installation::{
    Admission, Denied, Enrolment, InstallationBackend, InstallationRegistry, InstallationToken,
    Limits, SubmissionRequest, TIMESTAMP_WINDOW, TokenHash, TokenHashKey,
};
pub use presence::{
    ActiveRuns, PRESENCE_RETENTION, PRESENCE_TTL, PresenceBackend, PresenceError, PresenceRefusal,
    RunPresence,
};
pub use snapshot::{
    MAX_MANIFEST_BYTES, PublicKey, SignedSnapshot, SnapshotClient, SnapshotError, SnapshotManifest,
    SnapshotSigner,
};
pub use uuid::Uuid;

use makingrest_bindb::restmemory::{
    ArtifactEnvelope, Readiness, RestMemoryError, validate_history,
};
use std::fmt;

/// Why nothing was stored or answered. No message repeats text of an artifact or a token.
#[derive(Debug)]
pub enum Error {
    /// The artifact breaks the contract.
    Artifact(RestMemoryError),
    /// The artifact is not the revision after the expected one.
    RevisionMismatch {
        expected_revision: u64,
        revision: u64,
    },
    /// The expected revision is not the current one. An empty slot has no head and is
    /// revision 0. Trying again with another expectation is up to the submitter.
    Conflict {
        expected_revision: u64,
        head: Option<Box<SealedArtifact>>,
    },
    /// The artifact may not have this readiness, for one of these reasons:
    /// - It claims to be validated with evidence the slot already had, and that evidence does
    ///   not currently stand for this value.
    /// - It is unverified and would replace a validated head.
    /// - An installation submitted it, and it is not unverified.
    UnsupportedReadiness(Readiness),
    InvalidQuery,
    /// What the storage returned is not a history of the slot.
    CorruptHistory(RestMemoryError),
    Snapshot(SnapshotError),
    UnknownSnapshot(u64),
    /// Something was stored while the snapshot was made, so it could lack a retraction.
    SnapshotConflict,
    /// An administrator paused publishing. Nothing is stored until it is resumed.
    PublishingPaused,
    /// The request of an installation was not admitted.
    Denied(Denied),
    /// The system has no secure random bytes.
    NoRandomness,
    Backend(BackendError),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Artifact(error) => error.fmt(f),
            Self::RevisionMismatch {
                expected_revision,
                revision,
            } => write!(f, "revision {revision} does not follow {expected_revision}"),
            Self::Conflict {
                expected_revision,
                head,
            } => {
                let current = head.as_ref().map_or(0, |head| head.envelope().revision);
                write!(
                    f,
                    "expected revision {expected_revision}, the current one is {current}"
                )
            }
            Self::UnsupportedReadiness(readiness) => {
                write!(f, "readiness {readiness} is not supported here")
            }
            Self::InvalidQuery => f.write_str("binary_sha256 is not a lowercase SHA-256"),
            Self::CorruptHistory(error) => write!(f, "stored history is not valid: {error}"),
            Self::Snapshot(error) => error.fmt(f),
            Self::UnknownSnapshot(sequence) => write!(f, "there is no snapshot {sequence}"),
            Self::SnapshotConflict => f.write_str("artifacts changed while the snapshot was made"),
            Self::PublishingPaused => f.write_str("publishing is paused"),
            Self::Denied(denied) => write!(f, "submission denied: {denied}"),
            Self::NoRandomness => f.write_str("no secure random bytes"),
            Self::Backend(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Backend(error) => error.source(),
            _ => None,
        }
    }
}

impl From<RestMemoryError> for Error {
    fn from(error: RestMemoryError) -> Self {
        Self::Artifact(error)
    }
}

impl From<SnapshotError> for Error {
    fn from(error: SnapshotError) -> Self {
        Self::Snapshot(error)
    }
}

impl From<BackendError> for Error {
    fn from(error: BackendError) -> Self {
        Self::Backend(error)
    }
}

/// The central histories and snapshots, with the rules of the contract.
#[derive(Debug, Default)]
pub struct RestMemory<B> {
    backend: B,
}

impl<B: ArtifactBackend> RestMemory<B> {
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    /// Stops all submissions, retractions, snapshots and rollbacks. Once this returns, nothing
    /// is stored until [`Self::resume_publishing`], also after a restart. Reading goes on.
    ///
    /// Only an administrator may pause and resume, which the caller has to check.
    pub fn pause_publishing(&self) -> Result<(), Error> {
        Ok(self.backend.set_publishing_paused(true)?)
    }

    pub fn resume_publishing(&self) -> Result<(), Error> {
        Ok(self.backend.set_publishing_paused(false)?)
    }

    pub fn is_publishing_paused(&self) -> Result<bool, Error> {
        Ok(self.backend.publishing_paused()?)
    }

    /// Lets a pause be reported before any other error. It is the backend that enforces it.
    fn check_not_paused(&self) -> Result<(), Error> {
        match self.is_publishing_paused()? {
            true => Err(Error::PublishingPaused),
            false => Ok(()),
        }
    }

    /// Parses an untrusted artifact and submits it.
    pub fn submit_json(&self, expected_revision: u64, text: &str) -> Result<SealedArtifact, Error> {
        self.check_not_paused()?;
        self.submit(expected_revision, ArtifactEnvelope::from_json(text)?)
    }

    /// Stores the artifact as revision `expected_revision + 1`, or stores nothing.
    ///
    /// Submitting the same artifact twice is a conflict whose head is that artifact.
    pub fn submit(
        &self,
        expected_revision: u64,
        artifact: ArtifactEnvelope,
    ) -> Result<SealedArtifact, Error> {
        self.check_not_paused()?;
        let artifact = SealedArtifact::seal(artifact)?;
        let revision = artifact.envelope().revision;
        if expected_revision.checked_add(1) != Some(revision) {
            return Err(Error::RevisionMismatch {
                expected_revision,
                revision,
            });
        }
        let conflict = |head: Option<Box<SealedArtifact>>| Error::Conflict {
            expected_revision,
            head,
        };
        let mut history = self.history(&artifact.slot())?;
        if history.len() as u64 != expected_revision {
            return Err(conflict(history.pop().map(Box::new)));
        }
        // Stored revisions never change, so this still holds if the append below succeeds.
        check_readiness(&history, artifact.envelope())?;
        match self.backend.append(&artifact)? {
            Append::Stored => Ok(artifact),
            Append::Conflict(head) => Err(conflict(head)),
            Append::Paused => Err(Error::PublishingPaused),
        }
    }

    /// All revisions of a slot, oldest first. It is empty for an unknown slot.
    pub fn history(&self, slot: &ArtifactSlot) -> Result<Vec<SealedArtifact>, Error> {
        let history = self.backend.history(slot)?;
        if let Some(first) = history.first() {
            let envelopes: Vec<_> = history.iter().map(|a| a.envelope().clone()).collect();
            validate_history(&envelopes).map_err(Error::CorruptHistory)?;
            if first.slot() != *slot {
                return Err(Error::CorruptHistory(RestMemoryError::SlotMismatch));
            }
        }
        Ok(history)
    }

    /// The highest revision of a slot whatever its readiness is, so it can be a retraction.
    pub fn current(&self, slot: &ArtifactSlot) -> Result<Option<SealedArtifact>, Error> {
        Ok(self.history(slot)?.pop())
    }

    /// The current artifacts of a binary that serve `purpose` at `now`, in slot order. A slot
    /// whose current revision does not is left out, and no older revision takes its place.
    pub fn query(
        &self,
        query: &ArtifactQuery,
        purpose: Purpose,
        now: i64,
    ) -> Result<Vec<SealedArtifact>, Error> {
        let mut heads = self.backend.heads(query)?;
        heads.retain(|head| eligible(head, query, purpose, now));
        Ok(heads)
    }

    /// The artifact with this content hash, which can be an old or a retracted revision.
    pub fn artifact(&self, hash: &ContentHash) -> Result<Option<SealedArtifact>, Error> {
        Ok(self.backend.artifact(hash)?)
    }

    pub fn snapshot(&self, sequence: u64) -> Result<Option<SignedSnapshot>, Error> {
        Ok(self.backend.snapshot(sequence)?)
    }

    /// The snapshot with the highest sequence, or `None` when nothing was published yet.
    pub fn latest_snapshot(&self) -> Result<Option<SignedSnapshot>, Error> {
        Ok(self.backend.latest_snapshot()?)
    }

    /// Signs and stores a snapshot of the current state.
    pub fn publish(
        &self,
        signer: &SnapshotSigner,
        created_at: i64,
    ) -> Result<SignedSnapshot, Error> {
        self.check_not_paused()?;
        let mut source = self.backend.snapshot_source()?;
        source.heads.retain(|head| !head.is_retraction());
        let artifacts = std::mem::take(&mut source.heads);
        self.store_snapshot(signer, created_at, &source, &artifacts)
    }

    /// Signs and stores a new snapshot with the artifacts of snapshot `target`, without those
    /// that were retracted since. The histories stay as they are.
    ///
    /// `signer` has to be the one that signed `target`.
    pub fn rollback(
        &self,
        signer: &SnapshotSigner,
        target: u64,
        created_at: i64,
    ) -> Result<SignedSnapshot, Error> {
        self.check_not_paused()?;
        let snapshot = self.backend.snapshot(target)?;
        let snapshot = snapshot.ok_or(Error::UnknownSnapshot(target))?;
        let manifest = snapshot.verify(&signer.public_key())?;
        if manifest.snapshot_sequence != target {
            return Err(SnapshotError::Malformed.into());
        }
        let source = self.backend.snapshot_source()?;
        let retracted = snapshot::retracted_revisions(&source.retractions);
        let mut artifacts = Vec::new();
        for hash in &manifest.artifacts {
            let artifact = self.backend.artifact(hash)?;
            let artifact = artifact.filter(|artifact| artifact.hash() == *hash);
            let artifact = artifact.ok_or(SnapshotError::MissingArtifact(*hash))?;
            if !snapshot::is_retracted(&retracted, &artifact) {
                artifacts.push(artifact);
            }
        }
        self.store_snapshot(signer, created_at, &source, &artifacts)
    }

    fn store_snapshot(
        &self,
        signer: &SnapshotSigner,
        created_at: i64,
        source: &SnapshotSource,
        artifacts: &[SealedArtifact],
    ) -> Result<SignedSnapshot, Error> {
        let sequence = source.latest_sequence + 1;
        let retractions = &source.retractions;
        let manifest = SnapshotManifest::new(sequence, created_at, artifacts, retractions);
        let snapshot = signer.sign(&manifest)?;
        match self
            .backend
            .append_snapshot(&snapshot, sequence, source.version)?
        {
            AppendSnapshot::Stored => Ok(snapshot),
            AppendSnapshot::Conflict => Err(Error::SnapshotConflict),
            AppendSnapshot::Paused => Err(Error::PublishingPaused),
        }
    }
}

use artifact::eligible;

/// A validated revision needs evidence that is new to its slot. Only the value that is
/// validated now can keep its evidence, for example to change its validity window. This also
/// keeps a retracted value from coming back with the evidence it had before.
///
/// An unverified revision never follows a validated one, whatever its value is, because it
/// would take the live support away. Only a validated, stale or retracted revision may do that.
fn check_readiness(history: &[SealedArtifact], new: &ArtifactEnvelope) -> Result<(), Error> {
    let same_evidence = |a: &SealedArtifact| a.envelope().evidence_digest == new.evidence_digest;
    let validated_head = history
        .last()
        .filter(|head| head.envelope().readiness == Readiness::Validated);
    let supported = match new.readiness {
        Readiness::ImplementedButLiveUnverified => validated_head.is_none(),
        Readiness::Validated => {
            let still_stands = validated_head.is_some_and(|head| {
                same_evidence(head) && head.envelope().artifact_value == new.artifact_value
            });
            still_stands || !history.iter().any(same_evidence)
        }
        Readiness::Stale | Readiness::Retracted => true,
    };
    match supported {
        true => Ok(()),
        false => Err(Error::UnsupportedReadiness(new.readiness)),
    }
}
