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
const JSON: Option<&str> = Some("application/json");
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

fn service_on<B: ArtifactBackend + InstallationBackend>(backend: B, limits: Limits) -> Service<B> {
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

impl<B: ArtifactBackend + InstallationBackend> Api<B> {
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
        mut body: &[u8],
    ) -> Response {
        let request = Request {
            method,
            target,
            content_type,
            content_length: Some(body.len()),
            body: &mut body,
        };
        self.0.handle(listener, request, NOW)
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

    let camera = artifact(1, "validated");
    let (status, stored) = api.submit(&submission(&one, &camera));
    assert_eq!((status, &stored["revision"]), (201, &json!(1)));
    let hash = stored["content_hash"].as_str().unwrap();

    let (status, body) = api.get(&format!("/v1/artifacts/{hash}"));
    assert_eq!((status, &body), (200, &camera));
    assert_eq!(api.found("live_support"), [camera]);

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
    let unverified = artifact(1, "implemented_but_live_unverified");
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
        let next = submission(&one, &artifact(revision, "validated"));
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
    let first = hash_of(&api.submit(&submission(&one, &artifact(1, "validated"))));
    let latest = api.latest();
    assert_eq!((latest.snapshot_sequence, latest.created_at), (1, NOW));
    assert_eq!(
        (latest.artifacts, latest.retractions),
        (vec![first], vec![])
    );

    let second = submission(&one, &artifact(2, "validated"));
    let second_hash = hash_of(&api.submit(&second));
    assert_eq!(api.latest().artifacts, [second_hash]);

    // What stores nothing publishes nothing.
    let before = api.latest();
    assert_eq!(api.submit(&second).0, 409);
    let taken = submission(&one, &artifact(1, "validated"));
    assert_error(api.submit(&taken), 409, "conflict");
    let invalid = with(artifact(3, "validated"), "username", json!("x"));
    assert_eq!(api.submit(&submission(&one, &invalid)).0, 422);
    let wrong = submission(&one, &artifact(3, "validated"));
    let wrong = with(wrong, "installation_token", json!("x"));
    assert_eq!(api.submit(&wrong).0, 401);
    assert_eq!(api.latest(), before);

    let retraction = hash_of(&api.submit(&submission(&one, &artifact(3, "retracted"))));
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

#[test]
fn a_rollback_lasts_until_the_next_submission() {
    let api = Api::new();
    let one = api.enrol();
    let first = hash_of(&api.submit(&submission(&one, &artifact(1, "validated"))));
    let second = hash_of(&api.submit(&submission(&one, &artifact(2, "validated"))));
    assert_eq!(api.admin("/v1/admin/rollback", r#"{"target":1}"#).0, 201);
    assert_eq!(api.latest().artifacts, [first]);
    let other = with(
        artifact(1, "validated"),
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
    B: ArtifactBackend + InstallationBackend + Send + Sync,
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
                    let artifact = with(artifact(1, "validated"), "artifact_key", key);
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
        let first = submission(&one, &artifact(1, "validated"));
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
            artifact(1, "validated"),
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
    let hash = hash_of(&api.submit(&submission(&one, &artifact(1, "validated"))));
    assert_eq!(api.latest().artifacts, [hash]);
}

#[test]
fn a_submission_without_valid_credentials_only_learns_that() {
    let api = Api::new();
    let (one, two) = (api.enrol(), api.enrol());
    let valid = submission(&one, &artifact(1, "validated"));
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
    let valid = submission(&one, &artifact(1, "validated"));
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
    let first = submission(&one, &artifact(1, "validated"));
    let late = with(first.clone(), "timestamp", json!(NOW - 100_000));
    let (status, body) = api.submit(&late);
    assert_eq!(
        (status, &body["error"]),
        (400, &json!(Denied::TimestampOutOfWindow.as_str()))
    );
    assert_eq!(api.submit(&first).0, 201);
    assert_error(api.submit(&first), 409, Denied::Replayed.as_str());

    let (status, conflict) = api.submit(&submission(&one, &artifact(1, "validated")));
    assert_eq!(conflict["head"], artifact(1, "validated"));
    assert_error((status, conflict), 409, "conflict");

    let next = artifact(2, "validated");
    let mismatch = with(submission(&one, &next), "expected_revision", json!(0));
    assert_error(api.submit(&mismatch), 422, "revision_mismatch");
    let private = with(next, "username", json!("PRIVATE"));
    let (status, body) = api.submit(&submission(&one, &private));
    assert!(!body.to_string().contains("PRIVATE"), "{body}");
    assert_error((status, body), 422, "invalid_artifact");
    assert_eq!(api.found("implementation"), [artifact(1, "validated")]);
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
        api.submit(&submission(&one, &artifact(1, "validated"))).0,
        201
    );
    let limited = api.submit(&submission(&one, &artifact(2, "validated")));
    assert_error(limited, 429, Denied::RateLimited.as_str());

    let revoke = |id: &str| api.admin(&format!("/v1/admin/installations/{id}/revoke"), "");
    let id = two["installation_id"].as_str().unwrap();
    for _ in 0..2 {
        assert_eq!(revoke(id), (200, json!({ "revoked": true })));
    }
    let revoked = api.submit(&submission(&two, &artifact(2, "validated")));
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
    let result = api.submit(&submission(&one, &artifact(1, "validated")));
    assert_error(result, 503, "publishing_paused");
    assert_error(api.admin("/v1/admin/publish", ""), 503, "publishing_paused");
    assert!(api.found("implementation").is_empty());
    assert_eq!(api.get("/healthz").0, 200);
    assert_eq!(api.admin("/v1/admin/resume", "{}"), paused(false));
    assert_eq!(
        api.submit(&submission(&one, &artifact(1, "validated"))).0,
        201
    );
}

const ADMIN_ROUTES: [&str; 5] = [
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
            content_length,
            body: &mut Endless(allowed),
        };
        parsed(&api.0.handle(listener, request, NOW))
    };
    let routes = ["/v1/installations", "/v1/artifacts"].map(|route| (Listener::Public, route));
    let admin = ADMIN_ROUTES.map(|route| (Listener::Admin, route));
    for (listener, target) in routes.into_iter().chain(admin) {
        // Nothing is read when the length already says it.
        let result = send(listener, target, Some(MAX_BODY + 1), 0);
        assert_error(result, 413, "body_too_large");
        let result = send(listener, target, None, MAX_BODY + 1);
        assert_error(result, 413, "body_too_large");
    }
    let one = api.enrol();
    let mut body = submission(&one, &artifact(1, "validated")).to_string();
    body.push_str(&" ".repeat(MAX_BODY - body.len()));
    assert_error(
        api.post("/v1/artifacts", &format!("{body} ")),
        413,
        "body_too_large",
    );
    assert_eq!(api.post("/v1/artifacts", &body).0, 201);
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
    assert!(head.contains("Content-Type: application/json"), "{head}");
    (status, serde_json::from_str(body).unwrap())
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
    let first = submission_at(&one, &artifact(1, "validated"), unix_now()).to_string();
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
    ] {
        assert!(!log.contains(private), "{log}");
    }
}
