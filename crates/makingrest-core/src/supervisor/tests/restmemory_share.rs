//! What the end of a run shares with the central RestMemory, against the routes of the real
//! server on a loopback port.

use super::restmemory::{Prepared, prepare, restmemory_config, share_target};
use super::*;
use makingrest_bindb::restmemory::{ArtifactEnvelope, Readiness};
use makingrest_bindb::{BinaryDb, FactWrite};
use makingrest_models::config::RestMemorySection;
use makingrest_restmemory::server::{Listener, Request, Service};
use makingrest_restmemory::{Limits, MemoryBackend, SnapshotSigner, TokenHashKey};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub(super) const ENROL: &str = "POST /v1/installations";
const SUBMIT: &str = "POST /v1/artifacts";
pub(super) const LIST: &str = "POST /v1/diagnostics/list";
pub(super) const RESPOND: &str = "POST /v1/diagnostics/respond";
pub(super) const PRESENCE: &str = "POST /v1/presence";

fn now() -> i64 {
    let since = std::time::SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap().as_secs() as i64
}

fn signer() -> SnapshotSigner {
    SnapshotSigner::from_seed(&[7; 32])
}

/// The public listener, with a record of the requests and their bodies.
pub(super) struct Server {
    service: Arc<Service<MemoryBackend>>,
    http: Arc<tiny_http::Server>,
    worker: Option<JoinHandle<()>>,
    pub(super) endpoint: String,
    seen: Arc<Mutex<Vec<(String, String)>>>,
    reads: Arc<Mutex<Vec<String>>>,
    /// Diagnostics answers fail before they reach the service.
    pub(super) lose_answers: Arc<AtomicBool>,
}

impl Server {
    pub(super) fn new() -> Self {
        let limits = Limits {
            per_minute: 100,
            per_day: 100,
        };
        let key = TokenHashKey::from_bytes(&[9; 32]);
        let backend = Arc::new(MemoryBackend::default());
        let service = Arc::new(Service::new(backend, limits, key, signer(), 100_000));
        let public = Arc::clone(&service);
        let http = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let endpoint = format!("http://{}", http.server_addr().to_ip().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let reads = Arc::new(Mutex::new(Vec::new()));
        let (server, log, read) = (Arc::clone(&http), Arc::clone(&seen), Arc::clone(&reads));
        let lose_answers = Arc::new(AtomicBool::new(false));
        let lose = Arc::clone(&lose_answers);
        let worker = std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let (method, target) = (request.method().to_string(), request.url().to_string());
                if lose.load(Ordering::Relaxed) && RESPOND == format!("{method} {target}") {
                    log.lock().unwrap().push((RESPOND.into(), body));
                    let _ = request.respond(tiny_http::Response::empty(503));
                    continue;
                }
                let content_type = request
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("content-type"))
                    .map(|h| h.value.to_string());
                let answer = public.handle(
                    Listener::Public,
                    Request {
                        method: &method,
                        target: &target,
                        content_type: content_type.as_deref(),
                        cookie: None,
                        content_length: Some(body.len()),
                        body: &mut body.as_bytes(),
                    },
                    now(),
                );
                if method == "GET" {
                    read.lock().unwrap().push(target);
                } else {
                    let line = format!("{method} {target}");
                    log.lock().unwrap().push((line, body));
                }
                let response = tiny_http::Response::from_string(answer.body);
                let _ = request.respond(response.with_status_code(answer.status));
            }
        });
        Self {
            service,
            http,
            worker: Some(worker),
            endpoint,
            seen,
            reads,
            lose_answers,
        }
    }

    /// What the admin listener answers.
    pub(super) fn admin(&self, method: &str, target: &str, body: &str) -> (u16, Value) {
        let request = Request {
            method,
            target,
            content_type: Some("application/json"),
            cookie: None,
            content_length: Some(body.len()),
            body: &mut body.as_bytes(),
        };
        let answer = self.service.handle(Listener::Admin, request, now());
        (answer.status, serde_json::from_str(&answer.body).unwrap())
    }

    /// The paths read since the last call. A run reads the snapshot before its first brief.
    pub(super) fn reads(&self) -> Vec<String> {
        std::mem::take(&mut self.reads.lock().unwrap())
    }

    /// The requests since the last call that sent something.
    pub(super) fn seen(&self) -> Vec<(String, String)> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }

    /// How many such requests there were since the last call of `seen`, which are kept.
    pub(super) fn count(&self, line: &str) -> usize {
        let seen = self.seen.lock().unwrap();
        seen.iter().filter(|(found, _)| found == line).count()
    }

    pub(super) fn lines(&self) -> Vec<String> {
        self.seen().into_iter().map(|(line, _)| line).collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.http.unblock();
        let ended = self.worker.take().unwrap().join();
        if !std::thread::panicking() {
            ended.unwrap();
        }
    }
}

