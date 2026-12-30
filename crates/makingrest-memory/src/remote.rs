//! The client of a central RestMemory server, as described in docs/restmemory-contract.md.
//!
//! [`RemoteRestMemory::sync`] brings the cache in a [`BinaryDb`] up to the latest snapshot that
//! the pinned key signed, or leaves it exactly as it was. The other calls enrol an installation
//! and submit artifacts for it. Nothing runs by itself, and nothing is tried twice.
//!
//! What is sent is fixed here: no call takes a URL, a header or free text. No error repeats
//! text of a response, an artifact or a token.

use makingrest_bindb::BinaryDb;
use makingrest_bindb::restmemory::{ArtifactEnvelope, MAX_ARTIFACT_BYTES};
use makingrest_restmemory::{
    ContentHash, Enrolment, InstallationToken, MAX_MANIFEST_BYTES, PublicKey, SealedArtifact,
    SignedSnapshot, SnapshotClient, Uuid,
};
use ring::rand::{SystemRandom, generate};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::Read;
use std::net::IpAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A manifest is sent as a JSON string, where each of its quotes takes two bytes.
const MAX_SNAPSHOT_RESPONSE: usize = 2 * MAX_MANIFEST_BYTES + 1024;
/// A conflict has a whole artifact in it.
const MAX_RESPONSE: usize = MAX_ARTIFACT_BYTES + 4096;
const MAX_TOKEN: usize = 256;
/// The code of the failure of a damaged cache, which storing a snapshot repairs.
const CORRUPT_CACHE: &str = "SharedCacheCorrupt";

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
    /// For one whole request with its response. A sync makes one for every artifact.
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
    /// written until every artifact it names has arrived and was checked.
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

        match db.load_shared_snapshot() {
            Ok((cached, _)) if offered == cached => return Ok(SyncOutcome::Unchanged),
            Ok((cached, _)) if offered < cached => {
                return Ok(SyncOutcome::Older { cached, offered });
            }
            Ok(_) => {}
            // Storing a snapshot repairs it, and still refuses one that is older.
            Err(failure) if failure.code == CORRUPT_CACHE => {}
            Err(failure) => return local!(Err(failure)),
        }

        let mut envelopes = Vec::new();
        for hash in manifest.artifacts.iter().chain(&manifest.retractions) {
            envelopes.push(self.artifact(hash)?);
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
        let nonce: [u8; 16] = generate(&SystemRandom::new())
            .map_err(|_| RemoteError::NoRandomness)?
            .expose();
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let submission = Submission {
            installation_id: installation.installation_id.to_string(),
            installation_token: installation.token.expose(),
            nonce: nonce.iter().map(|byte| format!("{byte:02x}")).collect(),
            timestamp: since.map_or(0, |since| since.as_secs() as i64),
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

/// Parses exactly 128 lowercase hex characters.
fn signature(text: &str) -> Option<[u8; 64]> {
    let (first, second) = text.split_at_checked(64)?;
    let halves = [ContentHash::parse(first)?, ContentHash::parse(second)?];
    let bytes = halves.each_ref().map(ContentHash::as_bytes);
    bytes.map(|half| *half).as_flattened().try_into().ok()
}

fn installation(id: &str, token: String) -> Option<Enrolment> {
    let installation_id = Uuid::try_parse(id).ok()?;
    let valid = installation_id.to_string() == id
        && (1..=MAX_TOKEN).contains(&token.len())
        && token.bytes().all(|byte| byte.is_ascii_graphic());
    valid.then(|| Enrolment {
        installation_id,
        token: InstallationToken::new(token),
    })
}
