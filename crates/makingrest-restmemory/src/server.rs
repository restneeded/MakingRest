//! The HTTP interface of RestMemory, with one listener for everyone and one for administrators.
//!
//! [`Service::handle`] has all routes and knows nothing of sockets. [`serve`] connects it to
//! them. The administrative routes under `/v1/admin` have no login: whoever reaches that listener
//! may use them, so the deployment has to make it unreachable for everyone else. Only the web
//! pages for administrators, which [`Service::with_portal`] turns on, ask for a password.
//!
//! The listeners have no timeouts, so the public one has to be behind a proxy that reads whole
//! requests before it passes them on, and that limits how often an address may enrol.
//!
//! No log has a token, an address, or anything of a request, and no error repeats text of one.
//! Bundles of diagnostics are only in the response to an administrator who fetches one.

use crate::artifact::{ArtifactQuery, ContentHash, Purpose, SealedArtifact, unhex, unhex_all};
use crate::backend::ArtifactBackend;
use crate::diagnostics::{
    DiagnosticsBackend, DiagnosticsError, DiagnosticsMailbox, DiagnosticsRefusal,
    DiagnosticsRequest, MAX_DIAGNOSTICS_BYTES, MAX_DIAGNOSTICS_TTL,
};
use crate::installation::{
    Denied, InstallationBackend, InstallationRegistry, InstallationToken, Limits,
    SubmissionRequest, TokenHashKey,
};
use crate::portal::Portal;
use crate::presence::{ActiveRuns, PresenceBackend, PresenceError, PresenceRefusal, RunPresence};
use crate::snapshot::{SignedSnapshot, SnapshotSigner};
use crate::{Error, RestMemory};
use makingrest_bindb::restmemory::{ArtifactEnvelope, ArtifactRole};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};
use std::io::{self, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Requests that one listener handles at the same time.
const WORKERS: usize = 16;

/// How often the snapshot of a submission is tried. A try only fails when something else was
/// stored during it. Every other worker can do that once, and then waits for its own turn to
/// publish, so more tries are only used up by other processes.
const PUBLISH_ATTEMPTS: usize = 2 * WORKERS;

/// The largest body of an answer to a diagnostics request, whatever the limit of the other
/// routes is. The hex of the largest bundle fits in it with everything else.
pub const MAX_DIAGNOSTICS_BODY_BYTES: usize = 600 * 1024;
const _: () = assert!(2 * MAX_DIAGNOSTICS_BYTES < MAX_DIAGNOSTICS_BODY_BYTES);

/// Which routes a request can reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listener {
    Public,
    Admin,
}

/// A request without anything that tells who sent it.
pub struct Request<'a> {
    pub method: &'a str,
    /// The path and the query, as they were sent.
    pub target: &'a str,
    pub content_type: Option<&'a str>,
    /// Only the web pages for administrators look at it.
    pub cookie: Option<&'a str>,
    /// The length of the body, if the client said it.
    pub content_length: Option<usize>,
    /// Only read when the route takes a body, and never much further than the limit.
    pub body: &'a mut dyn Read,
}

/// A response, which is JSON for all routes but the web pages for administrators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    /// Headers besides those that every response has.
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
}

impl Response {
    fn json(status: u16, body: &impl Serialize) -> Self {
        let body = serde_json::to_string(body).expect("responses have only JSON types");
        Self::json_text(status, body)
    }

    fn json_text(status: u16, body: String) -> Self {
        Self {
            status,
            content_type: "application/json",
            headers: Vec::new(),
            body,
        }
    }

    /// `error` is stable and for programs, `message` is for people.
    fn error(status: u16, error: &str, message: &str) -> Self {
        Self::json(status, &json!({ "error": error, "message": message }))
    }

    fn not_found(message: &str) -> Self {
        Self::error(404, "not_found", message)
    }

    fn invalid(message: &str) -> Self {
        Self::error(400, "invalid_request", message)
    }

    fn snapshot(status: u16, snapshot: &SignedSnapshot) -> Self {
        // As text, because the signature is of exactly these bytes.
        let body = json!({
            "manifest": snapshot.manifest,
            "signature": hex(&snapshot.signature),
        });
        Self::json(status, &body)
    }

