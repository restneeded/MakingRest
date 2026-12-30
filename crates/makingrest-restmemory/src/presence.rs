//! Which installation has a run right now, so that an administrator knows whom to ask for
//! diagnostics.
//!
//! An installation has at most one current run. The run that was heard from last is the current
//! one, and it stops being active when it ends or is not heard from for [`PRESENCE_TTL`]
//! seconds. Of a run nothing is known but a hash that only the installation can resolve.

use crate::backend::BackendError;
use crate::installation::DAY;
use std::fmt;
use std::sync::Arc;
use uuid::Uuid;

/// How long a run is active after it was last heard from, in seconds.
pub const PRESENCE_TTL: i64 = 90;
/// How long presence is stored after its run ended or was last heard from, in seconds.
pub const PRESENCE_RETENTION: i64 = DAY;

/// Why presence was not changed. It holds nothing of the request, so it can be logged and sent
/// back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PresenceRefusal {
    /// There is no such installation, or it was revoked.
    InstallationNotFound,
    /// The run has ended, so this heartbeat came late and does not bring it back.
    RunEnded,
    /// The run to end is not the current one of the installation: it is unknown, was deleted
    /// or another run took its place. It is not said which.
    RunNotCurrent,
}

impl PresenceRefusal {
    /// A stable name, for logs and responses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InstallationNotFound => "installation_not_found",
            Self::RunEnded => "run_ended",
            Self::RunNotCurrent => "run_not_current",
        }
    }
}

impl fmt::Display for PresenceRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug)]
pub enum PresenceError {
    Refused(PresenceRefusal),
    Backend(BackendError),
}

impl fmt::Display for PresenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refusal) => write!(f, "presence refused: {refusal}"),
            Self::Backend(_) => f.write_str("presence storage failed"),
        }
    }
}

impl std::error::Error for PresenceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Backend(error) => error.source(),
            Self::Refused(_) => None,
        }
    }
}

impl From<PresenceRefusal> for PresenceError {
    fn from(refusal: PresenceRefusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<BackendError> for PresenceError {
    fn from(error: BackendError) -> Self {
        Self::Backend(error)
    }
}

/// The current run of an installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunPresence {
    pub installation_id: Uuid,
    pub run_hash: [u8; 32],
    /// The time of the server at the last heartbeat, in Unix seconds.
    pub last_seen: i64,
}

/// What is stored for an installation. The rules for both backends are here.
#[derive(Debug, Clone)]
pub(crate) struct StoredPresence {
    pub presence: RunPresence,
    pub ended_at: Option<i64>,
}

/// A run that was last heard from at this time or before is not active.
pub(crate) fn stale_until(now: i64) -> i64 {
    now.saturating_sub(PRESENCE_TTL)
}

/// What is from this time or before is deleted.
pub(crate) fn presence_deleted_until(now: i64) -> i64 {
    now.saturating_sub(PRESENCE_RETENTION)
}

impl StoredPresence {
    pub fn is_kept(&self, now: i64) -> bool {
        self.ended_at.unwrap_or(self.presence.last_seen) > presence_deleted_until(now)
    }

    pub fn is_active(&self, now: i64) -> bool {
        self.ended_at.is_none() && self.presence.last_seen > stale_until(now)
    }

    /// Whether `run_hash` may become or stay the current run where `found` is stored.
    pub fn check_heartbeat(
        found: Option<&Self>,
        run_hash: &[u8; 32],
        now: i64,
    ) -> Result<(), PresenceRefusal> {
        match found.filter(|stored| stored.is_kept(now)) {
            Some(stored) if stored.ended_at.is_some() && stored.presence.run_hash == *run_hash => {
                Err(PresenceRefusal::RunEnded)
            }
            _ => Ok(()),
        }
    }

    /// Whether `run_hash` is the run that is stored, also when it is stale or already ended.
    pub fn check_end(
        found: Option<&Self>,
        run_hash: &[u8; 32],
        now: i64,
    ) -> Result<(), PresenceRefusal> {
        found
            .filter(|stored| stored.is_kept(now) && stored.presence.run_hash == *run_hash)
            .map(|_| ())
            .ok_or(PresenceRefusal::RunNotCurrent)
    }
}

/// Storage of presence. Each method is atomic, and also deletes everything of all installations
/// that is older than [`PRESENCE_RETENTION`], even when it refuses.
pub trait PresenceBackend {
    /// Makes the run the current one of its installation, in place of any other.
    fn heartbeat(
        &self,
        presence: &RunPresence,
    ) -> Result<Result<(), PresenceRefusal>, BackendError>;

    /// Ends the run if it is the current one. The time of the first end stays.
    fn end_run(
        &self,
        installation_id: Uuid,
        run_hash: &[u8; 32],
        now: i64,
    ) -> Result<Result<(), PresenceRefusal>, BackendError>;

    /// The active runs of all installations that are not revoked, last heard from first.
    fn active_runs(&self, now: i64) -> Result<Vec<RunPresence>, BackendError>;
}

impl<B: PresenceBackend> PresenceBackend for Arc<B> {
    fn heartbeat(
        &self,
        presence: &RunPresence,
    ) -> Result<Result<(), PresenceRefusal>, BackendError> {
        (**self).heartbeat(presence)
    }

    fn end_run(
        &self,
        installation_id: Uuid,
        run_hash: &[u8; 32],
        now: i64,
    ) -> Result<Result<(), PresenceRefusal>, BackendError> {
        (**self).end_run(installation_id, run_hash, now)
    }

    fn active_runs(&self, now: i64) -> Result<Vec<RunPresence>, BackendError> {
        (**self).active_runs(now)
    }
}

/// The active runs. It trusts its caller about who is asking: [`Self::active`] is only for an
/// administrator, and the installation of [`Self::heartbeat`] and [`Self::end`] has to be one
/// that [`crate::InstallationRegistry::admit`] admitted.
///
/// `now` is always the time of the server in Unix seconds.
#[derive(Debug, Default)]
pub struct ActiveRuns<B> {
    backend: B,
}

impl<B: PresenceBackend> ActiveRuns<B> {
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    /// Says that the run is going on, when it starts and then more often than every
    /// [`PRESENCE_TTL`] seconds. Of several runs at once the last to say so is the current one.
    pub fn heartbeat(
        &self,
        installation_id: Uuid,
        run_hash: [u8; 32],
        now: i64,
    ) -> Result<(), PresenceError> {
        Ok(self.backend.heartbeat(&RunPresence {
            installation_id,
            run_hash,
            last_seen: now,
        })??)
    }

    /// Ends the run, but never another one that took its place. It can be repeated.
    pub fn end(
        &self,
        installation_id: Uuid,
        run_hash: [u8; 32],
        now: i64,
    ) -> Result<(), PresenceError> {
        Ok(self.backend.end_run(installation_id, &run_hash, now)??)
    }

    /// At most one run for each installation, last heard from first.
    pub fn active(&self, now: i64) -> Result<Vec<RunPresence>, PresenceError> {
        Ok(self.backend.active_runs(now)?)
    }
}
