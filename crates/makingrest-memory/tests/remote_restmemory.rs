//! The RestMemory client against the routes of the real server, over real sockets.

use makingrest_bindb::BinaryDb;
use makingrest_bindb::restmemory::ArtifactEnvelope;
use makingrest_memory::{RemoteError, RemoteRestMemory, Submitted, SyncOutcome, Timeouts};
use makingrest_restmemory::server::{Listener, Request, Service};
use makingrest_restmemory::*;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LATEST: &str = "/v1/snapshots/latest";
const LIMITS: Limits = Limits {
    per_minute: 100,
    per_day: 100,
};
const TIMEOUTS: Timeouts = Timeouts {
    connect: Duration::from_secs(5),
    request: Duration::from_secs(10),
};

fn signer() -> SnapshotSigner {
    SnapshotSigner::from_seed(&[7; 32])
}

fn token_key() -> TokenHashKey {
    TokenHashKey::from_bytes(&[9; 32])
}

fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since.as_secs() as i64
}

fn client(endpoint: &str) -> RemoteRestMemory {
    RemoteRestMemory::new(endpoint, signer().public_key(), TIMEOUTS).unwrap()
}

fn keyed(key: &str, revision: u64, readiness: &str) -> ArtifactEnvelope {
    let artifact = json!({
        "schema_version": 1,
        "game_slug": "example-game",
        "binary_sha256": "a".repeat(64),
        "module_name": "game.exe",
        "arch": "x64",
        "byte_size": 4096,
        "engine": "unreal",
        "artifact_role": "camera",
        "artifact_key": key,
        "artifact_value": {"offset": revision * 16},
        "evidence_digest": format!("{revision:064x}"),
        "revision": revision,
        "supersedes": (revision > 1).then(|| revision - 1),
        "readiness": readiness,
        "valid_from": null,
        "valid_until": null,
    });
    ArtifactEnvelope::from_json(&artifact.to_string()).unwrap()
}

/// The only readiness that the public route takes.
const UNVERIFIED: &str = "implemented_but_live_unverified";

fn revision(number: u64, readiness: &str) -> ArtifactEnvelope {
    keyed("camera/view_matrix", number, readiness)
}

fn hash(artifact: &ArtifactEnvelope) -> ContentHash {
    SealedArtifact::seal(artifact.clone()).unwrap().hash()
}

fn path_of(artifact: &ArtifactEnvelope) -> String {
    format!("/v1/artifacts/{}", hash(artifact))
}

/// The response with a snapshot of any content.
fn signed(
    signer: &SnapshotSigner,
    sequence: u64,
    artifacts: &[ArtifactEnvelope],
    retractions: &[ArtifactEnvelope],
) -> String {
    let hashes = |of: &[ArtifactEnvelope]| {
        let mut hashes: Vec<_> = of.iter().map(hash).collect();
        hashes.sort();
        hashes
    };
    let manifest = SnapshotManifest {
        schema_version: 1,
        snapshot_sequence: sequence,
        created_at: 1,
        artifacts: hashes(artifacts),
        retractions: hashes(retractions),
    };
    let snapshot = signer.sign(&manifest).unwrap();
    let signature = snapshot.signature.iter().map(|b| format!("{b:02x}"));
    json!({"manifest": snapshot.manifest, "signature": signature.collect::<String>()}).to_string()
}

#[derive(Debug, Clone)]
struct Seen {
    /// Before the response was sent.
    at: Instant,
    line: String,
    headers: Vec<(String, String)>,
    body: String,
}

/// The public listener, which records requests and can give other responses than the service.
struct Server {
    http: Arc<tiny_http::Server>,
    worker: Option<JoinHandle<()>>,
    endpoint: String,
    backend: Arc<MemoryBackend>,
    memory: RestMemory<Arc<MemoryBackend>>,
    seen: Arc<Mutex<Vec<Seen>>>,
    fakes: Arc<Mutex<HashMap<String, (u16, String)>>>,
}

impl Server {
    fn new() -> Self {
        let backend = Arc::new(MemoryBackend::default());
        let service = Service::new(Arc::clone(&backend), LIMITS, token_key(), signer(), 100_000);
        let http = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let endpoint = format!("http://{}", http.server_addr().to_ip().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let fakes = Arc::new(Mutex::new(HashMap::<String, (u16, String)>::new()));
        let (server, log, other) = (Arc::clone(&http), Arc::clone(&seen), Arc::clone(&fakes));
        let worker = thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let (method, target) = (request.method().to_string(), request.url().to_string());
                let headers = request.headers().iter();
                let headers: Vec<_> = headers
                    .map(|h| {
                        let name = h.field.as_str().as_str().to_ascii_lowercase();
                        (name, h.value.to_string())
                    })
                    .collect();
                let content_type = headers.iter().find(|(name, _)| name == "content-type");
                let fake = other.lock().unwrap().get(&target).cloned();
                let (status, answer) = fake.unwrap_or_else(|| {
                    let response = service.handle(
                        Listener::Public,
                        Request {
                            method: &method,
                            target: &target,
                            content_type: content_type.map(|(_, value)| &**value),
                            cookie: None,
                            content_length: Some(body.len()),
                            body: &mut body.as_bytes(),
                        },
                        now(),
                    );
                    (response.status, response.body)
                });
                log.lock().unwrap().push(Seen {
                    at: Instant::now(),
                    line: format!("{method} {target}"),
                    headers,
                    body,
                });
                let mut response = tiny_http::Response::from_string(answer);
                if status == 302 {
                    let location = "Location: /v1/snapshots/1";
                    response.add_header(location.parse::<tiny_http::Header>().unwrap());
                }
                // The client may have left.
                let _ = request.respond(response.with_status_code(status));
            }
        });
        Self {
            http,
            worker: Some(worker),
            endpoint,
            memory: RestMemory::new(Arc::clone(&backend)),
            backend,
            seen,
            fakes,
        }
    }

    fn client(&self) -> RemoteRestMemory {
        client(&self.endpoint)
    }

    fn store(&self, artifact: &ArtifactEnvelope) {
        let expected = artifact.revision - 1;
        self.memory.submit(expected, artifact.clone()).unwrap();
    }

    fn publish(&self) {
        self.memory.publish(&signer(), 1).unwrap();
    }

    fn fake(&self, target: &str, status: u16, body: impl Into<String>) {
        let answer = (status, body.into());
        self.fakes.lock().unwrap().insert(target.into(), answer);
    }

    /// The requests since the last call.
    fn seen(&self) -> Vec<Seen> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }

    fn lines(&self) -> Vec<String> {
        self.seen().into_iter().map(|seen| seen.line).collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.http.unblock();
        let ended = self.worker.take().unwrap().join();
        if !thread::panicking() {
            ended.unwrap();
        }
    }
}

