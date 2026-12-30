//! The mailbox for diagnostics: an administrator asks one installation for a bundle, and that
//! installation may answer once and only for a short time.
//!
//! A bundle is untrusted bytes. Nothing here looks into it, and a request can ask for nothing
//! but a bundle.

use crate::backend::BackendError;
use crate::installation::DAY;
use ring::digest::{SHA256, digest};
use ring::rand::{SystemRandom, generate};
use std::fmt;
use std::sync::Arc;
use subtle::ConstantTimeEq;
use uuid::Uuid;

/// The longest time a request can be answered, in seconds.
pub const MAX_DIAGNOSTICS_TTL: u32 = 15 * 60;
/// The largest bundle, in bytes.
pub const MAX_DIAGNOSTICS_BYTES: usize = 256 * 1024;
/// How long a bundle is kept after it was received, and a request without one after it expired,
/// in seconds.
pub const DIAGNOSTICS_RETENTION: i64 = 7 * DAY;

/// Why the mailbox did not do what it was asked. It holds nothing of the request, so it can be
/// logged and sent back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagnosticsRefusal {
    /// The time to answer is 0 or more than [`MAX_DIAGNOSTICS_TTL`].
    InvalidTtl,
    /// There is no such installation, or it was revoked and so could never answer.
    InstallationNotFound,
    /// There is no such request, it was deleted, or it is for another installation. It is not
    /// said which.
    RequestNotFound,
    /// The request can still be answered, but was not yet.
    ResponseNotFound,
    /// The request was not answered in time.
    Expired,
    AlreadyResponded,
    /// The bundle is empty or larger than [`MAX_DIAGNOSTICS_BYTES`].
    InvalidSize,
    /// The bundle does not have the SHA-256 that was sent with it.
    HashMismatch,
}

impl DiagnosticsRefusal {
    /// A stable name, for logs and responses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidTtl => "invalid_ttl",
            Self::InstallationNotFound => "installation_not_found",
            Self::RequestNotFound => "request_not_found",
            Self::ResponseNotFound => "response_not_found",
            Self::Expired => "expired",
            Self::AlreadyResponded => "already_responded",
            Self::InvalidSize => "invalid_size",
            Self::HashMismatch => "hash_mismatch",
        }
    }
}

impl fmt::Display for DiagnosticsRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug)]
pub enum DiagnosticsError {
    Refused(DiagnosticsRefusal),
    /// The system has no secure random bytes.
    NoRandomness,
    Backend(BackendError),
}

impl fmt::Display for DiagnosticsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refusal) => write!(f, "diagnostics refused: {refusal}"),
            Self::NoRandomness => f.write_str("no secure random bytes"),
            Self::Backend(_) => f.write_str("diagnostics storage failed"),
        }
    }
}

impl std::error::Error for DiagnosticsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Backend(error) => error.source(),
            _ => None,
        }
    }
}

impl From<DiagnosticsRefusal> for DiagnosticsError {
    fn from(refusal: DiagnosticsRefusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<BackendError> for DiagnosticsError {
    fn from(error: BackendError) -> Self {
        Self::Backend(error)
    }
}

/// Asks one installation for a bundle. The times are those of the server, in Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticsRequest {
    pub request_id: Uuid,
    pub installation_id: Uuid,
    /// Which run the bundle should be about, as a hash that only the installation can resolve.
    pub run_hash: Option<[u8; 32]>,
    pub created_at: i64,
    /// The first second at which it can no longer be answered.
    pub expires_at: i64,
}

/// Untrusted bytes of a valid size that have the SHA-256 they came with.
#[derive(Clone, PartialEq, Eq)]
pub struct DiagnosticsBundle {
    bytes: Vec<u8>,
    sha256: [u8; 32],
}

impl DiagnosticsBundle {
    pub fn new(bytes: Vec<u8>, sha256: [u8; 32]) -> Result<Self, DiagnosticsRefusal> {
        // The size comes first, so that nothing large is hashed.
        if bytes.is_empty() || bytes.len() > MAX_DIAGNOSTICS_BYTES {
            return Err(DiagnosticsRefusal::InvalidSize);
        }
        if digest(&SHA256, &bytes).as_ref() != sha256 {
            return Err(DiagnosticsRefusal::HashMismatch);
        }
        Ok(Self { bytes, sha256 })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn sha256(&self) -> &[u8; 32] {
        &self.sha256
    }
}

/// It can have private data, so this only shows its size.
impl fmt::Debug for DiagnosticsBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DiagnosticsBundle({} bytes)", self.bytes.len())
    }
}

