//! The storage RestMemory needs, and one that is only in memory.

use crate::artifact::{ArtifactQuery, ArtifactSlot, ContentHash, SealedArtifact};
use crate::diagnostics::{
    DiagnosticsBackend, DiagnosticsBundle, DiagnosticsRefusal, DiagnosticsRequest,
    DiagnosticsResponse, StoredRequest,
};
use crate::installation::{
    Admission, DAY, Denied, Installation, InstallationBackend, MINUTE, TokenHash, Usage,
};
use crate::presence::{PresenceBackend, PresenceRefusal, RunPresence, StoredPresence};
use crate::snapshot::SignedSnapshot;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use uuid::Uuid;

/// The storage failed. This is never used for a conflict.
#[derive(Debug)]
pub struct BackendError(pub Box<dyn std::error::Error + Send + Sync>);

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("artifact storage failed")
    }
}

impl BackendError {
    /// What failed, for logs. An error of PostgreSQL is only its code or kind, because its
    /// message can have addresses or stored values.
    pub fn reason(&self) -> String {
        let Some(error) = self.0.downcast_ref::<postgres::Error>() else {
            return self.0.to_string();
        };
        if let Some(code) = error.code() {
            return format!("SQLSTATE {}", code.code());
        }
        let cause = std::error::Error::source(error);
        match cause.and_then(|cause| cause.downcast_ref::<std::io::Error>()) {
            Some(io) => format!("connection failed: {}", io.kind()),
            None => "connection failed".into(),
        }
    }
}

impl std::error::Error for BackendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Append {
    Stored,
    /// Nothing was stored, because the head of the slot is not the predecessor.
    Conflict(Option<Box<SealedArtifact>>),
    /// Nothing was stored, because publishing is paused.
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendSnapshot {
    Stored,
    /// Nothing was stored, because the sequence or the version is not the current one.
    Conflict,
    /// Nothing was stored, because publishing is paused.
    Paused,
}

/// What a snapshot is made from, all read at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotSource {
    /// Changes with every artifact and snapshot that is stored.
    pub version: u64,
    /// 0 when there is no snapshot yet.
    pub latest_sequence: u64,
    /// The highest revision of every slot, whatever its readiness is.
    pub heads: Vec<SealedArtifact>,
    /// The latest retraction of every slot that has one, also when a newer revision follows.
    pub retractions: Vec<SealedArtifact>,
}

/// Append-only storage. It has no way to change or remove an artifact or a snapshot.
///
/// Each method is atomic. The two that append check the pause, compare and store in one step,
/// and their rules are all that a backend decides: everything else is up to
/// [`crate::RestMemory`]. A pause comes before a conflict.
pub trait ArtifactBackend {
    /// All revisions of a slot, oldest first.
    fn history(&self, slot: &ArtifactSlot) -> Result<Vec<SealedArtifact>, BackendError>;

    /// The highest revision of every slot that matches, in slot order. A backend must not
    /// filter by readiness or validity, because that could bring back an older revision.
    fn heads(&self, query: &ArtifactQuery) -> Result<Vec<SealedArtifact>, BackendError>;

    fn artifact(&self, hash: &ContentHash) -> Result<Option<SealedArtifact>, BackendError>;

    /// Stores the artifact only if its revision is one more than that of the head of its slot,
    /// or 1 in an empty slot.
    fn append(&self, artifact: &SealedArtifact) -> Result<Append, BackendError>;

    fn snapshot_source(&self) -> Result<SnapshotSource, BackendError>;

    fn snapshot(&self, sequence: u64) -> Result<Option<SignedSnapshot>, BackendError>;

    /// The snapshot with the highest sequence.
    fn latest_snapshot(&self) -> Result<Option<SignedSnapshot>, BackendError>;

    /// Stores the snapshot as `sequence` only if that is the next one and the version is still
    /// `version`.
    fn append_snapshot(
        &self,
        snapshot: &SignedSnapshot,
        sequence: u64,
        version: u64,
    ) -> Result<AppendSnapshot, BackendError>;

    fn publishing_paused(&self) -> Result<bool, BackendError>;

    /// Stores whether publishing is paused, as durably as the artifacts. Once this returns
    /// with `true`, no append may store anything until it is called with `false`, whichever
    /// process or backend the append comes from.
    fn set_publishing_paused(&self, paused: bool) -> Result<(), BackendError>;
}

