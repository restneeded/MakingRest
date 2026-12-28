//! `dump import --batch-file`: several dumps of one binary, stored whole or not at all.

#[path = "support/envelope_check.rs"]
mod envelope_check;

use envelope_check::assert_error;
use makingrest_bindb::BinaryDb;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        let env = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        // Not a real module, so nothing says that a dump is about another build of it.
        std::fs::write(env.binary(), "the same in every test").unwrap();
        env
    }

    /// Named so that IL2CPP metadata is kept for it.
    fn binary(&self) -> PathBuf {
        self.dir.path().join("GameAssembly.dll")
    }

    fn db(&self) -> BinaryDb {
        BinaryDb::open(&self.dir.path().join("binary.db")).unwrap()
    }

    /// Runs `dump import` with no session to find.
    fn import(&self, args: &[&str]) -> (i32, Value) {
        let out = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
            .args(["dump", "import"])
            .args(args)
            .env("MAKINGREST_HOME", self.dir.path())
            .env("MAKINGREST_WORKBENCH_DIR", self.dir.path().join("wb"))
            .env("MAKINGREST_DB", self.dir.path().join("binary.db"))
            .env_remove("MAKINGREST_RUN_ID")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
            let stderr = String::from_utf8_lossy(&out.stderr);
            panic!("{args:?}: {e}\nstdout:\n{stdout}\nstderr:\n{stderr}")
        });
        (out.status.code().unwrap_or(-1), value)
    }

    fn single(&self, file: &Path) -> Value {
        let binary = self.binary();
        let args = ["--file", text(file), "--binary", text(&binary)];
        let (exit, value) = self.import(&args);
        assert_eq!(exit, 0, "{value}");
        value
    }

    /// Imports a batch file with this text.
    fn batch(&self, batch: &str) -> (i32, Value) {
        let file = self.dir.path().join("batch.json");
        std::fs::write(&file, batch).unwrap();
        let binary = self.binary();
        self.import(&["--batch-file", text(&file), "--binary", text(&binary)])
    }

    #[track_caller]
    fn batch_ok(&self, files: &[PathBuf]) -> Value {
        let (exit, value) = self.batch(&json!(files).to_string());
        assert_eq!(exit, 0, "{value}");
        assert_eq!(value["ok"], true);
        value
    }

    #[track_caller]
    fn refuses(&self, batch: &str, code: &str, part: &str) {
        let (exit, value) = self.batch(batch);
        assert_error(&value);
        assert_eq!((exit, &value["code"]), (1, &json!(code)), "{value}");
        assert!(value["message"].as_str().unwrap().contains(part), "{value}");
    }

    /// Writes a dump with one class of the given fields.
    fn dump(&self, name: &str, engine: Option<&str>, class: &str, fields: &[&str]) -> PathBuf {
        let fields: Vec<Value> = fields
            .iter()
            .enumerate()
            .map(|(at, field)| json!({"name": field, "offset": at * 4, "ty": "u32", "size": 4}))
            .collect();
        let mut dump = json!({"classes": [{"name": class, "size": 64, "fields": fields}]});
        if let Some(engine) = engine {
            dump["engine"] = json!(engine);
        }
        let path = self.dir.path().join(name);
        std::fs::write(&path, dump.to_string()).unwrap();
        path
    }

    /// Every stored revision in the order it was written, without times and command lines.
    fn rows(&self) -> Vec<Value> {
        let db = self.db();
        let mut query = db
            .conn()
            .prepare(
                "SELECT json_array(f.id, r.id, s.id, f.binary_id, f.kind, f.key, r.revision,
                        r.value_json, r.status, r.confidence, r.carried_from, s.tool, s.version,
                        s.command IS NULL, s.run_id, s.session_id, s.evidence, s.provenance)
                 FROM fact_revisions r
                 JOIN facts f ON f.id = r.fact_id
                 JOIN fact_sources s ON s.fact_id = r.fact_id AND s.revision = r.revision
                 ORDER BY r.id",
            )
            .unwrap();
        let rows = query.query_map([], |row| row.get::<_, String>(0)).unwrap();
        rows.map(|row| serde_json::from_str(&row.unwrap()).unwrap())
            .collect()
    }

    fn engine(&self) -> Option<String> {
        let binaries = self.db().binaries().unwrap();
        assert_eq!(binaries.len(), 1);
        binaries[0].engine.clone()
    }

    /// The files kept for pseudocode, by folder and name.
    fn cache(&self) -> BTreeMap<String, Vec<u8>> {
        let cache = self.dir.path().join("cache");
        let mut out = BTreeMap::new();
        for kind in ["unreal", "il2cpp"] {
            let Ok(files) = std::fs::read_dir(cache.join(kind)) else {
                continue;
            };
            for file in files {
                let file = file.unwrap();
                let name = format!("{kind}/{}", file.file_name().to_str().unwrap());
                out.insert(name, std::fs::read(file.path()).unwrap());
            }
        }
        out
    }
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn fixture(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/dumps")
        .join(name);
    assert!(path.is_file(), "{}", path.display());
    path
}