    /// For an artifact that was stored, so that it must not be submitted again, but that no
    /// snapshot has yet. The next snapshot that is published will have it.
    fn unpublished(hash: &ContentHash, revision: u64, error: &Error) -> Self {
        let reason = match error {
            Error::Backend(error) => error.reason(),
            error => error.to_string(),
        };
        eprintln!("a stored artifact was not published: {reason}");
        let status = match error {
            Error::SnapshotConflict | Error::PublishingPaused | Error::Backend(_) => 503,
            _ => 500,
        };
        let body = json!({
            "error": "stored_not_published",
            "message": "the artifact was stored, but it is not in a snapshot yet",
            "content_hash": hash,
            "revision": revision,
        });
        Self::json(status, &body)
    }

    /// For what is wrong with the server and not with the request. Only the log says what.
    fn internal(status: u16, reason: &str) -> Self {
        eprintln!("request failed: {reason}");
        match status {
            503 => Self::error(503, "unavailable", "the storage cannot be used now"),
            _ => Self::error(500, "internal", "the server failed"),
        }
    }
}

impl From<Error> for Response {
    fn from(error: Error) -> Self {
        let (status, name) = match &error {
            Error::Artifact(_) => (422, "invalid_artifact"),
            Error::RevisionMismatch { .. } => (422, "revision_mismatch"),
            Error::UnsupportedReadiness(_) => (422, "unsupported_readiness"),
            Error::Conflict { head, .. } => {
                let head = head.as_ref().map(|head| head.envelope());
                let body = json!({
                    "error": "conflict",
                    "message": error.to_string(),
                    "head": head,
                });
                return Self::json(409, &body);
            }
            Error::InvalidQuery => (400, "invalid_request"),
            Error::UnknownSnapshot(_) => (404, "not_found"),
            Error::SnapshotConflict => (409, "snapshot_conflict"),
            // Only an administrator gets these, for example after the signing key was changed.
            Error::Snapshot(_) => (500, "snapshot_failed"),
            Error::PublishingPaused => (503, "publishing_paused"),
            Error::Denied(denied) => {
                let status = match denied {
                    Denied::Unauthorized => 401,
                    Denied::Revoked => 403,
                    Denied::TimestampOutOfWindow => 400,
                    Denied::Replayed => 409,
                    Denied::RateLimited | Denied::QuotaExceeded => 429,
                };
                (status, denied.as_str())
            }
            Error::Backend(error) => return Self::internal(503, &error.reason()),
            Error::CorruptHistory(_) | Error::NoRandomness => {
                return Self::internal(500, &error.to_string());
            }
        };
        Self::error(status, name, &error.to_string())
    }
}

impl From<DiagnosticsRefusal> for Response {
    fn from(refusal: DiagnosticsRefusal) -> Self {
        let (status, message) = match refusal {
            DiagnosticsRefusal::InvalidTtl => (400, "ttl_seconds is not from 1 to 900"),
            DiagnosticsRefusal::InstallationNotFound => {
                (404, "there is no such installation, or it was revoked")
            }
            DiagnosticsRefusal::RequestNotFound => (404, "there is no such diagnostics request"),
            DiagnosticsRefusal::ResponseNotFound => (404, "the request was not answered yet"),
            DiagnosticsRefusal::Expired => (410, "the request was not answered in time"),
            DiagnosticsRefusal::AlreadyResponded => (409, "the request was answered before"),
            DiagnosticsRefusal::InvalidSize => (422, "the bundle is empty or too large"),
            DiagnosticsRefusal::HashMismatch => (422, "the bundle does not have this SHA-256"),
        };
        Self::error(status, refusal.as_str(), message)
    }
}

impl From<DiagnosticsError> for Response {
    fn from(error: DiagnosticsError) -> Self {
        match error {
            DiagnosticsError::Refused(refusal) => refusal.into(),
            DiagnosticsError::NoRandomness => Self::internal(500, &error.to_string()),
            DiagnosticsError::Backend(error) => Self::internal(503, &error.reason()),
        }
    }
}