/// Lets artifacts and installations share one backend.
impl<B: ArtifactBackend> ArtifactBackend for Arc<B> {
    fn history(&self, slot: &ArtifactSlot) -> Result<Vec<SealedArtifact>, BackendError> {
        (**self).history(slot)
    }

    fn heads(&self, query: &ArtifactQuery) -> Result<Vec<SealedArtifact>, BackendError> {
        (**self).heads(query)
    }

    fn artifact(&self, hash: &ContentHash) -> Result<Option<SealedArtifact>, BackendError> {
        (**self).artifact(hash)
    }

    fn append(&self, artifact: &SealedArtifact) -> Result<Append, BackendError> {
        (**self).append(artifact)
    }

    fn snapshot_source(&self) -> Result<SnapshotSource, BackendError> {
        (**self).snapshot_source()
    }

    fn snapshot(&self, sequence: u64) -> Result<Option<SignedSnapshot>, BackendError> {
        (**self).snapshot(sequence)
    }

    fn latest_snapshot(&self) -> Result<Option<SignedSnapshot>, BackendError> {
        (**self).latest_snapshot()
    }

    fn append_snapshot(
        &self,
        snapshot: &SignedSnapshot,
        sequence: u64,
        version: u64,
    ) -> Result<AppendSnapshot, BackendError> {
        (**self).append_snapshot(snapshot, sequence, version)
    }

    fn publishing_paused(&self) -> Result<bool, BackendError> {
        (**self).publishing_paused()
    }

    fn set_publishing_paused(&self, paused: bool) -> Result<(), BackendError> {
        (**self).set_publishing_paused(paused)
    }
}

#[derive(Debug, Default)]
struct State {
    /// The revision of an artifact is its index plus 1.
    slots: BTreeMap<ArtifactSlot, Vec<SealedArtifact>>,
    by_hash: HashMap<ContentHash, SealedArtifact>,
    /// The sequence of a snapshot is its index plus 1.
    snapshots: Vec<SignedSnapshot>,
    publishing_paused: bool,
    installations: HashMap<Uuid, (Installation, Admissions)>,
    diagnostics: HashMap<Uuid, (StoredRequest, Option<DiagnosticsBundle>)>,
    /// By installation.
    presence: HashMap<Uuid, StoredPresence>,
}

/// When each nonce was admitted.
type Admissions = HashMap<[u8; 16], i64>;

impl State {
    fn version(&self) -> u64 {
        (self.by_hash.len() + self.snapshots.len()) as u64
    }

    fn delete_old_diagnostics(&mut self, now: i64) {
        self.diagnostics
            .retain(|_, (stored, _)| stored.is_kept(now));
    }

    fn delete_old_presence(&mut self, now: i64) {
        self.presence.retain(|_, stored| stored.is_kept(now));
    }

    fn is_enrolled(&self, installation_id: Uuid) -> bool {
        let found = self.installations.get(&installation_id);
        found.is_some_and(|(installation, _)| !installation.revoked)
    }
}

/// What a [`MemoryBackend`] stores. It outlives the backend as a database would, but not the
/// process. Clones are the same store.
#[derive(Debug, Clone, Default)]
pub struct MemoryStore(Arc<RwLock<State>>);

/// Keeps everything in memory, for tests.
#[derive(Debug, Default)]
pub struct MemoryBackend(MemoryStore);

impl MemoryBackend {
    /// A backend with all that is in `store`. Several can be open at once.
    pub fn open(store: &MemoryStore) -> Self {
        Self(store.clone())
    }