/// Everything stored in the DB for the shared memory.
fn stored(db: &BinaryDb) -> Vec<String> {
    let sql = "SELECT 'meta ' || key || value FROM meta
               UNION ALL SELECT 'artifact ' || envelope FROM shared_artifacts
               UNION ALL SELECT 'retraction ' || envelope FROM shared_retractions ORDER BY 1";
    let mut query = db.conn().prepare(sql).unwrap();
    let rows = query.query_map([], |row| row.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

/// A server and a cache that both have snapshot 1, with revision 1.
fn synced() -> (Server, BinaryDb) {
    let server = Server::new();
    server.store(&revision(1, "validated"));
    server.publish();
    let mut db = BinaryDb::open_in_memory().unwrap();
    let outcome = server.client().sync(&mut db).unwrap();
    assert_eq!(outcome, SyncOutcome::Updated { sequence: 1 });
    server.seen();
    (server, db)
}

#[track_caller]
fn fails_unchanged(client: &RemoteRestMemory, db: &mut BinaryDb) -> RemoteError {
    let before = stored(db);
    let error = client.sync(db).unwrap_err();
    assert_eq!(stored(db), before, "{error}");
    error
}

#[test]
fn a_synced_snapshot_is_used_offline_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin.db");
    let server = Server::new();
    let client = server.client();
    let mut db = BinaryDb::open(&path).unwrap();
    assert_eq!(client.sync(&mut db).unwrap(), SyncOutcome::Unchanged);
    assert_eq!(db.load_shared_snapshot().unwrap(), (0, vec![]));

    let (a, b) = (
        revision(1, "validated"),
        keyed("camera/other", 1, "validated"),
    );
    server.store(&a);
    server.store(&b);
    server.publish();
    let outcome = client.sync(&mut db).unwrap();
    assert_eq!(outcome, SyncOutcome::Updated { sequence: 1 });
    let endpoint = server.endpoint.clone();
    drop((db, client, server));

    let mut db = BinaryDb::open(&path).unwrap();
    let client = self::client(&endpoint);
    assert!(matches!(
        fails_unchanged(&client, &mut db),
        RemoteError::Network(_)
    ));
    assert_eq!(db.load_shared_snapshot().unwrap(), (1, vec![b, a]));
}

#[test]
fn an_unchanged_snapshot_requests_and_writes_nothing_more() {
    let (server, mut db) = synced();
    db.conn().execute_batch("PRAGMA query_only = ON").unwrap();
    let outcome = server.client().sync(&mut db).unwrap();
    assert_eq!(outcome, SyncOutcome::Unchanged);
    assert_eq!(server.lines(), [format!("GET {LATEST}")]);
}

#[test]
fn a_newer_snapshot_requests_only_what_is_not_cached() {
    let (server, mut db) = synced();
    let (kept, new) = (
        revision(1, "validated"),
        keyed("camera/other", 1, "validated"),
    );
    server.store(&new);
    server.publish();
    let outcome = server.client().sync(&mut db).unwrap();
    assert_eq!(outcome, SyncOutcome::Updated { sequence: 2 });
    let expected = [format!("GET {LATEST}"), format!("GET {}", path_of(&new))];
    assert_eq!(server.lines(), expected);
    assert_eq!(db.load_shared_snapshot().unwrap(), (2, vec![new, kept]));
}

#[test]
fn downloads_are_spaced_and_cached_artifacts_are_not_waited_for() {
    const PAUSE: Duration = Duration::from_millis(100);
    let server = Server::new();
    let client = server.client();
    let mut db = BinaryDb::open_in_memory().unwrap();
    // More than the burst that the server allows.
    let mut artifacts: Vec<_> = (0..25)
        .map(|i| keyed(&format!("camera/k{i}"), 1, "validated"))
        .collect();
    for artifact in &artifacts {
        server.store(artifact);
    }
    server.publish();
    client.sync(&mut db).unwrap();
    let seen = server.seen();
    assert_eq!(seen.len(), 1 + artifacts.len());
    // A request is noted before it is answered, so a slow computer only widens the gaps.
    for pair in seen[1..].windows(2) {
        let gap = pair[1].at - pair[0].at;
        assert!(gap >= PAUSE, "{gap:?}");
    }

    // One new artifact, and then none. A pause for each cached one would take this long.
    let paused = PAUSE * artifacts.len() as u32;
    let new = keyed("camera/new", 1, "validated");
    server.store(&new);
    server.publish();
    artifacts.push(new.clone());
    let latest = format!("GET {LATEST}");
    for (sequence, expected) in [
        (2, vec![latest.clone(), format!("GET {}", path_of(&new))]),
        (3, vec![latest]),
    ] {
        server.fake(LATEST, 200, signed(&signer(), sequence, &artifacts, &[]));
        let start = Instant::now();
        let outcome = client.sync(&mut db).unwrap();
        let elapsed = start.elapsed();
        assert_eq!(outcome, SyncOutcome::Updated { sequence });
        assert_eq!(server.lines(), expected);
        assert!(elapsed < paused, "{elapsed:?}");
    }
}

#[test]
fn a_replayed_older_snapshot_is_not_used() {
    let (server, mut db) = synced();
    let old = signed(&signer(), 1, &[revision(1, "validated")], &[]);
    server.store(&revision(2, "validated"));
    server.publish();
    let client = server.client();
    client.sync(&mut db).unwrap();
    server.seen();

    let before = stored(&db);
    server.fake(LATEST, 200, old);
    let older = SyncOutcome::Older {
        cached: 2,
        offered: 1,
    };
    assert_eq!(client.sync(&mut db).unwrap(), older);
    assert_eq!(stored(&db), before);
    assert_eq!(server.lines(), [format!("GET {LATEST}")]);
}

#[test]
fn a_forged_snapshot_is_refused_before_anything_is_fetched() {
    let (server, mut db) = synced();
    let next = [revision(1, "validated")];
    let stranger = signed(&SnapshotSigner::from_seed(&[8; 32]), 2, &next, &[]);
    let mut altered: Value = serde_json::from_str(&signed(&signer(), 2, &next, &[])).unwrap();
    let manifest = altered["manifest"].as_str().unwrap();
    let manifest = manifest.replace("\"snapshot_sequence\":2", "\"snapshot_sequence\":3");
    altered["manifest"] = json!(manifest);
    // It is not even JSON, but what is wrong first is the signature.
    let garbage = json!({"manifest": "private-text", "signature": "0".repeat(128)});
    for body in [stranger, altered.to_string(), garbage.to_string()] {
        server.fake(LATEST, 200, body);
        let error = fails_unchanged(&server.client(), &mut db);
        assert!(
            matches!(
                error,
                RemoteError::Invalid(Error::Snapshot(SnapshotError::InvalidSignature))
            ),
            "{error:?}"
        );
        assert_eq!(server.lines(), [format!("GET {LATEST}")]);
    }
}

#[test]
fn a_malformed_response_is_refused_without_repeating_it() {
    let (server, mut db) = synced();
    let good: Value = serde_json::from_str(&signed(&signer(), 2, &[], &[])).unwrap();
    let mut short = good.clone();
    short["signature"] = json!("private-text");
    let mut extra = good.clone();
    extra["private-text"] = json!(1);
    for body in [
        String::new(),
        "private-text".into(),
        "{}".into(),
        short.to_string(),
        extra.to_string(),
    ] {
        server.fake(LATEST, 200, body);
        let error = fails_unchanged(&server.client(), &mut db);
        assert!(matches!(error, RemoteError::MalformedResponse));
        assert!(!format!("{error} {error:?}").contains("private"));
    }
}

#[test]
fn other_statuses_are_errors_and_redirects_are_not_followed() {
    let (server, mut db) = synced();
    let private = json!({"error": "Private Text", "message": "private"}).to_string();
    let unavailable = json!({"error": "unavailable", "message": "private"}).to_string();
    for (status, body, expected) in [
        // Not the 404 of RestMemory, so it does not mean that there is no snapshot.
        (404, private.clone(), None),
        (500, private, None),
        (503, unavailable, Some("unavailable")),
        (302, String::new(), None),
    ] {
        server.fake(LATEST, status, body);
        match fails_unchanged(&server.client(), &mut db) {
            RemoteError::Refused { status: got, code } => {
                assert_eq!((got, code.as_deref()), (status, expected));
            }
            error => panic!("{error:?}"),
        }
        assert_eq!(server.lines(), [format!("GET {LATEST}")]);
    }
}

#[test]
fn an_incomplete_snapshot_is_not_stored() {
    let (server, mut db) = synced();
    let (kept, missing) = (
        revision(1, "validated"),
        keyed("camera/missing", 1, "validated"),
    );
    let gone = keyed("camera/gone", 2, "retracted");
    for (artifacts, retractions) in [
        (vec![kept.clone(), missing], vec![]),
        (vec![kept.clone()], vec![gone]),
    ] {
        let body = signed(&signer(), 2, &artifacts, &retractions);
        server.fake(LATEST, 200, body);
        let error = fails_unchanged(&server.client(), &mut db);
        assert!(
            matches!(error, RemoteError::Refused { status: 404, .. }),
            "{error:?}"
        );
    }
    // Everything arrives, but an artifact is listed as a retraction.
    server.fake(LATEST, 200, signed(&signer(), 2, &[], &[kept]));
    assert!(matches!(
        fails_unchanged(&server.client(), &mut db),
        RemoteError::Invalid(Error::Snapshot(SnapshotError::WrongList(_)))
    ));
}

#[test]
fn a_bad_artifact_is_not_stored() {
    let (server, mut db) = synced();
    let next = revision(2, "validated");
    server.store(&next);
    server.publish();
    let text = SealedArtifact::seal(next.clone()).unwrap().canonical_json();
    let mut private: Value = serde_json::from_str(&text).unwrap();
    private["game_slug"] = json!("C:\\Users\\private");
    let other = SealedArtifact::seal(revision(1, "validated")).unwrap();
    for body in [
        other.canonical_json(),
        // The right artifact, but not its canonical bytes.
        format!("{text} "),
        private.to_string(),
        "private".into(),
        "x".repeat(1_000_000),
    ] {
        server.fake(&path_of(&next), 200, body);
        let error = fails_unchanged(&server.client(), &mut db);
        assert!(
            matches!(
                error,
                RemoteError::WrongArtifact(_)
                    | RemoteError::Invalid(Error::Artifact(_))
                    | RemoteError::MalformedResponse
            ),
            "{error:?}"
        );
        assert!(!format!("{error} {error:?}").contains("rivate"), "{error}");
    }
    server.fakes.lock().unwrap().clear();
    server.client().sync(&mut db).unwrap();
    assert_eq!(db.load_shared_snapshot().unwrap(), (2, vec![next]));
}

#[test]
fn a_rollback_keeps_the_current_retraction() {
    let (server, mut db) = synced();
    let client = server.client();
    let other = keyed("camera/other", 1, "validated");
    let retraction = revision(2, "retracted");
    server.store(&other);
    server.publish();
    client.sync(&mut db).unwrap();
    server.store(&retraction);
    // Snapshot 1 has only the revision that is retracted now, and snapshot 2 has both.
    for (target, sequence, mut expected) in [
        (1, 3, vec![retraction.clone()]),
        (2, 4, vec![other, retraction]),
    ] {
        server.memory.rollback(&signer(), target, 1).unwrap();
        assert_eq!(
            client.sync(&mut db).unwrap(),
            SyncOutcome::Updated { sequence }
        );
        let (cached, mut found) = db.load_shared_snapshot().unwrap();
        found.sort_by(|a, b| a.artifact_key.cmp(&b.artifact_key));
        expected.sort_by(|a, b| a.artifact_key.cmp(&b.artifact_key));
        assert_eq!((cached, found), (sequence, expected));
    }
}

#[test]
fn a_db_that_fails_halfway_keeps_the_old_snapshot() {
    let (server, mut db) = synced();
    server.store(&revision(2, "retracted"));
    server.store(&keyed("camera/z", 1, "validated"));
    server.publish();
    let trigger = "CREATE TRIGGER fail BEFORE INSERT ON meta
                   WHEN NEW.key = 'shared_snapshot_sequence'
                   BEGIN SELECT RAISE(ABORT, 'full'); END";
    db.conn().execute_batch(trigger).unwrap();
    match fails_unchanged(&server.client(), &mut db) {
        RemoteError::Local { code, .. } => assert_eq!(code, "DbError"),
        error => panic!("{error:?}"),
    }
    db.conn().execute_batch("DROP TRIGGER fail").unwrap();
    let outcome = server.client().sync(&mut db).unwrap();
    assert_eq!(outcome, SyncOutcome::Updated { sequence: 2 });
}

#[test]
fn a_damaged_cache_is_repaired_with_the_same_snapshot() {
    let (server, mut db) = synced();
    let before = stored(&db);
    let damage = "UPDATE shared_artifacts SET envelope = '{}'";
    db.conn().execute_batch(damage).unwrap();
    let outcome = server.client().sync(&mut db).unwrap();
    assert_eq!(outcome, SyncOutcome::Updated { sequence: 1 });
    assert_eq!(stored(&db), before);
}

#[test]
fn a_connection_that_breaks_or_hangs_is_a_network_error() {
    let (_server, mut db) = synced();
    for hang in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]).unwrap();
            let start = b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n{\"manifest\"";
            stream.write_all(start).unwrap();
            if hang {
                let _ = wait.recv();
            }
        });
        let timeouts = Timeouts {
            request: Duration::from_millis(500),
            ..TIMEOUTS
        };
        let client = RemoteRestMemory::new(&endpoint, signer().public_key(), timeouts).unwrap();
        let error = fails_unchanged(&client, &mut db);
        assert!(matches!(error, RemoteError::Network(_)), "{error:?}");
        drop(done);
        worker.join().unwrap();
    }
}