pub(super) fn configure(h: &Harness, endpoint: &str, more: &str) {
    let key = signer().public_key().0.map(|b| format!("{b:02x}")).concat();
    let text = format!("[restmemory]\nendpoint = \"{endpoint}\"\npublic_key = \"{key}\"\n{more}\n");
    std::fs::write(h.path("config.toml"), text).unwrap();
}

pub(super) fn open(h: &Harness) -> BinaryDb {
    BinaryDb::open(&h.path("binary.db")).unwrap()
}

pub(super) fn record(
    h: &Harness,
    binary: &str,
    run: &str,
    status: &str,
    kind: &str,
    key: &str,
    value: Value,
) {
    let write: FactWrite = serde_json::from_value(json!({
        "binary_id": binary, "kind": kind, "key": key, "value": value, "status": status,
        "source": {"tool": "secret-tool", "version": "1", "at": 1, "run_id": run},
        "evidence": "read at C:\\Users\\somebody\\notes.txt",
    }))
    .unwrap();
    open(h).record_fact(&write).unwrap();
}

/// The camera role at `rva` in the module, as facts `run` wrote.
pub(super) fn camera(h: &Harness, binary: &str, run: &str, status: &str, rva: u64) {
    let address = json!({"address": {"kind": "module_rva", "module": "Demo.exe", "rva": rva}});
    let role = json!({"role": "view_matrix", "ty": "f32[16]",
        "source": {"kind": "binding", "key": "matrix"}});
    record(h, binary, run, status, "binding", "matrix", address);
    record(
        h,
        binary,
        run,
        status,
        "binding",
        "visual::view_matrix",
        role,
    );
}

/// Ends a run on `game`, checks that it ended as it would have without sharing, and returns
/// what it logged about the sharing.
#[track_caller]
pub(super) fn finish(h: &mut Harness, game: Option<&str>) -> Vec<Value> {
    h.log = InMemoryEventLog::new();
    h.tasks = TaskStore::in_memory().unwrap();
    let mut s = settings();
    s.game_id = game.map(str::to_string);
    s.binary_db = Some(h.path("binary.db"));
    s.run_dir = Some(h.path("runs").join("run-1"));
    let mut model = script(json!([call("finish", json!({"summary": "looked"}))]));
    let report = h.start(&mut model, GoalContract::new("say hello", 5, 60), s);
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{:?}",
        report.outcome
    );
    assert_eq!(h.events(EventKind::RunEnded).len(), 1);
    h.events(EventKind::Memory)
        .into_iter()
        .filter(|data| data["action"] == "restmemory_shared")
        .cloned()
        .collect()
}

fn prepared(h: &Harness, game: &str) -> Prepared {
    let targets = h.memory.game_targets(game).unwrap();
    prepare(&open(h), "run-1", &targets).unwrap()
}

fn cache(h: &Harness, sequence: u64, artifact: &ArtifactEnvelope) {
    open(h)
        .replace_shared_snapshot(sequence, std::slice::from_ref(artifact))
        .unwrap();
}

