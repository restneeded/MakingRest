//! `goal bind`: one binding, or a batch that is stored whole or not at all.

#[path = "support/envelope_check.rs"]
mod envelope_check;

use envelope_check::assert_error;
use makingrest_bindb::{BinaryDb, FactRecord, FactWrite};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Confidence, FactStatus, Source};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;

struct Env {
    dir: tempfile::TempDir,
    binary: String,
}

impl Env {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            binary: "ab".repeat(32),
        }
    }

    fn db_path(&self) -> PathBuf {
        self.dir.path().join("binary.db")
    }

    fn db(&self) -> BinaryDb {
        BinaryDb::open(&self.db_path()).unwrap()
    }

    fn bindings(&self) -> Vec<FactRecord> {
        self.db().facts_of_kind(&self.binary, "binding").unwrap()
    }

    /// Runs `goal bind` with no session to find.
    fn bind(&self, args: &[&str]) -> (i32, Value) {
        let out = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
            .args(["goal", "bind"])
            .args(args)
            .env("MAKINGREST_HOME", self.dir.path())
            .env("MAKINGREST_WORKBENCH_DIR", self.dir.path().join("wb"))
            .env("MAKINGREST_DB", self.db_path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
            let stderr = String::from_utf8_lossy(&out.stderr);
            panic!("{args:?}: {e}\nstdout:\n{stdout}\nstderr:\n{stderr}")
        });
        (out.status.code().unwrap_or(-1), value)
    }

    #[track_caller]
    fn ok(&self, args: &[&str]) -> Value {
        let (exit, value) = self.bind(&[args, &["--binary", &self.binary]].concat());
        assert_eq!(exit, 0, "{value}");
        assert_eq!(value["ok"], true);
        assert_eq!(value["binary_id"], self.binary);
        value
    }

    /// The batch is refused and the message has `part` in it.
    #[track_caller]
    fn refuses(&self, batch: &Value, part: &str) {
        let (exit, value) = self.bind(&["--batch", &batch.to_string(), "--binary", &self.binary]);
        assert_error(&value);
        assert_eq!(exit, 1, "{value}");
        assert_eq!(value["code"], "InvalidArgument", "{value}");
        assert!(value["message"].as_str().unwrap().contains(part), "{value}");
    }
}

fn entry(field: &str, address: &str, evidence: &str) -> Value {
    json!({"struct": "Player", "field": field, "address": address, "evidence": evidence})
}

fn single<'a>(field: &'a str, address: &'a str, evidence: &'a str) -> [&'a str; 8] {
    [
        "--struct",
        "Player",
        "--field",
        field,
        "--address",
        address,
        "--evidence",
        evidence,
    ]
}

/// A fact without what differs between two runs: row, times, and the command line.
fn stable(fact: &Value) -> Value {
    let mut fact = fact.clone();
    let fields = fact.as_object_mut().unwrap();
    for key in ["id", "created_at", "updated_at"] {
        assert!(fields.remove(key).is_some(), "no {key}");
    }
    for source in fact["sources"].as_array_mut().unwrap() {
        let source = source.as_object_mut().unwrap();
        assert!(source.remove("at").is_some());
        assert!(source.remove("command").is_some());
    }
    fact
}

fn record_field(env: &Env, key: &str, value: Value) {
    env.db()
        .record_fact(&FactWrite {
            binary_id: env.binary.clone(),
            kind: "field".into(),
            key: key.into(),
            value,
            status: FactStatus::Observed,
            confidence: Confidence::Medium,
            source: Source::new("test", "1", Provenance::Derived),
            evidence: None,
            carried_from: None,
        })
        .unwrap();
}

#[test]
fn a_batch_stores_what_the_same_single_binds_store() {
    let (one_by_one, together) = (Env::new(), Env::new());
    for env in [&one_by_one, &together] {
        record_field(env, "Player::health", json!({"offset": 16, "ty": "f32"}));
        // Both ways have to add a revision to a binding that exists.
        env.ok(&single("ammo", "0x1000", "old-read"));
    }
    let requests = [
        ("health", "game.exe+0x10", "before, after"),
        ("ammo", "0x2000", "read-1"),
        ("armor", "game.exe+0x30", "read-2"),
    ];
    let expected: Vec<Value> = requests
        .iter()
        .map(|(field, address, evidence)| {
            let mut args = single(field, address, evidence).to_vec();
            if *field == "armor" {
                args.push("--confirm");
            }
            stable(&one_by_one.ok(&args)["fact"])
        })
        .collect();

    let mut batch = requests.map(|(field, address, evidence)| entry(field, address, evidence));
    batch[2]["confirm"] = json!(true);
    let bound = together.ok(&["--batch", &json!(batch).to_string()]);
    assert_eq!(bound["count"], 3);
    let results = bound["results"].as_array().unwrap();
    let keys: Vec<&Value> = results.iter().map(|r| &r["key"]).collect();
    assert_eq!(keys, ["Player::health", "Player::ammo", "Player::armor"]);
    let got: Vec<Value> = results.iter().map(|r| stable(&r["fact"])).collect();
    assert_eq!(got, expected);

    // What was printed is what is stored.
    for result in results {
        let id = result["fact"]["id"].as_i64().unwrap();
        let stored = together.db().fact_by_id(id).unwrap().unwrap();
        assert_eq!(json!(stored), result["fact"]);
    }
    let ammo = results[1]["fact"]["id"].as_i64().unwrap();
    assert_eq!(together.db().explain(ammo).unwrap().revisions.len(), 2);
    assert_eq!(together.bindings().len(), 3);
}