#[test]
fn only_an_https_or_loopback_origin_is_an_endpoint() {
    let new = |endpoint: &str| RemoteRestMemory::new(endpoint, signer().public_key(), TIMEOUTS);
    for good in [
        "https://memory.example",
        "https://memory.example:8443/",
        "http://127.0.0.1:80",
        "http://[::1]:8080",
    ] {
        assert!(new(good).is_ok(), "{good}");
    }
    for bad in [
        "",
        "memory.example",
        "http://memory.example",
        "http://192.168.0.1",
        "http://localhost",
        "http://127.0.0.1.example",
        "http://127.0.0.1@memory.example",
        "ftp://127.0.0.1",
        "file:///C:/private",
        "https://user:secret@memory.example",
        "https://memory.example/path",
        "https://memory.example/?query",
        "https://memory.example/#fragment",
    ] {
        let error = new(bad).unwrap_err();
        assert!(matches!(error, RemoteError::InvalidEndpoint), "{bad}");
    }
}

/// The headers that say nothing about who sends them.
fn assert_plain_headers(seen: &Seen) {
    let known = [
        "host",
        "user-agent",
        "accept",
        "accept-encoding",
        "content-type",
        "content-length",
    ];
    for (name, value) in &seen.headers {
        assert!(known.contains(&name.as_str()), "{name}: {value}");
        if name == "user-agent" {
            assert!(value.starts_with("ureq/"), "{value}");
        }
    }
}

