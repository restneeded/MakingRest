//! `db artifacts`: what it answers, what it keeps to itself, and that it only writes what it
//! syncs from the RestMemory server of the config.

use makingrest_bindb::restmemory::ArtifactEnvelope;
use makingrest_bindb::{BinaryDb, BinaryRow, FactWrite};
use makingrest_restmemory::server::{Listener, Request, Service};
use makingrest_restmemory::{Limits, MemoryBackend, RestMemory, SnapshotSigner, TokenHashKey};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{BinaryInfo, Confidence, FactStatus, Mode, Source, WorkbenchSession};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

const GAME: &str = "example-game";

struct Env {
    dir: tempfile::TempDir,
    id: String,
}

impl Env {
    /// A session on a binary, with no DB yet, and syncing off so that the official server is
    /// never asked.
    fn new() -> Self {
        let env = Self {
            dir: tempfile::tempdir().unwrap(),
            id: "a".repeat(64),
        };
        let mut session = WorkbenchSession::new(Mode::External);
        session.binary = Some(BinaryInfo {
            path: "C:\\Users\\somebody\\Game.exe".into(),
            // The case of a hash does not matter.
            sha256: env.id.to_uppercase(),
            size: 4096,
            arch: Some("x64".into()),
            image_base: None,
            pe_timestamp: None,
        });
        session.save(&env.path("session.json")).unwrap();
        env.configure("[restmemory]\nenabled = false\n");
        env
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The memory DB's tables of games, with `game` linked to `binary`.
    fn link(&self, game: &str, binary: &str) {
        let conn = makingrest_bindb::facts::open_conn(&self.path("memory.db")).unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE game_targets (game_id TEXT NOT NULL, target_hash TEXT NOT NULL);
             CREATE TABLE game_aliases (old_id TEXT PRIMARY KEY, game_id TEXT NOT NULL);
             INSERT INTO game_targets VALUES ('{game}', '{binary}');
             INSERT INTO game_aliases VALUES ('old-game', '{game}');"
        ))
        .unwrap();
    }

    /// A camera, one good signature, and one whose key cannot be shared.
    fn facts(&self, engine: &str) {
        let mut db = BinaryDb::open(&self.path("binary.db")).unwrap();
        db.upsert_binary(&BinaryRow {
            binary_id: self.id.clone(),
            path: "C:\\Users\\somebody\\Game.exe".into(),
            size: 4096,
            arch: Some("x64".into()),
            image_base: None,
            pe_timestamp: None,
            engine: Some(engine.into()),
            anti_cheat: None,
            first_seen: 0,
            updated_at: 0,
        })
        .unwrap();
        let signature = json!({"bytes": "488b05aabbccdd", "mask": "ffffff00000000",
                               "module_hint": "game.exe", "anchor_rva": 0x500});
        for (kind, key, value) in [
            (
                "binding",
                "matrix",
                json!({"address": {"kind": "module_rva", "module": "Game.exe", "rva": 0x1000}}),
            ),
            (
                "binding",
                "visual::view_matrix",
                json!({"role": "view_matrix", "ty": "f32[16]",
                       "source": {"kind": "binding", "key": "matrix"}}),
            ),
            ("signature", "camera::update", signature.clone()),
            ("signature", "Private Notes", signature),
        ] {
            db.record_fact(&FactWrite {
                binary_id: self.id.clone(),
                kind: kind.into(),
                key: key.into(),
                value,
                status: FactStatus::Confirmed,
                confidence: Confidence::High,
                source: Source::new("test", "1", Provenance::Derived),
                evidence: Some("read at C:\\Users\\somebody\\notes.txt".into()),
                carried_from: None,
            })
            .unwrap();
        }
    }

    fn command(&self, game: Option<&str>, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"));
        command
            .args(["db", "artifacts"])
            .args(args)
            .env("MAKINGREST_HOME", self.dir.path())
            .env("MAKINGREST_WORKBENCH_DIR", self.dir.path())
            .env("MAKINGREST_DB", self.path("binary.db"))
            .env_remove("MAKINGREST_CONFIG")
            .env_remove("MAKINGREST_GAME_ID");
        if let Some(game) = game {
            command.env("MAKINGREST_GAME_ID", game);
        }
        command
    }

    fn run(&self, game: Option<&str>, args: &[&str]) -> (i32, String) {
        let out = self.command(game, args).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        if out.status.success() {
            assert_eq!(String::from_utf8_lossy(&out.stderr), "");
        }
        (out.status.code().unwrap(), text)
    }

    fn ok(&self, game: &str, args: &[&str]) -> Value {
        let (code, text) = self.run(Some(game), args);
        assert_eq!(code, 0, "{text}");
        assert_eq!(text.trim_end().lines().count(), 1, "not compact: {text}");
        for private in ["somebody", "Private", "notes", "fact_id", "reason"] {
            assert!(!text.contains(private), "{private}: {text}");
        }
        serde_json::from_str(&text).unwrap()
    }

    fn refused(&self, game: Option<&str>, code: &str) {
        let (exit, text) = self.run(game, &[]);
        assert_eq!(exit, 1, "{text}");
        assert!(text.contains(&format!("\"{code}\"")), "{text}");
    }
}

