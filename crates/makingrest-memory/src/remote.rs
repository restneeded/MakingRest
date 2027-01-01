//! The client of a central RestMemory server, as described in docs/restmemory-contract.md.
//!
//! [`RemoteRestMemory::sync`] brings the cache in a [`BinaryDb`] up to the latest snapshot that
//! the pinned key signed, or leaves it exactly as it was. The other calls enrol an installation
//! and submit artifacts for it, list the requests for diagnostics and answer one, or say
//! whether a run is active. Nothing runs by itself, and nothing is tried twice.
//!
//! What is sent is fixed here: no call takes a URL or a header, and only a bundle of
//! diagnostics is free content. No error repeats text of a response, an artifact, a bundle or
//! a token.

use makingrest_bindb::BinaryDb;
use makingrest_bindb::restmemory::{ArtifactEnvelope, MAX_ARTIFACT_BYTES};
use makingrest_restmemory::{
    ContentHash, DiagnosticsRequest, Enrolment, InstallationToken, MAX_DIAGNOSTICS_BYTES,
    MAX_DIAGNOSTICS_TTL, MAX_MANIFEST_BYTES, PublicKey, SealedArtifact, SignedSnapshot,
    SnapshotClient, Uuid,
};
use ring::digest::{SHA256, digest};
use ring::rand::{SystemRandom, generate};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::io::Read;
use std::net::IpAddr;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A manifest is sent as a JSON string, where each of its quotes takes two bytes.
const MAX_SNAPSHOT_RESPONSE: usize = 2 * MAX_MANIFEST_BYTES + 1024;
/// A conflict has a whole artifact in it.
const MAX_RESPONSE: usize = MAX_ARTIFACT_BYTES + 4096;
const MAX_TOKEN: usize = 256;
/// The pause between two downloads of artifacts in one sync. The server takes 10 requests a
/// second from an address, with a burst of 20. This alone keeps a sync at that rate, and the
/// time that each request takes only lowers it, so the burst is left for other requests.
const DOWNLOAD_PAUSE: Duration = Duration::from_millis(100);
/// The code of the failure of a damaged cache, which storing a snapshot repairs.
const CORRUPT_CACHE: &str = "SharedCacheCorrupt";
/// The reasons that the routes for diagnostics and presence give. Another one is not repeated,
/// because the server has just been sent a token and private data.
const PRIVATE_ROUTE_CODES: [&str; 20] = [
    "already_responded",
    "body_too_large",
    "expired",
    "hash_mismatch",
    "installation_not_found",
    "internal",
    "invalid_request",
    "invalid_size",
    "method_not_allowed",
    "not_found",
    "quota_exceeded",
    "rate_limited",
    "replayed",
    "request_not_found",
    "revoked",
    // Only from servers that did not let a run be resumed.
    "run_ended",
    "run_not_current",
    "timestamp_out_of_window",
    "unauthorized",
    "unavailable",
];

/// Why a call failed. The cache is then as it was before.
#[derive(Debug)]
pub enum RemoteError {
    /// The endpoint is not the `https` origin of a server, or `http` on a loopback address.
    InvalidEndpoint,
    /// No whole response arrived. A submission may have been stored all the same.
    Network(ureq::ErrorKind),
    /// The server refused. `code` is its stable name for the reason, if it gave one.
    Refused { status: u16, code: Option<String> },
    /// The expected revision is not the current one, which is `head`. An empty slot has none.
    Conflict { head: Option<Box<ArtifactEnvelope>> },
    /// The response is too large or not what the contract says.
    MalformedResponse,
    /// The artifact that arrived is not the one the manifest names.
    WrongArtifact(ContentHash),
    /// A snapshot or an artifact breaks the rules of RestMemory.
    Invalid(makingrest_restmemory::Error),
    /// No installation is saved for this server.
    NotEnrolled,
    /// The bundle of diagnostics is empty or over 256 KiB. Nothing was sent.
    InvalidBundleSize,
    /// The system has no secure random bytes.
    NoRandomness,
    /// The local DB failed.
    Local { code: String, message: String },
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEndpoint => {
                f.write_str("the RestMemory endpoint is not an https:// origin without a path")
            }
            Self::Network(kind) => write!(f, "RestMemory could not be reached: {kind}"),
            Self::Refused { status, code } => {
                let code = code.as_deref().unwrap_or("no reason");
                write!(f, "RestMemory answered {status} ({code})")
            }
            Self::Conflict { head } => {
                let revision = head.as_ref().map_or(0, |head| head.revision);
                write!(f, "the current revision is {revision}")
            }
            Self::MalformedResponse => f.write_str("RestMemory sent a malformed response"),
            Self::WrongArtifact(hash) => write!(f, "what was sent is not artifact {hash}"),
            Self::Invalid(error) => error.fmt(f),
            Self::NotEnrolled => f.write_str("no installation is saved for this RestMemory"),
            Self::InvalidBundleSize => {
                write!(f, "a bundle has 1 to {MAX_DIAGNOSTICS_BYTES} bytes")
            }
            Self::NoRandomness => f.write_str("no secure random bytes"),
            Self::Local { code, message } => write!(f, "{code}: {message}"),
        }
    }
}

