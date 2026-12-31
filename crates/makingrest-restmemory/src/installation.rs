//! Pseudonymous installations and what each of them may submit.
//!
//! An installation is a random id and a random token, and nothing about who or where it is.
//! Its token is a bearer secret, so it may only travel over an encrypted connection: the nonce
//! and the time stop a request from being sent twice, not someone who has read the token.

use crate::Error;
use crate::RestMemory;
use crate::artifact::SealedArtifact;
use crate::artifact::unhex;
use crate::backend::{ArtifactBackend, BackendError};
use makingrest_bindb::restmemory::{ArtifactEnvelope, Readiness};
use ring::hmac;
use ring::rand::{SystemRandom, generate};
use std::fmt;
use std::sync::Arc;
use subtle::ConstantTimeEq;
use uuid::Uuid;

/// How far the time of a request may be from that of the server, in seconds.
pub const TIMESTAMP_WINDOW: i64 = 300;
/// The seconds that [`Limits::per_minute`] looks back.
pub(crate) const MINUTE: i64 = 60;
/// The seconds that [`Limits::per_day`] looks back. Nonces are kept as long.
pub(crate) const DAY: i64 = 24 * 60 * 60;
// A nonce can only be forgotten once its time is refused anyway. A request can be from the
// future by one window, and is then accepted until one window after its time.
const _: () = assert!(DAY > 2 * TIMESTAMP_WINDOW);

/// The secret of an installation. Only [`Self::expose`] shows it.
#[derive(Clone)]
pub struct InstallationToken(String);

impl InstallationToken {
    /// A token as it was received. Whether it is right only turns out when it is used.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The secret text, to hand to the installation. It must not be logged or stored.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub(crate) fn hash(&self, key: &TokenHashKey) -> TokenHash {
        let tag = hmac::sign(&key.0, self.0.as_bytes());
        TokenHash(tag.as_ref().try_into().expect("HMAC-SHA256 has 32 bytes"))
    }
}

/// The secret that token hashes are made with, so that whoever can only write to the database
/// cannot make an installation. With another key, all tokens that exist are wrong.
#[derive(Clone)]
pub struct TokenHashKey(hmac::Key);

impl TokenHashKey {
    pub fn from_bytes(key: &[u8; 32]) -> Self {
        Self(hmac::Key::new(hmac::HMAC_SHA256, key))
    }

    /// [`Self::from_bytes`] with the key as exactly 64 lowercase hex characters.
    pub fn from_hex(text: &str) -> Option<Self> {
        Some(Self::from_bytes(&unhex(text)?))
    }
}

impl fmt::Debug for TokenHashKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenHashKey(redacted)")
    }
}

impl fmt::Debug for InstallationToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InstallationToken(redacted)")
    }
}

/// The HMAC-SHA256 of the text of a token with a [`TokenHashKey`]. It has no `==`, which would not take constant time.
#[derive(Clone)]
pub struct TokenHash([u8; 32]);

impl TokenHash {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Whether this is the token of the stored installation and that may still submit.
    pub(crate) fn authenticate(&self, stored: Option<&Installation>) -> Result<(), Denied> {
        // An unknown installation takes a comparison too.
        let hash = stored.map_or(&[0; 32], |stored| stored.token_hash.as_bytes());
        let equal = bool::from(self.0.ct_eq(hash));
        match stored {
            Some(stored) if equal && stored.revoked => Err(Denied::Revoked),
            Some(_) if equal => Ok(()),
            _ => Err(Denied::Unauthorized),
        }
    }
}

impl fmt::Debug for TokenHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenHash(redacted)")
    }
}

/// What a new installation gets. This is the only time its token exists outside of it.
#[derive(Debug)]
pub struct Enrolment {
    pub installation_id: Uuid,
    pub token: InstallationToken,
}

/// What an installation sends with a submission.
#[derive(Debug, Clone)]
pub struct SubmissionRequest {
    pub installation_id: Uuid,
    pub token: InstallationToken,
    /// Random, and new for every request.
    pub nonce: [u8; 16],
    /// When the request was made, in Unix seconds.
    pub timestamp: i64,
}

/// How many submissions of one installation are admitted. The periods end now, so there is no
/// moment at which a new one begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub per_minute: u32,
    pub per_day: u32,
}

/// Why a submission was not admitted. It holds nothing of the request, so it can be logged and
/// sent back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Denied {
    /// The installation is unknown or the token is wrong. It is not said which.
    Unauthorized,
    /// The token is right but was revoked.
    Revoked,
    /// The time of the request is too far from that of the server.
    TimestampOutOfWindow,
    /// The installation used this nonce before.
    Replayed,
    RateLimited,
    QuotaExceeded,
}

impl Denied {
    /// A stable name, for logs and responses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::Revoked => "revoked",
            Self::TimestampOutOfWindow => "timestamp_out_of_window",
            Self::Replayed => "replayed",
            Self::RateLimited => "rate_limited",
            Self::QuotaExceeded => "quota_exceeded",
        }
    }
}

impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A [`SubmissionRequest`] as a backend gets it: without the token.
#[derive(Debug, Clone)]
pub struct Admission {
    pub installation_id: Uuid,
    pub token_hash: TokenHash,
    pub nonce: [u8; 16],
    pub timestamp: i64,
    pub now: i64,
    pub limits: Limits,
}

/// What is stored of an installation, besides its admissions.
#[derive(Debug, Clone)]
pub(crate) struct Installation {
    pub token_hash: TokenHash,
    pub revoked: bool,
}

/// The stored admissions of an installation, as far as they matter for one request.
pub(crate) struct Usage {
    pub nonce_used: bool,
    pub last_minute: u64,
    pub last_day: u64,
}

