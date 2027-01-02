//! `artifact import|status|inspect`: what is stored of a dump, what is refused, and that
//! nothing else of the DB changes.

#[path = "support/envelope_check.rs"]
mod envelope_check;

use envelope_check::assert_error;
use makingrest_bindb::{BinaryDb, FactWrite};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{
    BinaryInfo, Confidence, FactStatus, Mode, Source, WorkbenchSession, menu::sha256_hex,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const GAME: &str = "example-game";

struct Env(tempfile::TempDir);

impl Env {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) -> String {
        let path = self.path(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_str().unwrap().into()
    }

    fn fixture(&self, name: &str) -> String {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/dumps");
        self.write(name, std::fs::read(root.join(name)).unwrap())
    }

    fn run(&self, args: &[&str]) -> (i32, Value) {
        let out = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
            .arg("artifact")
            .args(args)
            .current_dir(self.0.path())
            .env("MAKINGREST_HOME", self.0.path())
            .env("MAKINGREST_WORKBENCH_DIR", self.0.path())
            .env("MAKINGREST_DB", self.path("binary.db"))
            .env_remove("MAKINGREST_CONFIG")
            .env_remove("MAKINGREST_GAME_ID")
            .env_remove("MAKINGREST_RUN_ID")
            .output()
            .unwrap();
        let value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
        (out.status.code().unwrap(), value)
    }

    #[track_caller]
    fn ok(&self, args: &[&str]) -> Value {
        let (code, value) = self.run(args);
        assert_eq!(code, 0, "{value}");
        assert_eq!(value["ok"], true, "{value}");
        value
    }

    #[track_caller]
    fn refused(&self, args: &[&str], code: &str) -> Value {
        let (exit, value) = self.run(args);
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
        value
    }

    #[track_caller]
    fn import(&self, file: &str, more: &[&str]) -> Value {
        self.ok(&import_args(file, more))
    }

    /// Every entry of a list, read `limit` at a time.
    #[track_caller]
    fn all(&self, args: &[&str], list: &str, limit: usize) -> Vec<Value> {
        let size = limit.to_string();
        let mut after = "0".to_string();
        let mut out = Vec::new();
        loop {
            let mut args = args.to_vec();
            args.extend(["--limit", &size, "--after", &after]);
            let page = self.ok(&args);
            let items = page[list].as_array().unwrap();
            assert!(items.len() <= limit, "{page}");
            out.extend(items.iter().cloned());
            match page["next"].as_u64() {
                Some(next) => {
                    assert_eq!(items.len(), limit, "{page}");
                    after = next.to_string();
                }
                None => return out,
            }
        }
    }
}

fn import_args<'a>(file: &'a str, more: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["import", "--file", file, "--game", GAME];
    args.extend(more);
    args
}