#[test]
fn enrolment_and_submission_send_only_what_the_contract_has() {
    let server = Server::new();
    let client = server.client();
    let installation = client.enrol().unwrap();
    let [enrolment] = &server.seen()[..] else {
        panic!("one request")
    };
    assert_eq!(enrolment.line, "POST /v1/installations");
    assert_eq!(enrolment.body, "{}");
    assert_plain_headers(enrolment);

    let mut nonces = HashSet::new();
    for number in 1..=3 {
        let artifact = revision(number, UNVERIFIED);
        let stored = client.submit(&installation, number - 1, &artifact).unwrap();
        let content_hash = hash(&artifact);
        let expected = Submitted {
            content_hash,
            published: true,
        };
        assert_eq!(stored, expected);
        assert!(server.memory.artifact(&content_hash).unwrap().is_some());

        let [seen] = &server.seen()[..] else {
            panic!("one request")
        };
        assert_eq!(seen.line, "POST /v1/artifacts");
        assert_plain_headers(seen);
        // The token is only in the body, so no proxy logs it.
        let token = installation.token.expose();
        assert!(!format!("{:?}", seen.headers).contains(token));
        let canonical = SealedArtifact::seal(artifact).unwrap().canonical_json();
        assert!(seen.body.contains(&canonical));
        let body: Value = serde_json::from_str(&seen.body).unwrap();
        let fields: HashSet<_> = body.as_object().unwrap().keys().map(|k| &**k).collect();
        let expected = HashSet::from([
            "installation_id",
            "installation_token",
            "nonce",
            "timestamp",
            "expected_revision",
            "artifact",
        ]);
        assert_eq!(fields, expected);
        assert_eq!(
            body["installation_id"],
            installation.installation_id.to_string()
        );
        assert_eq!(body["installation_token"], token);
        assert_eq!(body["expected_revision"], number - 1);
        assert!(body["timestamp"].as_i64().unwrap().abs_diff(now()) < 60);
        let nonce = body["nonce"].as_str().unwrap().to_string();
        assert_eq!(nonce.len(), 32);
        assert!(nonces.insert(nonce));
    }
}

#[test]
fn a_conflict_gives_the_current_revision_and_is_not_tried_again() {
    let server = Server::new();
    let client = server.client();
    let installation = client.enrol().unwrap();
    let current = revision(1, UNVERIFIED);
    server.store(&current);
    server.seen();
    match client.submit(&installation, 0, &current).unwrap_err() {
        RemoteError::Conflict { head } => assert_eq!(head.as_deref(), Some(&current)),
        error => panic!("{error:?}"),
    }
    assert_eq!(server.lines(), ["POST /v1/artifacts"]);
    let third = revision(3, UNVERIFIED);
    let error = client.submit(&installation, 2, &third).unwrap_err();
    assert!(matches!(error, RemoteError::Conflict { head: Some(_) }));
}

#[test]
fn an_artifact_that_was_stored_but_not_published_is_a_success() {
    let server = Server::new();
    let client = server.client();
    let installation = client.enrol().unwrap();
    server.seen();
    let artifact = revision(1, "validated");
    let content_hash = hash(&artifact);
    let other = hash(&keyed("camera/other", 1, "validated"));
    let answer = |hash: ContentHash, revision: u64| {
        json!({
            "error": "stored_not_published",
            "message": "the artifact was stored, but it is not in a snapshot yet",
            "content_hash": hash,
            "revision": revision,
        })
        .to_string()
    };
    for status in [503, 500] {
        server.fake("/v1/artifacts", status, answer(content_hash, 1));
        let expected = Submitted {
            content_hash,
            published: false,
        };
        assert_eq!(
            client.submit(&installation, 0, &artifact).unwrap(),
            expected
        );
        assert_eq!(server.lines(), ["POST /v1/artifacts"]);

        // It says that something else was stored, or not what.
        let incomplete = json!({"error": "stored_not_published"}).to_string();
        for body in [answer(other, 1), answer(content_hash, 2), incomplete] {
            server.fake("/v1/artifacts", status, body);
            let error = client.submit(&installation, 0, &artifact).unwrap_err();
            assert!(matches!(error, RemoteError::MalformedResponse), "{error:?}");
        }
        server.seen();

        // Other failures with these statuses stay failures.
        let failure = json!({"error": "unavailable", "message": ""}).to_string();
        server.fake("/v1/artifacts", status, failure);
        let error = client.submit(&installation, 0, &artifact).unwrap_err();
        assert!(matches!(error, RemoteError::Refused { status: got, .. } if got == status));
        server.seen();
    }
}

#[test]
fn an_invalid_artifact_is_not_sent() {
    let server = Server::new();
    let client = server.client();
    let installation = client.enrol().unwrap();
    server.seen();
    let mut artifact = revision(1, "validated");
    artifact.game_slug = "C:\\Users\\private".into();
    let error = client.submit(&installation, 0, &artifact).unwrap_err();
    assert!(matches!(error, RemoteError::Invalid(_)));
    assert!(!format!("{error} {error:?}").contains("private"));
    assert!(server.seen().is_empty());
}

