//! `db artifacts`: what it answers, what it keeps to itself, and that it only reads.

use makingrest_bindb::{BinaryDb, BinaryRow, FactWrite};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{BinaryInfo, Confidence, FactStatus, Mode, Source, WorkbenchSession};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const GAME: &str = "example-game";

struct Env {
    dir: tempfile::TempDir,
    id: String,
}

impl Env {
    /// A session on a binary, with no DB yet.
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

    fn run(&self, game: Option<&str>, args: &[&str]) -> (i32, String) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"));
        command
            .args(["db", "artifacts"])
            .args(args)
            .env("MAKINGREST_HOME", self.dir.path())
            .env("MAKINGREST_WORKBENCH_DIR", self.dir.path())
            .env("MAKINGREST_DB", self.path("binary.db"))
            .env_remove("MAKINGREST_GAME_ID");
        if let Some(game) = game {
            command.env("MAKINGREST_GAME_ID", game);
        }
        let out = command.output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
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