impl From<PresenceError> for Response {
    fn from(error: PresenceError) -> Self {
        let refusal = match error {
            PresenceError::Refused(refusal) => refusal,
            PresenceError::Backend(error) => return Self::internal(503, &error.reason()),
        };
        let (status, message) = match refusal {
            PresenceRefusal::InstallationNotFound => {
                (404, "there is no such installation, or it was revoked")
            }
            PresenceRefusal::RunNotCurrent => (409, "this is not the current run"),
        };
        Self::error(status, refusal.as_str(), message)
    }
}

/// What has to be known before anything else about a submission is said. Other fields are
/// ignored here.
#[derive(Deserialize)]
struct Credentials {
    installation_id: String,
    installation_token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission<'a> {
    #[serde(rename = "installation_id")]
    _installation_id: String,
    #[serde(rename = "installation_token")]
    _installation_token: String,
    nonce: String,
    timestamp: i64,
    expected_revision: u64,
    /// Unparsed, because the contract also decides about repeated fields and the size.
    #[serde(borrow)]
    artifact: &'a RawValue,
}

/// A submission of an administrator.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustedSubmission<'a> {
    expected_revision: u64,
    /// Unparsed, as in [`Submission`].
    #[serde(borrow)]
    artifact: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewDiagnostics {
    installation_id: String,
    run_hash: Option<String>,
    ttl_seconds: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OnlyCredentials {
    #[serde(rename = "installation_id")]
    _installation_id: String,
    #[serde(rename = "installation_token")]
    _installation_token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiagnosticsAnswer {
    #[serde(rename = "installation_id")]
    _installation_id: String,
    #[serde(rename = "installation_token")]
    _installation_token: String,
    nonce: String,
    timestamp: i64,
    request_id: String,
    bundle_hex: String,
    bundle_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewPresence {
    #[serde(rename = "installation_id")]
    _installation_id: String,
    #[serde(rename = "installation_token")]
    _installation_token: String,
    nonce: String,
    timestamp: i64,
    run_hash: String,
    active: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rollback {
    target: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

/// Parses a JSON object. The error says where it is wrong but repeats nothing of it.
fn object<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, Response> {
    // Serde would also take an array with the values of the fields.
    if body.trim_ascii_start().first() != Some(&b'{') {
        return Err(Response::invalid("the body is not a JSON object"));
    }
    serde_json::from_slice(body).map_err(|error| {
        Response::invalid(&format!(
            "the body does not have exactly the expected fields (line {}, column {})",
            error.line(),
            error.column()
        ))
    })
}

/// For routes that need nothing from the body.
fn nothing(body: &[u8]) -> Result<(), Response> {
    match body.is_empty() {
        true => Ok(()),
        false => object::<Empty>(body).map(|_| ()),
    }
}

/// Only the usual form with hyphens and lowercase letters.
pub(crate) fn uuid(text: &str) -> Option<Uuid> {
    let id = Uuid::try_parse(text).ok()?;
    (id.to_string() == text).then_some(id)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let digits = bytes.iter().flat_map(|byte| [byte >> 4, byte & 15]);
    digits
        .map(|digit| char::from(b"0123456789abcdef"[usize::from(digit)]))
        .collect()
}

fn run_hash(text: &str) -> Result<[u8; 32], Response> {
    unhex(text).ok_or_else(|| Response::invalid("run_hash is not 64 lowercase hex characters"))
}

fn nonce(text: &str) -> Result<[u8; 16], Response> {
    unhex(text).ok_or_else(|| Response::invalid("nonce is not 32 lowercase hex characters"))
}

fn diagnostics_metadata(request: &DiagnosticsRequest) -> Value {
    json!({
        "request_id": request.request_id.to_string(),
        "installation_id": request.installation_id.to_string(),
        "run_hash": request.run_hash.map(|hash| hex(&hash)),
        "created_at": request.created_at,
        "expires_at": request.expires_at,
    })
}

/// The routes of both listeners, for one storage.
pub struct Service<B> {
    memory: RestMemory<Arc<B>>,
    installations: InstallationRegistry<Arc<B>>,
    diagnostics: DiagnosticsMailbox<Arc<B>>,
    presence: ActiveRuns<Arc<B>>,
    /// The web pages for administrators, if they are turned on.
    portal: Option<Portal>,
    signer: SnapshotSigner,
    /// Held while a snapshot is made, because of two at the same time one fails.
    publishing: Mutex<()>,
    /// For all routes but the one with [`MAX_DIAGNOSTICS_BODY_BYTES`].
    max_body_bytes: usize,
}

impl<B> Service<B>
where
    B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend,
{
    pub fn new(
        backend: Arc<B>,
        limits: Limits,
        token_key: TokenHashKey,
        signer: SnapshotSigner,
        max_body_bytes: usize,
    ) -> Self {
        Self {
            memory: RestMemory::new(Arc::clone(&backend)),
            diagnostics: DiagnosticsMailbox::new(Arc::clone(&backend)),
            presence: ActiveRuns::new(Arc::clone(&backend)),
            portal: None,
            installations: InstallationRegistry::new(backend, limits, token_key),
            signer,
            publishing: Mutex::new(()),
            max_body_bytes,
        }
    }

    /// Turns on the web pages for administrators at `/portal`, on their listener only. Whoever
    /// knows the password can see the active runs there and ask them for diagnostics.
    pub fn with_portal(mut self, password: &str) -> Self {
        self.portal = Some(Portal::new(password));
        self
    }

    /// Answers a request. `now` is the time of the server in Unix seconds.
    pub fn handle(&self, listener: Listener, request: Request<'_>, now: i64) -> Response {
        self.route(listener, request, now)
            .unwrap_or_else(|response| response)
    }

    fn route(
        &self,
        listener: Listener,
        request: Request<'_>,
        now: i64,
    ) -> Result<Response, Response> {
        let (path, query) = match request.target.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (request.target, None),
        };
        // Nothing is decoded, so another spelling of a path is an unknown path.
        let path: Vec<&str> = path.split('/').skip(1).collect();
        if let ["healthz"] = path[..] {
            // The query is ignored, because monitoring adds one to get past caches.
            self.expect_method(&request, "GET")?;
            self.memory.is_publishing_paused()?;
            return Ok(Response::json(200, &json!({ "status": "ok" })));
        }
        match listener {
            Listener::Public => self.public(&path, query, request, now),
            Listener::Admin => self.admin(&path, query, request, now),
        }
    }

    fn public(
        &self,
        path: &[&str],
        query: Option<&str>,
        mut request: Request<'_>,
        now: i64,
    ) -> Result<Response, Response> {
        match path {
            ["v1", "installations"] => {
                nothing(&self.body(&mut request, query)?)?;
                let enrolment = self.installations.enrol()?;
                let body = json!({
                    "installation_id": enrolment.installation_id.to_string(),
                    "installation_token": enrolment.token.expose(),
                });
                Ok(Response::json(201, &body))
            }
            ["v1", "artifacts"] if request.method == "POST" => {
                let limit = self.max_body_bytes;
                let (body, installation_id, token) =
                    self.authenticated(&mut request, query, limit)?;
                self.submit(installation_id, token, &body, now)
            }
            ["v1", "presence"] => {
                let limit = self.max_body_bytes;
                let (body, installation_id, token) =
                    self.authenticated(&mut request, query, limit)?;
                self.set_presence(installation_id, token, &body, now)
            }
            ["v1", "diagnostics", "list"] => {
                let limit = self.max_body_bytes;
                let (body, installation_id, _) = self.authenticated(&mut request, query, limit)?;
                let _: OnlyCredentials = object(&body)?;
                let pending = self.diagnostics.pending(installation_id, now)?;
                let requests: Vec<_> = pending.iter().map(diagnostics_metadata).collect();
                Ok(Response::json(200, &json!({ "requests": requests })))
            }
            ["v1", "diagnostics", "respond"] => {
                let limit = MAX_DIAGNOSTICS_BODY_BYTES;
                let (body, installation_id, token) =
                    self.authenticated(&mut request, query, limit)?;
                self.respond(installation_id, token, &body, now)
            }
            ["v1", "artifacts"] => {
                self.expect_method(&request, "GET")?;
                self.query(query.unwrap_or_default(), now)
            }
            ["v1", "artifacts", hash] => {
                self.expect_get(&request, query)?;
                let hash = ContentHash::parse(hash)
                    .ok_or_else(|| Response::invalid("not a content hash"))?;
                match self.memory.artifact(&hash)? {
                    // The bytes that the hash is of.
                    Some(artifact) => Ok(Response::json_text(200, artifact.canonical_json())),
                    None => Err(Response::not_found("there is no such artifact")),
                }
            }
            ["v1", "snapshots", sequence] => {
                self.expect_get(&request, query)?;
                let snapshot = match *sequence {
                    "latest" => self.memory.latest_snapshot()?,
                    text => {
                        let sequence: Option<u64> = text.parse().ok();
                        let sequence = sequence.filter(|number| number.to_string() == text);
                        let sequence =
                            sequence.ok_or_else(|| Response::invalid("not a snapshot sequence"))?;
                        self.memory.snapshot(sequence)?
                    }
                };
                match snapshot {
                    Some(snapshot) => Ok(Response::snapshot(200, &snapshot)),
                    None => Err(Response::not_found("there is no such snapshot")),
                }
            }
            _ => Err(Response::not_found("there is no such route")),
        }
    }

    fn admin(
        &self,
        path: &[&str],
        query: Option<&str>,
        mut request: Request<'_>,
        now: i64,
    ) -> Result<Response, Response> {
        if let (["portal", path @ ..], Some(portal)) = (path, &self.portal) {
            let (presence, diagnostics) = (&self.presence, &self.diagnostics);
            return Ok(portal.handle(presence, diagnostics, path, query, &mut request, now));
        }
        let ["v1", "admin", path @ ..] = path else {
            return Err(Response::not_found("there is no such route"));
        };
        match path {
            ["artifacts"] => {
                let body = self.body(&mut request, query)?;
                self.submit_trusted(&body, now)
            }
            ["publish"] => {
                nothing(&self.body(&mut request, query)?)?;
                let _turn = self.publishing_turn();
                let snapshot = self.memory.publish(&self.signer, now)?;
                Ok(Response::snapshot(201, &snapshot))
            }
            ["rollback"] => {
                let body = self.body(&mut request, query)?;
                let Rollback { target } = object(&body)?;
                let _turn = self.publishing_turn();
                let snapshot = self.memory.rollback(&self.signer, target, now)?;
                Ok(Response::snapshot(201, &snapshot))
            }
            [action @ ("pause" | "resume")] => {
                nothing(&self.body(&mut request, query)?)?;
                let pause = *action == "pause";
                match pause {
                    true => self.memory.pause_publishing()?,
                    false => self.memory.resume_publishing()?,
                }
                Ok(Response::json(200, &json!({ "publishing_paused": pause })))
            }
            ["presence"] => {
                self.expect_get(&request, query)?;
                let active = self.presence.active(now)?;
                let run = |run: &RunPresence| {
                    json!({
                        "installation_id": run.installation_id.to_string(),
                        "run_hash": hex(&run.run_hash),
                        "last_seen": run.last_seen,
                    })
                };
                let runs: Vec<_> = active.iter().map(run).collect();
                Ok(Response::json(200, &json!({ "runs": runs })))
            }
            ["diagnostics"] => {
                let body = self.body(&mut request, query)?;
                self.request_diagnostics(object(&body)?, now)
            }
            ["diagnostics", id] => {
                self.expect_get(&request, query)?;
                let id = uuid(id).ok_or_else(|| Response::invalid("not a request id"))?;
                let response = self.diagnostics.fetch(id, now)?;
                let mut body = diagnostics_metadata(&response.request);
                body["responded_at"] = response.responded_at.into();
                body["bundle_hex"] = hex(response.bundle.bytes()).into();
                body["bundle_sha256"] = hex(response.bundle.sha256()).into();
                Ok(Response::json(200, &body))
            }
            ["installations", id, "revoke"] => {
                nothing(&self.body(&mut request, query)?)?;
                let id = uuid(id).ok_or_else(|| Response::invalid("not an installation id"))?;
                match self.installations.revoke(id)? {
                    true => Ok(Response::json(200, &json!({ "revoked": true }))),
                    false => Err(Response::not_found("there is no such installation")),
                }
            }
            _ => Err(Response::not_found("there is no such route")),
        }
    }

    /// The body of a `POST` with credentials. Without a valid token, all that matters of the
    /// body is that it is not too large.
    fn authenticated(
        &self,
        request: &mut Request<'_>,
        query: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<u8>, Uuid, InstallationToken), Response> {
        self.expect_method(request, "POST")?;
        let body = read(request, limit)?;
        let (installation_id, token) = self.authenticate(&body)?;
        self.expect_no_query(query)?;
        expect_json(request)?;
        Ok((body, installation_id, token))
    }

    fn request_diagnostics(&self, new: NewDiagnostics, now: i64) -> Result<Response, Response> {
        let id = uuid(&new.installation_id);
        let id = id.ok_or_else(|| Response::invalid("not an installation id"))?;
        let run_hash = new.run_hash.as_deref().map(run_hash).transpose()?;
        let ttl = new.ttl_seconds.unwrap_or(MAX_DIAGNOSTICS_TTL);
        let request = self.diagnostics.create(id, run_hash, ttl, now)?;
        Ok(Response::json(201, &diagnostics_metadata(&request)))
    }

    /// Either the whole bundle is stored or nothing is, besides that the nonce is used up. After
    /// a failure of the storage the request can still be answered, with a new nonce.
    fn respond(
        &self,
        installation_id: Uuid,
        token: InstallationToken,
        body: &[u8],
        now: i64,
    ) -> Result<Response, Response> {
        let answer: DiagnosticsAnswer = object(body)?;
        let admission = SubmissionRequest {
            installation_id,
            token,
            nonce: nonce(&answer.nonce)?,
            timestamp: answer.timestamp,
        };
        let request_id =
            uuid(&answer.request_id).ok_or_else(|| Response::invalid("not a request id"))?;
        let sha256 = unhex(&answer.bundle_sha256)
            .ok_or_else(|| Response::invalid("bundle_sha256 is not 64 lowercase hex characters"))?;
        if answer.bundle_hex.is_empty() || answer.bundle_hex.len() > 2 * MAX_DIAGNOSTICS_BYTES {
            return Err(DiagnosticsRefusal::InvalidSize.into());
        }
        let bundle = unhex_all(&answer.bundle_hex)
            .ok_or_else(|| Response::invalid("bundle_hex is not lowercase hex"))?;
        // This checks the token again, together with everything else.
        self.installations.admit(&admission, now)?;
        self.diagnostics
            .respond(installation_id, request_id, bundle, sha256, now)?;
        let body = json!({ "request_id": request_id.to_string(), "responded_at": now });
        Ok(Response::json(201, &body))
    }

    /// Admitted like a submission, so that an old heartbeat cannot be sent again.
    fn set_presence(
        &self,
        installation_id: Uuid,
        token: InstallationToken,
        body: &[u8],
        now: i64,
    ) -> Result<Response, Response> {
        let new: NewPresence = object(body)?;
        let admission = SubmissionRequest {
            installation_id,
            token,
            nonce: nonce(&new.nonce)?,
            timestamp: new.timestamp,
        };
        let run_hash = run_hash(&new.run_hash)?;
        self.installations.admit(&admission, now)?;
        match new.active {
            true => self.presence.heartbeat(installation_id, run_hash, now)?,
            false => self.presence.end(installation_id, run_hash, now)?,
        }
        let body = json!({ "run_hash": new.run_hash, "active": new.active });
        Ok(Response::json(200, &body))
    }

    fn authenticate(&self, body: &[u8]) -> Result<(Uuid, InstallationToken), Response> {
        let unauthorized = || Response::from(Error::Denied(Denied::Unauthorized));
        let credentials: Credentials = object(body).map_err(|_| unauthorized())?;
        let installation_id = uuid(&credentials.installation_id).ok_or_else(unauthorized)?;
        let token = InstallationToken::new(credentials.installation_token);
        self.installations.authenticate(installation_id, &token)?;
        Ok((installation_id, token))
    }

    fn submit(
        &self,
        installation_id: Uuid,
        token: InstallationToken,
        body: &[u8],
        now: i64,
    ) -> Result<Response, Response> {
        let submission: Submission = object(body)?;
        let request = SubmissionRequest {
            installation_id,
            token,
            nonce: nonce(&submission.nonce)?,
            timestamp: submission.timestamp,
        };
        // This checks the token again, together with everything else.
        let stored = self.installations.submit_json(
            &self.memory,
            &request,
            now,
            submission.expected_revision,
            submission.artifact.get(),
        )?;
        self.published(&stored, now)
    }

    /// Stores an artifact of any readiness for an administrator, who needs no installation.
    fn submit_trusted(&self, body: &[u8], now: i64) -> Result<Response, Response> {
        let submission: TrustedSubmission = object(body)?;
        let stored = self
            .memory
            .submit_json(submission.expected_revision, submission.artifact.get())?;
        self.published(&stored, now)
    }

    /// The answer to a submission that was stored, after a snapshot that has it.
    fn published(&self, stored: &SealedArtifact, now: i64) -> Result<Response, Response> {
        let (hash, revision) = (stored.hash(), stored.envelope().revision);
        if let Err(error) = self.publish_stored(now) {
            return Err(Response::unpublished(&hash, revision, &error));
        }
        let body = json!({ "content_hash": hash, "revision": revision });
        Ok(Response::json(201, &body))
    }

    /// Makes a snapshot that has everything that was stored before this was called.
    fn publish_stored(&self, now: i64) -> Result<(), Error> {
        let _turn = self.publishing_turn();
        for _ in 1..PUBLISH_ATTEMPTS {
            match self.memory.publish(&self.signer, now) {
                Err(Error::SnapshotConflict) => {}
                result => return result.map(|_| ()),
            }
        }
        self.memory.publish(&self.signer, now).map(|_| ())
    }

    fn publishing_turn(&self) -> MutexGuard<'_, ()> {
        // It guards no data that a panic could have left half changed.
        let turn = self.publishing.lock();
        turn.unwrap_or_else(PoisonError::into_inner)
    }

    fn query(&self, query: &str, now: i64) -> Result<Response, Response> {
        let [mut binary, mut role, mut purpose] = [None; 3];
        for parameter in query.split('&').filter(|text| !text.is_empty()) {
            let (name, value) = parameter.split_once('=').unwrap_or((parameter, ""));
            let place = match name {
                "binary_sha256" => &mut binary,
                "role" => &mut role,
                "purpose" => &mut purpose,
                _ => return Err(Response::invalid("unknown query parameter")),
            };
            if place.replace(value).is_some() {
                return Err(Response::invalid("repeated query parameter"));
            }
        }
        let role = match role {
            Some(text) => {
                let role = ArtifactRole::ALL.iter().find(|role| role.as_str() == text);
                Some(*role.ok_or_else(|| Response::invalid("unknown role"))?)
            }
            None => None,
        };
        let purpose = match purpose {
            Some("live_support") => Purpose::LiveSupport,
            Some("implementation") => Purpose::Implementation,
            _ => {
                let message = "purpose is not live_support or implementation";
                return Err(Response::invalid(message));
            }
        };
        #[derive(Serialize)]
        struct Found<'a> {
            artifacts: Vec<&'a ArtifactEnvelope>,
        }
        let query = ArtifactQuery::new(binary.unwrap_or_default(), role)?;
        let found = self.memory.query(&query, purpose, now)?;
        let artifacts = found.iter().map(SealedArtifact::envelope).collect();
        Ok(Response::json(200, &Found { artifacts }))
    }

    fn expect_method(&self, request: &Request<'_>, method: &str) -> Result<(), Response> {
        match request.method == method {
            true => Ok(()),
            false => {
                let message = format!("this route only has {method}");
                Err(Response::error(405, "method_not_allowed", &message))
            }
        }
    }

    fn expect_no_query(&self, query: Option<&str>) -> Result<(), Response> {
        match query {
            None => Ok(()),
            Some(_) => Err(Response::invalid("this route has no query parameters")),
        }
    }

    fn expect_get(&self, request: &Request<'_>, query: Option<&str>) -> Result<(), Response> {
        self.expect_method(request, "GET")?;
        self.expect_no_query(query)
    }

    /// The body of a `POST` to a route without query parameters.
    fn body(&self, request: &mut Request<'_>, query: Option<&str>) -> Result<Vec<u8>, Response> {
        self.expect_method(request, "POST")?;
        self.expect_no_query(query)?;
        expect_json(request)?;
        read(request, self.max_body_bytes)
    }
}

/// The body of a request, if it has at most `limit` bytes.
pub(crate) fn read(request: &mut Request<'_>, limit: usize) -> Result<Vec<u8>, Response> {
    let too_large = || {
        let message = format!("the body is over {limit} bytes");
        Response::error(413, "body_too_large", &message)
    };
    if request.content_length.is_some_and(|length| length > limit) {
        return Err(too_large());
    }
    let mut body = Vec::new();
    let mut limited = request.body.take(limit as u64 + 1);
    if limited.read_to_end(&mut body).is_err() {
        return Err(Response::invalid("the body could not be read"));
    }
    if body.len() > limit {
        return Err(too_large());
    }
    Ok(body)
}

/// Also for requests without a body: a web page that an administrator visits can send other
/// types to the administrative listener, but not this one.
fn expect_json(request: &Request<'_>) -> Result<(), Response> {
    let content_type = request.content_type.unwrap_or_default();
    let media_type = content_type.split(';').next().unwrap_or_default();
    if media_type.trim().eq_ignore_ascii_case("application/json") {
        return Ok(());
    }
    let message = "Content-Type is not application/json";
    Err(Response::error(415, "unsupported_media_type", message))
}

/// The body of a request. The client is only told to send it when it is read.
struct Body<'a>(&'a mut tiny_http::Request);

impl Read for Body<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.as_reader().read(buffer)
    }
}