#[test]
fn malformed_answers_to_enrolment_and_submission_are_refused() {
    let server = Server::new();
    let client = server.client();
    let installation = client.enrol().unwrap();
    let id = installation.installation_id.to_string();
    for body in [
        json!({"installation_id": id}),
        json!({"installation_id": "secret-id", "installation_token": "secret"}),
        json!({"installation_id": id, "installation_token": ""}),
        json!({"installation_id": id, "installation_token": "secret\n"}),
        json!({"installation_id": id, "installation_token": "secret", "more": 1}),
    ] {
        server.fake("/v1/installations", 201, body.to_string());
        let error = client.enrol().unwrap_err();
        assert!(matches!(error, RemoteError::MalformedResponse), "{body}");
        assert!(!format!("{error} {error:?}").contains("secret"));
    }
    let artifact = revision(1, "validated");
    let other = keyed("camera/other", 1, "validated");
    for (status, body) in [
        (201, json!({"content_hash": hash(&other), "revision": 1})),
        (201, json!({"content_hash": hash(&artifact), "revision": 2})),
        (409, json!({"error": "conflict", "head": other})),
    ] {
        server.fake("/v1/artifacts", status, body.to_string());
        let error = client.submit(&installation, 0, &artifact).unwrap_err();
        assert!(matches!(error, RemoteError::MalformedResponse), "{body}");
    }
}

#[test]
fn a_saved_installation_submits_after_a_restart_without_enrolling() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin.db");
    let server = Server::new();
    let mut db = BinaryDb::open(&path).unwrap();
    let client = server.client();
    assert!(client.load_installation(&db).unwrap().is_none());
    let enrolled = client.enrol().unwrap();
    client.save_installation(&mut db, &enrolled).unwrap();
    drop((db, client));
    server.seen();

    let mut db = BinaryDb::open(&path).unwrap();
    let client = server.client();
    let loaded = client.load_installation(&db).unwrap().unwrap();
    assert_eq!(loaded.installation_id, enrolled.installation_id);
    client.submit(&loaded, 0, &revision(1, UNVERIFIED)).unwrap();
    server.publish();
    client.sync(&mut db).unwrap();
    let lines = server.lines();
    assert!(!lines.iter().any(|line| line.contains("installations")));

    // A sync leaves the credentials alone, and only their own record has the token.
    let token = enrolled.token.expose();
    let loaded = client.load_installation(&db).unwrap().unwrap();
    assert_eq!(loaded.token.expose(), token);
    let with_token: Vec<_> = stored(&db)
        .into_iter()
        .filter(|row| row.contains(token))
        .collect();
    assert_eq!(with_token.len(), 1);
    assert!(with_token[0].starts_with("meta shared_installation"));
    assert!(!db.export_jsonl().unwrap().contains(token));
    assert!(!format!("{loaded:?} {client:?}").contains(token));
}

#[test]
fn a_revoked_installation_can_be_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin.db");
    let server = Server::new();
    let client = server.client();
    let mut db = BinaryDb::open(&path).unwrap();
    let first = client.enrol().unwrap();
    client.save_installation(&mut db, &first).unwrap();
    let registry = InstallationRegistry::new(Arc::clone(&server.backend), LIMITS, token_key());
    assert!(registry.revoke(first.installation_id).unwrap());

    let artifact = revision(1, UNVERIFIED);
    let error = client.submit(&first, 0, &artifact).unwrap_err();
    assert!(!format!("{error} {error:?}").contains(first.token.expose()));
    match error {
        RemoteError::Refused { status, code } => {
            assert_eq!((status, code.as_deref()), (403, Some("revoked")));
        }
        error => panic!("{error:?}"),
    }
    // It is only replaced when the caller does so.
    let kept = client.load_installation(&db).unwrap().unwrap();
    assert_eq!(kept.installation_id, first.installation_id);

    let second = client.enrol().unwrap();
    client.save_installation(&mut db, &second).unwrap();
    drop(db);
    let db = BinaryDb::open(&path).unwrap();
    let loaded = client.load_installation(&db).unwrap().unwrap();
    assert_eq!(loaded.installation_id, second.installation_id);
    client.submit(&loaded, 0, &artifact).unwrap();
    let old = first.token.expose();
    assert!(!stored(&db).iter().any(|row| row.contains(old)));
}

#[test]
fn a_saved_installation_is_only_for_its_server() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let here = client("https://memory.example");
    let installation = Enrolment {
        installation_id: Uuid::from_u128(1),
        token: InstallationToken::new("secret"),
    };
    here.save_installation(&mut db, &installation).unwrap();
    let same = client("https://memory.example/");
    assert!(same.load_installation(&db).unwrap().is_some());
    let other = client("https://other.example");
    assert!(other.load_installation(&db).unwrap().is_none());
}

#[test]
fn a_damaged_installation_is_an_error_without_its_token() {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let client = client("https://memory.example");
    for text in [
        "secret".to_string(),
        json!({"endpoint": "https://memory.example", "installation_id": "secret",
               "installation_token": "secret"})
        .to_string(),
    ] {
        db.set_shared_installation(&text).unwrap();
        let error = client.load_installation(&db).unwrap_err();
        assert!(!format!("{error} {error:?}").contains("secret"));
        match error {
            RemoteError::Local { code, .. } => assert_eq!(code, "SharedInstallationCorrupt"),
            error => panic!("{error:?}"),
        }
    }
}

const LIST: &str = "/v1/diagnostics/list";
const RESPOND: &str = "/v1/diagnostics/respond";

/// A DB with a new installation of the server.
fn enrolled(server: &Server) -> (BinaryDb, Enrolment) {
    let mut db = BinaryDb::open_in_memory().unwrap();
    let client = server.client();
    let installation = client.enrol().unwrap();
    client.save_installation(&mut db, &installation).unwrap();
    server.seen();
    (db, installation)
}

fn mailbox(server: &Server) -> DiagnosticsMailbox<Arc<MemoryBackend>> {
    DiagnosticsMailbox::new(Arc::clone(&server.backend))
}

#[track_caller]
fn assert_refused(error: &RemoteError, expected: (u16, Option<&str>)) {
    match error {
        RemoteError::Refused { status, code } => {
            assert_eq!((*status, code.as_deref()), expected);
        }
        error => panic!("{error:?}"),
    }
}

fn fields(body: &Value) -> HashSet<&str> {
    body.as_object().unwrap().keys().map(|k| &**k).collect()
}