#[test]
fn a_run_shares_what_it_confirmed_and_says_only_how_much() {
    let mut h = Harness::new();
    let server = Server::new();
    configure(&h, &server.endpoint, "");
    let (game, hash) = game_with_a_fact(&mut h);
    camera(&h, &hash, "run-1", "confirmed", 0x1000);

    let events = finish(&mut h, Some(&game));
    assert_eq!(events.len(), 1, "{events:?}");
    let mut event = events[0].clone();
    event.as_object_mut().unwrap().remove("step");
    let expected = json!({
        "action": "restmemory_shared", "outcome": "done", "binaries": 1, "unchanged": 0,
        "submitted": 1, "conflicts": 0, "refused": 0, "failed": 0, "not_sent": 0,
    });
    assert_eq!(event, expected);

    let seen = server.seen();
    let lines: Vec<_> = seen.iter().map(|(line, _)| line.as_str()).collect();
    assert_eq!(lines, [ENROL, PRESENCE, PRESENCE, LIST, SUBMIT]);
    let body = &seen[4].1;
    assert!(body.contains("camera/view_matrix") && body.contains(&hash));
    for private in ["somebody", "secret-tool", "notes.txt", "run-1", "Games"] {
        assert!(!body.contains(private), "{private}: {body}");
    }
    // No event of the run has the credentials or the server.
    let saved = open(&h).shared_installation().unwrap().unwrap();
    let saved: Value = serde_json::from_str(&saved).unwrap();
    let log = json!(h.log.events().iter().map(|e| &e.data).collect::<Vec<_>>()).to_string();
    for private in [
        saved["installation_token"].as_str().unwrap(),
        saved["installation_id"].as_str().unwrap(),
        &server.endpoint,
    ] {
        assert!(!log.contains(private));
    }

    // The installation is used again. The server has the slot, and one conflict is the end. The
    // cache is of a later snapshot than the server's, so the sync at the start leaves it empty.
    open(&h).replace_shared_snapshot(99, &[]).unwrap();
    let events = finish(&mut h, Some(&game));
    assert_eq!(events[0]["conflicts"], 1, "{events:?}");
    assert_eq!(events[0]["outcome"], "done");
    assert_eq!(server.lines(), [PRESENCE, PRESENCE, LIST, SUBMIT]);
}

/// Only what is selected is looked at, because a run would reach the official server.
#[test]
fn without_a_config_file_the_official_server_is_selected() {
    let h = Harness::new();
    let dir = h.dir.path();
    let official = RestMemorySection::default().with_official();
    assert!(official.endpoint.is_some() && official.public_key.is_some());
    // An empty name is none.
    for named in [None, Some("".into())] {
        let config = restmemory_config(dir, named.clone()).unwrap();
        assert_eq!(config.as_ref(), Some(&official));
        assert!(share_target(dir, named).unwrap().is_some());
    }
    // A config that was named has to be there.
    let missing = Some(h.path("missing.toml").into_os_string());
    assert_eq!(
        restmemory_config(dir, missing.clone()),
        Err("invalid_config")
    );
    assert_eq!(share_target(dir, missing).err(), Some("invalid_config"));

    let write = |text: &str| std::fs::write(h.path("config.toml"), text).unwrap();
    write("[restmemory]\nenabled = false\n");
    assert_eq!(restmemory_config(dir, None), Ok(None));
    assert!(share_target(dir, None).unwrap().is_none());
    // Without sharing the official server is still read.
    write("[restmemory]\nshare = false\n");
    let config = restmemory_config(dir, None).unwrap().unwrap();
    assert_eq!(config.endpoint, official.endpoint);
    assert!(share_target(dir, None).unwrap().is_none());
}

#[test]
fn nothing_is_shared_when_sharing_is_off_or_not_set_up() {
    let mut h = Harness::new();
    let server = Server::new();
    let (game, hash) = game_with_a_fact(&mut h);
    camera(&h, &hash, "run-1", "confirmed", 0x1000);

    // Having no config file is neither of them.
    assert!(share_target(h.dir.path(), None).unwrap().is_some());
    configure(&h, &server.endpoint, "enabled = false");
    assert!(finish(&mut h, Some(&game)).is_empty(), "off");
    let endpoint = format!("[restmemory]\nendpoint = \"{}\"\n", server.endpoint);
    std::fs::write(h.path("config.toml"), endpoint).unwrap();
    assert!(finish(&mut h, Some(&game)).is_empty(), "no key");
    // A config that cannot be understood may be one that says no.
    configure(&h, &server.endpoint, "shares = false");
    let events = finish(&mut h, Some(&game));
    assert_eq!(events[0]["outcome"], "invalid_config");
    assert_eq!(server.lines(), Vec::<String>::new());
    assert_eq!(open(&h).shared_installation().unwrap(), None);

    // Diagnostics still go on, but no artifact is sent.
    configure(&h, &server.endpoint, "share = false");
    assert!(finish(&mut h, Some(&game)).is_empty(), "share");
    configure(&h, &server.endpoint, "");
    assert!(finish(&mut h, None).is_empty(), "no game");
    assert!(finish(&mut h, Some("none")).is_empty(), "game disabled");
    let lines = server.lines();
    assert!(lines.iter().any(|line| line == PRESENCE), "{lines:?}");
    assert!(lines.iter().all(|line| line != SUBMIT), "{lines:?}");
}