    // Nothing panics between two related writes, so a poisoned state is still consistent.
    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.0.0.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.0.0.write().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ArtifactBackend for MemoryBackend {
    fn history(&self, slot: &ArtifactSlot) -> Result<Vec<SealedArtifact>, BackendError> {
        Ok(self.read().slots.get(slot).cloned().unwrap_or_default())
    }

    fn heads(&self, query: &ArtifactQuery) -> Result<Vec<SealedArtifact>, BackendError> {
        let state = self.read();
        let matching = state.slots.iter().filter(|(slot, _)| query.matches(slot));
        Ok(matching.filter_map(|(_, h)| h.last().cloned()).collect())
    }

    fn artifact(&self, hash: &ContentHash) -> Result<Option<SealedArtifact>, BackendError> {
        Ok(self.read().by_hash.get(hash).cloned())
    }

    fn append(&self, artifact: &SealedArtifact) -> Result<Append, BackendError> {
        let mut state = self.write();
        if state.publishing_paused {
            return Ok(Append::Paused);
        }
        let slot = artifact.slot();
        let head = state.slots.get(&slot).and_then(|history| history.last());
        let revision = head.map_or(0, |head| head.envelope().revision);
        if artifact.envelope().revision.checked_sub(1) != Some(revision) {
            return Ok(Append::Conflict(head.cloned().map(Box::new)));
        }
        state.by_hash.insert(artifact.hash(), artifact.clone());
        state.slots.entry(slot).or_default().push(artifact.clone());
        Ok(Append::Stored)
    }

    fn snapshot_source(&self) -> Result<SnapshotSource, BackendError> {
        let state = self.read();
        let histories = || state.slots.values();
        Ok(SnapshotSource {
            version: state.version(),
            latest_sequence: state.snapshots.len() as u64,
            heads: histories().filter_map(|h| h.last().cloned()).collect(),
            retractions: histories()
                .filter_map(|h| h.iter().rev().find(|a| a.is_retraction()).cloned())
                .collect(),
        })
    }

    fn snapshot(&self, sequence: u64) -> Result<Option<SignedSnapshot>, BackendError> {
        let index = sequence
            .checked_sub(1)
            .and_then(|i| usize::try_from(i).ok());
        Ok(index.and_then(|index| self.read().snapshots.get(index).cloned()))
    }

    fn latest_snapshot(&self) -> Result<Option<SignedSnapshot>, BackendError> {
        Ok(self.read().snapshots.last().cloned())
    }

    fn append_snapshot(
        &self,
        snapshot: &SignedSnapshot,
        sequence: u64,
        version: u64,
    ) -> Result<AppendSnapshot, BackendError> {
        let mut state = self.write();
        if state.publishing_paused {
            return Ok(AppendSnapshot::Paused);
        }
        if state.version() != version || sequence != state.snapshots.len() as u64 + 1 {
            return Ok(AppendSnapshot::Conflict);
        }
        state.snapshots.push(snapshot.clone());
        Ok(AppendSnapshot::Stored)
    }

    fn publishing_paused(&self) -> Result<bool, BackendError> {
        Ok(self.read().publishing_paused)
    }

    fn set_publishing_paused(&self, paused: bool) -> Result<(), BackendError> {
        self.write().publishing_paused = paused;
        Ok(())
    }
}

impl InstallationBackend for MemoryBackend {
    fn enrol(&self, installation_id: Uuid, token_hash: &TokenHash) -> Result<(), BackendError> {
        let mut state = self.write();
        if state.installations.contains_key(&installation_id) {
            return Err(BackendError("the installation exists".into()));
        }
        let installation = Installation {
            token_hash: token_hash.clone(),
            revoked: false,
        };
        let new = (installation, Admissions::new());
        state.installations.insert(installation_id, new);
        Ok(())
    }

    fn revoke(&self, installation_id: Uuid) -> Result<bool, BackendError> {
        let mut state = self.write();
        let found = state.installations.get_mut(&installation_id);
        Ok(found
            .map(|(installation, _)| installation.revoked = true)
            .is_some())
    }

    fn authenticate(
        &self,
        installation_id: Uuid,
        token_hash: &TokenHash,
    ) -> Result<Result<(), Denied>, BackendError> {
        let state = self.read();
        let found = state.installations.get(&installation_id);
        Ok(token_hash.authenticate(found.map(|found| &found.0)))
    }

    fn admit(&self, admission: &Admission) -> Result<Result<(), Denied>, BackendError> {
        let mut state = self.write();
        let found = state.installations.get_mut(&admission.installation_id);
        if let Err(denied) = admission
            .token_hash
            .authenticate(found.as_ref().map(|found| &found.0))
        {
            return Ok(Err(denied));
        }
        let Some((_, admissions)) = found else {
            return Ok(Err(Denied::Unauthorized));
        };
        let since = |seconds| {
            let start = admission.now.saturating_sub(seconds);
            admissions.values().filter(|at| **at > start).count() as u64
        };
        let usage = Usage {
            nonce_used: admissions.contains_key(&admission.nonce),
            last_minute: since(MINUTE),
            last_day: since(DAY),
        };
        if let Err(denied) = admission.check_usage(&usage) {
            return Ok(Err(denied));
        }
        let expired = admission.now.saturating_sub(DAY);
        admissions.retain(|_, at| *at > expired);
        admissions.insert(admission.nonce, admission.now);
        Ok(Ok(()))
    }
}

impl DiagnosticsBackend for MemoryBackend {
    fn create_diagnostics(
        &self,
        request: &DiagnosticsRequest,
    ) -> Result<Result<(), DiagnosticsRefusal>, BackendError> {
        let mut state = self.write();
        state.delete_old_diagnostics(request.created_at);
        if !state.is_enrolled(request.installation_id) {
            return Ok(Err(DiagnosticsRefusal::InstallationNotFound));
        }
        if state.diagnostics.contains_key(&request.request_id) {
            return Err(BackendError("the diagnostics request exists".into()));
        }
        let stored = StoredRequest {
            request: request.clone(),
            responded_at: None,
        };
        state.diagnostics.insert(request.request_id, (stored, None));
        Ok(Ok(()))
    }

