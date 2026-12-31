//! The HTTP server: its routes in memory, both listeners over real sockets, and the program on
//! PostgreSQL. See `database/mod.rs` for how to name a server.

#[macro_use]
mod database;

use database::Database;
use makingrest_restmemory::server::{Listener, Request, Response, Service, serve};
use makingrest_restmemory::*;
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Barrier};
use std::thread::scope;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const NOW: i64 = 1_800_000_000;
const MAX_BODY: usize = 81_920;
const MAX_RESPOND_BODY: usize = 614_400;
const MAX_BUNDLE: usize = 262_144;
const JSON: Option<&str> = Some("application/json");
/// The only readiness that an installation can submit.
const UNVERIFIED: &str = "implemented_but_live_unverified";
const MANY: Limits = Limits {
    per_minute: 1000,
    per_day: 1000,
};

fn signer() -> SnapshotSigner {
    SnapshotSigner::from_seed(&[7; 32])
}

fn service(limits: Limits) -> Service<MemoryBackend> {
    service_on(MemoryBackend::default(), limits)
}

fn service_on<B>(backend: B, limits: Limits) -> Service<B>
where
    B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend,
{
    let backend = Arc::new(backend);
    let key = TokenHashKey::from_bytes(&[9; 32]);
    Service::new(backend, limits, key, signer(), MAX_BODY)
}

/// A service at [`NOW`].
struct Api<B = MemoryBackend>(Service<B>);

impl Api {
    fn new() -> Self {
        Self(service(MANY))
    }
}

impl<B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend> Api<B> {
    /// The latest snapshot as everyone gets it, with its signature checked.
    #[track_caller]
    fn latest(&self) -> SnapshotManifest {
        let (status, body) = self.get("/v1/snapshots/latest");
        assert_eq!(status, 200, "{body}");
        signed(&body).verify(&signer().public_key()).unwrap()
    }