fn unix_now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs() as i64)
}

fn answer<B>(service: &Service<B>, listener: Listener, mut request: tiny_http::Request)
where
    B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend,
{
    let method = request.method().to_string();
    let target = request.url().to_string();
    let header = |name: &'static str| {
        let mut headers = request.headers().iter();
        let header = headers.find(|header| header.field.equiv(name));
        header.map(|header| header.value.to_string())
    };
    let (content_type, cookie) = (header("Content-Type"), header("Cookie"));
    let content_length = request.body_length();
    let handled = catch_unwind(AssertUnwindSafe(|| {
        let request = Request {
            method: &method,
            target: &target,
            content_type: content_type.as_deref(),
            cookie: cookie.as_deref(),
            content_length,
            body: &mut Body(&mut request),
        };
        service.handle(listener, request, unix_now())
    }));
    let response = handled.unwrap_or_else(|_| Response::internal(500, "a handler panicked"));
    let mut http = tiny_http::Response::from_string(response.body);
    http = http.with_status_code(response.status);
    let headers = [
        ("Content-Type", response.content_type),
        ("Cache-Control", "no-store"),
        ("X-Content-Type-Options", "nosniff"),
    ];
    let more = response.headers.iter();
    let more = more.map(|(name, value)| (*name, value.as_str()));
    for (name, value) in headers.into_iter().chain(more) {
        let header = tiny_http::Header::from_bytes(name, value);
        http.add_header(header.expect("these headers are valid"));
    }
    // A client that is gone does not matter.
    let _ = request.respond(http);
}

/// Answers requests on both listeners. It only returns when one of them cannot go on, and then
/// the process should end: the threads of the other are still running.
pub fn serve<B>(
    service: Service<B>,
    public: tiny_http::Server,
    admin: tiny_http::Server,
) -> io::Error
where
    B: ArtifactBackend
        + InstallationBackend
        + DiagnosticsBackend
        + PresenceBackend
        + Send
        + Sync
        + 'static,
{
    let service = Arc::new(service);
    let (failed, failure) = mpsc::channel();
    for (listener, server) in [(Listener::Public, public), (Listener::Admin, admin)] {
        let server = Arc::new(server);
        for _ in 0..WORKERS {
            let (service, server) = (Arc::clone(&service), Arc::clone(&server));
            let failed = failed.clone();
            let work = move || {
                let error = loop {
                    match server.recv() {
                        Ok(request) => answer(&service, listener, request),
                        Err(error) => break error,
                    }
                };
                let _ = failed.send(error);
            };
            if let Err(error) = thread::Builder::new().spawn(work) {
                return error;
            }
        }
    }
    drop(failed);
    let ended = |_| io::Error::other("all threads ended");
    failure.recv().unwrap_or_else(ended)
}