#[test]
fn diagnostics_are_listed_and_answered_with_the_saved_installation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bin.db");
    let server = Server::new();
    let client = server.client();
    let mut db = BinaryDb::open(&path).unwrap();
    let installation = client.enrol().unwrap();
    client.save_installation(&mut db, &installation).unwrap();
    drop(db);
    server.seen();
    let db = BinaryDb::open(&path).unwrap();
    assert_eq!(client.pending_diagnostics(&db).unwrap(), []);

    let mailbox = mailbox(&server);
    let id = installation.installation_id;
    let first = mailbox.create(id, Some([0xab; 32]), 60, now() - 1).unwrap();
    let second = mailbox.create(id, None, 900, now()).unwrap();
    let pending = client.pending_diagnostics(&db).unwrap();
    assert_eq!(pending, [first.clone(), second.clone()]);
    assert_eq!(server.lines(), vec![format!("POST {LIST}"); 2]);

    // Every byte is stored as it was sent.
    let bundle: Vec<u8> = (0..=255).cycle().take(32 * 1024).collect();
    let responded_at = client
        .respond_diagnostics(&db, first.request_id, &bundle)
        .unwrap();
    assert_eq!(server.lines(), [format!("POST {RESPOND}")]);
    let stored = mailbox.fetch(first.request_id, now()).unwrap();
    assert_eq!(stored.responded_at, responded_at);
    assert_eq!(stored.bundle.bytes(), bundle);
    assert_eq!(client.pending_diagnostics(&db).unwrap(), [second]);
}

#[test]
fn diagnostics_send_only_what_the_contract_has() {
    let server = Server::new();
    let (db, installation) = enrolled(&server);
    let id = installation.installation_id;
    let request = mailbox(&server).create(id, None, 60, now()).unwrap();
    let client = server.client();
    client.pending_diagnostics(&db).unwrap();
    client
        .respond_diagnostics(&db, request.request_id, b"abc")
        .unwrap();
    let [list, respond] = &server.seen()[..] else {
        panic!("two requests")
    };
    let token = installation.token.expose();
    for seen in [list, respond] {
        assert_plain_headers(seen);
        assert!(!format!("{} {:?}", seen.line, seen.headers).contains(token));
    }
    let credentials = json!({"installation_id": id.to_string(), "installation_token": token});
    assert_eq!(
        serde_json::from_str::<Value>(&list.body).unwrap(),
        credentials
    );
    let body: Value = serde_json::from_str(&respond.body).unwrap();
    let expected = HashSet::from([
        "installation_id",
        "installation_token",
        "nonce",
        "timestamp",
        "request_id",
        "bundle_hex",
        "bundle_sha256",
    ]);
    assert_eq!(fields(&body), expected);
    assert_eq!(body["installation_id"], credentials["installation_id"]);
    assert_eq!(body["installation_token"], token);
    assert_eq!(body["request_id"], request.request_id.to_string());
    assert_eq!(body["bundle_hex"], "616263");
    let sha256 = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert_eq!(body["bundle_sha256"], sha256);
    assert_eq!(body["nonce"].as_str().unwrap().len(), 32);
    assert!(body["timestamp"].as_i64().unwrap().abs_diff(now()) < 60);
}

#[test]
fn diagnostics_without_a_saved_installation_send_nothing() {
    let server = Server::new();
    let client = server.client();
    let mut elsewhere = BinaryDb::open_in_memory().unwrap();
    let installation = Enrolment {
        installation_id: Uuid::from_u128(1),
        token: InstallationToken::new("secret"),
    };
    self::client("https://memory.example")
        .save_installation(&mut elsewhere, &installation)
        .unwrap();
    for db in [BinaryDb::open_in_memory().unwrap(), elsewhere] {
        let error = client.pending_diagnostics(&db).unwrap_err();
        assert!(matches!(error, RemoteError::NotEnrolled), "{error:?}");
        let error = client.respond_diagnostics(&db, Uuid::from_u128(2), b"x");
        assert!(matches!(error, Err(RemoteError::NotEnrolled)), "{error:?}");
    }
    assert!(server.seen().is_empty());
}

#[test]
fn diagnostics_are_only_for_the_right_installation() {
    let server = Server::new();
    let client = server.client();
    let (mut db, installation) = enrolled(&server);
    let (other, _) = enrolled(&server);
    let mailbox = mailbox(&server);
    let id = installation.installation_id;
    let request = mailbox.create(id, None, 60, now()).unwrap();

    assert_eq!(client.pending_diagnostics(&other).unwrap(), []);
    let respond = |db: &BinaryDb| {
        client
            .respond_diagnostics(db, request.request_id, b"private")
            .unwrap_err()
    };
    assert_refused(&respond(&other), (404, Some("request_not_found")));

    let wrong = Enrolment {
        installation_id: id,
        token: InstallationToken::new("secret"),
    };
    client.save_installation(&mut db, &wrong).unwrap();
    for error in [client.pending_diagnostics(&db).unwrap_err(), respond(&db)] {
        assert_refused(&error, (401, Some("unauthorized")));
        let text = format!("{error} {error:?}");
        assert!(!text.contains("secret") && !text.contains("private"));
    }

    client.save_installation(&mut db, &installation).unwrap();
    let pending = client.pending_diagnostics(&db).unwrap();
    assert_eq!(pending, std::slice::from_ref(&request));
    let registry = InstallationRegistry::new(Arc::clone(&server.backend), LIMITS, token_key());
    assert!(registry.revoke(id).unwrap());
    for error in [client.pending_diagnostics(&db).unwrap_err(), respond(&db)] {
        assert_refused(&error, (403, Some("revoked")));
    }
    // None of that enrolled again.
    let lines = server.lines();
    assert!(!lines.iter().any(|line| line.contains("installations")));
}

#[test]
fn diagnostics_are_answered_once_and_cannot_be_replayed() {
    let server = Server::new();
    let client = server.client();
    let (db, installation) = enrolled(&server);
    let mailbox = mailbox(&server);
    let id = installation.installation_id;
    let request = mailbox.create(id, None, 60, now()).unwrap();
    let respond = |bytes: &[u8]| client.respond_diagnostics(&db, request.request_id, bytes);
    respond(b"first").unwrap();
    let first = server.seen().remove(0).body;

    // Someone who has the bytes of the request sends them again.
    let replay = ureq::post(&format!("{}{RESPOND}", server.endpoint))
        .set("Content-Type", "application/json")
        .send_string(&first);
    match replay {
        Err(ureq::Error::Status(409, response)) => {
            let body: Value = serde_json::from_str(&response.into_string().unwrap()).unwrap();
            assert_eq!(body["error"], "replayed");
        }
        other => panic!("{other:?}"),
    }
    server.seen();

    // The client sends a new nonce, so this is another answer and not a replay.
    let error = respond(b"second").unwrap_err();
    assert_refused(&error, (409, Some("already_responded")));
    let [second] = &server.seen()[..] else {
        panic!("one request")
    };
    let nonce = |body: &str| serde_json::from_str::<Value>(body).unwrap()["nonce"].clone();
    assert_ne!(nonce(&first), nonce(&second.body));
    let stored = mailbox.fetch(request.request_id, now()).unwrap();
    assert_eq!(stored.bundle.bytes(), b"first");
}

#[test]
fn expired_diagnostics_are_not_listed_or_answered() {
    let server = Server::new();
    let client = server.client();
    let (db, installation) = enrolled(&server);
    let id = installation.installation_id;
    let request = mailbox(&server).create(id, None, 60, now() - 60).unwrap();
    assert_eq!(client.pending_diagnostics(&db).unwrap(), []);
    let error = client.respond_diagnostics(&db, request.request_id, b"private");
    assert_refused(&error.unwrap_err(), (410, Some("expired")));
}