#[test]
fn a_batch_can_come_from_a_file_with_a_byte_order_mark() {
    let env = Env::new();
    let file = env.dir.path().join("batch.json");
    let batch = json!([entry("health", "0x10", "a,b"), entry("ammo", "0x20", "a,b")]);
    std::fs::write(&file, format!("\u{feff}{batch}")).unwrap();
    let bound = env.ok(&["--batch-file", file.to_str().unwrap()]);
    assert_eq!(bound["count"], 2);
    assert_eq!(env.bindings().len(), 2);

    let (exit, value) = env.bind(&["--batch-file", "no-such-file.json"]);
    assert_error(&value);
    assert_eq!((exit, &value["code"]), (1, &json!("FileReadFailed")));
}

#[test]
fn one_invalid_entry_leaves_every_binding_as_it_was() {
    let env = Env::new();
    env.ok(&single("health", "0x10", "before,after"));
    let before = env.db().export_jsonl().unwrap();
    let good = || entry("health", "0x99", "before,after");
    let mut no_evidence = entry("ammo", "0x20", "x");
    no_evidence.as_object_mut().unwrap().remove("evidence");
    let mut unknown = entry("ammo", "0x20", "x");
    unknown["binary"] = json!(env.binary);
    for (bad, part) in [
        (entry("ammo", "nowhere", "a,b"), "batch entry 1: "),
        (
            entry("ammo", "0x20", " , "),
            "batch entry 1: evidence is empty",
        ),
        (no_evidence, "missing field `evidence`"),
        (unknown, "unknown field `binary`"),
        (
            json!(["Player", "ammo", "0x20", "x"]),
            "not a JSON array of objects",
        ),
    ] {
        env.refuses(&json!([good(), bad, entry("armor", "0x30", "a,b")]), part);
        assert_eq!(env.db().export_jsonl().unwrap(), before, "{part}");
    }
    env.refuses(&json!([]), "no bindings");
    env.refuses(&good(), "not a JSON array of objects");
    assert_eq!(env.db().export_jsonl().unwrap(), before);
}

#[test]
fn a_write_that_fails_midway_rolls_the_batch_back() {
    let env = Env::new();
    env.ok(&single("health", "0x10", "before,after"));
    let before = env.db().export_jsonl().unwrap();
    env.db()
        .conn()
        .execute_batch(
            "CREATE TRIGGER refuse_ammo BEFORE INSERT ON facts WHEN NEW.key = 'Player::ammo'
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
        )
        .unwrap();
    let batch = json!([
        entry("health", "0x99", "before,after"),
        entry("armor", "0x30", "before,after"),
        entry("ammo", "0x20", "before,after"),
    ]);
    let (exit, value) = env.bind(&["--batch", &batch.to_string(), "--binary", &env.binary]);
    assert_error(&value);
    assert_eq!((exit, &value["code"]), (1, &json!("DbError")), "{value}");
    assert!(
        value["message"]
            .as_str()
            .unwrap()
            .contains("refused by the test")
    );
    assert_eq!(env.db().export_jsonl().unwrap(), before);
}

#[test]
fn duplicate_keys_in_a_batch_are_refused() {
    let env = Env::new();
    let batch = json!([
        entry("health", "0x10", "a,b"),
        entry("ammo", "0x20", "a,b"),
        entry("health", "0x30", "a,b"),
    ]);
    env.refuses(&batch, "batch entries 0 and 2 both bind Player::health");
    assert!(env.bindings().is_empty());
}

#[test]
fn a_single_bind_keeps_its_output_and_rules() {
    let env = Env::new();
    record_field(&env, "Player::health", json!({"offset": 16, "ty": "f32"}));
    let bound = env.ok(&single("health", "game.exe+0x10", "read-1"));
    let keys: Vec<&String> = bound.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["binary_id", "fact", "ok"]);
    let fact = &bound["fact"];
    assert_eq!(fact["kind"], "binding");
    assert_eq!(fact["key"], "Player::health");
    assert_eq!(fact["revision"], 1);
    assert_eq!(fact["status"], "observed");
    assert_eq!(fact["confidence"], "medium");
    assert_eq!(fact["value"]["offset"], 16);
    assert_eq!(fact["value"]["ty"], "f32");
    assert_eq!(fact["value"]["evidence"], json!(["read-1"]));
    assert_eq!(fact["value"]["address"]["module"], "game.exe");
    let twice = env.ok(&single("health", "game.exe+0x10", "before,after"));
    assert_eq!(twice["fact"]["status"], "confirmed");
    assert_eq!(twice["fact"]["confidence"], "high");
    assert_eq!(twice["fact"]["revision"], 2);
    assert_eq!(twice["fact"]["sources"][0]["evidence"], "before, after");

    // Without a session or --binary there is nothing to bind to, whatever else is wrong.
    let (exit, value) = env.bind(&single("health", "nowhere", "x"));
    assert_eq!((exit, &value["code"]), (1, &json!("SessionMissing")));

    // Refused by the command line: a missing option, or both forms at once.
    let batch = json!([entry("ammo", "0x20", "a,b")]).to_string();
    let args = single("health", "0x10", "a,b");
    for args in [
        &args[..6],
        &args[2..],
        &["--binary", &env.binary],
        &[&args[..], &["--batch", &batch]].concat(),
        &["--batch", &batch, "--confirm"],
        &["--batch", &batch, "--batch-file", "x.json"],
    ] {
        let (exit, value) = env.bind(args);
        assert_error(&value);
        assert_eq!(
            (exit, &value["code"]),
            (2, &json!("InvalidArgument")),
            "{args:?}"
        );
    }
    assert_eq!(env.bindings().len(), 1);
}