/// Every file of the folder with its bytes.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| (path.clone(), std::fs::read(&path).unwrap()))
        .collect()
}

#[test]
fn all_roles_are_counts_of_the_exact_binary() {
    let env = Env::new();
    env.link(GAME, &env.id);
    env.facts("unreal");
    let miss = json!({"hits": 0, "misses": 1});
    let expected = json!({
        "binary_sha256": env.id,
        "roles": {
            "camera": {"hits": 1, "misses": 0},
            "entity_list": miss, "local_player": miss, "root_transform": miss,
            "bone_transform": miss, "active_buffer_selector": miss,
            "transform_composition": miss, "visibility": miss, "bone_link": miss,
            "signature": {"hits": 1, "misses": 1},
        },
    });
    assert_eq!(env.ok(GAME, &[]), expected);
}

#[test]
fn one_role_is_its_envelopes_without_the_misses() {
    let env = Env::new();
    env.link(GAME, &env.id);
    env.facts("unreal");
    let camera = env.ok(GAME, &["--role", "camera"]);
    assert_eq!(camera["binary_sha256"], json!(env.id));
    assert_eq!(camera["artifacts"].as_array().unwrap().len(), 1);
    let artifact = &camera["artifacts"][0];
    assert_eq!(artifact["artifact_role"], "camera");
    assert_eq!(artifact["game_slug"], GAME);
    assert_eq!(artifact["module_name"], "game.exe");
    assert_eq!(artifact["engine"], "unreal");
    assert_eq!(artifact["readiness"], "implemented_but_live_unverified");
    assert_eq!(artifact["artifact_value"]["offset"], 0x1000);

    let signatures = env.ok(GAME, &["--role", "signature"]);
    assert_eq!(signatures["artifacts"].as_array().unwrap().len(), 1);
    assert_eq!(
        signatures["artifacts"][0]["artifact_key"],
        "signature/camera::update"
    );
    assert_eq!(
        env.ok(GAME, &["--role", "visibility"]),
        json!({"binary_sha256": env.id, "artifacts": []})
    );
}

#[test]
fn an_engine_artifacts_do_not_name_is_unknown() {
    let env = Env::new();
    env.link(GAME, &env.id);
    env.facts("dotnet");
    let camera = env.ok(GAME, &["--role", "camera"]);
    assert_eq!(camera["artifacts"][0]["engine"], "unknown");
}