    fn pending_diagnostics(
        &self,
        installation_id: Uuid,
        now: i64,
    ) -> Result<Vec<DiagnosticsRequest>, BackendError> {
        let mut state = self.write();
        state.delete_old_diagnostics(now);
        let stored = state.diagnostics.values().map(|(stored, _)| stored);
        let mut pending: Vec<_> = stored
            .filter(|s| s.request.installation_id == installation_id && s.is_pending(now))
            .map(|stored| stored.request.clone())
            .collect();
        pending.sort_by_key(|request| (request.created_at, request.request_id));
        Ok(pending)
    }

    fn respond_diagnostics(
        &self,
        installation_id: Uuid,
        request_id: Uuid,
        bundle: &DiagnosticsBundle,
        now: i64,
    ) -> Result<Result<(), DiagnosticsRefusal>, BackendError> {
        let mut state = self.write();
        state.delete_old_diagnostics(now);
        let found = state.diagnostics.get_mut(&request_id);
        let stored = found.as_ref().map(|found| &found.0);
        let checked = StoredRequest::check_respond(stored, installation_id, now);
        if let (Ok(()), Some((stored, stored_bundle))) = (checked, found) {
            stored.responded_at = Some(now);
            *stored_bundle = Some(bundle.clone());
        }
        Ok(checked)
    }

    fn diagnostics_response(
        &self,
        request_id: Uuid,
        now: i64,
    ) -> Result<Result<DiagnosticsResponse, DiagnosticsRefusal>, BackendError> {
        let mut state = self.write();
        state.delete_old_diagnostics(now);
        let found = state.diagnostics.get(&request_id);
        let responded_at = match StoredRequest::check_fetch(found.map(|found| &found.0), now) {
            Ok(responded_at) => responded_at,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let Some((stored, Some(bundle))) = found else {
            return Err(BackendError("an answered request has no bundle".into()));
        };
        Ok(Ok(DiagnosticsResponse {
            request: stored.request.clone(),
            responded_at,
            bundle: bundle.clone(),
        }))
    }
}

impl PresenceBackend for MemoryBackend {
    fn heartbeat(
        &self,
        presence: &RunPresence,
    ) -> Result<Result<(), PresenceRefusal>, BackendError> {
        let now = presence.last_seen;
        let mut state = self.write();
        state.delete_old_presence(now);
        if !state.is_enrolled(presence.installation_id) {
            return Ok(Err(PresenceRefusal::InstallationNotFound));
        }
        let found = state.presence.get(&presence.installation_id);
        let checked = StoredPresence::check_heartbeat(found, &presence.run_hash, now);
        if checked.is_ok() {
            let stored = StoredPresence {
                presence: presence.clone(),
                ended_at: None,
            };
            state.presence.insert(presence.installation_id, stored);
        }
        Ok(checked)
    }

    fn end_run(
        &self,
        installation_id: Uuid,
        run_hash: &[u8; 32],
        now: i64,
    ) -> Result<Result<(), PresenceRefusal>, BackendError> {
        let mut state = self.write();
        state.delete_old_presence(now);
        let found = state.presence.get_mut(&installation_id);
        let checked = StoredPresence::check_end(found.as_deref(), run_hash, now);
        if let (Ok(()), Some(stored)) = (checked, found) {
            stored.ended_at.get_or_insert(now);
        }
        Ok(checked)
    }

    fn active_runs(&self, now: i64) -> Result<Vec<RunPresence>, BackendError> {
        let mut state = self.write();
        state.delete_old_presence(now);
        let stored = state.presence.values();
        let mut active: Vec<_> = stored
            .filter(|s| s.is_active(now) && state.is_enrolled(s.presence.installation_id))
            .map(|stored| stored.presence.clone())
            .collect();
        active.sort_by_key(|run| (Reverse(run.last_seen), run.installation_id));
        Ok(active)
    }
}