/// The list of function names of one binary, and its metadata for RestDecomp.
#[track_caller]
fn assert_unreal_files<'a>(files: impl Iterator<Item = &'a String>) {
    let files: Vec<&str> = files.filter_map(|f| f.strip_prefix("unreal/")).collect();
    let [metadata, names] = files[..] else {
        panic!("{files:?}");
    };
    let binary = names.strip_suffix(".tsv").unwrap();
    assert_eq!(metadata, format!("{binary}.meta.tsv"));
}

#[test]
fn a_batch_stores_what_the_same_single_imports_store() {
    let (one_by_one, together) = (Env::new(), Env::new());
    let shared = tempfile::tempdir().unwrap();
    // The same classes again with another size, and one class twice in a dump.
    let again = shared.path().join("again.json");
    let class = |size: u32| {
        json!({"name": "Player", "size": size, "fields": [
            {"name": "health", "offset": size, "ty": "f32", "size": 4},
            {"name": "armor", "offset": 4, "ty": "u32", "size": 4},
        ]})
    };
    let dump = json!({"engine": "unreal", "classes": [class(100), class(200)]});
    std::fs::write(&again, dump.to_string()).unwrap();
    // Does not know the engine, so the one from before it has to stay.
    let unknown = shared.path().join("unknown.json");
    let dump = json!({"classes": [{"name": "Extra", "fields": [
        {"name": "x", "offset": 0, "ty": "u32", "size": 4},
    ]}]});
    std::fs::write(&unknown, dump.to_string()).unwrap();
    let files = [
        fixture("il2cpp-dump.cs"),
        fixture("zircon-mini.json"),
        fixture("Engine_classes.hpp"),
        fixture("zircon-packages.json"),
        again,
        unknown,
    ];

    for env in [&one_by_one, &together] {
        // Both ways have to add revisions to facts that exist.
        env.single(&files[1]);
    }
    let singles: Vec<Value> = files.iter().map(|file| one_by_one.single(file)).collect();
    let batch = together.batch_ok(&files);

    assert_eq!(together.rows(), one_by_one.rows());
    assert_eq!(together.engine().as_deref(), Some("unreal"));
    assert_eq!(together.engine(), one_by_one.engine());
    let cache = together.cache();
    assert_eq!(cache, one_by_one.cache());
    let kinds: Vec<&str> = cache.keys().map(|k| k.split('/').next().unwrap()).collect();
    assert_eq!(kinds, ["il2cpp", "unreal", "unreal"]);
    assert_unreal_files(cache.keys());

    // Each result has the counts that the single import printed.
    assert_eq!(batch["count"], files.len());
    assert_eq!(batch["binary_id"], singles[0]["binary_id"]);
    let results = batch["results"].as_array().unwrap();
    let mut total = 0;
    for ((file, single), result) in files.iter().zip(&singles).zip(results) {
        assert_eq!(result["file"], json!(file));
        for key in [
            "engine",
            "source",
            "class_count",
            "field_count",
            "enum_count",
            "facts_written",
            "import",
        ] {
            assert_eq!(result[key], single[key], "{key} of {}", file.display());
        }
        let saved = |value: &Value| value["pseudocode_metadata"]["saved"].clone();
        assert_eq!(saved(result), saved(single));
        total += single["facts_written"].as_u64().unwrap();
    }
    assert_eq!(results[0]["pseudocode_metadata"]["saved"], true);
    assert_eq!(batch["facts_written"], total);
}