#[test]
fn a_joined_game_is_named_by_its_current_id() {
    let env = Env::new();
    env.link(GAME, &env.id);
    env.facts("unreal");
    let camera = env.ok("old-game", &["--role", "camera"]);
    assert_eq!(camera["artifacts"][0]["game_slug"], GAME);
}

#[test]
fn only_the_binary_of_the_current_game_is_answered_for() {
    let env = Env::new();
    env.facts("unreal");
    env.refused(None, "GameMissing");
    env.refused(Some(""), "GameMissing");
    // There is no memory DB, and asking makes none.
    env.refused(Some(GAME), "GameBinaryNotLinked");
    assert!(!env.path("memory.db").exists());
    env.link(GAME, &"b".repeat(64));
    env.refused(Some(GAME), "GameBinaryNotLinked");
    env.refused(Some("other-game"), "GameBinaryNotLinked");

    std::fs::remove_file(env.path("session.json")).unwrap();
    env.refused(Some(GAME), "SessionMissing");
}

#[test]
fn nothing_is_written() {
    let env = Env::new();
    env.link(GAME, &env.id);
    // Without a DB every role is a miss, and none is made.
    let before = files(env.dir.path());
    let all = env.ok(GAME, &[]);
    for (role, counts) in all["roles"].as_object().unwrap() {
        assert_eq!(*counts, json!({"hits": 0, "misses": 1}), "{role}");
    }
    assert!(files(env.dir.path()) == before, "a file changed");

    env.facts("unreal");
    let before = files(env.dir.path());
    env.ok(GAME, &[]);
    env.ok(GAME, &["--role", "signature"]);
    assert!(files(env.dir.path()) == before, "a file changed");
}

#[test]
fn facts_of_an_open_db_are_seen() {
    let env = Env::new();
    env.link(GAME, &env.id);
    let _open = BinaryDb::open(&env.path("binary.db")).unwrap();
    env.facts("unreal");
    assert_eq!(env.ok(GAME, &[])["roles"]["camera"]["hits"], 1);
}

#[test]
fn a_role_is_one_of_the_known_names() {
    let env = Env::new();
    for role in ["Camera", "all", ""] {
        let (code, text) = env.run(Some(GAME), &["--role", role]);
        assert_eq!(code, 2, "{role}: {text}");
    }
    let (_, text) = env.run(Some(GAME), &["--role", "all"]);
    assert!(text.contains("active_buffer_selector"), "{text}");
}

fn signer() -> SnapshotSigner {
    SnapshotSigner::from_seed(&[7; 32])
}

/// The public routes of the real server on a loopback port, with a record of what is asked.
struct Server {
    http: Arc<tiny_http::Server>,
    worker: Option<JoinHandle<()>>,
    endpoint: String,
    memory: RestMemory<Arc<MemoryBackend>>,
    seen: Arc<Mutex<Vec<String>>>,
    /// Answers every request instead of the service.
    fake: Arc<Mutex<Option<(u16, String)>>>,
}