impl Admission {
    /// Whether an authenticated request can be admitted.
    pub(crate) fn check_usage(&self, usage: &Usage) -> Result<(), Denied> {
        if self.now.abs_diff(self.timestamp) > TIMESTAMP_WINDOW as u64 {
            Err(Denied::TimestampOutOfWindow)
        } else if usage.nonce_used {
            Err(Denied::Replayed)
        } else if usage.last_minute >= self.limits.per_minute.into() {
            Err(Denied::RateLimited)
        } else if usage.last_day >= self.limits.per_day.into() {
            Err(Denied::QuotaExceeded)
        } else {
            Ok(())
        }
    }
}

/// Storage of installations. Each method is atomic.
pub trait InstallationBackend {
    /// Stores a new installation. An id that exists is an error.
    fn enrol(&self, installation_id: Uuid, token_hash: &TokenHash) -> Result<(), BackendError>;

    /// Revokes an installation for good, and returns whether there is one. Once this returns,
    /// none of its requests is admitted, whichever process or backend it comes from.
    fn revoke(&self, installation_id: Uuid) -> Result<bool, BackendError>;

    /// Checks a token and stores nothing.
    fn authenticate(
        &self,
        installation_id: Uuid,
        token_hash: &TokenHash,
    ) -> Result<Result<(), Denied>, BackendError>;

    /// Checks a request and, only if it is admitted, stores its nonce and that it counts.
    fn admit(&self, admission: &Admission) -> Result<Result<(), Denied>, BackendError>;
}

impl<B: InstallationBackend> InstallationBackend for Arc<B> {
    fn enrol(&self, installation_id: Uuid, token_hash: &TokenHash) -> Result<(), BackendError> {
        (**self).enrol(installation_id, token_hash)
    }

    fn revoke(&self, installation_id: Uuid) -> Result<bool, BackendError> {
        (**self).revoke(installation_id)
    }

    fn authenticate(
        &self,
        installation_id: Uuid,
        token_hash: &TokenHash,
    ) -> Result<Result<(), Denied>, BackendError> {
        (**self).authenticate(installation_id, token_hash)
    }

    fn admit(&self, admission: &Admission) -> Result<Result<(), Denied>, BackendError> {
        (**self).admit(admission)
    }
}

/// The installations, and the way for them to submit.
#[derive(Debug)]
pub struct InstallationRegistry<B> {
    backend: B,
    limits: Limits,
    key: TokenHashKey,
}

impl<B: InstallationBackend> InstallationRegistry<B> {
    /// `key` has to be the same for as long as the installations are used.
    pub fn new(backend: B, limits: Limits, key: TokenHashKey) -> Self {
        Self {
            backend,
            limits,
            key,
        }
    }

    /// Creates an installation. Anyone may do this, so how often is up to the caller to limit.
    pub fn enrol(&self) -> Result<Enrolment, Error> {
        let random = SystemRandom::new();
        let id: [u8; 16] = generate(&random).map_err(|_| Error::NoRandomness)?.expose();
        let secret: [u8; 32] = generate(&random).map_err(|_| Error::NoRandomness)?.expose();
        let text = secret.iter().map(|byte| format!("{byte:02x}")).collect();
        let enrolment = Enrolment {
            installation_id: uuid::Builder::from_random_bytes(id).into_uuid(),
            token: InstallationToken(text),
        };
        let hash = enrolment.token.hash(&self.key);
        self.backend.enrol(enrolment.installation_id, &hash)?;
        Ok(enrolment)
    }

    /// Revokes an installation for good, and returns whether there is one. A submission that
    /// was admitted before this may still be stored after it.
    ///
    /// Only an administrator may do this, which the caller has to check.
    pub fn revoke(&self, installation_id: Uuid) -> Result<bool, Error> {
        Ok(self.backend.revoke(installation_id)?)
    }

    /// Whether the token is right and not revoked, or [`Error::Denied`]. It admits nothing: this
    /// only decides what someone may be told about a request that cannot be admitted.
    pub fn authenticate(
        &self,
        installation_id: Uuid,
        token: &InstallationToken,
    ) -> Result<(), Error> {
        let result = self
            .backend
            .authenticate(installation_id, &token.hash(&self.key))?;
        result.map_err(Error::Denied)
    }

    /// Admits a request or fails with [`Error::Denied`]. `now` is the time of the server in
    /// Unix seconds. An admitted request counts and its nonce is used up, whatever becomes of
    /// its artifact. A denied one leaves nothing behind.
    pub fn admit(&self, request: &SubmissionRequest, now: i64) -> Result<(), Error> {
        let admission = Admission {
            installation_id: request.installation_id,
            token_hash: request.token.hash(&self.key),
            nonce: request.nonce,
            timestamp: request.timestamp,
            now,
            limits: self.limits,
        };
        self.backend.admit(&admission)?.map_err(Error::Denied)
    }

    /// [`RestMemory::submit_json`] for an installation. Nothing of `memory` is used, and `text`
    /// is not looked at, unless the request is admitted.
    ///
    /// An installation can only submit unverified artifacts. Any other readiness is
    /// [`Error::UnsupportedReadiness`], before the histories are read: to validate, to make
    /// stale and to retract is up to trusted callers of [`RestMemory::submit`].
    pub fn submit_json<A: ArtifactBackend>(
        &self,
        memory: &RestMemory<A>,
        request: &SubmissionRequest,
        now: i64,
        expected_revision: u64,
        text: &str,
    ) -> Result<SealedArtifact, Error> {
        self.admit(request, now)?;
        memory.check_not_paused()?;
        let artifact = ArtifactEnvelope::from_json(text)?;
        if artifact.readiness != Readiness::ImplementedButLiveUnverified {
            return Err(Error::UnsupportedReadiness(artifact.readiness));
        }
        memory.submit(expected_revision, artifact)
    }
}