/// A request that was answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticsResponse {
    pub request: DiagnosticsRequest,
    pub responded_at: i64,
    pub bundle: DiagnosticsBundle,
}

/// What is stored of a request, besides its bundle. The rules for both backends are here.
#[derive(Debug, Clone)]
pub(crate) struct StoredRequest {
    pub request: DiagnosticsRequest,
    pub responded_at: Option<i64>,
}

/// What is from this time or before is deleted.
pub(crate) fn deleted_until(now: i64) -> i64 {
    now.saturating_sub(DIAGNOSTICS_RETENTION)
}

impl StoredRequest {
    pub fn is_kept(&self, now: i64) -> bool {
        self.responded_at.unwrap_or(self.request.expires_at) > deleted_until(now)
    }

    pub fn is_pending(&self, now: i64) -> bool {
        self.responded_at.is_none() && now < self.request.expires_at
    }

    /// Whether `installation_id` may answer the request that was found.
    pub fn check_respond(
        found: Option<&Self>,
        installation_id: Uuid,
        now: i64,
    ) -> Result<(), DiagnosticsRefusal> {
        // An unknown request takes a comparison too.
        let owner = found.map_or(Uuid::nil(), |stored| stored.request.installation_id);
        let owned = bool::from(owner.as_bytes().ct_eq(installation_id.as_bytes()));
        match found.filter(|stored| owned && stored.is_kept(now)) {
            None => Err(DiagnosticsRefusal::RequestNotFound),
            Some(stored) if stored.responded_at.is_some() => {
                Err(DiagnosticsRefusal::AlreadyResponded)
            }
            Some(stored) if !stored.is_pending(now) => Err(DiagnosticsRefusal::Expired),
            Some(_) => Ok(()),
        }
    }

    /// The time of the answer to the request that was found.
    pub fn check_fetch(found: Option<&Self>, now: i64) -> Result<i64, DiagnosticsRefusal> {
        let stored = found.filter(|stored| stored.is_kept(now));
        let stored = stored.ok_or(DiagnosticsRefusal::RequestNotFound)?;
        stored.responded_at.ok_or(if stored.is_pending(now) {
            DiagnosticsRefusal::ResponseNotFound
        } else {
            DiagnosticsRefusal::Expired
        })
    }
}

/// Storage of the mailbox. Each method is atomic, and first deletes everything of all
/// installations that is older than [`DIAGNOSTICS_RETENTION`], also when it then refuses.
pub trait DiagnosticsBackend {
    /// Stores a new request at its `created_at`. An id that exists is an error.
    fn create_diagnostics(
        &self,
        request: &DiagnosticsRequest,
    ) -> Result<Result<(), DiagnosticsRefusal>, BackendError>;

    /// What the installation can answer, oldest first.
    fn pending_diagnostics(
        &self,
        installation_id: Uuid,
        now: i64,
    ) -> Result<Vec<DiagnosticsRequest>, BackendError>;

    /// Stores the bundle, only if the request is of this installation and still pending. Of
    /// simultaneous answers one is stored, whichever process or backend they come from.
    fn respond_diagnostics(
        &self,
        installation_id: Uuid,
        request_id: Uuid,
        bundle: &DiagnosticsBundle,
        now: i64,
    ) -> Result<Result<(), DiagnosticsRefusal>, BackendError>;