impl Server {
    fn new() -> Self {
        let backend = Arc::new(MemoryBackend::default());
        let limits = Limits {
            per_minute: 100,
            per_day: 100,
        };
        let key = TokenHashKey::from_bytes(&[9; 32]);
        let service = Service::new(Arc::clone(&backend), limits, key, signer(), 100_000);
        let http = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let endpoint = format!("http://{}", http.server_addr().to_ip().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let fake = Arc::new(Mutex::new(None::<(u16, String)>));
        let (server, log, other) = (Arc::clone(&http), Arc::clone(&seen), Arc::clone(&fake));
        let worker = thread::spawn(move || {
            for request in server.incoming_requests() {
                let (method, target) = (request.method().to_string(), request.url().to_string());
                log.lock().unwrap().push(format!("{method} {target}"));
                for header in request.headers() {
                    let text = header.to_string().to_lowercase();
                    for private in ["somebody", GAME, &"a".repeat(64)] {
                        assert!(!text.contains(private), "{text}");
                    }
                }
                let fake = other.lock().unwrap().clone();
                let (status, body) = fake.unwrap_or_else(|| {
                    let request = Request {
                        method: &method,
                        target: &target,
                        content_type: None,
                        cookie: None,
                        content_length: Some(0),
                        body: &mut std::io::empty(),
                    };
                    let response = service.handle(Listener::Public, request, 1);
                    (response.status, response.body)
                });
                let response = tiny_http::Response::from_string(body).with_status_code(status);
                // The client may have left.
                let _ = request.respond(response);
            }
        });
        Self {
            http,
            worker: Some(worker),
            endpoint,
            memory: RestMemory::new(backend),
            seen,
            fake,
        }
    }

    /// Publishes a first revision of an entity list for `binary`.
    fn publish(&self, binary: &str) {
        let artifact = json!({
            "schema_version": 1, "game_slug": GAME, "binary_sha256": binary,
            "module_name": "game.exe", "arch": "x64", "byte_size": 4096, "engine": "unreal",
            "artifact_role": "entity_list", "artifact_key": "entity_list/main",
            "artifact_value": {"offset": 0x2000}, "evidence_digest": "e".repeat(64),
            "revision": 1, "supersedes": null, "readiness": "validated",
            "valid_from": null, "valid_until": null,
        });
        let artifact = ArtifactEnvelope::from_json(&artifact.to_string()).unwrap();
        self.memory.submit(0, artifact).unwrap();
        self.memory.publish(&signer(), 1).unwrap();
    }

    /// The requests since the last call.
    fn seen(&self) -> Vec<String> {
        std::mem::take(&mut self.seen.lock().unwrap())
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

const LATEST: &str = "GET /v1/snapshots/latest";

/// The `[restmemory]` section for the server, and `more` lines in it.
fn section(endpoint: &str, signer: &SnapshotSigner, more: &str) -> String {
    let key = signer.public_key().0.map(|b| format!("{b:02x}")).concat();
    format!("[restmemory]\nendpoint = \"{endpoint}\"\npublic_key = \"{key}\"\n{more}\n")
}

/// A linked binary with its facts, and a server that has an entity list for it.
fn shared() -> (Env, Server) {
    let env = Env::new();
    env.link(GAME, &env.id);
    env.facts("unreal");
    let server = Server::new();
    server.publish(&env.id);
    env.configure(&section(&server.endpoint, &signer(), ""));
    (env, server)
}

impl Env {
    fn configure(&self, text: &str) {
        std::fs::write(self.path("config.toml"), text).unwrap();
    }

    fn cached(&self) -> u64 {
        let db = BinaryDb::open_read_only(&self.path("binary.db")).unwrap();
        db.unwrap().load_shared_snapshot().unwrap().0
    }

    /// The status of the sync, after checking whether the shared entity list was found. The
    /// local camera always is.
    #[track_caller]
    fn sync(&self, shared: bool) -> Value {
        let all = self.ok(GAME, &[]);
        assert_eq!(all["roles"]["camera"]["hits"], 1);
        let entities = json!({"hits": u8::from(shared), "misses": u8::from(!shared)});
        assert_eq!(all["roles"]["entity_list"], entities);
        all["sync"].clone()
    }
}

#[test]
fn a_remote_artifact_fills_a_missing_role_also_offline() {
    let (env, server) = shared();
    let found = env.ok(GAME, &["--role", "entity_list"]);
    assert_eq!(found.as_object().unwrap().len(), 2, "{found}");
    assert_eq!(found["artifacts"][0]["artifact_value"]["offset"], 0x2000);
    assert_eq!(found["artifacts"][0]["readiness"], "validated");
    let seen = server.seen();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(seen[0], LATEST);
    assert!(seen[1].starts_with("GET /v1/artifacts/"), "{seen:?}");

    // The cached snapshot is the latest, so its artifacts are not fetched again.
    assert_eq!(env.sync(true), "unchanged");
    assert_eq!(server.seen(), [LATEST]);

    drop(server);
    assert_eq!(env.sync(true), "failed");
    assert_eq!(env.cached(), 1);
}

#[test]
fn a_sync_makes_the_db_when_there_is_none() {
    let env = Env::new();
    env.link(GAME, &env.id);
    let server = Server::new();
    server.publish(&env.id);
    env.configure(&section(&server.endpoint, &signer(), "enabled = true"));
    let all = env.ok(GAME, &[]);
    assert_eq!(all["sync"], "updated");
    assert_eq!(all["roles"]["entity_list"]["hits"], 1);
}

#[test]
fn an_artifact_of_another_binary_is_not_used() {
    let env = Env::new();
    env.link(GAME, &env.id);
    env.facts("unreal");
    let server = Server::new();
    server.publish(&"b".repeat(64));
    env.configure(&section(&server.endpoint, &signer(), ""));
    assert_eq!(env.sync(false), "updated");
}

#[test]
fn nothing_is_sent_or_written_when_sync_is_off_or_not_set_up() {
    let (env, server) = shared();
    let full = section(&server.endpoint, &signer(), "");
    let without = |key: &str| -> String {
        let lines = full.lines().filter(|line| !line.starts_with(key));
        lines.map(|line| format!("{line}\n")).collect()
    };
    for (config, status) in [
        (format!("{full}enabled = false\n"), Value::Null),
        (without("endpoint"), Value::Null),
        (without("public_key"), Value::Null),
        // It may be meant to turn syncing off.
        (format!("{full}enabled = \"no\"\n"), "invalid_config".into()),
        (full.replace("http:", "ftp:"), "invalid_config".into()),
        (
            full.replace("public_key = \"", "public_key = \"0"),
            "invalid_config".into(),
        ),
    ] {
        env.configure(&config);
        let before = files(env.dir.path());
        assert_eq!(env.sync(false), status, "{config}");
        assert!(files(env.dir.path()) == before, "a file changed: {config}");
    }
    assert!(server.seen().is_empty());
}

#[test]
fn a_config_file_named_by_the_environment_decides() {
    let (env, server) = shared();
    let off = env.path("off.toml");
    std::fs::write(
        &off,
        section(&server.endpoint, &signer(), "enabled = false"),
    )
    .unwrap();
    for (config, status) in [
        (off, None),
        (env.path("missing.toml"), Some("invalid_config")),
    ] {
        let mut command = env.command(Some(GAME), &[]);
        let out = command.env("MAKINGREST_CONFIG", config).output().unwrap();
        assert!(out.status.success());
        let all: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(all.get("sync").and_then(Value::as_str), status);
    }
    assert!(server.seen().is_empty());
}

#[test]
fn nothing_is_synced_before_the_binary_is_verified() {
    let (env, server) = shared();
    env.refused(Some("other-game"), "GameBinaryNotLinked");
    env.refused(None, "GameMissing");
    assert!(server.seen().is_empty());
}

#[test]
fn a_snapshot_of_another_key_is_not_used() {
    let (env, server) = shared();
    let stranger = SnapshotSigner::from_seed(&[8; 32]);
    env.configure(&section(&server.endpoint, &stranger, ""));
    assert_eq!(env.sync(false), "failed");
    assert_eq!(server.seen(), [LATEST]);
    assert_eq!(env.cached(), 0);
}

#[test]
fn text_of_the_server_is_never_shown() {
    let (env, server) = shared();
    assert_eq!(env.sync(true), "updated");
    let private = json!({"error": "somebody", "message": "Private notes"}).to_string();
    for status in [200, 404, 500] {
        *server.fake.lock().unwrap() = Some((status, private.clone()));
        // `ok` checks the output for the private words.
        assert_eq!(env.sync(true), "failed");
        env.ok(GAME, &["--role", "entity_list"]);
    }
}