/// The answer is a fake, so this does not depend on the limit of the server's route.
#[test]
fn the_largest_bundle_is_sent_whole_and_once() {
    let server = Server::new();
    let (db, _) = enrolled(&server);
    let request_id = Uuid::from_u128(5);
    let stored = json!({"request_id": request_id.to_string(), "responded_at": 7});
    server.fake(RESPOND, 201, stored.to_string());
    let bundle: Vec<u8> = (0..=255).cycle().take(256 * 1024).collect();
    let client = server.client();
    let responded_at = client.respond_diagnostics(&db, request_id, &bundle);
    assert_eq!(responded_at.unwrap(), 7);
    let [seen] = &server.seen()[..] else {
        panic!("one request")
    };
    assert_eq!(seen.line, format!("POST {RESPOND}"));
    assert!(seen.body.len() <= 600 * 1024);
    let body: Value = serde_json::from_str(&seen.body).unwrap();
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    // Not assert_eq, which would print all of it.
    assert!(body["bundle_hex"] == hex(&bundle));
    let sha256 = ring::digest::digest(&ring::digest::SHA256, &bundle);
    assert_eq!(body["bundle_sha256"], hex(sha256.as_ref()));
}

#[test]
fn an_empty_or_oversized_bundle_is_not_sent() {
    let server = Server::new();
    let client = server.client();
    let (db, installation) = enrolled(&server);
    let id = installation.installation_id;
    let request = mailbox(&server).create(id, None, 60, now()).unwrap();
    for size in [0, 256 * 1024 + 1] {
        let error = client.respond_diagnostics(&db, request.request_id, &vec![b'x'; size]);
        let error = error.unwrap_err();
        assert!(matches!(error, RemoteError::InvalidBundleSize), "{error:?}");
        assert!(!format!("{error} {error:?}").contains("xx"));
    }
    assert!(server.seen().is_empty());
    assert_eq!(client.pending_diagnostics(&db).unwrap(), [request]);
}

#[test]
fn answers_of_the_diagnostics_routes_are_checked_and_not_repeated() {
    let server = Server::new();
    let client = server.client();
    let (db, installation) = enrolled(&server);
    let request_id = Uuid::from_u128(5);
    let respond = || client.respond_diagnostics(&db, request_id, b"private");
    let good = json!({
        "request_id": request_id.to_string(),
        "installation_id": installation.installation_id.to_string(),
        "run_hash": null,
        "created_at": 100,
        "expires_at": 1000,
    });
    server.fake(LIST, 200, json!({"requests": [good]}).to_string());
    assert_eq!(client.pending_diagnostics(&db).unwrap().len(), 1);
    for (field, value) in [
        ("request_id", json!("private")),
        ("installation_id", json!(request_id.to_string())),
        ("run_hash", json!("private")),
        ("run_hash", json!("AB".repeat(32))),
        ("expires_at", json!(100)),
        ("expires_at", json!(1001)),
        ("created_at", json!(i64::MIN)),
        ("command", json!("private")),
    ] {
        let mut bad = good.clone();
        bad[field] = value;
        let body = json!({"requests": [good, bad]}).to_string();
        server.fake(LIST, 200, body);
        let error = client.pending_diagnostics(&db).unwrap_err();
        assert!(matches!(error, RemoteError::MalformedResponse), "{field}");
    }
    for body in [
        "private".to_string(),
        json!({"request_id": Uuid::from_u128(6).to_string(), "responded_at": 1}).to_string(),
        json!({"request_id": request_id.to_string()}).to_string(),
    ] {
        server.fake(RESPOND, 201, body);
        let error = respond().unwrap_err();
        assert!(matches!(error, RemoteError::MalformedResponse), "{error:?}");
    }

    // Text of the server is not even shown when it looks like a reason.
    for code in ["private", "Private Text"] {
        let body = json!({"error": code, "message": "private"}).to_string();
        for target in [LIST, RESPOND] {
            server.fake(target, 500, body.clone());
        }
        for error in [
            client.pending_diagnostics(&db).unwrap_err(),
            respond().unwrap_err(),
        ] {
            assert_refused(&error, (500, None));
            assert!(!format!("{error} {error:?}").contains("rivate"));
        }
    }
    server.seen();
    let failure = json!({"error": "unavailable", "message": ""}).to_string();
    server.fake(RESPOND, 503, failure);
    assert_refused(&respond().unwrap_err(), (503, Some("unavailable")));
    // It is not tried again.
    assert_eq!(server.lines(), [format!("POST {RESPOND}")]);
}

const PRESENCE: &str = "/v1/presence";
const RUN: [u8; 32] = [0xab; 32];

fn runs(server: &Server) -> ActiveRuns<Arc<MemoryBackend>> {
    ActiveRuns::new(Arc::clone(&server.backend))
}

fn active(server: &Server) -> Vec<(Uuid, [u8; 32])> {
    let active = runs(server).active(now()).unwrap();
    let runs = active.iter().map(|run| (run.installation_id, run.run_hash));
    runs.collect()
}