    fn send(
        &self,
        listener: Listener,
        method: &str,
        target: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Response {
        self.send_at(listener, method, target, content_type, body, NOW)
    }

    fn send_at(
        &self,
        listener: Listener,
        method: &str,
        target: &str,
        content_type: Option<&str>,
        mut body: &[u8],
        now: i64,
    ) -> Response {
        let request = Request {
            method,
            target,
            content_type,
            cookie: None,
            content_length: Some(body.len()),
            body: &mut body,
        };
        self.0.handle(listener, request, now)
    }

    fn get(&self, target: &str) -> (u16, Value) {
        parsed(&self.send(Listener::Public, "GET", target, None, b""))
    }

    fn post(&self, target: &str, body: &str) -> (u16, Value) {
        parsed(&self.send(Listener::Public, "POST", target, JSON, body.as_bytes()))
    }

    fn admin(&self, target: &str, body: &str) -> (u16, Value) {
        parsed(&self.send(Listener::Admin, "POST", target, JSON, body.as_bytes()))
    }

    fn enrol(&self) -> Value {
        let (status, enrolment) = self.post("/v1/installations", "");
        assert_eq!(status, 201);
        enrolment
    }

    fn submit(&self, submission: &Value) -> (u16, Value) {
        self.post("/v1/artifacts", &submission.to_string())
    }

    /// Submits as the administrator.
    fn submit_trusted(&self, artifact: &Value) -> (u16, Value) {
        self.admin(TRUSTED, &trusted_submission(artifact).to_string())
    }

    fn found(&self, purpose: &str) -> Vec<Value> {
        let sha = "a".repeat(64);
        let target = format!("/v1/artifacts?binary_sha256={sha}&purpose={purpose}");
        let (status, body) = self.get(&target);
        assert_eq!(status, 200, "{body}");
        body["artifacts"].as_array().unwrap().clone()
    }
}

fn parsed(response: &Response) -> (u16, Value) {
    let body = serde_json::from_str(&response.body).unwrap();
    (response.status, body)
}

#[track_caller]
fn assert_error((status, body): (u16, Value), expected: u16, error: &str) {
    assert_eq!(
        (status, &body["error"]),
        (expected, &json!(error)),
        "{body}"
    );
}

fn artifact(revision: u64, readiness: &str) -> Value {
    json!({
        "schema_version": 1,
        "game_slug": "example-game",
        "binary_sha256": "a".repeat(64),
        "module_name": "game-win64.exe",
        "arch": "x86_64",
        "byte_size": 4096,
        "engine": "unreal",
        "artifact_role": "camera",
        "artifact_key": "camera/view_matrix",
        "artifact_value": {"offset": revision * 16, "rows": 4, "columns": 4},
        "evidence_digest": format!("{revision:064x}"),
        "revision": revision,
        "supersedes": (revision > 1).then(|| revision - 1),
        "readiness": readiness,
        "valid_from": null,
        "valid_until": null,
    })
}

/// A submission with a nonce that no other has.
fn submission_at(enrolment: &Value, artifact: &Value, now: i64) -> Value {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    json!({
        "installation_id": enrolment["installation_id"],
        "installation_token": enrolment["installation_token"],
        "nonce": format!("{:032x}", NEXT.fetch_add(1, Ordering::Relaxed)),
        "timestamp": now,
        "expected_revision": artifact["revision"].as_u64().unwrap() - 1,
        "artifact": artifact,
    })
}

fn submission(enrolment: &Value, artifact: &Value) -> Value {
    submission_at(enrolment, artifact, NOW)
}

const TRUSTED: &str = "/v1/admin/artifacts";

fn trusted_submission(artifact: &Value) -> Value {
    json!({
        "expected_revision": artifact["revision"].as_u64().unwrap() - 1,
        "artifact": artifact,
    })
}

fn with(mut object: Value, field: &str, value: Value) -> Value {
    object[field] = value;
    object
}

fn signed(body: &Value) -> SignedSnapshot {
    let hex = body["signature"].as_str().unwrap();
    let byte = |at: usize| u8::from_str_radix(&hex[at * 2..][..2], 16).unwrap();
    assert_eq!(hex.len(), 128);
    SignedSnapshot {
        manifest: body["manifest"].as_str().unwrap().into(),
        signature: std::array::from_fn(byte),
    }
}

#[test]
fn an_artifact_goes_from_enrolment_to_a_verified_snapshot() {
    let api = Api::new();
    let one = api.enrol();
    let fields: Vec<_> = one.as_object().unwrap().keys().collect();
    assert_eq!(fields, ["installation_id", "installation_token"]);
    assert_eq!(api.post("/v1/installations", "{}").0, 201);

    let camera = artifact(1, UNVERIFIED);
    let (status, stored) = api.submit(&submission(&one, &camera));
    assert_eq!((status, &stored["revision"]), (201, &json!(1)));
    let hash = stored["content_hash"].as_str().unwrap();

    let (status, body) = api.get(&format!("/v1/artifacts/{hash}"));
    assert_eq!((status, &body), (200, &camera));
    assert_eq!(api.found("implementation"), [camera]);

    let (status, published) = api.admin("/v1/admin/publish", "");
    assert_eq!(status, 201);
    let manifest = signed(&published).verify(&signer().public_key()).unwrap();
    assert_eq!(json!(manifest.artifacts), json!([hash]));
    let sequence = manifest.snapshot_sequence;
    for name in ["latest".to_string(), sequence.to_string()] {
        let snapshot = api.get(&format!("/v1/snapshots/{name}"));
        assert_eq!(snapshot, (200, published.clone()));
    }
}

#[test]
fn queries_filter_by_role_and_purpose() {
    let api = Api::new();
    let one = api.enrol();
    let unverified = artifact(1, UNVERIFIED);
    assert_eq!(api.submit(&submission(&one, &unverified)).0, 201);
    assert!(api.found("live_support").is_empty());
    assert_eq!(api.found("implementation"), [unverified]);

    let base = format!("/v1/artifacts?binary_sha256={}", "a".repeat(64));
    for (role, count) in [("camera", 1), ("local_player", 0)] {
        let (status, body) = api.get(&format!("{base}&purpose=implementation&role={role}"));
        let found = body["artifacts"].as_array().unwrap();
        assert_eq!((status, found.len()), (200, count));
    }
    for bad in [
        "/v1/artifacts".to_string(),
        "/v1/artifacts?purpose=live_support".to_string(),
        "/v1/artifacts?purpose=live_support&binary_sha256=abc".to_string(),
        base.clone(),
        format!("{base}&purpose=PRIVATE"),
        format!("{base}&purpose=live_support&role=PRIVATE"),
        format!("{base}&purpose=live_support&PRIVATE=1"),
        format!("{base}&purpose=live_support&purpose=live_support"),
    ] {
        let (status, body) = api.get(&bad);
        assert!(!body.to_string().contains("PRIVATE"), "{body}");
        assert_error((status, body), 400, "invalid_request");
    }
}

#[test]
fn what_is_not_there_is_not_found() {
    let api = Api::new();
    let hash = "0".repeat(64);
    for target in [
        &format!("/v1/artifacts/{hash}"),
        "/v1/snapshots/latest",
        "/v1/snapshots/1",
        "/",
        "",
        "/v1",
        "/v1/",
        "/health",
        "/metrics",
        "/v1/artifacts/",
        "/v1//artifacts",
        "/v1/snapshots/1/2",
    ] {
        let (status, body) = api.get(target);
        assert!(matches!(status, 400 | 404), "{target}: {body}");
        assert!(status == 404 || target == "/v1/artifacts/", "{target}");
    }
    for target in [
        "/v1/artifacts/XYZ",
        "/v1/snapshots/01",
        "/v1/snapshots/-1",
        "/v1/snapshots/latest?a=b",
        "/v1/snapshots/99999999999999999999999",
    ] {
        assert_error(api.get(target), 400, "invalid_request");
    }
}

#[test]
fn the_latest_snapshot_is_the_newest_also_after_a_rollback() {
    let api = Api::new();
    let one = api.enrol();
    let mut published = Vec::new();
    for revision in 1..=2 {
        let next = submission(&one, &artifact(revision, UNVERIFIED));
        assert_eq!(api.submit(&next).0, 201);
        published.push(api.admin("/v1/admin/publish", "{}").1);
        assert_eq!(
            api.get("/v1/snapshots/latest").1,
            published[published.len() - 1]
        );
    }
    let key = signer().public_key();
    let first = signed(&published[0]).verify(&key).unwrap();
    let target = json!({ "target": first.snapshot_sequence }).to_string();
    let (status, rolled_back) = api.admin("/v1/admin/rollback", &target);
    assert_eq!(status, 201);
    let manifest = signed(&rolled_back).verify(&key).unwrap();
    assert_eq!(manifest.artifacts, first.artifacts);
    assert!(manifest.snapshot_sequence > first.snapshot_sequence + 1);
    assert_eq!(api.get("/v1/snapshots/latest").1, rolled_back);

    let unknown = api.admin("/v1/admin/rollback", r#"{"target":999}"#);
    assert_error(unknown, 404, "not_found");
    for bad in ["", "{}", "[1]", r#"{"target":-1}"#, r#"{"target":1,"x":1}"#] {
        let result = api.admin("/v1/admin/rollback", bad);
        assert_error(result, 400, "invalid_request");
    }
}

fn hash_of(stored: &(u16, Value)) -> ContentHash {
    assert_eq!(stored.0, 201, "{}", stored.1);
    ContentHash::parse(stored.1["content_hash"].as_str().unwrap()).unwrap()
}

#[test]
fn a_submission_alone_updates_the_latest_snapshot() {
    let api = Api::new();
    let one = api.enrol();
    let first = hash_of(&api.submit(&submission(&one, &artifact(1, UNVERIFIED))));
    let latest = api.latest();
    assert_eq!((latest.snapshot_sequence, latest.created_at), (1, NOW));
    assert_eq!(
        (latest.artifacts, latest.retractions),
        (vec![first], vec![])
    );

    let second = submission(&one, &artifact(2, UNVERIFIED));
    let second_hash = hash_of(&api.submit(&second));
    assert_eq!(api.latest().artifacts, [second_hash]);

    // What stores nothing publishes nothing.
    let before = api.latest();
    assert_eq!(api.submit(&second).0, 409);
    let taken = submission(&one, &artifact(1, UNVERIFIED));
    assert_error(api.submit(&taken), 409, "conflict");
    let invalid = with(artifact(3, UNVERIFIED), "username", json!("x"));
    assert_eq!(api.submit(&submission(&one, &invalid)).0, 422);
    let wrong = submission(&one, &artifact(3, UNVERIFIED));
    let wrong = with(wrong, "installation_token", json!("x"));
    assert_eq!(api.submit(&wrong).0, 401);
    assert_eq!(api.latest(), before);

    // Neither does a retraction, which is up to the administrator, need another request.
    let retraction = hash_of(&api.submit_trusted(&artifact(3, "retracted")));
    let latest = api.latest();
    assert_eq!(latest.snapshot_sequence, 3);
    assert_eq!(
        (latest.artifacts, latest.retractions),
        (vec![], vec![retraction])
    );

    // Neither of the older revisions comes back.
    for target in [1, 2] {
        let target = json!({ "target": target }).to_string();
        assert_eq!(api.admin("/v1/admin/rollback", &target).0, 201);
        let latest = api.latest();
        assert_eq!(
            (latest.artifacts, latest.retractions),
            (vec![], vec![retraction])
        );
    }
}

/// A service, and trusted access to the same histories.
fn with_trusted(limits: Limits) -> (Api<Arc<MemoryBackend>>, RestMemory<Arc<MemoryBackend>>) {
    let backend = Arc::new(MemoryBackend::default());
    let api = Api(service_on(Arc::clone(&backend), limits));
    (api, RestMemory::new(backend))
}

#[test]
fn an_installation_cannot_validate_make_stale_or_retract() {
    // As many as are admitted below.
    let limits = Limits {
        per_minute: 5,
        per_day: 1000,
    };
    let (api, trusted) = with_trusted(limits);
    let one = api.enrol();
    let validated = artifact(1, "validated");
    let slot = trusted.submit_json(0, &validated.to_string());
    let slot = slot.unwrap().slot();
    assert_eq!(api.admin("/v1/admin/publish", "").0, 201);

    let state = || {
        (
            trusted.history(&slot).unwrap(),
            api.get("/v1/snapshots/latest"),
            api.found("live_support"),
        )
    };
    let before = state();
    assert_eq!((before.0.len(), &before.2), (1, &vec![validated]));
    let elsewhere = with(
        artifact(1, "validated"),
        "artifact_key",
        json!("camera/other"),
    );
    for refused in [
        artifact(2, "validated"),
        artifact(2, "stale"),
        artifact(2, "retracted"),
        // Not even in an empty slot.
        elsewhere,
        // This one would only take the live support away.
        artifact(2, UNVERIFIED),
    ] {
        let refused = submission(&one, &refused);
        assert_error(api.submit(&refused), 422, "unsupported_readiness");
        // It was admitted, so its nonce is used up.
        assert_error(api.submit(&refused), 409, Denied::Replayed.as_str());
        assert_eq!(state(), before);
    }
    // And all of them counted.
    let limited = api.submit(&submission(&one, &artifact(2, "retracted")));
    assert_error(limited, 429, Denied::RateLimited.as_str());
    assert_eq!(state(), before);
}

#[test]
fn an_administrator_validates_makes_stale_and_retracts() {
    let api = Api::new();
    let one = api.enrol();
    assert_eq!(
        api.submit(&submission(&one, &artifact(1, UNVERIFIED))).0,
        201
    );
    assert!(api.found("live_support").is_empty());

    // Each is in a snapshot of its own before it is answered.
    for (revision, readiness) in [
        (2, "validated"),
        (3, "stale"),
        (4, "validated"),
        (5, "retracted"),
    ] {
        let new = artifact(revision, readiness);
        let stored = api.submit_trusted(&new);
        assert_eq!(stored.1["revision"], json!(revision));
        let hash = hash_of(&stored);
        let latest = api.latest();
        assert_eq!(
            (latest.snapshot_sequence, latest.created_at),
            (revision, NOW)
        );
        let retracted = readiness == "retracted";
        let lists = (latest.artifacts, latest.retractions);
        match retracted {
            true => assert_eq!(lists, (vec![], vec![hash])),
            false => assert_eq!(lists, (vec![hash], vec![])),
        }
        let live = api.found("live_support");
        match readiness {
            "validated" => assert_eq!(live, [new]),
            _ => assert!(live.is_empty()),
        }
    }
}

#[test]
fn a_refused_trusted_submission_changes_nothing() {
    let api = Api::new();
    let one = api.enrol();
    let validated = artifact(1, "validated");
    assert_eq!(api.submit_trusted(&validated).0, 201);
    let before = api.latest();

    // The rules of the histories are the same for an administrator.
    let unverified = api.submit_trusted(&artifact(2, UNVERIFIED));
    assert_error(unverified, 422, "unsupported_readiness");
    assert_error(api.submit_trusted(&validated), 409, "conflict");
    let body = trusted_submission(&artifact(2, "retracted"));
    for wrong in [
        // This route has no use for credentials.
        submission(&one, &artifact(2, "retracted")),
        with(body.clone(), "PRIVATE", json!(1)),
        json!({ "artifact": body["artifact"] }),
        json!({ "expected_revision": 1 }),
        json!([1, body["artifact"]]),
    ] {
        let result = api.admin(TRUSTED, &wrong.to_string());
        assert!(!result.1.to_string().contains("PRIVATE"), "{result:?}");
        assert_error(result, 400, "invalid_request");
    }
    // Without credentials, the public route does not take it.
    let public = api.post("/v1/artifacts", &body.to_string());
    assert_error(public, 401, Denied::Unauthorized.as_str());
    assert_eq!(api.admin("/v1/admin/pause", "").0, 200);
    let paused = api.submit_trusted(&artifact(2, "retracted"));
    assert_error(paused, 503, "publishing_paused");

    assert_eq!(api.latest(), before);
    assert_eq!(api.found("live_support"), [validated]);
}

#[test]
fn a_trusted_submission_that_could_not_be_published_is_reported_as_stored() {
    let backend = Arc::new(Unpublishing::default());
    let api = Api(service_on(Arc::clone(&backend), MANY));
    backend.fails.store(true, Ordering::Relaxed);
    let (status, body) = api.submit_trusted(&artifact(1, "validated"));
    let hash = body["content_hash"].as_str().unwrap().to_string();
    assert_eq!(body["revision"], json!(1));
    assert_error((status, body), 503, "stored_not_published");
    assert_eq!(api.get(&format!("/v1/artifacts/{hash}")).0, 200);
    assert_eq!(api.get("/v1/snapshots/latest").0, 404);

    backend.fails.store(false, Ordering::Relaxed);
    assert_eq!(api.admin("/v1/admin/publish", "").0, 201);
    assert_eq!(json!(api.latest().artifacts), json!([hash]));
}

#[test]
fn a_rollback_lasts_until_the_next_submission() {
    let api = Api::new();
    let one = api.enrol();
    let first = hash_of(&api.submit(&submission(&one, &artifact(1, UNVERIFIED))));
    let second = hash_of(&api.submit(&submission(&one, &artifact(2, UNVERIFIED))));
    assert_eq!(api.admin("/v1/admin/rollback", r#"{"target":1}"#).0, 201);
    assert_eq!(api.latest().artifacts, [first]);
    let other = with(
        artifact(1, UNVERIFIED),
        "artifact_key",
        json!("camera/other"),
    );
    let other = hash_of(&api.submit(&submission(&one, &other)));
    let mut expected = [second, other];
    expected.sort_unstable();
    assert_eq!(api.latest().artifacts, expected);
}

/// Everybody submits at the same time, and finds the artifact in the latest snapshot at once.
fn simultaneous_submissions_are_all_published<B>(backend: B)
where
    B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend + Send + Sync,
{
    let api = Api(service_on(backend, MANY));
    let one = api.enrol();
    let barrier = Barrier::new(16);
    scope(|scope| {
        for writer in 0..16 {
            let (api, one, barrier) = (&api, &one, &barrier);
            scope.spawn(move || {
                barrier.wait();
                for number in 0..3 {
                    let key = json!(format!("camera/{writer}_{number}"));
                    let artifact = with(artifact(1, UNVERIFIED), "artifact_key", key);
                    let hash = hash_of(&api.submit(&submission(one, &artifact)));
                    assert!(api.latest().artifacts.contains(&hash));
                }
            });
        }
    });
    let latest = api.latest();
    assert_eq!((latest.artifacts.len(), latest.snapshot_sequence), (48, 48));
}

#[test]
fn simultaneous_submissions_are_all_published_in_memory() {
    simultaneous_submissions_are_all_published(MemoryBackend::default());
}

#[test]
fn simultaneous_submissions_are_all_published_in_postgres() {
    let database = database!(
        migrated,
        "simultaneous_submissions_are_all_published_in_postgres"
    );
    simultaneous_submissions_are_all_published(database.backend());
}

/// Stores artifacts, but its snapshots fail as they are told to.
#[derive(Default)]
struct Unpublishing {
    inner: MemoryBackend,
    /// As many snapshots are too late.
    conflicts: AtomicU32,
    /// An administrator pauses between the artifact and its snapshot.
    pauses: AtomicBool,
    /// The storage is gone before the snapshot.
    fails: AtomicBool,
}

impl ArtifactBackend for Unpublishing {
    fn history(&self, slot: &ArtifactSlot) -> Result<Vec<SealedArtifact>, BackendError> {
        self.inner.history(slot)
    }

    fn heads(&self, query: &ArtifactQuery) -> Result<Vec<SealedArtifact>, BackendError> {
        self.inner.heads(query)
    }

    fn artifact(&self, hash: &ContentHash) -> Result<Option<SealedArtifact>, BackendError> {
        self.inner.artifact(hash)
    }

    fn append(&self, artifact: &SealedArtifact) -> Result<Append, BackendError> {
        self.inner.append(artifact)
    }

    fn snapshot_source(&self) -> Result<SnapshotSource, BackendError> {
        if self.fails.load(Ordering::Relaxed) {
            return Err(BackendError("PRIVATE".into()));
        }
        self.inner.snapshot_source()
    }

    fn snapshot(&self, sequence: u64) -> Result<Option<SignedSnapshot>, BackendError> {
        self.inner.snapshot(sequence)
    }

    fn latest_snapshot(&self) -> Result<Option<SignedSnapshot>, BackendError> {
        self.inner.latest_snapshot()
    }

    fn append_snapshot(
        &self,
        snapshot: &SignedSnapshot,
        sequence: u64,
        version: u64,
    ) -> Result<AppendSnapshot, BackendError> {
        let left = self.conflicts.load(Ordering::Relaxed);
        if left > 0 {
            self.conflicts.store(left - 1, Ordering::Relaxed);
            return Ok(AppendSnapshot::Conflict);
        }
        if self.pauses.load(Ordering::Relaxed) {
            self.inner.set_publishing_paused(true)?;
        }
        self.inner.append_snapshot(snapshot, sequence, version)
    }

    fn publishing_paused(&self) -> Result<bool, BackendError> {
        self.inner.publishing_paused()
    }

    fn set_publishing_paused(&self, paused: bool) -> Result<(), BackendError> {
        self.inner.set_publishing_paused(paused)
    }
}

impl PresenceBackend for Unpublishing {
    fn heartbeat(
        &self,
        presence: &RunPresence,
    ) -> Result<Result<(), PresenceRefusal>, BackendError> {
        if self.fails.load(Ordering::Relaxed) {
            return Err(BackendError("PRIVATE".into()));
        }
        self.inner.heartbeat(presence)
    }

    fn end_run(
        &self,
        id: Uuid,
        run_hash: &[u8; 32],
        now: i64,
    ) -> Result<Result<(), PresenceRefusal>, BackendError> {
        self.inner.end_run(id, run_hash, now)
    }

    fn active_runs(&self, now: i64) -> Result<Vec<RunPresence>, BackendError> {
        if self.fails.load(Ordering::Relaxed) {
            return Err(BackendError("PRIVATE".into()));
        }
        self.inner.active_runs(now)
    }
}

impl InstallationBackend for Unpublishing {
    fn enrol(&self, id: Uuid, token_hash: &TokenHash) -> Result<(), BackendError> {
        self.inner.enrol(id, token_hash)
    }

    fn revoke(&self, id: Uuid) -> Result<bool, BackendError> {
        self.inner.revoke(id)
    }

    fn authenticate(
        &self,
        id: Uuid,
        token_hash: &TokenHash,
    ) -> Result<Result<(), Denied>, BackendError> {
        self.inner.authenticate(id, token_hash)
    }

    fn admit(&self, admission: &Admission) -> Result<Result<(), Denied>, BackendError> {
        self.inner.admit(admission)
    }
}

impl DiagnosticsBackend for Unpublishing {
    fn create_diagnostics(
        &self,
        request: &DiagnosticsRequest,
    ) -> Result<Result<(), DiagnosticsRefusal>, BackendError> {
        self.inner.create_diagnostics(request)
    }

    fn pending_diagnostics(
        &self,
        installation_id: Uuid,
        now: i64,
    ) -> Result<Vec<DiagnosticsRequest>, BackendError> {
        self.inner.pending_diagnostics(installation_id, now)
    }

    fn respond_diagnostics(
        &self,
        installation_id: Uuid,
        request_id: Uuid,
        bundle: &DiagnosticsBundle,
        now: i64,
    ) -> Result<Result<(), DiagnosticsRefusal>, BackendError> {
        // The storage is gone after the nonce was used up.
        if self.fails.load(Ordering::Relaxed) {
            return Err(BackendError("PRIVATE".into()));
        }
        self.inner
            .respond_diagnostics(installation_id, request_id, bundle, now)
    }

    fn diagnostics_response(
        &self,
        request_id: Uuid,
        now: i64,
    ) -> Result<Result<DiagnosticsResponse, DiagnosticsRefusal>, BackendError> {
        self.inner.diagnostics_response(request_id, now)
    }
}

#[test]
fn an_answer_that_could_not_be_stored_can_be_sent_again() {
    let backend = Arc::new(Unpublishing::default());
    let api = Api(service_on(Arc::clone(&backend), MANY));
    let one = api.enrol();
    let request = api.request(&one);
    backend.fails.store(true, Ordering::Relaxed);
    let failed = api.respond(&answer(&one, &request, b"x"));
    assert!(!failed.1.to_string().contains("PRIVATE"));
    assert_error(failed, 503, "unavailable");
    backend.fails.store(false, Ordering::Relaxed);
    assert_eq!(api.listed(&one), json!([request]));
    assert_eq!(api.respond(&answer(&one, &request, b"x")).0, 201);
}

#[test]
fn an_artifact_that_could_not_be_published_is_reported_as_stored() {
    type Change = fn(&Unpublishing);
    let cases: [Change; 3] = [
        |backend| backend.conflicts.store(u32::MAX, Ordering::Relaxed),
        |backend| backend.pauses.store(true, Ordering::Relaxed),
        |backend| backend.fails.store(true, Ordering::Relaxed),
    ];
    for change in cases {
        let backend = Arc::new(Unpublishing::default());
        let api = Api(service_on(Arc::clone(&backend), MANY));
        let one = api.enrol();
        change(&backend);
        let first = submission(&one, &artifact(1, UNVERIFIED));
        let (status, body) = api.submit(&first);
        assert!(!body.to_string().contains("PRIVATE"), "{body}");
        let hash = body["content_hash"].as_str().unwrap().to_string();
        assert_eq!(body["revision"], json!(1));
        assert_error((status, body), 503, "stored_not_published");
        assert_eq!(api.get(&format!("/v1/artifacts/{hash}")).0, 200);
        assert_eq!(api.get("/v1/snapshots/latest").0, 404);

        // The next submission that is published brings it along.
        backend.conflicts.store(0, Ordering::Relaxed);
        backend.pauses.store(false, Ordering::Relaxed);
        backend.fails.store(false, Ordering::Relaxed);
        assert_eq!(api.admin("/v1/admin/resume", "").0, 200);
        assert_error(api.submit(&first), 409, Denied::Replayed.as_str());
        let other = with(
            artifact(1, UNVERIFIED),
            "artifact_key",
            json!("camera/other"),
        );
        let other = hash_of(&api.submit(&submission(&one, &other)));
        let mut expected = [ContentHash::parse(&hash).unwrap(), other];
        expected.sort_unstable();
        assert_eq!(api.latest().artifacts, expected);
    }
}

#[test]
fn a_snapshot_that_was_too_late_is_made_again() {
    let backend = Arc::new(Unpublishing::default());
    let api = Api(service_on(Arc::clone(&backend), MANY));
    let one = api.enrol();
    backend.conflicts.store(5, Ordering::Relaxed);
    let hash = hash_of(&api.submit(&submission(&one, &artifact(1, UNVERIFIED))));
    assert_eq!(api.latest().artifacts, [hash]);
}

#[test]
fn a_submission_without_valid_credentials_only_learns_that() {
    let api = Api::new();
    let (one, two) = (api.enrol(), api.enrol());
    let valid = submission(&one, &artifact(1, UNVERIFIED));
    let other_token = two["installation_token"].clone();
    let unknown = json!("00000000-0000-4000-8000-000000000000");
    let upper = one["installation_id"].as_str().unwrap().to_uppercase();
    for body in [
        String::new(),
        "{}".into(),
        "[]".into(),
        "not json".into(),
        with(valid.clone(), "installation_token", other_token).to_string(),
        with(valid.clone(), "installation_token", json!("PRIVATE")).to_string(),
        with(valid.clone(), "installation_token", json!(1)).to_string(),
        with(valid.clone(), "installation_id", unknown).to_string(),
        with(valid.clone(), "installation_id", json!(format!("{upper}A"))).to_string(),
        json!({"installation_id": "PRIVATE", "installation_token": "PRIVATE"}).to_string(),
    ] {
        let expected = json!({
            "error": "unauthorized",
            "message": Error::Denied(Denied::Unauthorized).to_string(),
        });
        assert_eq!(api.post("/v1/artifacts", &body), (401, expected), "{body}");
        // Nor is it told what else is wrong.
        let body = body.as_bytes();
        let response = api.send(Listener::Public, "POST", "/v1/artifacts?a=b", None, body);
        assert_eq!(response.status, 401);
    }
    assert!(api.found("implementation").is_empty());
    // None of them used up the nonce.
    assert_eq!(api.submit(&valid).0, 201);
}

#[test]
fn a_submission_has_exactly_the_expected_fields() {
    let api = Api::new();
    let one = api.enrol();
    let valid = submission(&one, &artifact(1, UNVERIFIED));
    for field in ["nonce", "timestamp", "expected_revision", "artifact"] {
        let mut missing = valid.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert_error(api.submit(&missing), 400, "invalid_request");
    }
    let text = valid.to_string();
    let repeated = format!("{},\"timestamp\":1}}", &text[..text.len() - 1]);
    assert_error(api.post("/v1/artifacts", &repeated), 400, "invalid_request");
    for (field, value) in [
        ("PRIVATE", json!("PRIVATE")),
        ("username", json!("PRIVATE")),
        ("nonce", json!("PRIVATE")),
        ("nonce", json!("A".repeat(32))),
        ("timestamp", json!("PRIVATE")),
        ("timestamp", json!(1.5)),
        ("expected_revision", json!(-1)),
    ] {
        let (status, body) = api.submit(&with(valid.clone(), field, value));
        assert!(!body.to_string().contains("PRIVATE"), "{body}");
        assert_error((status, body), 400, "invalid_request");
    }
    let bytes = text.as_bytes();
    for content_type in [None, Some("text/plain"), Some("application/jsonp")] {
        let response = api.send(
            Listener::Public,
            "POST",
            "/v1/artifacts",
            content_type,
            bytes,
        );
        assert_error(parsed(&response), 415, "unsupported_media_type");
    }
    assert!(api.found("implementation").is_empty());
    let charset = Some("Application/JSON; charset=utf-8");
    let response = api.send(Listener::Public, "POST", "/v1/artifacts", charset, bytes);
    assert_eq!(response.status, 201);
}

#[test]
fn denied_and_rejected_submissions_have_their_own_errors() {
    let api = Api::new();
    let one = api.enrol();
    let first = submission(&one, &artifact(1, UNVERIFIED));
    let late = with(first.clone(), "timestamp", json!(NOW - 100_000));
    let (status, body) = api.submit(&late);
    assert_eq!(
        (status, &body["error"]),
        (400, &json!(Denied::TimestampOutOfWindow.as_str()))
    );
    assert_eq!(api.submit(&first).0, 201);
    assert_error(api.submit(&first), 409, Denied::Replayed.as_str());

    let (status, conflict) = api.submit(&submission(&one, &artifact(1, UNVERIFIED)));
    assert_eq!(conflict["head"], artifact(1, UNVERIFIED));
    assert_error((status, conflict), 409, "conflict");

    let next = artifact(2, UNVERIFIED);
    let mismatch = with(submission(&one, &next), "expected_revision", json!(0));
    assert_error(api.submit(&mismatch), 422, "revision_mismatch");
    let private = with(next, "username", json!("PRIVATE"));
    let (status, body) = api.submit(&submission(&one, &private));
    assert!(!body.to_string().contains("PRIVATE"), "{body}");
    assert_error((status, body), 422, "invalid_artifact");
    assert_eq!(api.found("implementation"), [artifact(1, UNVERIFIED)]);
}

#[test]
fn the_limits_and_revocations_apply_over_http() {
    let limits = Limits {
        per_minute: 1,
        per_day: 1000,
    };
    let api = Api(service(limits));
    let (one, two) = (api.enrol(), api.enrol());
    assert_eq!(
        api.submit(&submission(&one, &artifact(1, UNVERIFIED))).0,
        201
    );
    let limited = api.submit(&submission(&one, &artifact(2, UNVERIFIED)));
    assert_error(limited, 429, Denied::RateLimited.as_str());

    let revoke = |id: &str| api.admin(&format!("/v1/admin/installations/{id}/revoke"), "");
    let id = two["installation_id"].as_str().unwrap();
    for _ in 0..2 {
        assert_eq!(revoke(id), (200, json!({ "revoked": true })));
    }
    let revoked = api.submit(&submission(&two, &artifact(2, UNVERIFIED)));
    assert_error(revoked, 403, Denied::Revoked.as_str());
    assert_error(
        revoke("00000000-0000-4000-8000-000000000000"),
        404,
        "not_found",
    );
    assert_error(
        revoke(&id.to_uppercase().replace('-', "")),
        400,
        "invalid_request",
    );
    assert_eq!(api.found("implementation").len(), 1);
}

#[test]
fn a_pause_stops_writes_but_not_reads() {
    let api = Api::new();
    let one = api.enrol();
    let paused = |paused: bool| (200, json!({ "publishing_paused": paused }));
    assert_eq!(api.admin("/v1/admin/pause", ""), paused(true));
    let result = api.submit(&submission(&one, &artifact(1, UNVERIFIED)));
    assert_error(result, 503, "publishing_paused");
    assert_error(api.admin("/v1/admin/publish", ""), 503, "publishing_paused");
    assert!(api.found("implementation").is_empty());
    assert_eq!(api.get("/healthz").0, 200);
    assert_eq!(api.admin("/v1/admin/resume", "{}"), paused(false));
    assert_eq!(
        api.submit(&submission(&one, &artifact(1, UNVERIFIED))).0,
        201
    );
}

const ADMIN_ROUTES: [&str; 7] = [
    DIAGNOSTICS,
    TRUSTED,
    "/v1/admin/publish",
    "/v1/admin/rollback",
    "/v1/admin/pause",
    "/v1/admin/resume",
    "/v1/admin/installations/00000000-0000-4000-8000-000000000000/revoke",
];

#[test]
fn each_listener_only_has_its_own_routes() {
    let api = Api::new();
    let others = [
        "/admin",
        "/v1/admin",
        "/v1/x/%2e%2e/admin/pause",
        "/v1/x/../admin/pause",
        "/v1/%61dmin/pause",
        "//v1/admin/pause",
        "/V1/ADMIN/PAUSE",
    ];
    for target in ADMIN_ROUTES.into_iter().chain(others) {
        for method in ["GET", "POST", "PUT", "DELETE", "OPTIONS"] {
            let body = br#"{"target":1}"#;
            let response = api.send(Listener::Public, method, target, JSON, body);
            assert_error(parsed(&response), 404, "not_found");
        }
    }
    for target in ["/v1/installations", "/v1/artifacts", "/v1/snapshots/latest"] {
        for method in ["GET", "POST"] {
            let response = api.send(Listener::Admin, method, target, JSON, b"");
            assert_error(parsed(&response), 404, "not_found");
        }
    }
    for listener in [Listener::Public, Listener::Admin] {
        for target in ["/healthz", "/healthz?x=1"] {
            let response = api.send(listener, "GET", target, None, b"");
            assert_eq!(parsed(&response), (200, json!({ "status": "ok" })));
        }
    }
}

#[test]
fn other_methods_and_types_change_nothing() {
    let api = Api::new();
    for target in ADMIN_ROUTES {
        let response = api.send(Listener::Admin, "GET", target, None, b"");
        assert_error(parsed(&response), 405, "method_not_allowed");
        // What a form on a web page can send.
        for content_type in [None, Some("text/plain"), Some("multipart/form-data")] {
            let response = api.send(Listener::Admin, "POST", target, content_type, b"{}");
            assert_error(parsed(&response), 415, "unsupported_media_type");
        }
    }
    assert_error(
        api.admin("/v1/admin/pause", r#"{"x":1}"#),
        400,
        "invalid_request",
    );
    assert_error(api.admin("/v1/admin/pause?x=1", ""), 400, "invalid_request");
    let enrol = api.post("/v1/installations", r#"{"email":"PRIVATE"}"#);
    assert!(!enrol.1.to_string().contains("PRIVATE"));
    assert_error(enrol, 400, "invalid_request");
    for (method, target) in [
        ("GET", "/v1/installations"),
        ("DELETE", "/v1/artifacts"),
        ("POST", "/v1/snapshots/latest"),
        ("POST", "/healthz"),
    ] {
        let response = api.send(Listener::Public, method, target, JSON, b"");
        assert_error(parsed(&response), 405, "method_not_allowed");
    }
    // Publishing was not paused by any of them.
    assert_eq!(api.admin("/v1/admin/publish", "").0, 201);
}

/// A body that fails the test when more of it is read than was allowed.
struct Endless(usize);

impl Read for Endless {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = buffer.len().min(self.0);
        assert!(count > 0, "too much of the body was read");
        buffer[..count].fill(b' ');
        self.0 -= count;
        Ok(count)
    }
}

#[test]
fn bodies_are_bounded_with_and_without_a_length() {
    let api = Api::new();
    let send = |listener, target, content_length, allowed| {
        let request = Request {
            method: "POST",
            target,
            content_type: JSON,
            cookie: None,
            content_length,
            body: &mut Endless(allowed),
        };
        parsed(&api.0.handle(listener, request, NOW))
    };
    let routes = [
        "/v1/installations",
        "/v1/artifacts",
        LIST,
        RESPOND,
        PRESENCE,
    ];
    let routes = routes.map(|route| (Listener::Public, route));
    let admin = ADMIN_ROUTES.map(|route| (Listener::Admin, route));
    for (listener, target) in routes.into_iter().chain(admin) {
        // Only the route that takes bundles has a larger limit.
        let limit = match target {
            RESPOND => MAX_RESPOND_BODY,
            _ => MAX_BODY,
        };
        // Nothing is read when the length already says it.
        let result = send(listener, target, Some(limit + 1), 0);
        assert_error(result, 413, "body_too_large");
        let result = send(listener, target, None, limit + 1);
        assert_error(result, 413, "body_too_large");
    }
    let one = api.enrol();
    let mut body = submission(&one, &artifact(1, UNVERIFIED)).to_string();
    body.push_str(&" ".repeat(MAX_BODY - body.len()));
    assert_error(
        api.post("/v1/artifacts", &format!("{body} ")),
        413,
        "body_too_large",
    );
    assert_eq!(api.post("/v1/artifacts", &body).0, 201);
}

/// The routes of diagnostics and presence, in memory and in PostgreSQL.
macro_rules! routes_on_both {
    ($($scenario:ident,)+) => {
        mod in_memory {
            use super::*;
            $(#[test]
            fn $scenario() {
                super::$scenario(&Api::new());
            })+
        }
        mod in_postgres {
            use super::*;
            $(#[test]
            fn $scenario() {
                if let Some(database) = Database::migrated(stringify!($scenario)) {
                    super::$scenario(&Api(service_on(database.backend(), MANY)));
                }
            })+
        }
    };
}

routes_on_both! {
    diagnostics_go_from_a_request_to_an_administrator,
    diagnostics_need_the_credentials_of_the_installation,
    diagnostics_are_answered_once,
    diagnostics_expire,
    diagnostics_are_checked_for_size_and_hash,
    diagnostics_requests_have_exactly_the_expected_fields,
    presence_goes_from_a_run_to_an_administrator,
    presence_is_admitted_like_a_submission,
}

const DIAGNOSTICS: &str = "/v1/admin/diagnostics";
const LIST: &str = "/v1/diagnostics/list";
const RESPOND: &str = "/v1/diagnostics/respond";
const NOBODY: &str = "00000000-0000-4000-8000-000000000000";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha256(bytes: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

/// An answer with a nonce that no other has.
fn answer_at(enrolment: &Value, request: &Value, bundle: &[u8], now: i64) -> Value {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    json!({
        "installation_id": enrolment["installation_id"],
        "installation_token": enrolment["installation_token"],
        "nonce": format!("d{:031x}", NEXT.fetch_add(1, Ordering::Relaxed)),
        "timestamp": now,
        "request_id": request["request_id"],
        "bundle_hex": hex(bundle),
        "bundle_sha256": sha256(bundle),
    })
}

fn answer(enrolment: &Value, request: &Value, bundle: &[u8]) -> Value {
    answer_at(enrolment, request, bundle, NOW)
}

impl<B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend> Api<B> {
    #[track_caller]
    fn request(&self, enrolment: &Value) -> Value {
        let body = json!({ "installation_id": enrolment["installation_id"] });
        let (status, request) = self.admin(DIAGNOSTICS, &body.to_string());
        assert_eq!(status, 201, "{request}");
        request
    }

    fn list_at(&self, enrolment: &Value, now: i64) -> (u16, Value) {
        let body = enrolment.to_string();
        let public = Listener::Public;
        parsed(&self.send_at(public, "POST", LIST, JSON, body.as_bytes(), now))
    }

    /// The requests that the installation is told of.
    #[track_caller]
    fn listed(&self, enrolment: &Value) -> Value {
        let (status, body) = self.list_at(enrolment, NOW);
        assert_eq!(status, 200, "{body}");
        body["requests"].clone()
    }

    fn respond_at(&self, answer: &Value, now: i64) -> (u16, Value) {
        let body = answer.to_string();
        let public = Listener::Public;
        parsed(&self.send_at(public, "POST", RESPOND, JSON, body.as_bytes(), now))
    }

    fn respond(&self, answer: &Value) -> (u16, Value) {
        self.respond_at(answer, NOW)
    }

    fn fetch_at(&self, request: &Value, now: i64) -> (u16, Value) {
        let target = format!("{DIAGNOSTICS}/{}", request["request_id"].as_str().unwrap());
        parsed(&self.send_at(Listener::Admin, "GET", &target, None, b"", now))
    }

    fn fetch(&self, request: &Value) -> (u16, Value) {
        self.fetch_at(request, NOW)
    }
}

fn diagnostics_go_from_a_request_to_an_administrator<B>(api: &Api<B>)
where
    B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend,
{
    let one = api.enrol();
    let run_hash = "0f".repeat(32);
    let new = json!({
        "installation_id": one["installation_id"],
        "run_hash": run_hash,
        "ttl_seconds": 60,
    });
    let (status, first) = api.admin(DIAGNOSTICS, &new.to_string());
    let expected = json!({
        "request_id": first["request_id"],
        "installation_id": one["installation_id"],
        "run_hash": run_hash,
        "created_at": NOW,
        "expires_at": NOW + 60,
    });
    assert_eq!((status, &first), (201, &expected));
    assert!(Uuid::try_parse(first["request_id"].as_str().unwrap()).is_ok());
    let second = api.request(&one);
    assert_eq!(second["run_hash"], json!(null));
    assert_eq!(second["expires_at"], json!(NOW + 900));

    // Listing uses nothing up.
    for _ in 0..2 {
        let listed = api.listed(&one);
        let listed = listed.as_array().unwrap();
        assert!(listed.len() == 2 && listed.contains(&first) && listed.contains(&second));
    }
    assert_error(api.fetch(&first), 404, "response_not_found");

    // The largest bundle, with every byte.
    let bundle: Vec<u8> = (0..=255).cycle().take(MAX_BUNDLE).collect();
    let result = api.respond(&answer(&one, &first, &bundle));
    let expected = json!({ "request_id": first["request_id"], "responded_at": NOW });
    assert_eq!(result, (201, expected));
    assert_eq!(api.listed(&one), json!([second]));
    let expected = with(first.clone(), "responded_at", json!(NOW));
    let expected = with(expected, "bundle_hex", json!(hex(&bundle)));
    let expected = with(expected, "bundle_sha256", json!(sha256(&bundle)));
    for _ in 0..2 {
        assert_eq!(api.fetch(&first), (200, expected.clone()));
    }
}

fn diagnostics_need_the_credentials_of_the_installation<B>(api: &Api<B>)
where
    B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend,
{
    let (one, two) = (api.enrol(), api.enrol());
    let request = api.request(&one);
    let valid = answer(&one, &request, b"PRIVATE");
    let other_token = two["installation_token"].clone();
    for (field, value) in [
        ("installation_token", other_token),
        ("installation_token", json!("PRIVATE")),
        ("installation_token", json!(null)),
        ("installation_id", json!(NOBODY)),
        ("installation_id", two["installation_id"].clone()),
    ] {
        let list = api.list_at(&with(one.clone(), field, value.clone()), NOW);
        assert_error(list, 401, "unauthorized");
        // Also when something else is wrong with it.
        for answer in [valid.clone(), with(valid.clone(), "bundle_hex", json!("x"))] {
            let result = api.respond(&with(answer, field, value.clone()));
            assert!(!result.1.to_string().contains("PRIVATE"));
            assert_error(result, 401, "unauthorized");
        }
    }
    for target in [LIST, RESPOND] {
        for body in ["", "{}", "[]", "PRIVATE"] {
            assert_error(api.post(target, body), 401, "unauthorized");
        }
    }

    // Another installation with its own token learns no more than of an unknown request.
    assert_eq!(api.listed(&two), json!([]));
    let unknown = json!({ "request_id": NOBODY });
    let foreign = api.respond(&answer(&two, &request, b"x"));
    assert_eq!(foreign, api.respond(&answer(&two, &unknown, b"x")));
    assert_error(foreign, 404, "request_not_found");
    assert_error(api.fetch(&unknown), 404, "request_not_found");

    // None of that used up the request or the nonce.
    assert_eq!(api.listed(&one), json!([request]));
    assert_eq!(api.respond(&valid).0, 201);
    assert_error(
        api.respond(&answer(&two, &request, b"x")),
        404,
        "request_not_found",
    );

    let id = one["installation_id"].as_str().unwrap();
    let revoke = format!("/v1/admin/installations/{id}/revoke");
    assert_eq!(api.admin(&revoke, "").0, 200);
    assert_error(api.list_at(&one, NOW), 403, "revoked");
    let result = api.respond(&answer(&one, &request, b"x"));
    assert_error(result, 403, "revoked");
    for id in [id, NOBODY] {
        let body = json!({ "installation_id": id }).to_string();
        let result = api.admin(DIAGNOSTICS, &body);
        assert_error(result, 404, "installation_not_found");
    }
}

fn diagnostics_are_answered_once<B>(api: &Api<B>)
where
    B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend,
{
    let one = api.enrol();
    let (first, second) = (api.request(&one), api.request(&one));
    let sent = answer(&one, &first, b"first");
    assert_eq!(api.respond(&sent).0, 201);
    let stored = api.fetch(&first);
    // The same nonce is of no use for the same request, another one, or an artifact.
    assert_error(api.respond(&sent), 409, "replayed");
    let moved = with(sent.clone(), "request_id", second["request_id"].clone());
    assert_error(api.respond(&moved), 409, "replayed");
    let artifact = submission(&one, &artifact(1, UNVERIFIED));
    let artifact = with(artifact, "nonce", sent["nonce"].clone());
    assert_error(api.submit(&artifact), 409, "replayed");
    // A new nonce does not make a second answer possible.
    let again = api.respond(&answer(&one, &first, b"again"));
    assert_error(again, 409, "already_responded");
    assert_eq!(api.fetch(&first), stored);
    assert_eq!(api.listed(&one), json!([second]));

    for timestamp in [NOW - 301, NOW + 301] {
        let result = api.respond(&answer_at(&one, &second, b"x", timestamp));
        assert_error(result, 400, "timestamp_out_of_window");
    }
    assert_eq!(api.respond(&answer(&one, &second, b"x")).0, 201);
}

fn diagnostics_expire<B>(api: &Api<B>)
where
    B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend,
{
    let one = api.enrol();
    let new = json!({ "installation_id": one["installation_id"] });
    for ttl in [0, 901] {
        let body = with(new.clone(), "ttl_seconds", json!(ttl)).to_string();
        assert_error(api.admin(DIAGNOSTICS, &body), 400, "invalid_ttl");
    }
    let (late, in_time) = (api.request(&one), api.request(&one));
    let end = NOW + 900;
    let (_, listed) = api.list_at(&one, end - 1);
    assert_eq!(listed["requests"].as_array().unwrap().len(), 2);
    let result = api.respond_at(&answer_at(&one, &in_time, b"x", end - 1), end - 1);
    assert_eq!(result.0, 201);

    assert_eq!(api.list_at(&one, end), (200, json!({ "requests": [] })));
    let result = api.respond_at(&answer_at(&one, &late, b"x", end), end);
    assert_error(result, 410, "expired");
    assert_error(api.fetch_at(&late, end), 410, "expired");
    assert_eq!(api.fetch_at(&in_time, end).0, 200);
    let deleted = api.fetch_at(&in_time, end + 7 * 86_400);
    assert_error(deleted, 404, "request_not_found");
}

fn diagnostics_are_checked_for_size_and_hash<B>(api: &Api<B>)
where
    B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend,
{
    let one = api.enrol();
    let request = api.request(&one);
    for size in [0, MAX_BUNDLE + 1] {
        let result = api.respond(&answer(&one, &request, &vec![7; size]));
        assert_error(result, 422, "invalid_size");
    }
    let valid = || answer(&one, &request, b"PRIVATE");
    let result = api.respond(&with(valid(), "bundle_sha256", json!(sha256(b"x"))));
    assert_error(result, 422, "hash_mismatch");
    for (field, value) in [
        ("bundle_hex", json!("abc")),
        ("bundle_hex", json!("AB")),
        ("bundle_hex", json!("PRIVATE!")),
        ("bundle_hex", json!("\u{e9}")),
        ("bundle_hex", json!([1, 2])),
        ("bundle_sha256", json!("PRIVATE")),
        ("bundle_sha256", json!(sha256(b"PRIVATE").to_uppercase())),
        ("nonce", json!("PRIVATE")),
        ("timestamp", json!("PRIVATE")),
        ("request_id", json!("PRIVATE")),
        ("PRIVATE", json!(1)),
    ] {
        let result = api.respond(&with(valid(), field, value));
        assert!(!result.1.to_string().contains("PRIVATE"), "{}", result.1);
        assert_error(result, 400, "invalid_request");
    }
    // None of them used the request up.
    assert_eq!(api.listed(&one), json!([request]));
    assert_eq!(api.respond(&valid()).0, 201);
}

fn diagnostics_requests_have_exactly_the_expected_fields<B>(api: &Api<B>)
where
    B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend,
{
    let one = api.enrol();
    let new = json!({ "installation_id": one["installation_id"] });
    for (field, value) in [
        ("installation_id", json!("PRIVATE")),
        ("installation_id", json!(null)),
        ("run_hash", json!("PRIVATE")),
        ("run_hash", json!("AB".repeat(32))),
        ("run_hash", json!("ab".repeat(31))),
        ("ttl_seconds", json!(-1)),
        ("ttl_seconds", json!("60")),
        // There is nothing to ask for but a bundle.
        ("command", json!("PRIVATE")),
        ("path", json!("PRIVATE")),
    ] {
        let result = api.admin(DIAGNOSTICS, &with(new.clone(), field, value).to_string());
        assert!(!result.1.to_string().contains("PRIVATE"), "{}", result.1);
        assert_error(result, 400, "invalid_request");
    }
    let nonce = with(one.clone(), "nonce", json!("0".repeat(32)));
    assert_error(api.list_at(&nonce, NOW), 400, "invalid_request");
    let query = format!("{LIST}?x=1");
    assert_error(api.post(&query, &one.to_string()), 400, "invalid_request");
    let malformed = json!({ "request_id": NOBODY.replace('-', "") });
    assert_error(api.fetch(&malformed), 400, "invalid_request");
    assert_eq!(api.listed(&one), json!([]));
}

#[test]
fn diagnostics_routes_are_only_on_their_listener() {
    let api = Api::new();
    let one = api.enrol();
    let request = api.request(&one);
    assert_eq!(api.respond(&answer(&one, &request, b"PRIVATE")).0, 201);
    let fetch = format!("{DIAGNOSTICS}/{}", request["request_id"].as_str().unwrap());
    let new = json!({ "installation_id": one["installation_id"] }).to_string();
    // Not even with valid credentials or the right id.
    for method in ["GET", "POST", "PUT", "DELETE", "OPTIONS"] {
        for target in [DIAGNOSTICS, &fetch] {
            for body in [&new, &one.to_string()] {
                let body = body.as_bytes();
                let response = api.send(Listener::Public, method, target, JSON, body);
                assert_error(parsed(&response), 404, "not_found");
            }
        }
        for target in [LIST, RESPOND] {
            let body = one.to_string();
            let response = api.send(Listener::Admin, method, target, JSON, body.as_bytes());
            assert_error(parsed(&response), 404, "not_found");
        }
    }
    assert_eq!(api.listed(&one), json!([]));
    for (listener, method, target) in [
        (Listener::Admin, "POST", fetch.as_str()),
        (Listener::Public, "GET", LIST),
        (Listener::Public, "GET", RESPOND),
    ] {
        let response = api.send(listener, method, target, JSON, b"");
        assert_error(parsed(&response), 405, "method_not_allowed");
    }
    let response = api.send(
        Listener::Public,
        "POST",
        LIST,
        None,
        one.to_string().as_bytes(),
    );
    assert_error(parsed(&response), 415, "unsupported_media_type");
}

#[test]
fn answers_count_for_the_limits_but_listing_does_not() {
    let limits = Limits {
        per_minute: 1,
        per_day: 1000,
    };
    let api = Api(service(limits));
    let one = api.enrol();
    let (first, second) = (api.request(&one), api.request(&one));
    for _ in 0..3 {
        api.listed(&one);
    }
    assert_eq!(api.respond(&answer(&one, &first, b"x")).0, 201);
    let limited = api.respond(&answer(&one, &second, b"x"));
    assert_error(limited, 429, "rate_limited");
    assert_eq!(api.listed(&one), json!([second]));
}

/// One request from an administrator to its bundle. Returns what must not be logged.
fn diagnostics_smoke(public: SocketAddr, admin: SocketAddr) -> Vec<String> {
    let enrol = || http(public, "POST", "/v1/installations", "").1;
    let (one, two) = (enrol(), enrol());
    let run_hash = "0f".repeat(32);
    let new = json!({ "installation_id": one["installation_id"], "run_hash": run_hash });
    let new = new.to_string();
    assert_eq!(http(public, "POST", DIAGNOSTICS, &new).0, 404);
    let (status, request) = http(admin, "POST", DIAGNOSTICS, &new);
    assert_eq!(status, 201, "{request}");
    let id = request["request_id"].as_str().unwrap();
    let fetch = format!("{DIAGNOSTICS}/{id}");
    assert_error(http(admin, "GET", &fetch, ""), 404, "response_not_found");

    let list = |who: &Value| http(public, "POST", LIST, &who.to_string());
    assert_eq!(list(&one), (200, json!({ "requests": [request] })));
    assert_eq!(list(&two), (200, json!({ "requests": [] })));
    let wrong = with(one.clone(), "installation_token", json!("not-a-token"));
    assert_error(list(&wrong), 401, "unauthorized");

    // The largest bundle fits in a body.
    let bundle = b"C:\\PRIVATE\\".repeat(MAX_BUNDLE / 11);
    let bundle = [bundle, vec![0; MAX_BUNDLE % 11]].concat();
    let respond = |answer: &Value| http(public, "POST", RESPOND, &answer.to_string());
    let larger = [&bundle[..], b"x"].concat();
    let larger = answer_at(&one, &request, &larger, unix_now());
    assert_error(respond(&larger), 422, "invalid_size");
    let padded = " ".repeat(MAX_RESPOND_BODY + 1);
    let result = http(public, "POST", RESPOND, &padded);
    assert_error(result, 413, "body_too_large");
    // No other route takes a body of that size.
    let full = answer_at(&one, &request, &bundle, unix_now()).to_string();
    for target in ["/v1/artifacts", LIST, PRESENCE, "/v1/installations"] {
        let result = http(public, "POST", target, &full);
        assert_error(result, 413, "body_too_large");
    }
    let foreign = answer_at(&two, &request, &bundle, unix_now());
    assert_error(respond(&foreign), 404, "request_not_found");
    let mismatch = answer_at(&one, &request, &bundle, unix_now());
    let mismatch = with(mismatch, "bundle_sha256", json!(sha256(b"x")));
    assert_error(respond(&mismatch), 422, "hash_mismatch");
    let sent = answer_at(&one, &request, &bundle, unix_now());
    assert_eq!(respond(&sent).0, 201);
    assert_error(respond(&sent), 409, "replayed");
    let again = answer_at(&one, &request, &bundle, unix_now());
    assert_error(respond(&again), 409, "already_responded");
    assert_eq!(list(&one), (200, json!({ "requests": [] })));

    assert_error(http(public, "GET", &fetch, ""), 404, "not_found");
    let (status, fetched) = http(admin, "GET", &fetch, "");
    assert_eq!(status, 200);
    assert_eq!(fetched["bundle_hex"], json!(hex(&bundle)));
    assert_eq!(fetched["bundle_sha256"], json!(sha256(&bundle)));
    let text = |value: &Value| value.as_str().unwrap().to_string();
    vec![
        text(&one["installation_id"]),
        text(&one["installation_token"]),
        text(&two["installation_token"]),
        text(&sent["nonce"]),
        id.to_string(),
        run_hash,
        sha256(&bundle),
        hex(b"PRIVATE"),
        "PRIVATE".into(),
    ]
}

const PRESENCE: &str = "/v1/presence";
const ACTIVE: &str = "/v1/admin/presence";

/// A change of presence with a nonce that no other has.
fn presence_at(enrolment: &Value, run_hash: &str, active: bool, now: i64) -> Value {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    json!({
        "installation_id": enrolment["installation_id"],
        "installation_token": enrolment["installation_token"],
        "nonce": format!("e{:031x}", NEXT.fetch_add(1, Ordering::Relaxed)),
        "timestamp": now,
        "run_hash": run_hash,
        "active": active,
    })
}

impl<B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend> Api<B> {
    fn set_presence(&self, presence: &Value) -> (u16, Value) {
        let now = presence["timestamp"].as_i64().unwrap_or(NOW);
        let body = presence.to_string();
        let public = Listener::Public;
        parsed(&self.send_at(public, "POST", PRESENCE, JSON, body.as_bytes(), now))
    }

    fn active_at(&self, now: i64) -> (u16, Value) {
        parsed(&self.send_at(Listener::Admin, "GET", ACTIVE, None, b"", now))
    }
}

fn presence_goes_from_a_run_to_an_administrator<B>(api: &Api<B>)
where
    B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend,
{
    let (one, run, next) = (api.enrol(), "0f".repeat(32), "1e".repeat(32));
    let set = |run: &str, active, now| api.set_presence(&presence_at(&one, run, active, now));
    let runs = |run: &str, seen: i64| {
        let id = &one["installation_id"];
        let run = json!({ "installation_id": id, "run_hash": run, "last_seen": seen });
        (200, json!({ "runs": [run] }))
    };
    let none = (200, json!({ "runs": [] }));
    let changed = |run: &str, active: bool| (200, json!({ "run_hash": run, "active": active }));
    assert_eq!(api.active_at(NOW), none);
    assert_error(set(&run, false, NOW), 409, "run_not_current");
    assert_eq!(set(&run, true, NOW), changed(&run, true));
    assert_eq!(api.active_at(NOW + 89), runs(&run, NOW));
    assert_eq!(api.active_at(NOW + 90), none);
    assert_eq!(set(&next, true, NOW + 100), changed(&next, true));
    assert_error(set(&run, false, NOW + 101), 409, "run_not_current");
    assert_eq!(api.active_at(NOW + 101), runs(&next, NOW + 100));
    for _ in 0..2 {
        assert_eq!(set(&next, false, NOW + 102), changed(&next, false));
    }
    assert_eq!(api.active_at(NOW + 102), none);
    // A run that is resumed is active again, and can end again.
    assert_eq!(set(&next, true, NOW + 103), changed(&next, true));
    assert_eq!(api.active_at(NOW + 103), runs(&next, NOW + 103));
    assert_error(set(&run, false, NOW + 104), 409, "run_not_current");
    assert_eq!(set(&next, false, NOW + 104), changed(&next, false));
    assert_eq!(api.active_at(NOW + 104), none);
}

fn presence_is_admitted_like_a_submission<B>(api: &Api<B>)
where
    B: ArtifactBackend + InstallationBackend + DiagnosticsBackend + PresenceBackend,
{
    let (one, run) = (api.enrol(), "0f".repeat(32));
    let valid = || presence_at(&one, &run, true, NOW);
    let wrong = with(valid(), "installation_token", json!("PRIVATE"));
    assert_error(api.set_presence(&wrong), 401, "unauthorized");
    for (field, value) in [
        ("nonce", json!("PRIVATE")),
        ("timestamp", json!("PRIVATE")),
        ("run_hash", json!("PRIVATE")),
        ("run_hash", json!("AB".repeat(32))),
        ("active", json!(1)),
        ("PRIVATE", json!(1)),
    ] {
        let result = api.set_presence(&with(valid(), field, value));
        assert!(!result.1.to_string().contains("PRIVATE"), "{}", result.1);
        assert_error(result, 400, "invalid_request");
    }
    let old = presence_at(&one, &run, true, NOW - 301).to_string();
    assert_error(api.post(PRESENCE, &old), 400, "timestamp_out_of_window");
    assert_eq!(api.active_at(NOW), (200, json!({ "runs": [] })));

    let sent = valid();
    assert_eq!(api.set_presence(&sent).0, 200);
    assert_error(api.set_presence(&sent), 409, "replayed");
    let id = one["installation_id"].as_str().unwrap();
    let revoke = format!("/v1/admin/installations/{id}/revoke");
    assert_eq!(api.admin(&revoke, "").0, 200);
    assert_error(api.set_presence(&valid()), 403, "revoked");
    assert_eq!(api.active_at(NOW), (200, json!({ "runs": [] })));
}

#[test]
fn presence_routes_are_only_on_their_listener() {
    let api = Api::new();
    let body = presence_at(&api.enrol(), &"0f".repeat(32), true, NOW).to_string();
    for method in ["GET", "POST", "PUT", "DELETE", "OPTIONS"] {
        for (listener, target) in [(Listener::Public, ACTIVE), (Listener::Admin, PRESENCE)] {
            let response = api.send(listener, method, target, JSON, body.as_bytes());
            assert_error(parsed(&response), 404, "not_found");
        }
    }
    for (listener, method, target) in [
        (Listener::Public, "GET", PRESENCE),
        (Listener::Admin, "POST", ACTIVE),
    ] {
        let response = api.send(listener, method, target, JSON, b"");
        assert_error(parsed(&response), 405, "method_not_allowed");
    }
    let response = api.send(Listener::Public, "POST", PRESENCE, None, body.as_bytes());
    assert_error(parsed(&response), 415, "unsupported_media_type");
    assert_eq!(api.active_at(NOW), (200, json!({ "runs": [] })));
}

#[test]
fn presence_without_its_storage_is_unavailable() {
    let backend = Unpublishing {
        fails: true.into(),
        ..Unpublishing::default()
    };
    let api = Api(service_on(backend, MANY));
    let presence = presence_at(&api.enrol(), &"0f".repeat(32), true, NOW);
    for result in [api.set_presence(&presence), api.active_at(NOW)] {
        assert!(!result.1.to_string().contains("PRIVATE"));
        assert_error(result, 503, "unavailable");
    }
}

/// Sends the text of a request and returns the status and the whole response.
fn exchange(address: SocketAddr, request: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(address).unwrap();
    let timeout = Some(Duration::from_secs(20));
    stream.set_read_timeout(timeout).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    (response[9..12].parse().unwrap(), response)
}

fn http(address: SocketAddr, method: &str, target: &str, body: &str) -> (u16, Value) {
    let length = body.len();
    let (status, response) = exchange(
        address,
        &format!(
            "{method} {target} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {length}\r\n\r\n{body}"
        ),
    );
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let headers = head.to_lowercase();
    assert!(headers.contains("content-type: application/json"), "{head}");
    let body = if headers.contains("transfer-encoding: chunked") {
        unchunked(body)
    } else {
        body.into()
    };
    (status, serde_json::from_str(&body).unwrap())
}

/// A body that was sent in chunks, as large ones are.
fn unchunked(mut body: &str) -> String {
    let mut whole = String::new();
    loop {
        let (size, rest) = body.split_once("\r\n").unwrap();
        let (chunk, rest) = rest.split_at(usize::from_str_radix(size, 16).unwrap());
        body = rest.strip_prefix("\r\n").unwrap();
        if chunk.is_empty() {
            return whole;
        }
        whole += chunk;
    }
}

fn unix_now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since.as_secs() as i64
}

/// What `deploy/restmemory/smoke.sh` expects, and one artifact from enrolment to a snapshot.
fn smoke(public: SocketAddr, admin: SocketAddr) -> Value {
    for address in [public, admin] {
        assert_eq!(http(address, "GET", "/healthz", "").0, 200);
    }
    assert_eq!(http(public, "POST", "/v1/artifacts", "{}").0, 401);
    let bearer = "POST /v1/artifacts HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
                  Authorization: Bearer not-a-token\r\nContent-Type: application/json\r\n\
                  Content-Length: 2\r\n\r\n{}";
    assert_eq!(exchange(public, bearer).0, 401);
    let large = "x".repeat(90_000);
    assert_eq!(http(public, "POST", "/v1/artifacts", &large).0, 413);
    let chunked = format!(
        "POST /v1/artifacts HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
         Transfer-Encoding: chunked\r\n\r\n{:x}\r\n{large}\r\n0\r\n\r\n",
        large.len()
    );
    assert_eq!(exchange(public, &chunked).0, 413);
    for target in [
        "/",
        "/admin",
        "/v1/admin",
        "/v1/admin/pause",
        "/v1/x/%2e%2e/admin/pause",
        "/metrics",
    ] {
        assert_eq!(http(public, "POST", target, "{}").0, 404, "{target}");
    }

    let (status, one) = http(public, "POST", "/v1/installations", "");
    assert_eq!(status, 201);
    let first = submission_at(&one, &artifact(1, UNVERIFIED), unix_now()).to_string();
    let stored = http(public, "POST", "/v1/artifacts", &first);
    let (status, latest) = http(public, "GET", "/v1/snapshots/latest", "");
    assert_eq!(status, 200);
    let latest = signed(&latest).verify(&signer().public_key()).unwrap();
    assert_eq!(latest.artifacts, [hash_of(&stored)]);
    assert_eq!(http(public, "POST", "/v1/artifacts", &first).0, 409);
    let (status, published) = http(admin, "POST", "/v1/admin/publish", "");
    assert_eq!(status, 201);
    signed(&published).verify(&signer().public_key()).unwrap();
    assert_eq!(
        http(public, "GET", "/v1/snapshots/latest", ""),
        (200, published)
    );
    one
}

#[test]
fn both_listeners_answer_over_http() {
    let listen = || tiny_http::Server::http("127.0.0.1:0").unwrap();
    let (public, admin) = (listen(), listen());
    let address = |server: &tiny_http::Server| server.server_addr().to_ip().unwrap();
    let addresses = (address(&public), address(&admin));
    std::thread::spawn(|| serve(service(MANY), public, admin));
    smoke(addresses.0, addresses.1);
    diagnostics_smoke(addresses.0, addresses.1);
}

const PROGRAM: &str = env!("CARGO_BIN_EXE_makingrest-restmemory-server");
const TOKEN_KEY: &str = "0909090909090909090909090909090909090909090909090909090909090909";
const SEED: &str = "0707070707070707070707070707070707070707070707070707070707070707";

/// The program with only these variables of its own.
fn program(command: &str, variables: &[(&str, &str)]) -> Command {
    let mut program = Command::new(PROGRAM);
    program.arg(command);
    for name in [
        "DATABASE_URL",
        "TOKEN_HASH_KEY",
        "MASTER_SIGNING_KEY",
        "ADMIN_PASSWORD",
        "PUBLIC_BIND",
        "ADMIN_BIND",
        "MAX_BODY_BYTES",
    ] {
        program.env_remove(format!("RESTMEMORY_{name}"));
    }
    for (name, value) in variables {
        program.env(format!("RESTMEMORY_{name}"), value);
    }
    program
}

fn text(output: &Output) -> String {
    let all = [&output.stdout[..], &output.stderr[..]].concat();
    String::from_utf8(all).unwrap()
}

#[track_caller]
fn assert_fails(mut program: Command, reason: &str) {
    let output = program.output().unwrap();
    let text = text(&output);
    assert!(!output.status.success() && text.contains(reason), "{text}");
    assert!(
        !text.contains("PRIVATE") && !text.contains("0909"),
        "{text}"
    );
}

#[test]
fn the_program_refuses_a_bad_configuration_without_repeating_it() {
    // Nothing listens on this port, so a good configuration would fail with another reason.
    let good = [
        ("DATABASE_URL", "postgres://PRIVATE:PRIVATE@127.0.0.1:1/x"),
        ("TOKEN_HASH_KEY", TOKEN_KEY),
        ("MASTER_SIGNING_KEY", SEED),
        ("PUBLIC_BIND", "127.0.0.1:0"),
        ("ADMIN_BIND", "127.0.0.1:0"),
    ];
    assert_fails(program("serve", &good), "the database cannot be used");
    for name in ["DATABASE_URL", "TOKEN_HASH_KEY", "MASTER_SIGNING_KEY"] {
        let others: Vec<_> = good.into_iter().filter(|(n, _)| *n != name).collect();
        assert_fails(
            program("serve", &others),
            &format!("RESTMEMORY_{name} is not set"),
        );
    }
    for (name, value) in [
        ("DATABASE_URL", "PRIVATE"),
        ("TOKEN_HASH_KEY", "PRIVATE"),
        ("MASTER_SIGNING_KEY", "PRIVATE"),
        ("PUBLIC_BIND", "PRIVATE"),
        ("ADMIN_BIND", "PRIVATE:1"),
        ("MAX_BODY_BYTES", "PRIVATE"),
        ("MAX_BODY_BYTES", "0"),
    ] {
        let bad: Vec<_> = good.into_iter().chain([(name, value)]).collect();
        assert_fails(program("serve", &bad), &format!("RESTMEMORY_{name} is not"));
    }
    let same = [
        ("PUBLIC_BIND", "127.0.0.1:9"),
        ("ADMIN_BIND", "127.0.0.1:9"),
    ];
    let same: Vec<_> = good.into_iter().chain(same).collect();
    assert_fails(program("serve", &same), "are the same");
    assert_fails(
        program("migrate", &[]),
        "RESTMEMORY_DATABASE_URL is not set",
    );
    assert_fails(
        program("healthcheck", &[("PUBLIC_BIND", "127.0.0.1:1")]),
        "no answer",
    );
    assert_fails(program("PRIVATE", &[]), "usage:");
}

/// Ends the program also when the test fails.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn the_program_serves_a_migrated_database_and_logs_nothing_private() {
    let database = database!(
        empty,
        "the_program_serves_a_migrated_database_and_logs_nothing_private"
    );
    let url = database.url();
    let variables = [
        ("DATABASE_URL", &*url),
        ("TOKEN_HASH_KEY", TOKEN_KEY),
        ("MASTER_SIGNING_KEY", SEED),
        ("PUBLIC_BIND", "0.0.0.0:0"),
        ("ADMIN_BIND", "127.0.0.1:0"),
    ];
    // It does not migrate on its own.
    assert_fails(program("serve", &variables), "was not migrated");
    for _ in 0..2 {
        let output = program("migrate", &variables[..1]).output().unwrap();
        assert!(output.status.success(), "{}", text(&output));
    }

    let mut serving = program("serve", &variables);
    serving.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut running = Running(serving.spawn().unwrap());
    let mut stdout = BufReader::new(running.0.stdout.take().unwrap());
    let mut log = String::new();
    for _ in 0..3 {
        stdout.read_line(&mut log).unwrap();
    }
    let port = |name: &str| -> u16 {
        let line = log.lines().find(|line| line.starts_with(name));
        let line = line.unwrap_or_else(|| panic!("{log}"));
        line.rsplit(':').next().unwrap().parse().unwrap()
    };
    let local = |port| SocketAddr::from(([127, 0, 0, 1], port));
    let (public, admin) = (local(port("public")), local(port("admin")));
    let one = smoke(public, admin);
    let diagnostics = diagnostics_smoke(public, admin);

    let bind = format!("0.0.0.0:{}", public.port());
    let healthcheck = || program("healthcheck", &[("PUBLIC_BIND", &bind)]);
    let output = healthcheck().output().unwrap();
    assert!(output.status.success(), "{}", text(&output));

    // Without its database it is not healthy, and says no more than that.
    database
        .connect()
        .batch_execute("ALTER TABLE restmemory_control RENAME TO gone")
        .unwrap();
    assert_fails(healthcheck(), "not healthy");
    assert_eq!(http(public, "GET", "/healthz", "").0, 503);

    running.0.kill().unwrap();
    stdout.read_to_string(&mut log).unwrap();
    let mut stderr = running.0.stderr.take().unwrap();
    stderr.read_to_string(&mut log).unwrap();
    assert!(log.contains("request failed"), "{log}");
    let id = one["installation_id"].as_str().unwrap();
    let token = one["installation_token"].as_str().unwrap();
    for private in [
        id,
        token,
        TOKEN_KEY,
        SEED,
        &url,
        "/healthz",
        "/v1",
        "not-a-token",
    ]
    .into_iter()
    .chain(diagnostics.iter().map(String::as_str))
    {
        assert!(!log.contains(private), "{log}");
    }
}