    fn diagnostics_response(
        &self,
        request_id: Uuid,
        now: i64,
    ) -> Result<Result<DiagnosticsResponse, DiagnosticsRefusal>, BackendError>;
}

impl<B: DiagnosticsBackend> DiagnosticsBackend for Arc<B> {
    fn create_diagnostics(
        &self,
        request: &DiagnosticsRequest,
    ) -> Result<Result<(), DiagnosticsRefusal>, BackendError> {
        (**self).create_diagnostics(request)
    }

    fn pending_diagnostics(
        &self,
        installation_id: Uuid,
        now: i64,
    ) -> Result<Vec<DiagnosticsRequest>, BackendError> {
        (**self).pending_diagnostics(installation_id, now)
    }

    fn respond_diagnostics(
        &self,
        installation_id: Uuid,
        request_id: Uuid,
        bundle: &DiagnosticsBundle,
        now: i64,
    ) -> Result<Result<(), DiagnosticsRefusal>, BackendError> {
        (**self).respond_diagnostics(installation_id, request_id, bundle, now)
    }

    fn diagnostics_response(
        &self,
        request_id: Uuid,
        now: i64,
    ) -> Result<Result<DiagnosticsResponse, DiagnosticsRefusal>, BackendError> {
        (**self).diagnostics_response(request_id, now)
    }
}

/// The mailbox. It trusts its caller about who is asking: [`Self::create`] and [`Self::fetch`]
/// are only for an administrator, and the installation of [`Self::pending`] and
/// [`Self::respond`] has to be one that [`crate::InstallationRegistry::admit`] admitted.
///
/// `now` is always the time of the server in Unix seconds.
#[derive(Debug, Default)]
pub struct DiagnosticsMailbox<B> {
    backend: B,
}

impl<B: DiagnosticsBackend> DiagnosticsMailbox<B> {
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    /// Asks an installation for a bundle, which it can send for `ttl` seconds.
    pub fn create(
        &self,
        installation_id: Uuid,
        run_hash: Option<[u8; 32]>,
        ttl: u32,
        now: i64,
    ) -> Result<DiagnosticsRequest, DiagnosticsError> {
        if ttl == 0 || ttl > MAX_DIAGNOSTICS_TTL {
            return Err(DiagnosticsRefusal::InvalidTtl.into());
        }
        let id = generate(&SystemRandom::new()).map_err(|_| DiagnosticsError::NoRandomness)?;
        let request = DiagnosticsRequest {
            request_id: uuid::Builder::from_random_bytes(id.expose()).into_uuid(),
            installation_id,
            run_hash,
            created_at: now,
            expires_at: now.saturating_add(ttl.into()),
        };
        self.backend.create_diagnostics(&request)??;
        Ok(request)
    }

    /// The requests that the installation can answer now, oldest first.
    pub fn pending(
        &self,
        installation_id: Uuid,
        now: i64,
    ) -> Result<Vec<DiagnosticsRequest>, DiagnosticsError> {
        Ok(self.backend.pending_diagnostics(installation_id, now)?)
    }

    /// Stores the one answer to a request. A bundle that is refused does not use it up.
    pub fn respond(
        &self,
        installation_id: Uuid,
        request_id: Uuid,
        bytes: Vec<u8>,
        sha256: [u8; 32],
        now: i64,
    ) -> Result<(), DiagnosticsError> {
        let bundle = DiagnosticsBundle::new(bytes, sha256)?;
        let backend = &self.backend;
        Ok(backend.respond_diagnostics(installation_id, request_id, &bundle, now)??)
    }

    /// The answer to a request. It can be fetched again until it is deleted.
    pub fn fetch(
        &self,
        request_id: Uuid,
        now: i64,
    ) -> Result<DiagnosticsResponse, DiagnosticsError> {
        Ok(self.backend.diagnostics_response(request_id, now)??)
    }
}
