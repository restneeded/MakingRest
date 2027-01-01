//! `goal visual-bind`, `goal visual-status`, and `goal visual-check`.

#[path = "support/envelope_check.rs"]
mod envelope_check;

use envelope_check::assert_error;
use makingrest_bindb::BinaryDb;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;

struct Env {
    dir: tempfile::TempDir,
    binary: String,
}

impl Env {
    fn new() -> Self {
        let env = Self {
            dir: tempfile::tempdir().unwrap(),
            binary: "ab".repeat(32),
        };
        let facts = json!([
            {"struct": "Camera", "field": "matrix", "address": "game.exe+0x5000", "evidence": "a"},
            {"struct": "World", "field": "entities", "address": "game.exe+0x5100", "evidence": "a"},
            {"struct": "World", "field": "local", "address": "game.exe+0x5200", "evidence": "a"},
        ]);
        env.ok(&["goal", "bind", "--batch", &facts.to_string()]);
        env.field("position", 0x30, "f32");
        env.field("health", 0x50, "f32");
        env
    }

    fn field(&self, name: &str, offset: u64, ty: &str) {
        let fact = makingrest_bindb::FactWrite {
            binary_id: self.binary.clone(),
            kind: "field".into(),
            key: format!("Entity::{name}"),
            value: json!({"offset": offset, "ty": ty}),
            status: makingrest_wbcore::FactStatus::Observed,
            confidence: makingrest_wbcore::Confidence::Medium,
            source: makingrest_wbcore::Source::new(
                "test",
                "1",
                makingrest_wbcore::source::Provenance::Derived,
            ),
            evidence: None,
            carried_from: None,
        };
        self.db().record_fact(&fact).unwrap();
    }

    fn db_path(&self) -> PathBuf {
        self.dir.path().join("binary.db")
    }

    fn db(&self) -> BinaryDb {
        BinaryDb::open(&self.db_path()).unwrap()
    }