impl std::error::Error for RemoteError {}

impl<E: Into<makingrest_restmemory::Error>> From<E> for RemoteError {
    fn from(error: E) -> Self {
        Self::Invalid(error.into())
    }
}

/// Makes a [`RemoteError::Local`] of a failure of the binary DB.
macro_rules! local {
    ($result:expr) => {
        $result.map_err(|failure| RemoteError::Local {
            code: failure.code,
            message: failure.message,
        })
    };
}

/// How long to wait for the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    pub connect: Duration,
    /// For one whole request with its response. A sync makes one for every new artifact.
    pub request: Duration,
}

/// What [`RemoteRestMemory::sync`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncOutcome {
    /// The cached snapshot is the latest, or nothing was published yet.
    Unchanged,
    /// The server offered an older snapshot than the cached one, which was kept.
    Older { cached: u64, offered: u64 },
    /// This snapshot is now the cached one.
    Updated { sequence: u64 },
}

/// An artifact that [`RemoteRestMemory::submit`] stored. It must not be submitted again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Submitted {
    pub content_hash: ContentHash,
    /// Whether a snapshot has it already. If not, the next one that is published will.
    pub published: bool,
}

/// The response with a snapshot.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotResponse {
    manifest: String,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnrolmentResponse {
    installation_id: String,
    installation_token: String,
}

#[derive(Serialize)]
struct Submission<'a> {
    installation_id: String,
    installation_token: &'a str,
    nonce: String,
    timestamp: i64,
    expected_revision: u64,
    /// Written in the order of its fields, which is its canonical JSON.
    artifact: &'a ArtifactEnvelope,
}

/// Also in the error for an artifact that was stored but not published, with more fields.
#[derive(Deserialize)]
struct SubmissionResponse {
    content_hash: ContentHash,
    revision: u64,
}

#[derive(Deserialize)]
struct ConflictResponse {
    head: Option<Box<ArtifactEnvelope>>,
}

#[derive(Serialize)]
struct DiagnosticsList<'a> {
    installation_id: String,
    installation_token: &'a str,
}

/// Unknown fields are refused, because a request can ask for nothing but a bundle.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiagnosticsMetadata {
    request_id: String,
    installation_id: String,
    run_hash: Option<String>,
    created_at: i64,
    expires_at: i64,
}