/// The status and the reason that the route gives for this body.
fn post_presence(server: &Server, body: &str) -> (u16, String) {
    let request = ureq::post(&format!("{}{PRESENCE}", server.endpoint));
    let request = request.set("Content-Type", "application/json");
    match request.send_string(body) {
        Err(ureq::Error::Status(status, response)) => {
            let body: Value = serde_json::from_str(&response.into_string().unwrap()).unwrap();
            (status, body["error"].as_str().unwrap().into())
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_run_is_active_from_its_heartbeat_to_its_end() {
    let server = Server::new();
    let client = server.client();
    let (db, installation) = enrolled(&server);
    let id = installation.installation_id;
    client.set_presence(&db, RUN, true).unwrap();
    assert_eq!(active(&server), [(id, RUN)]);
    // A worker needs no DB for the next ones.
    client.set_presence_as(&installation, RUN, true).unwrap();
    assert_eq!(active(&server), [(id, RUN)]);
    client.set_presence_as(&installation, RUN, false).unwrap();
    assert_eq!(active(&server), []);
    client.set_presence(&db, RUN, false).unwrap();

    let seen = server.seen();
    assert_eq!(seen.len(), 4);
    let token = installation.token.expose();
    let mut nonces = HashSet::new();
    for (seen, active) in seen.iter().zip([true, true, false, false]) {
        assert_eq!(seen.line, format!("POST {PRESENCE}"));
        assert_plain_headers(seen);
        assert!(!format!("{:?}", seen.headers).contains(token));
        let body: Value = serde_json::from_str(&seen.body).unwrap();
        let expected = HashSet::from([
            "installation_id",
            "installation_token",
            "nonce",
            "timestamp",
            "run_hash",
            "active",
        ]);
        assert_eq!(fields(&body), expected);
        assert_eq!(body["installation_id"], id.to_string());
        assert_eq!(body["installation_token"], token);
        assert_eq!(body["run_hash"], "ab".repeat(32));
        assert_eq!(body["active"], active);
        assert!(body["timestamp"].as_i64().unwrap().abs_diff(now()) < 60);
        let nonce = body["nonce"].as_str().unwrap().to_string();
        assert_eq!(nonce.len(), 32);
        assert!(nonces.insert(nonce));
    }
}

#[test]
fn presence_without_a_saved_installation_sends_nothing() {
    let server = Server::new();
    let db = BinaryDb::open_in_memory().unwrap();
    let error = server.client().set_presence(&db, RUN, true).unwrap_err();
    assert!(matches!(error, RemoteError::NotEnrolled), "{error:?}");
    assert!(server.seen().is_empty());
}

#[test]
fn presence_needs_the_right_token_and_does_not_enrol_again() {
    let server = Server::new();
    let client = server.client();
    let (mut db, installation) = enrolled(&server);
    let id = installation.installation_id;
    let wrong = Enrolment {
        installation_id: id,
        token: InstallationToken::new("secret"),
    };
    client.save_installation(&mut db, &wrong).unwrap();
    for error in [
        client.set_presence(&db, RUN, true).unwrap_err(),
        client.set_presence_as(&wrong, RUN, false).unwrap_err(),
    ] {
        assert_refused(&error, (401, Some("unauthorized")));
        assert!(!format!("{error} {error:?}").contains("secret"));
    }
    assert_eq!(active(&server), []);

    let registry = InstallationRegistry::new(Arc::clone(&server.backend), LIMITS, token_key());
    assert!(registry.revoke(id).unwrap());
    let error = client.set_presence_as(&installation, RUN, true);
    assert_refused(&error.unwrap_err(), (403, Some("revoked")));
    assert_eq!(server.lines(), vec![format!("POST {PRESENCE}"); 3]);
}

#[test]
fn presence_cannot_be_replayed() {
    let server = Server::new();
    let client = server.client();
    let (_, installation) = enrolled(&server);
    let set = |run, active| client.set_presence_as(&installation, run, active);
    set(RUN, true).unwrap();
    let heartbeat = server.seen().remove(0).body;
    // Another run is the current one now, and the old heartbeat would take its place.
    let other = [1; 32];
    set(other, true).unwrap();
    let replayed = (409, "replayed".to_string());
    assert_eq!(post_presence(&server, &heartbeat), replayed);
    assert_eq!(active(&server), [(installation.installation_id, other)]);

    // The time is checked too, for when the nonce is forgotten.
    let mut old: Value = serde_json::from_str(&heartbeat).unwrap();
    old["nonce"] = json!("0".repeat(32));
    old["timestamp"] = json!(now() - 2 * TIMESTAMP_WINDOW);
    let late = (400, "timestamp_out_of_window".to_string());
    assert_eq!(post_presence(&server, &old.to_string()), late);
    assert_eq!(active(&server), [(installation.installation_id, other)]);
}

#[test]
fn an_ended_run_can_be_resumed_and_a_stale_one_can_end() {
    let server = Server::new();
    let client = server.client();
    let (_, installation) = enrolled(&server);
    let id = installation.installation_id;
    let set = |run, active| client.set_presence_as(&installation, run, active);
    let unknown = set(RUN, false).unwrap_err();
    assert_refused(&unknown, (409, Some("run_not_current")));

    set(RUN, true).unwrap();
    set(RUN, false).unwrap();
    assert_eq!(active(&server), []);
    server.seen();
    set(RUN, true).unwrap();
    assert_eq!(server.lines(), [format!("POST {PRESENCE}")]);
    assert_eq!(active(&server), [(id, RUN)]);
    set(RUN, false).unwrap();
    assert_eq!(active(&server), []);

    let (stale, next) = ([1; 32], [2; 32]);
    let long_ago = now() - PRESENCE_TTL - 1;
    runs(&server).heartbeat(id, stale, long_ago).unwrap();
    assert_eq!(active(&server), []);
    set(stale, false).unwrap();
    assert_eq!(active(&server), []);

    // The end of a run that was replaced does not end the one in its place.
    set(next, true).unwrap();
    let replaced = set(stale, false).unwrap_err();
    assert_refused(&replaced, (409, Some("run_not_current")));
    assert_eq!(active(&server), [(id, next)]);
}

#[test]
fn a_malformed_presence_changes_nothing() {
    let server = Server::new();
    let (_, installation) = enrolled(&server);
    let good = json!({
        "installation_id": installation.installation_id.to_string(),
        "installation_token": installation.token.expose(),
        "nonce": "0".repeat(32),
        "timestamp": now(),
        "run_hash": "ab".repeat(32),
        "active": true,
    });
    let mut bodies = Vec::new();
    for (field, value) in [
        ("nonce", json!("0")),
        ("timestamp", json!("now")),
        ("run_hash", json!("AB".repeat(32))),
        ("run_hash", json!("ab")),
        ("active", json!("true")),
        ("goal", json!("private")),
    ] {
        let mut bad = good.clone();
        bad[field] = value;
        bodies.push(bad);
    }
    for field in ["nonce", "timestamp", "run_hash", "active"] {
        let mut bad = good.clone();
        bad.as_object_mut().unwrap().remove(field);
        bodies.push(bad);
    }
    for mut body in bodies {
        let answer = post_presence(&server, &body.to_string());
        body["installation_token"] = json!("");
        assert_eq!(answer, (400, "invalid_request".into()), "{body}");
    }
    assert_eq!(active(&server), []);
}

#[test]
fn answers_of_the_presence_route_are_checked_and_not_repeated() {
    let server = Server::new();
    let client = server.client();
    let (db, _) = enrolled(&server);
    let hash = "ab".repeat(32);
    for body in [
        "private".to_string(),
        json!({"run_hash": hash}).to_string(),
        json!({"run_hash": hash, "active": false}).to_string(),
        json!({"run_hash": "private", "active": true}).to_string(),
        json!({"run_hash": hash, "active": true, "command": "private"}).to_string(),
    ] {
        server.fake(PRESENCE, 200, body);
        let error = client.set_presence(&db, RUN, true).unwrap_err();
        assert!(matches!(error, RemoteError::MalformedResponse), "{error:?}");
        assert!(!format!("{error} {error:?}").contains("private"));
    }
    server.seen();
    for (code, expected) in [("private", None), ("unavailable", Some("unavailable"))] {
        let body = json!({"error": code, "message": "private"}).to_string();
        server.fake(PRESENCE, 503, body);
        let error = client.set_presence(&db, RUN, true).unwrap_err();
        assert_refused(&error, (503, expected));
        assert!(!format!("{error} {error:?}").contains("private"));
        assert_eq!(server.lines(), [format!("POST {PRESENCE}")]);
    }
}