    /// Runs a command for the binary with no session to find.
    fn run(&self, args: &[&str]) -> (i32, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
            .args(args)
            .args(["--binary", &self.binary])
            .env("MAKINGREST_HOME", self.dir.path())
            .env("MAKINGREST_WORKBENCH_DIR", self.dir.path().join("wb"))
            .env("MAKINGREST_DB", self.db_path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        (out.status.code().unwrap_or(-1), stdout)
    }

    #[track_caller]
    fn ok(&self, args: &[&str]) -> Value {
        let (exit, text) = self.run(args);
        assert_eq!(exit, 0, "{text}");
        serde_json::from_str(&text).unwrap()
    }

    #[track_caller]
    fn refuses(&self, batch: &Value, code: &str, part: &str) {
        let before = self.db().export_jsonl().unwrap();
        let (exit, text) = self.run(&["goal", "visual-bind", "--batch", &batch.to_string()]);
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_error(&value);
        assert_eq!((exit, &value["code"]), (1, &json!(code)), "{value}");
        assert!(value["message"].as_str().unwrap().contains(part), "{value}");
        assert_eq!(self.db().export_jsonl().unwrap(), before, "{part}");
    }
}

fn recipe() -> Value {
    let mut roles = vec![
        json!({"role": "view_matrix", "kind": "binding", "key": "Camera::matrix", "ty": "f32[16]", "evidence": "a,b"}),
        json!({"role": "entity_list", "kind": "binding", "key": "World::entities", "ty": "ptr", "evidence": "a"}),
        json!({"role": "list_stride", "stride": 8, "evidence": "a"}),
        json!({"role": "local_player", "kind": "binding", "key": "World::local", "ty": "ptr", "evidence": "a"}),
        json!({"role": "feet", "kind": "field", "key": "Entity::position", "ty": "f32[3]", "evidence": "a"}),
        json!({"role": "health", "kind": "field", "key": "Entity::health", "min": 0, "max": 100, "evidence": "a", "confirm": true}),
    ];
    for role in ["head_position", "armor", "team", "name", "skeleton_root"] {
        roles.push(json!({"role": role, "absent": true, "evidence": "a"}));
    }
    json!(roles)
}

#[test]
fn a_batch_makes_the_recipe_ready() {
    let env = Env::new();
    let status = env.ok(&["goal", "visual-status"]);
    assert_eq!(status["status"], "INCOMPLETE");
    assert_eq!(status["missing"].as_array().unwrap().len(), 12);

    let file = env.dir.path().join("roles.json");
    std::fs::write(&file, format!("\u{feff}{}", recipe())).unwrap();
    let bound = env.ok(&[
        "goal",
        "visual-bind",
        "--batch-file",
        file.to_str().unwrap(),
    ]);
    assert_eq!(bound["count"], 11);
    assert_eq!(bound["visual"]["status"], "READY", "{bound}");
    let of = |role: &str| {
        let facts = bound["facts"].as_array().unwrap();
        let key = format!("visual::{role}");
        facts.iter().find(|f| f["key"] == key).unwrap()
    };
    assert_eq!(of("view_matrix")["status"], "confirmed");
    assert_eq!(of("entity_list")["status"], "observed");
    assert_eq!(of("health")["status"], "confirmed");
    // The type came from the field.
    assert_eq!(of("health")["value"]["ty"], "f32");

    let status = env.ok(&["goal", "visual-status"]);
    assert_eq!(
        (&status["ok"], &status["status"]),
        (&json!(true), &json!("READY"))
    );
    assert_eq!(
        (&status["missing"], &status["invalid"]),
        (&json!([]), &json!([]))
    );
    assert_eq!(status["roles"], bound["visual"]["roles"]);
    assert_eq!(status["roles"][0]["at"], "game.exe+0x5000");
    let (exit, brief) = env.run(&["db", "brief"]);
    assert_eq!(exit, 0);
    assert!(
        brief.contains("aim INCOMPLETE\n- view_matrix = game.exe+0x5000"),
        "{brief}"
    );

    // A role is not a field to look for.
    let plan = env.ok(&["goal", "plan", "--goal", "health"]);
    assert!(!plan.to_string().contains("visual"), "{plan}");
}

#[test]
fn a_check_needs_a_ready_recipe_before_a_target() {
    let env = Env::new();
    let check = ["goal", "visual-check", "--width", "800", "--height", "400"];
    let fails = |code: &str, part: &str| {
        let (exit, text) = env.run(&check);
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_error(&value);
        assert_eq!((exit, &value["code"]), (1, &json!(code)), "{value}");
        assert!(value["message"].as_str().unwrap().contains(part), "{value}");
    };
    fails("InvalidArgument", "INCOMPLETE for overlay");
    env.ok(&["goal", "visual-bind", "--batch", &recipe().to_string()]);
    // Only now is the session's process looked for, and there is no session.
    fails("SessionMissing", "no session");
}

#[test]
fn candidates_check_their_arguments_and_the_recipe_before_a_target() {
    let env = Env::new();
    let fails = |more: &[&str], code: &str, part: &str| {
        let mut args = vec!["goal", "visual-candidates", "--width", "800"];
        args.extend(["--height", "400"]);
        args.extend(more);
        let (exit, text) = env.run(&args);
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_error(&value);
        assert_eq!((exit, &value["code"]), (1, &json!(code)), "{value}");
        assert!(value["message"].as_str().unwrap().contains(part), "{value}");
    };
    let bad = "InvalidArgument";
    let addr = ["--addr", "0x20000"];
    let with = |more: &[&'static str]| [&addr[..], more].concat();
    fails(&["--addr", "game.exe+0x10"], bad, "addr: ");
    fails(&["--addr", "0x10"], bad, "addr 0x10 cannot be");
    fails(&with(&["--entity", "x"]), bad, "entity: ");
    fails(&with(&["--links", "[[1]]"]), bad, "links: ");
    fails(&with(&["--links", "[[1, 2, 3]]"]), bad, "links: ");
    fails(
        &with(&["--links", "[[5, 5]]"]),
        bad,
        "5 is joined to itself",
    );
    fails(&with(&["--frames", "0"]), bad, "frames is 0");
    fails(&with(&["--frames", "121"]), bad, "frames is 121");
    fails(&with(&["--interval-ms", "1001"]), bad, "interval-ms is");
    fails(&addr, bad, "INCOMPLETE for overlay");
    let (exit, text) = env.run(&[
        "goal",
        "visual-finish",
        "--entity",
        "x",
        "--width",
        "800",
        "--height",
        "400",
    ]);
    assert_eq!(exit, 1, "{text}");
    let (exit, text) = env.run(&[
        "goal",
        "visual-finish",
        "--entity",
        "0x20000",
        "--width",
        "800",
        "--height",
        "400",
    ]);
    assert_eq!(exit, 1, "{text}");
    env.ok(&["goal", "visual-bind", "--batch", &recipe().to_string()]);
    fails(&addr, "SessionMissing", "no session");
}

#[test]
fn a_refused_or_failed_batch_changes_nothing() {
    let env = Env::new();
    let change = |at: usize, name: &str, value: Value| {
        let mut batch = recipe();
        batch[at][name] = value;
        batch
    };
    let bad = "InvalidArgument";
    env.refuses(&json!([]), bad, "no bindings");
    env.refuses(
        &change(5, "evidence", json!(" , ")),
        bad,
        "batch entry 5: evidence is empty",
    );
    env.refuses(
        &change(5, "address", json!("0x10")),
        bad,
        "unknown field `address`",
    );
    env.refuses(
        &change(2, "kind", json!("field")),
        bad,
        "batch entry 2: list_stride: kind and key",
    );
    env.refuses(
        &change(5, "key", json!("Entity::mana")),
        bad,
        "batch entry 5: health: this binary",
    );
    env.refuses(
        &change(5, "max", json!(-1)),
        bad,
        "batch entry 5: health: min 0 is not below",
    );

    env.db()
        .conn()
        .execute_batch(
            "CREATE TRIGGER refuse_team BEFORE INSERT ON facts WHEN NEW.key = 'visual::team'
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
        )
        .unwrap();
    env.refuses(&recipe(), "DbError", "refused by the test");
}

#[test]
fn a_path_leads_through_a_component_to_a_field() {
    let env = Env::new();
    let health = |path: Value| {
        let mut batch = recipe();
        batch[5]["path"] = path;
        batch
    };
    let bad = "InvalidArgument";
    env.refuses(
        &health(json!([])),
        bad,
        "batch entry 5: health: path is empty",
    );
    env.refuses(
        &health(json!([0x30, 0x18])),
        bad,
        "batch entry 5: health: its path ends at +0x18, but the field is at +0x50",
    );
    env.refuses(&health(json!([-1, 0x50])), bad, "");
    let mut global = recipe();
    global[0]["path"] = json!([0x30, 0x18]);
    env.refuses(&global, bad, "batch entry 0: view_matrix: it takes no path");

    let batch = health(json!([0x30, 0x50])).to_string();
    let bound = env.ok(&["goal", "visual-bind", "--batch", &batch]);
    assert_eq!(bound["visual"]["status"], "READY", "{bound}");
    assert_eq!(bound["facts"][5]["value"]["path"], json!([0x30, 0x50]));
    assert_eq!(bound["facts"][4]["value"].get("path"), None);
    let status = env.ok(&["goal", "visual-status"]);
    let of = |name: &str| {
        let roles = status["roles"].as_array().unwrap();
        roles.iter().find(|r| r["role"] == name).unwrap()
    };
    assert_eq!(of("health")["at"], "+0x30 -> +0x50");
    assert_eq!(
        of("health")["location"],
        json!({"form": "component_path", "offsets": [0x30, 0x50]})
    );
    assert_eq!(
        of("world_position")["location"],
        json!({"form": "offset", "offset": 0x30})
    );
}

#[test]
fn only_the_entity_list_can_be_sparse() {
    let env = Env::new();
    let sparse = |at: usize, value: Value| {
        let mut batch = recipe();
        batch[at]["sparse"] = value;
        batch
    };
    for (at, role) in [
        (0, "view_matrix"),
        (2, "list_stride"),
        (3, "local_player"),
        (5, "health"),
    ] {
        let part = format!("batch entry {at}: {role}: it takes no sparse");
        env.refuses(&sparse(at, json!(true)), "InvalidArgument", &part);
    }
    env.refuses(&sparse(1, json!(1)), "InvalidArgument", "");

    let list = |value: Value| {
        let batch = sparse(1, value).to_string();
        let bound = env.ok(&["goal", "visual-bind", "--batch", &batch]);
        assert_eq!(bound["visual"]["status"], "READY", "{bound}");
        let status = env.ok(&["goal", "visual-status"]);
        let stored = bound["facts"][1]["value"].get("sparse").cloned();
        (stored, status["roles"][1].get("sparse").cloned())
    };
    assert_eq!(list(json!(true)), (Some(json!(true)), Some(json!(true))));
    assert_eq!(list(json!(false)), (None, None));
}

#[test]
fn visibility_is_bound_and_reported_apart_from_other_roles() {
    let env = Env::new();
    let feature = |name: &str| env.ok(&["goal", "visual-status", "--feature", name]);
    assert_eq!(feature("chams")["status"], "INCOMPLETE");
    env.ok(&["goal", "visual-bind", "--batch", &recipe().to_string()]);
    assert_eq!(feature("overlay")["status"], "READY");
    let status = feature("chams");
    assert_eq!(status["status"], "VISIBILITY_MISSING", "{status}");
    // This game has no skeleton, so there are no bones to see one by one.
    assert_eq!(
        status["missing"],
        json!(["visibility", "visibility_generation"])
    );
    assert_eq!(feature("aim")["status"], "INCOMPLETE");
    let (exit, _) = env.run(&["goal", "visual-status", "--feature", "radar"]);
    assert_ne!(exit, 0);

    let roles = |age: u64| {
        json!([
            {"role": "visibility", "kind": "field", "key": "Entity::seen", "ty": "u32", "evidence": "a"},
            {"role": "visibility_timestamp", "kind": "field", "key": "Entity::seen_at", "ty": "f32", "max_age_ms": age, "evidence": "a"},
        ])
    };
    let bad = "InvalidArgument";
    env.refuses(&roles(250), bad, "this binary has no field fact");
    env.field("seen", 0x80, "u32");
    env.field("seen_at", 0x84, "f32");
    env.refuses(
        &roles(60_000),
        bad,
        "batch entry 1: visibility_generation: it needs max_age_ms",
    );
    let trigger = |sql: &str| env.db().conn().execute_batch(sql).unwrap();
    trigger(
        "CREATE TRIGGER refuse_time BEFORE INSERT ON facts
         WHEN NEW.key = 'visual::visibility_generation'
         BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
    );
    env.refuses(&roles(250), "DbError", "refused by the test");
    trigger("DROP TRIGGER refuse_time;");

    let bound = env.ok(&["goal", "visual-bind", "--batch", &roles(250).to_string()]);
    assert_eq!(bound["visual"]["status"], "READY", "{bound}");
    // The recipe is for chams now, and says so without being asked.
    let status = env.ok(&["goal", "visual-status"]);
    assert_eq!(
        (&status["feature"], &status["visibility"]),
        (&json!("chams"), &json!("READY"))
    );
}