impl DiagnosticsMetadata {
    /// The request, if it is a valid one for this installation.
    fn check(self, installation_id: Uuid) -> Option<DiagnosticsRequest> {
        let run_hash = match self.run_hash {
            Some(text) => Some(*ContentHash::parse(&text)?.as_bytes()),
            None => None,
        };
        let ttl = self.expires_at.checked_sub(self.created_at)?;
        let valid = uuid(&self.installation_id)? == installation_id
            && (1..=i64::from(MAX_DIAGNOSTICS_TTL)).contains(&ttl);
        let request_id = uuid(&self.request_id)?;
        valid.then_some(DiagnosticsRequest {
            request_id,
            installation_id,
            run_hash,
            created_at: self.created_at,
            expires_at: self.expires_at,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiagnosticsListResponse {
    requests: Vec<DiagnosticsMetadata>,
}

#[derive(Serialize)]
struct DiagnosticsAnswer<'a> {
    installation_id: String,
    installation_token: &'a str,
    nonce: String,
    timestamp: i64,
    request_id: String,
    bundle_hex: String,
    bundle_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiagnosticsAnswerResponse {
    request_id: String,
    responded_at: i64,
}

#[derive(Serialize)]
struct Presence<'a> {
    installation_id: String,
    installation_token: &'a str,
    nonce: String,
    timestamp: i64,
    run_hash: String,
    active: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresenceResponse {
    run_hash: String,
    active: bool,
}

/// How an installation is stored in the binary DB.
#[derive(Serialize, Deserialize)]
struct StoredInstallation {
    /// The only server that may get the token.
    endpoint: String,
    installation_id: String,
    installation_token: String,
}

/// One RestMemory server and the key that signs its snapshots.
#[derive(Debug, Clone)]
pub struct RemoteRestMemory {
    agent: ureq::Agent,
    /// Without a slash at the end.
    endpoint: String,
    key: PublicKey,
}

impl RemoteRestMemory {
    /// `endpoint` is an origin such as `https://memory.example`. Plain `http` is only for a
    /// loopback IP address.
    pub fn new(endpoint: &str, key: PublicKey, timeouts: Timeouts) -> Result<Self, RemoteError> {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(timeouts.connect)
            .timeout(timeouts.request)
            .redirects(0)
            .build();
        let url = agent.get(endpoint).request_url();
        let url = url.map_err(|_| RemoteError::InvalidEndpoint)?;
        let url = url.as_url();
        let host = url.host_str().unwrap_or_default();
        let address: Option<IpAddr> = host.trim_matches(['[', ']']).parse().ok();
        let loopback = address.is_some_and(|address| address.is_loopback());
        let encrypted = url.scheme() == "https" || url.scheme() == "http" && loopback;
        let origin = url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none();
        if !encrypted || !origin {
            return Err(RemoteError::InvalidEndpoint);
        }
        Ok(Self {
            endpoint: url.as_str().trim_end_matches('/').into(),
            agent,
            key,
        })
    }

    /// Replaces the cached snapshot if the server has a newer one.
    ///
    /// The signature is checked before anything of the manifest is used, and nothing is
    /// written until every artifact it names is there and was checked. Only those that are not
    /// in the cached snapshot are requested, with a short pause between them.
    pub fn sync(&self, db: &mut BinaryDb) -> Result<SyncOutcome, RemoteError> {
        let request = self.agent.get(&self.url("/v1/snapshots/latest"));
        let (status, body) = receive(request.call(), MAX_SNAPSHOT_RESPONSE)?;
        match status {
            200 => {}
            404 if error_code(&body).as_deref() == Some("not_found") => {
                return Ok(SyncOutcome::Unchanged);
            }
            _ => return Err(refused(status, &body)),
        }
        let response: SnapshotResponse = parse(&body)?;
        let snapshot = SignedSnapshot {
            manifest: response.manifest,
            signature: signature(&response.signature).ok_or(RemoteError::MalformedResponse)?,
        };
        let manifest = snapshot.verify(&self.key)?;
        let offered = manifest.snapshot_sequence;

        let cached = match db.load_shared_snapshot() {
            Ok((cached, _)) if offered == cached => return Ok(SyncOutcome::Unchanged),
            Ok((cached, _)) if offered < cached => {
                return Ok(SyncOutcome::Older { cached, offered });
            }
            Ok((_, envelopes)) => envelopes,
            // Storing a snapshot repairs it, and still refuses one that is older.
            Err(failure) if failure.code == CORRUPT_CACHE => Vec::new(),
            Err(failure) => return local!(Err(failure)),
        };
        // The hash of the content says which ones the manifest still names.
        let mut known = HashMap::new();
        for envelope in cached {
            let artifact = SealedArtifact::seal(envelope)?;
            known.insert(artifact.hash(), artifact.envelope().clone());
        }

        let mut envelopes = Vec::new();
        let mut downloaded = false;
        for hash in manifest.artifacts.iter().chain(&manifest.retractions) {
            envelopes.push(match known.remove(hash) {
                Some(envelope) => envelope,
                None => {
                    if downloaded {
                        thread::sleep(DOWNLOAD_PAUSE);
                    }
                    downloaded = true;
                    self.artifact(hash)?
                }
            });
        }
        SnapshotClient::new(self.key).apply(&snapshot, envelopes.iter().cloned())?;
        local!(db.replace_shared_snapshot(offered, &envelopes))?;
        Ok(SyncOutcome::Updated { sequence: offered })
    }

    fn artifact(&self, hash: &ContentHash) -> Result<ArtifactEnvelope, RemoteError> {
        let request = self.agent.get(&self.url(&format!("/v1/artifacts/{hash}")));
        let (status, body) = receive(request.call(), MAX_RESPONSE)?;
        if status != 200 {
            return Err(refused(status, &body));
        }
        let artifact = SealedArtifact::seal(ArtifactEnvelope::from_json(&body)?)?;
        if artifact.hash() != *hash || artifact.canonical_json() != body {
            return Err(RemoteError::WrongArtifact(*hash));
        }
        Ok(artifact.envelope().clone())
    }

    /// Creates a new installation on the server. Keep it with [`Self::save_installation`]:
    /// the server does not tell its token again.
    pub fn enrol(&self) -> Result<Enrolment, RemoteError> {
        let (status, body) = self.post("/v1/installations", "{}")?;
        if status != 201 {
            return Err(refused(status, &body));
        }
        let response: EnrolmentResponse = parse(&body)?;
        installation(&response.installation_id, response.installation_token)
            .ok_or(RemoteError::MalformedResponse)
    }

    /// The installation that was saved for this server, or `None`.
    pub fn load_installation(&self, db: &BinaryDb) -> Result<Option<Enrolment>, RemoteError> {
        let Some(text) = local!(db.shared_installation())? else {
            return Ok(None);
        };
        // The cause is left out, because it can have a part of the token.
        let corrupt = || RemoteError::Local {
            code: "SharedInstallationCorrupt".into(),
            message: "the saved RestMemory installation is damaged; enrol again".into(),
        };
        let stored: StoredInstallation = serde_json::from_str(&text).map_err(|_| corrupt())?;
        if stored.endpoint != self.endpoint {
            return Ok(None);
        }
        let found = installation(&stored.installation_id, stored.installation_token);
        found.map(Some).ok_or_else(corrupt)
    }

    /// Saves the installation for this server in place of any other, for example after that
    /// was revoked. The token is stored as plain text in the local DB.
    pub fn save_installation(
        &self,
        db: &mut BinaryDb,
        installation: &Enrolment,
    ) -> Result<(), RemoteError> {
        let stored = StoredInstallation {
            endpoint: self.endpoint.clone(),
            installation_id: installation.installation_id.to_string(),
            installation_token: installation.token.expose().into(),
        };
        local!(db.set_shared_installation(&json(&stored)))
    }

    /// Submits the artifact as the revision after `expected_revision`. It is stored if this is `Ok`.
    ///
    /// After a [`RemoteError::Conflict`] it is up to the caller to look at the current revision
    /// and decide whether to submit another artifact.
    pub fn submit(
        &self,
        installation: &Enrolment,
        expected_revision: u64,
        artifact: &ArtifactEnvelope,
    ) -> Result<Submitted, RemoteError> {
        let artifact = SealedArtifact::seal(artifact.clone())?;
        let submission = Submission {
            installation_id: installation.installation_id.to_string(),
            installation_token: installation.token.expose(),
            nonce: nonce()?,
            timestamp: unix_now(),
            expected_revision,
            artifact: artifact.envelope(),
        };
        let (status, body) = self.post("/v1/artifacts", &json(&submission))?;
        if status == 409 && error_code(&body).as_deref() == Some("conflict") {
            let ConflictResponse { head } = parse(&body)?;
            let same_slot = |head: &ArtifactEnvelope| head.same_slot(artifact.envelope());
            return Err(match head.as_deref().is_none_or(same_slot) {
                true => RemoteError::Conflict { head },
                false => RemoteError::MalformedResponse,
            });
        }
        let published = status == 201;
        let unpublished = matches!(status, 500 | 503)
            && error_code(&body).as_deref() == Some("stored_not_published");
        if !published && !unpublished {
            return Err(refused(status, &body));
        }
        let stored: SubmissionResponse = parse(&body)?;
        let same = stored.content_hash == artifact.hash()
            && stored.revision == artifact.envelope().revision;
        let submitted = Submitted {
            content_hash: stored.content_hash,
            published,
        };
        same.then_some(submitted)
            .ok_or(RemoteError::MalformedResponse)
    }

    /// The requests for diagnostics that the saved installation can answer now, oldest first.
    /// Each is only a request: whether to answer it, and with what, is up to the caller.
    pub fn pending_diagnostics(
        &self,
        db: &BinaryDb,
    ) -> Result<Vec<DiagnosticsRequest>, RemoteError> {
        let installation = self.saved_installation(db)?;
        let list = DiagnosticsList {
            installation_id: installation.installation_id.to_string(),
            installation_token: installation.token.expose(),
        };
        let (status, body) = self.post("/v1/diagnostics/list", &json(&list))?;
        if status != 200 {
            return Err(refused_private(status, &body));
        }
        let response: DiagnosticsListResponse = parse(&body)?;
        let requests = response.requests.into_iter();
        requests
            .map(|request| request.check(installation.installation_id))
            .collect::<Option<_>>()
            .ok_or(RemoteError::MalformedResponse)
    }

    /// Sends the one answer to a request, of 1 to 262144 bytes, for the saved installation.
    /// Returns when the server stored it, in its Unix seconds.
    ///
    /// The bytes are sent as they are, so the caller has to remove what is private. If no
    /// valid response arrived they may have been stored all the same; another call is then
    /// refused with `already_responded`.
    pub fn respond_diagnostics(
        &self,
        db: &BinaryDb,
        request_id: Uuid,
        bytes: &[u8],
    ) -> Result<i64, RemoteError> {
        if !(1..=MAX_DIAGNOSTICS_BYTES).contains(&bytes.len()) {
            return Err(RemoteError::InvalidBundleSize);
        }
        let installation = self.saved_installation(db)?;
        let answer = DiagnosticsAnswer {
            installation_id: installation.installation_id.to_string(),
            installation_token: installation.token.expose(),
            nonce: nonce()?,
            timestamp: unix_now(),
            request_id: request_id.to_string(),
            bundle_hex: hex(bytes),
            bundle_sha256: hex(digest(&SHA256, bytes).as_ref()),
        };
        let (status, body) = self.post("/v1/diagnostics/respond", &json(&answer))?;
        if status != 201 {
            return Err(refused_private(status, &body));
        }
        let stored: DiagnosticsAnswerResponse = parse(&body)?;
        (stored.request_id == answer.request_id)
            .then_some(stored.responded_at)
            .ok_or(RemoteError::MalformedResponse)
    }

    /// Says for the saved installation that the run is going on, or with `active` false that it
    /// ended. See [`Self::set_presence_as`].
    pub fn set_presence(
        &self,
        db: &BinaryDb,
        run_hash: [u8; 32],
        active: bool,
    ) -> Result<(), RemoteError> {
        self.set_presence_as(&self.saved_installation(db)?, run_hash, active)
    }

    /// [`Self::set_presence`] without the DB, for a worker that loaded the installation once
    /// with [`Self::load_installation`]. It has to be an installation of this server, which
    /// gets its token.
    ///
    /// A run is active for [`makingrest_restmemory::PRESENCE_TTL`] seconds after each call, so
    /// it has to be repeated more often than that. It also makes a run active again that
    /// ended. The end of one that is not the current run is refused with `run_not_current`. If
    /// no valid response arrived the server may have done it all the same; both calls can be
    /// repeated.
    pub fn set_presence_as(
        &self,
        installation: &Enrolment,
        run_hash: [u8; 32],
        active: bool,
    ) -> Result<(), RemoteError> {
        let presence = Presence {
            installation_id: installation.installation_id.to_string(),
            installation_token: installation.token.expose(),
            nonce: nonce()?,
            timestamp: unix_now(),
            run_hash: hex(&run_hash),
            active,
        };
        let (status, body) = self.post("/v1/presence", &json(&presence))?;
        if status != 200 {
            return Err(refused_private(status, &body));
        }
        let set: PresenceResponse = parse(&body)?;
        (set.run_hash == presence.run_hash && set.active == active)
            .then_some(())
            .ok_or(RemoteError::MalformedResponse)
    }

    fn saved_installation(&self, db: &BinaryDb) -> Result<Enrolment, RemoteError> {
        self.load_installation(db)?.ok_or(RemoteError::NotEnrolled)
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.endpoint)
    }

    fn post(&self, path: &str, body: &str) -> Result<(u16, String), RemoteError> {
        let request = self.agent.post(&self.url(path));
        let request = request.set("Content-Type", "application/json");
        receive(request.send_string(body), MAX_RESPONSE)
    }
}

/// The status and the whole body of a response, whatever the status is.
fn receive(
    result: Result<ureq::Response, ureq::Error>,
    limit: usize,
) -> Result<(u16, String), RemoteError> {
    let response = match result {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        // Only the kind, because the rest can have an address.
        Err(ureq::Error::Transport(error)) => return Err(RemoteError::Network(error.kind())),
    };
    let status = response.status();
    let mut body = Vec::new();
    let mut reader = response.into_reader().take(limit as u64 + 1);
    let read = reader.read_to_end(&mut body);
    read.map_err(|_| RemoteError::Network(ureq::ErrorKind::Io))?;
    if body.len() > limit {
        return Err(RemoteError::MalformedResponse);
    }
    let body = String::from_utf8(body).map_err(|_| RemoteError::MalformedResponse)?;
    Ok((status, body))
}

/// The cause of a failure is left out, because it can repeat text of the response.
fn parse<'a, T: Deserialize<'a>>(body: &'a str) -> Result<T, RemoteError> {
    serde_json::from_str(body).map_err(|_| RemoteError::MalformedResponse)
}

fn json(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("requests have only JSON types")
}

/// The name of an error, if the response has one that is safe to show.
fn error_code(body: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Code {
        error: String,
    }
    let Code { error } = serde_json::from_str(body).ok()?;
    let name = |byte: u8| byte.is_ascii_lowercase() || byte == b'_';
    ((1..=32).contains(&error.len()) && error.bytes().all(name)).then_some(error)
}

fn refused(status: u16, body: &str) -> RemoteError {
    let code = error_code(body);
    RemoteError::Refused { status, code }
}

fn refused_private(status: u16, body: &str) -> RemoteError {
    let code = error_code(body).filter(|code| PRIVATE_ROUTE_CODES.contains(&code.as_str()));
    RemoteError::Refused { status, code }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A new one for every request that the server admits only once.
fn nonce() -> Result<String, RemoteError> {
    let nonce = generate::<[u8; 16]>(&SystemRandom::new());
    let nonce = nonce.map_err(|_| RemoteError::NoRandomness)?;
    Ok(hex(&nonce.expose()))
}

fn unix_now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs() as i64)
}

/// Only the usual form with hyphens and lowercase letters.
fn uuid(text: &str) -> Option<Uuid> {
    let id = Uuid::try_parse(text).ok()?;
    (id.to_string() == text).then_some(id)
}

/// Parses exactly 128 lowercase hex characters.
fn signature(text: &str) -> Option<[u8; 64]> {
    let (first, second) = text.split_at_checked(64)?;
    let halves = [ContentHash::parse(first)?, ContentHash::parse(second)?];
    let bytes = halves.each_ref().map(ContentHash::as_bytes);
    bytes.map(|half| *half).as_flattened().try_into().ok()
}

fn installation(id: &str, token: String) -> Option<Enrolment> {
    let installation_id = uuid(id)?;
    let valid =
        (1..=MAX_TOKEN).contains(&token.len()) && token.bytes().all(|byte| byte.is_ascii_graphic());
    valid.then(|| Enrolment {
        installation_id,
        token: InstallationToken::new(token),
    })
}