fn id(value: &Value) -> String {
    value["artifact_id"].as_str().unwrap().into()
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
fn an_import_keeps_where_the_dump_is_from_and_is_stored_once() {
    let env = Env::new();
    let file = env.fixture("zircon-mini.json");
    let bytes = std::fs::read(&file).unwrap();
    let args = ["--module", "Game.exe", "--build", "1.2"];
    let first = env.import(&file, &args);
    assert_eq!(first["created"], true);
    assert_eq!(first["classification"], "generated_layout");
    assert_eq!(
        first["identity"],
        json!({"kind": "engine_dump", "game": GAME, "module": "Game.exe", "build": "1.2"})
    );
    assert_eq!(
        first["source"],
        json!({"tool": "zircon", "version": "0.10.0", "sha256": sha256_hex(&bytes),
               "name": "zircon-mini.json", "bytes": bytes.len()})
    );

    let again = env.import(&file, &args);
    assert_eq!(again["created"], false);
    assert_eq!(id(&again), id(&first));
    let shown = env.ok(&["inspect", &id(&first), "--section", "validations"]);
    let validations = shown["items"].as_array().unwrap();
    assert_eq!(validations.len(), 1, "{shown}");
    let validation = &validations[0]["validation"];
    assert_eq!(validation["check"], "generated_layout");
    assert_eq!(validation["outcome"], "passed");
    assert_eq!(validation["evidence_sha256"], first["source"]["sha256"]);

    // Another commit of the tool is another source.
    let other = env.import(
        &file,
        &[
            "--build",
            "1.2",
            "--source-tool",
            "own",
            "--source-version",
            "3",
            "--source-commit",
            "abc123",
        ],
    );
    assert_ne!(id(&other), id(&first));
    assert_eq!(other["source"]["tool"], "own");
    assert_eq!(other["source"]["version"], "3");
    assert_eq!(other["source"]["commit"], "abc123");
}

#[test]
fn a_dump_without_any_layout_is_only_a_candidate() {
    let env = Env::new();
    for (name, model) in [
        (
            "enums.json",
            json!({"engine": "unreal", "source": "tool@1", "classes": [],
                   "enums": [{"name": "ETeam", "values": [["Blue", 0]]}]}),
        ),
        (
            "names.json",
            json!({"engine": "unreal", "source": "tool@1",
                   "classes": [{"name": "Player", "fields": [{"name": "health", "ty": "f32"}]}]}),
        ),
    ] {
        let file = env.write(name, model.to_string());
        let stored = env.import(&file, &["--asset", "teams"]);
        assert_eq!(stored["classification"], "imported_candidate", "{name}");
        let shown = env.ok(&["inspect", &id(&stored)]);
        assert_eq!(
            shown["status"]["checks"],
            json!({"imported_candidate": "passed"})
        );
    }
}

#[test]
fn status_is_filtered_by_game_and_module_and_paged() {
    let env = Env::new();
    let none = env.ok(&["status"]);
    assert_eq!(none["artifacts"], json!([]));
    assert!(!env.path("binary.db").exists(), "status made a DB");

    let file = env.fixture("zircon-mini.json");
    let a = id(&env.import(&file, &["--build", "1", "--module", "a.dll"]));
    let b = id(&env.import(&file, &["--build", "1", "--module", "b.dll"]));
    let other = env.ok(&[
        "import", "--file", &file, "--game", "other", "--build", "1", "--module", "a.dll",
    ]);
    let other = id(&other);
    let ids = |args: &[&str]| -> Vec<String> {
        let found = env.all(args, "artifacts", 1);
        found.iter().map(|one| id(&one["artifact"])).collect()
    };
    assert_eq!(ids(&["status"]), [a.clone(), b.clone(), other.clone()]);
    assert_eq!(ids(&["status", "--game", GAME]), [a.clone(), b]);
    assert_eq!(ids(&["status", "--module", "a.dll"]), [a.clone(), other]);
    assert_eq!(ids(&["status", "--game", GAME, "--module", "a.dll"]), [a]);
    assert!(ids(&["status", "--game", "Example-Game"]).is_empty());
}

#[test]
fn every_list_of_an_artifact_is_paged() {
    let env = Env::new();
    // Bases that are missing give diagnostics.
    let classes: Vec<Value> = (0..5)
        .map(|at| json!({"name": format!("C{at}"), "parent": format!("Missing{at}"), "size": 8}))
        .collect();
    let model = json!({"engine": "unreal", "source": "tool@1", "classes": classes});
    let file = env.write("model.json", model.to_string());
    let stored = env.import(&file, &["--build", "1"]);
    assert_eq!(stored["node_count"], 6);
    assert_eq!(stored["edge_count"], 5);
    assert_eq!(stored["diagnostic_count"], 5);
    let id = id(&stored);
    for (section, count) in [
        ("nodes", 6),
        ("edges", 5),
        ("diagnostics", 5),
        ("validations", 1),
    ] {
        let args = ["inspect", &id, "--section", section];
        let whole = env.ok(&args);
        assert_eq!(whole["section"], section);
        assert_eq!(whole["next"], Value::Null);
        let whole = whole["items"].as_array().unwrap();
        assert_eq!(whole.len(), count, "{section}");
        for limit in [1, 2, 5] {
            assert_eq!(env.all(&args, "items", limit), *whole, "{section} {limit}");
        }
        let mut past = args.to_vec();
        past.extend(["--after", "1000"]);
        assert_eq!(env.ok(&past)["items"], json!([]), "{section}");
    }
    for limit in ["0", "201"] {
        let (code, _) = env.run(&["inspect", &id, "--limit", limit]);
        assert_eq!(code, 2, "{limit}");
    }
}

#[test]
fn an_unknown_artifact_is_not_an_empty_one() {
    let env = Env::new();
    let unknown = "0".repeat(64);
    env.refused(&["inspect", &unknown], "RegistryArtifactNotFound");
    assert!(!env.path("binary.db").exists(), "inspect made a DB");
    let file = env.fixture("zircon-mini.json");
    env.import(&file, &["--build", "1"]);
    env.refused(&["inspect", &unknown], "RegistryArtifactNotFound");
}

#[test]
fn refused_files_make_no_db() {
    let env = Env::new();
    let large = env.write("large.json", "{");
    let source = std::fs::File::options().write(true).open(&large).unwrap();
    source.set_len(64 * 1024 * 1024 + 1).unwrap();
    drop(source);
    let program = env.write("Assembly-CSharp.dll", b"MZ\x90\0");
    let binary = env.write("dump.json", [0xff, 0xfe]);
    // The dump next to it must not be read in its place.
    env.fixture("il2cpp-dump.cs");
    std::fs::rename(env.path("il2cpp-dump.cs"), env.path("dump.cs")).unwrap();
    let script = env.write("script.json", r#"{"ScriptMethod": []}"#);
    let missing = env.path("missing.json");
    for (file, code) in [
        (large.as_str(), "FileTooLarge"),
        (&program, "DumpImportInvalid"),
        (&binary, "DumpImportInvalid"),
        (&script, "DumpImportInvalid"),
        (missing.to_str().unwrap(), "FileReadFailed"),
    ] {
        env.refused(&import_args(file, &["--build", "1"]), code);
    }
    assert!(!env.path("binary.db").exists());
}

#[test]
fn files_next_to_an_il2cpp_dump_do_not_change_its_artifact() {
    let env = Env::new();
    env.fixture("il2cpp-dump.cs");
    let file = env.path("dump.cs");
    std::fs::rename(env.path("il2cpp-dump.cs"), &file).unwrap();
    let file = file.to_str().unwrap();
    let alone = env.import(file, &["--build", "1"]);
    assert_eq!(alone["classification"], "generated_layout");

    let script = json!({
        "ScriptMethod": [],
        "ScriptMetadata": [{"Address": 4096, "Name": "Player_TypeInfo", "Signature": "Player_c*"}],
    });
    env.write("script.json", script.to_string());
    env.write("il2cpp.h", "struct Player_Fields {\n};\n");
    // An import that reads the files next to the dump refuses this script.json.
    let beside = makingrest_dump::import_file(Path::new(file)).unwrap_err();
    assert!(beside.to_string().contains("script.json"), "{beside}");

    let again = env.import(file, &["--build", "1"]);
    assert_eq!(again["created"], false);
    assert_eq!(id(&again), id(&alone));
}

#[test]
fn a_dump_of_another_binary_is_refused() {
    let env = Env::new();
    let (own, other) = ("a".repeat(64), "b".repeat(64));
    let model = |binary: &str| {
        json!({"engine": "unreal", "source": "tool@1", "binary_id": binary,
               "classes": [{"name": "Player", "size": 8}]})
        .to_string()
    };
    let file = env.write("model.json", model(&own));
    let error = env.refused(
        &import_args(&file, &["--module", "Game.exe", "--binary", &other]),
        "ArtifactBinaryConflict",
    );
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains(&own) && message.contains(&other),
        "{error}"
    );
    let odd = env.write("odd.json", model("Game.exe"));
    env.refused(&import_args(&odd, &["--build", "1"]), "DumpImportInvalid");
    assert!(!env.path("binary.db").exists());

    // The case of a hash does not matter, and the one in the dump is enough.
    let named = env.import(&file, &["--binary", &own.to_uppercase()]);
    let unnamed = env.import(&file, &[]);
    assert_eq!(unnamed["identity"]["binary_sha256"], own.as_str());
    assert_eq!(id(&unnamed), id(&named));
}

#[test]
fn the_session_never_says_what_a_dump_is_of() {
    let env = Env::new();
    let mut session = WorkbenchSession::new(Mode::External);
    session.binary = Some(BinaryInfo {
        path: "C:\\Game\\Game.exe".into(),
        sha256: "a".repeat(64),
        size: 4096,
        arch: None,
        image_base: None,
        pe_timestamp: None,
    });
    session.save(&env.path("session.json")).unwrap();
    let file = env.fixture("zircon-mini.json");
    for more in [&[][..], &["--module", "Game.exe"]] {
        env.refused(&import_args(&file, more), "InvalidArgument");
    }
    let stored = env.import(&file, &["--build", "1"]);
    assert_eq!(
        stored["identity"],
        json!({"kind": "engine_dump", "game": GAME, "build": "1"})
    );
    // The game must be given too.
    let (code, _) = env.run(&["import", "--file", &file, "--build", "1"]);
    assert_eq!(code, 2);
}

#[test]
fn dependencies_must_be_stored() {
    let env = Env::new();
    let file = env.fixture("zircon-mini.json");
    let base = id(&env.import(&file, &["--build", "1"]));
    let depends = format!("base={base}");
    let stored = env.import(&file, &["--build", "2", "--depends", &depends]);
    let shown = env.ok(&["inspect", &id(&stored)]);
    assert_eq!(
        shown["dependencies"],
        json!([{"role": "base", "artifact_id": base}])
    );

    let missing = format!("base={}", "0".repeat(64));
    env.refused(
        &import_args(&file, &["--build", "3", "--depends", &missing]),
        "RegistryDependencyMissing",
    );
    for text in ["base", "=", &base] {
        let (code, _) = env.run(&import_args(&file, &["--build", "3", "--depends", text]));
        assert_eq!(code, 2, "{text}");
    }
    assert_eq!(env.all(&["status"], "artifacts", 50).len(), 2);
}

#[test]
fn imports_leave_the_facts_and_reads_leave_every_file() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let mut db = BinaryDb::open(&env.path("binary.db")).unwrap();
    db.record_fact(&FactWrite {
        binary_id: binary.clone(),
        kind: "field".into(),
        key: "Player::health".into(),
        value: json!({"offset": 4}),
        status: FactStatus::Confirmed,
        confidence: Confidence::High,
        source: Source::new("test", "1", Provenance::Derived),
        evidence: None,
        carried_from: None,
    })
    .unwrap();
    drop(db);
    // The facts with their revisions and sources, and the binaries.
    let facts = || {
        let db = BinaryDb::open_read_only(&env.path("binary.db"))
            .unwrap()
            .unwrap();
        let count = |table: &str| -> i64 {
            let sql = format!("SELECT COUNT(*) FROM {table}");
            db.conn().query_row(&sql, [], |row| row.get(0)).unwrap()
        };
        let counts = ["binaries", "facts", "fact_revisions", "fact_sources"].map(count);
        (counts, json!(db.facts(&binary).unwrap()))
    };
    let before = facts();
    let file = env.fixture("zircon-mini.json");
    let stored = id(&env.import(&file, &["--binary", &binary]));
    assert_eq!(facts(), before);

    let before = files(env.0.path());
    env.ok(&["status", "--game", GAME]);
    for section in ["nodes", "edges", "diagnostics", "validations"] {
        env.ok(&["inspect", &stored, "--section", section]);
    }
    assert!(files(env.0.path()) == before, "a file changed");
}

/// A DB from before the registry is read as one without artifacts, and is not migrated.
#[test]
fn reads_do_not_migrate_an_older_db() {
    let env = Env::new();
    let db = BinaryDb::open(&env.path("binary.db")).unwrap();
    for table in [
        "validations",
        "diagnostics",
        "edges",
        "transforms",
        "nodes",
        "dependencies",
        "artifacts",
    ] {
        let sql = format!("DROP TABLE registry_{table}");
        db.conn().execute_batch(&sql).unwrap();
    }
    drop(db);
    let before = files(env.0.path());
    assert_eq!(env.ok(&["status"])["artifacts"], json!([]));
    env.refused(&["inspect", &"0".repeat(64)], "RegistryArtifactNotFound");
    assert!(files(env.0.path()) == before, "a file changed");
}