#[test]
fn a_run_without_a_binary_store_shares_nothing() {
    let mut h = Harness::new();
    let (game, _) = game_with_a_fact(&mut h);
    configure(&h, "http://127.0.0.1:9", "enabled = false");
    assert!(finish(&mut h, Some(&game)).is_empty());
    assert!(!h.path("binary.db").exists());

    // The start of the run makes one to keep its installation in.
    configure(&h, "http://127.0.0.1:9", "");
    assert!(finish(&mut h, Some(&game)).is_empty());
    assert_eq!(open(&h).shared_installation().unwrap(), None);
}

#[test]
fn a_server_that_is_away_or_refuses_does_not_change_the_end_of_a_run() {
    let mut h = Harness::new();
    let (game, hash) = game_with_a_fact(&mut h);
    camera(&h, &hash, "run-1", "confirmed", 0x1000);
    let server = Server::new();
    let endpoint = server.endpoint.clone();
    configure(&h, &endpoint, "");
    drop(server);
    let events = finish(&mut h, Some(&game));
    assert_eq!(events[0]["outcome"], "enrolment_failed");
    assert_eq!(events[0]["not_sent"], 1);
    assert!(!json!(events).to_string().contains(&endpoint));

    // A damaged installation is not replaced behind the person's back.
    let server = Server::new();
    configure(&h, &server.endpoint, "");
    open(&h).set_shared_installation("private-text").unwrap();
    let events = finish(&mut h, Some(&game));
    assert_eq!(events[0]["outcome"], "local_failed");
    assert!(!json!(events).to_string().contains("private-text"));
    assert_eq!(server.lines(), Vec::<String>::new());
}

#[test]
fn only_what_this_run_confirmed_of_a_binary_of_the_game_is_prepared() {
    let mut h = Harness::new();
    let (game, hash) = game_with_a_fact(&mut h);
    camera(&h, &hash, "run-1", "observed", 0x1000);
    assert_eq!(prepared(&h, &game), Prepared::default(), "unconfirmed");

    // Another run confirmed it, and this one only something that is no artifact.
    camera(&h, &hash, "run-0", "confirmed", 0x1000);
    let field = json!({"offset": 0x50, "ty": "f32"});
    record(
        &h,
        &hash,
        "run-1",
        "confirmed",
        "field",
        "Entity::hp",
        field,
    );
    assert_eq!(prepared(&h, &game), Prepared::default(), "not convertible");

    let other = "cd".repeat(32);
    camera(&h, &other, "run-1", "confirmed", 0x1000);
    assert_eq!(prepared(&h, &game), Prepared::default(), "not of the game");

    camera(&h, &hash, "run-1", "confirmed", 0x2000);
    let found = prepared(&h, &game);
    assert_eq!((found.binaries, found.ready.len()), (1, 1));
    let artifact = &found.ready[0];
    assert_eq!(artifact.binary_sha256, hash);
    assert_eq!(artifact.game_slug, game);
    assert_eq!(artifact.module_name, "demo.exe");
    assert_eq!((artifact.revision, artifact.supersedes), (1, None));
    assert_eq!(
        prepared(&h, &game),
        found,
        "the same facts, the same artifacts"
    );
}

#[test]
fn the_cached_head_of_a_slot_decides_the_revision() {
    let mut h = Harness::new();
    let (game, hash) = game_with_a_fact(&mut h);
    camera(&h, &hash, "run-1", "confirmed", 0x1000);
    let mut head = prepared(&h, &game).ready.remove(0);
    let nothing_new = Prepared {
        binaries: 1,
        unchanged: 1,
        ready: Vec::new(),
    };

    cache(&h, 1, &head);
    assert_eq!(prepared(&h, &game), nothing_new);
    // A shared value that was validated is not replaced by the same one unverified.
    (head.revision, head.supersedes) = (4, Some(3));
    head.readiness = Readiness::Validated;
    cache(&h, 2, &head);
    assert_eq!(prepared(&h, &game), nothing_new);

    camera(&h, &hash, "run-1", "confirmed", 0x2000);
    let next = prepared(&h, &game).ready.remove(0);
    assert_eq!((next.revision, next.supersedes), (5, Some(4)));
    assert_ne!(next.artifact_value, head.artifact_value);
    next.validate().unwrap();

    // What was withdrawn stays so.
    (head.revision, head.supersedes) = (5, Some(4));
    head.readiness = Readiness::Retracted;
    cache(&h, 3, &head);
    assert_eq!(prepared(&h, &game), nothing_new);
}