#[test]
fn a_batch_reports_each_file_and_takes_a_byte_order_mark() {
    let env = Env::new();
    let one = env.dump("one.json", Some("unreal"), "One", &["a", "b"]);
    let two = env.dump("two.json", None, "Two", &["c"]);
    let (exit, value) = env.batch(&format!("\u{feff}{}", json!([one, two])));
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["count"], 2);
    assert_eq!(value["facts_written"], 5);
    assert_eq!(value["results"][0]["facts_written"], 3);
    assert_eq!(value["results"][1]["facts_written"], 2);
    assert_eq!(
        value["results"][1]["import"],
        json!({"fields": 1, "classes": 1, "enums": 0, "discarded": {},
               "inferred_offsets": 0, "unlocated_statics": 0})
    );
    assert_eq!(value["results"][1]["engine"], "unknown");

    // An engine that is given is that of every dump.
    let file = env.dir.path().join("batch.json");
    let binary = env.binary();
    let args = ["--batch-file", text(&file), "--binary", text(&binary)];
    let (exit, value) = env.import(&[&args[..], &["--engine", "source"]].concat());
    assert_eq!(exit, 0, "{value}");
    let engines: Vec<&Value> = (0..2).map(|at| &value["results"][at]["engine"]).collect();
    assert_eq!(engines, ["source", "source"]);
}

#[test]
fn one_malformed_file_leaves_everything_as_it_was() {
    let env = Env::new();
    env.single(&fixture("zircon-packages.json"));
    let state = || (env.db().export_jsonl().unwrap(), env.engine(), env.cache());
    let before = state();
    let good = env.dump("good.json", Some("source"), "Good", &["a"]);
    let bad = env.dir.path().join("bad.json");
    std::fs::write(&bad, "{\"classes\": [").unwrap();
    let gone = env.dir.path().join("gone.json");
    for one in [&bad, &gone] {
        let batch = json!([good, one, good]).to_string();
        let part = format!("batch entry 1 ({}): ", one.display());
        env.refuses(&batch, "DumpImportInvalid", &part);
        assert_eq!(state(), before);
    }
    for (batch, part) in [
        ("[]", "no dump files"),
        ("[1]", "not a JSON array of paths"),
        ("\"good.json\"", "not a JSON array of paths"),
        ("[", "not a JSON array of paths"),
    ] {
        env.refuses(batch, "InvalidArgument", part);
        assert_eq!(state(), before);
    }
}

#[test]
fn a_write_that_fails_midway_rolls_the_batch_back() {
    let env = Env::new();
    env.single(&env.dump("first.json", Some("source"), "One", &["a"]));
    let state = || (env.db().export_jsonl().unwrap(), env.engine(), env.cache());
    let before = state();
    assert!(before.2.is_empty());
    env.db()
        .conn()
        .execute_batch(
            "CREATE TRIGGER refuse_last BEFORE INSERT ON facts WHEN NEW.key = 'Two::last'
             BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
        )
        .unwrap();
    // The first dump has names to keep, a new class and an engine. None of it may stay.
    let batch = json!([
        fixture("zircon-packages.json"),
        env.dump("one.json", Some("unreal"), "One", &["a", "b"]),
        env.dump("two.json", Some("unreal"), "Two", &["c", "last"]),
    ]);
    env.refuses(&batch.to_string(), "DbError", "refused by the test");
    assert_eq!(state(), before);

    env.db()
        .conn()
        .execute_batch("DROP TRIGGER refuse_last")
        .unwrap();
    let (exit, value) = env.batch(&batch.to_string());
    assert_eq!(exit, 0, "{value}");
    assert_eq!(env.engine().as_deref(), Some("unreal"));
    let cache = env.cache();
    assert_eq!(cache.len(), 2);
    assert_unreal_files(cache.keys());
}

#[test]
fn a_single_import_keeps_its_output_and_the_forms_do_not_mix() {
    let env = Env::new();
    let one = env.single(&fixture("zircon-mini.json"));
    let keys: Vec<&String> = one.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "binary_id",
            "class_count",
            "classes",
            "engine",
            "enum_count",
            "facts_written",
            "field_count",
            "import",
            "ok",
            "source",
        ]
    );
    let before = env.db().export_jsonl().unwrap();

    let file = env.dump("one.json", None, "One", &["a"]);
    let batch = env.dir.path().join("batch.json");
    std::fs::write(&batch, json!([file]).to_string()).unwrap();
    for (args, expected) in [
        (&[][..], (2, "InvalidArgument")),
        (
            &["--file", text(&file), "--batch-file", text(&batch)],
            (2, "InvalidArgument"),
        ),
        (
            &["--batch-file", "no-such-file.json"],
            (1, "FileReadFailed"),
        ),
        (&["--batch-file", text(&batch)], (1, "SessionMissing")),
    ] {
        let (exit, value) = env.import(args);
        assert_error(&value);
        assert_eq!((exit, value["code"].as_str().unwrap()), expected, "{value}");
    }
    assert_eq!(env.db().export_jsonl().unwrap(), before);
}
