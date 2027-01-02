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

/// A place with a part in another one, and a weld between them.
fn roblox_xml() -> String {
    let part = |referent: &str, x: u32, inside: &str| {
        format!(
            "<Item class=\"Part\" referent=\"{referent}\"><Properties>\
             <string name=\"Name\">Part{referent}</string>\
             <CoordinateFrame name=\"CFrame\"><X>{x}</X><Y>0</Y><Z>0</Z>\
             <R00>1</R00><R01>0</R01><R02>0</R02><R10>0</R10><R11>1</R11><R12>0</R12>\
             <R20>0</R20><R21>0</R21><R22>1</R22></CoordinateFrame>\
             </Properties>{inside}</Item>"
        )
    };
    let weld = "<Item class=\"Weld\" referent=\"W\"><Properties><Ref name=\"Part0\">A</Ref>\
                <Hologram name=\"New\">?</Hologram></Properties></Item>";
    let inside = part("A", 3, &(part("B", 5, "") + weld));
    format!(
        "<roblox version=\"4\"><Item class=\"Workspace\" referent=\"S\">{inside}</Item></roblox>"
    )
}

#[test]
fn a_roblox_file_is_imported_and_inspected_as_asset_topology() {
    let env = Env::new();
    let file = env.write("place.rbxlx", roblox_xml());
    let stored = env.import(&file, &["--asset", "12345"]);
    assert_eq!(stored["classification"], "asset_topology");
    assert_eq!(stored["engine"], "roblox");
    assert_eq!(
        stored["identity"],
        json!({"kind": "roblox_place", "game": GAME, "asset": "12345"})
    );
    assert_eq!(
        stored["source"],
        json!({"tool": "roblox-xml", "version": "4", "sha256": sha256_hex(roblox_xml().as_bytes()),
               "name": "place.rbxlx", "bytes": roblox_xml().len()})
    );
    let id = id(&stored);

    let before = files(env.0.path());
    let list = |section: &str| env.all(&["inspect", &id, "--section", section], "items", 2);
    let nodes = list("nodes");
    assert_eq!(nodes.len(), 5);
    let text = json!(nodes).to_string();
    assert!(
        text.contains("PartB") && text.contains("CFrame.world"),
        "{text}"
    );
    let edges = json!(list("edges")).to_string();
    assert_eq!(edges.matches("\"contains\"").count(), 4, "{edges}");
    assert_eq!(edges.matches("\"references\"").count(), 1, "{edges}");
    let diagnostics = list("diagnostics");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0]["diagnostic"]["code"], "unsupported_type");
    // It is never said to be checked against a game.
    let shown = env.ok(&["inspect", &id]);
    assert_eq!(
        shown["status"]["checks"],
        json!({"asset_topology": "passed"})
    );
    env.ok(&["status", "--game", GAME]);
    assert!(files(env.0.path()) == before, "a file changed");

    let again = env.import(&file, &["--asset", "12345"]);
    assert_eq!(again["created"], false);
    let other = env.import(&file, &["--asset", "54321"]);
    assert_ne!(other["artifact_id"], again["artifact_id"]);
}

fn roblox_binary(name: &str) -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/roblox");
    std::fs::read(root.join(name)).unwrap()
}

#[test]
fn a_binary_roblox_file_has_the_graph_of_the_same_xml_and_its_own_source() {
    let env = Env::new();
    let list = |id: &str, section: &str| {
        let items = env.all(&["inspect", id, "--section", section], "items", 200);
        json!(items)
    };
    let xml = env.write("values.rbxlx", roblox_binary("values.rbxlx"));
    let xml = env.import(&xml, &["--asset", "1"]);
    assert_eq!(
        xml["adapter"],
        json!({"name": "roblox-xml", "version": "2"})
    );
    for (name, more) in [
        ("values-lz4.rbxl", &[][..]),
        ("values-zstd.rbxl", &["--format", "roblox-binary"]),
    ] {
        let bytes = roblox_binary(name);
        let file = env.write(name, &bytes);
        let stored = env.import(&file, &[&["--asset", "1"], more].concat());
        assert_eq!(stored["classification"], "asset_topology");
        assert_eq!(stored["identity"], xml["identity"]);
        assert_eq!(
            stored["source"],
            json!({"tool": "roblox-binary", "version": "0", "sha256": sha256_hex(&bytes),
                   "name": name, "bytes": bytes.len()})
        );
        assert_eq!(
            stored["adapter"],
            json!({"name": "roblox-binary", "version": "1"})
        );
        assert_ne!(stored["artifact_id"], xml["artifact_id"]);
        for section in ["nodes", "edges", "diagnostics"] {
            let (ours, theirs) = (list(&id(&stored), section), list(&id(&xml), section));
            assert!(ours == theirs, "{name}: other {section}");
        }
    }
    // The start of the file says what it is, and the name whether it is a place.
    for (name, kind) in [
        ("a.rbxm", "roblox_model"),
        ("b.rbxlx", "roblox_place"),
        ("c.bin", "roblox_place"),
    ] {
        let file = env.write(name, roblox_binary("values-raw.rbxl"));
        let stored = env.import(&file, &["--asset", name]);
        assert_eq!(stored["identity"]["kind"], kind, "{name}");
        assert_eq!(stored["adapter"]["name"], "roblox-binary", "{name}");
    }
}

#[test]
fn the_format_of_a_roblox_file_is_detected_or_given() {
    let env = Env::new();
    for (name, more, kind) in [
        ("a.RBXMX", &[][..], "roblox_model"),
        ("b.xml", &[], "roblox_place"),
        ("c.json", &["--format", "roblox-xml"], "roblox_place"),
    ] {
        let file = env.write(name, roblox_xml());
        let mut args = vec!["--asset", name];
        args.extend(more);
        assert_eq!(env.import(&file, &args)["identity"]["kind"], kind, "{name}");
    }
    let dump = env.fixture("zircon-mini.json");
    let stored = env.import(&dump, &["--build", "1", "--format", "engine"]);
    assert_eq!(stored["identity"]["kind"], "engine_dump");
    env.refused(
        &import_args(&dump, &["--asset", "1", "--format", "roblox-xml"]),
        "RobloxXmlInvalid",
    );
}

#[test]
fn refused_roblox_files_make_no_db() {
    let env = Env::new();
    let good = env.write("good.rbxlx", roblox_xml());
    // A build does not say which asset it is.
    env.refused(&import_args(&good, &["--build", "1"]), "InvalidArgument");
    let large = env.write("large.rbxlx", "<roblox version=\"4\">");
    let source = std::fs::File::options().write(true).open(&large).unwrap();
    source.set_len(64 * 1024 * 1024 + 1).unwrap();
    drop(source);
    let cut = env.write("cut.rbxlx", &roblox_xml()[..200]);
    let bytes = env.write("bytes.rbxmx", [0xff, 0xfe]);
    let binary = env.write("binary.rbxl", b"<roblox!\x89\xff\r\n\x1a\n\0\0");
    let misnamed = env.write("binary.rbxlx", b"<roblox!\x89\xff\r\n\x1a\n\0\0");
    for (file, code) in [
        (&large, "FileTooLarge"),
        (&cut, "RobloxXmlInvalid"),
        (&bytes, "RobloxXmlInvalid"),
        (&binary, "RobloxBinaryInvalid"),
        (&misnamed, "RobloxBinaryInvalid"),
    ] {
        env.refused(&import_args(file, &["--asset", "1"]), code);
    }
    let place = env.write("place.rbxl", roblox_binary("values-lz4.rbxl"));
    for (file, format, code) in [
        (&place, "roblox-xml", "RobloxXmlInvalid"),
        (&good, "roblox-binary", "RobloxBinaryInvalid"),
    ] {
        let args = ["--asset", "1", "--format", format];
        env.refused(&import_args(file, &args), code);
    }
    env.refused(&import_args(&place, &["--build", "1"]), "InvalidArgument");
    assert!(!env.path("binary.db").exists());
}

#[test]
fn a_read_only_roblox_file_is_imported_and_not_changed() {
    for (name, bytes) in [
        ("place.rbxlx", roblox_xml().into_bytes()),
        ("place.rbxl", roblox_binary("values-zstd.rbxl")),
    ] {
        import_read_only_with(name, &bytes, &["--asset", "1"]);
    }
}

fn import_read_only_with(name: &str, bytes: &[u8], more: &[&str]) {
    let env = Env::new();
    let file = env.write(name, bytes);
    let set = |is_read_only: bool| {
        let mut permissions = std::fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(is_read_only);
        std::fs::set_permissions(&file, permissions).unwrap();
    };
    set(true);
    let (code, value) = env.run(&import_args(&file, more));
    let is_kept = std::fs::metadata(&file).unwrap().permissions().readonly();
    // Windows does not delete a read-only file with the folder.
    set(false);
    assert_eq!(code, 0, "{value}");
    assert!(is_kept);
    assert!(std::fs::read(&file).unwrap() == bytes);
}

/// Mappings in version 4 of the format and without compression: `Actor`, and `Pawn` with a
/// `Health` and a base.
fn usmap() -> Vec<u8> {
    let mut data = 3u32.to_le_bytes().to_vec();
    for name in ["Actor", "Pawn", "Health"] {
        data.extend((name.len() as u16).to_le_bytes());
        data.extend(name.as_bytes());
    }
    data.extend(0u32.to_le_bytes());
    data.extend(2u32.to_le_bytes());
    // The name, the base, and how many properties there are, twice.
    data.extend([0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0]);
    data.extend([1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0]);
    // The place, the array size, the name, and the type of a float.
    data.extend([0, 0, 1, 2, 0, 0, 0, 3]);
    let size = (data.len() as u32).to_le_bytes();
    let header = [0xc4, 0x30, 4, 0, 0, 0, 0, 0];
    [&header[..], &size, &size, &data].concat()
}

#[test]
fn unreal_mappings_are_imported_and_inspected_as_a_candidate() {
    let env = Env::new();
    let file = env.write("Mappings.usmap", usmap());
    let args = ["--build", "1.2", "--source-tool", "Dumper-7"];
    let stored = env.import(&file, &args);
    assert_eq!(stored["created"], true);
    assert_eq!(stored["classification"], "imported_candidate");
    assert_eq!(stored["engine"], "unreal");
    assert_eq!(
        stored["identity"],
        json!({"kind": "unreal_mappings", "game": GAME, "build": "1.2"})
    );
    assert_eq!(
        stored["source"],
        json!({"tool": "Dumper-7", "version": "4", "sha256": sha256_hex(&usmap()),
               "name": "Mappings.usmap", "bytes": usmap().len()})
    );
    assert_eq!(
        stored["adapter"],
        json!({"name": "unreal-usmap", "version": "1"})
    );
    let again = env.import(&file, &args);
    assert_eq!(again["created"], false);
    assert_eq!(id(&again), id(&stored));

    let list = |section: &str| {
        let id = id(&stored);
        env.all(&["inspect", &id, "--section", section], "items", 2)
    };
    let nodes = list("nodes");
    assert_eq!(json!(nodes.len()), stored["node_count"]);
    let text = json!(nodes).to_string();
    for key in [
        "mappings",
        "type:Actor",
        "type:Pawn",
        "type:Pawn/field:Health",
    ] {
        assert!(text.contains(&format!("\"key\":\"{key}\"")), "{text}");
    }
    assert!(text.contains("\"compression\":\"none\""), "{text}");
    let edges = list("edges");
    assert_eq!(json!(edges.len()), stored["edge_count"]);
    assert!(json!(edges).to_string().contains("\"inherits\""));
    let diagnostics = json!(list("diagnostics")).to_string();
    assert!(diagnostics.contains("no_engine_version"), "{diagnostics}");
    let validations = list("validations");
    assert_eq!(validations.len(), 1);
    assert_eq!(validations[0]["validation"]["check"], "imported_candidate");
}

#[test]
fn the_format_of_unreal_mappings_is_detected_or_given() {
    let env = Env::new();
    for (name, more) in [
        ("a.bin", &[][..]),
        ("b.json", &["--format", "unreal-usmap"]),
        // How a file begins counts more than its name.
        ("c.rbxlx", &[]),
    ] {
        let file = env.write(name, usmap());
        let stored = env.import(&file, &[&["--asset", name], more].concat());
        assert_eq!(stored["adapter"]["name"], "unreal-usmap", "{name}");
    }
}

#[test]
fn refused_unreal_mappings_make_no_db() {
    let env = Env::new();
    let good = env.write("good.usmap", usmap());
    // The file does not say what it is of.
    env.refused(&import_args(&good, &[]), "InvalidArgument");
    let changed = |at: usize, to: u8| {
        let mut bytes = usmap();
        bytes[at] = to;
        bytes
    };
    for (name, bytes, code) in [
        ("cut.usmap", usmap()[..40].to_vec(), "UsmapInvalid"),
        ("text.usmap", b"{}".to_vec(), "UsmapInvalid"),
        ("empty.usmap", Vec::new(), "UsmapInvalid"),
        ("version.usmap", changed(2, 6), "UsmapUnsupported"),
        ("oodle.usmap", changed(7, 1), "UsmapUnsupported"),
        ("large.usmap", changed(15, 0x7f), "UsmapTooLarge"),
    ] {
        let file = env.write(name, bytes);
        env.refused(&import_args(&file, &["--build", "1"]), code);
    }
    let dump = env.fixture("zircon-mini.json");
    let args = ["--build", "1", "--format", "unreal-usmap"];
    env.refused(&import_args(&dump, &args), "UsmapInvalid");
    assert!(!env.path("binary.db").exists());
}

/// IDA mappings of `AActor` with a vtable and a function, and of `GObjects`.
fn idamap() -> Vec<u8> {
    let mut texts = Vec::new();
    let mut text = |text: &str| {
        let at = texts.len() as u32;
        texts.extend((text.len() as u16).to_le_bytes());
        texts.extend(text.as_bytes());
        at
    };
    let none = u32::MAX;
    let actor = [text("AActor"), none, 0x28, 8, 0];
    let global = [0x5000, text("TUObjectArray"), text("GObjects")];
    let vtable = [0x4000, none, text("AActor_VFT")];
    let (symbol, name) = (text("_ZN6AActor8execFireEv"), text("AActor::Fire"));
    let function = [symbol, name, 0x1000, none, text("void\x1f0\x1f0")];
    let bytes =
        |values: &[u32]| -> Vec<u8> { values.iter().flat_map(|n| n.to_le_bytes()).collect() };
    let mut out = vec![0xd7, 2, 0];
    out.extend(bytes(&[texts.len() as u32, 51]));
    let mut at = 51 + texts.len() as u32;
    for (count, size) in [(0, 0), (1, 20), (1, 12), (1, 12), (1, 20)] {
        out.extend(bytes(&[count, at]));
        at += size;
    }
    out.extend(texts);
    for record in [&actor[..], &global, &vtable, &function] {
        out.extend(bytes(record));
    }
    out
}

#[test]
fn ida_mappings_are_imported_and_inspected_as_a_candidate() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let schema = env.write("Mappings.usmap", usmap());
    let schema = id(&env.import(&schema, &["--binary", &binary]));
    let file = env.write("Game.idmap", idamap());
    let depends = format!("schema={schema}");
    let args = [
        "--module",
        "Game.exe",
        "--binary",
        &binary,
        "--depends",
        &depends,
    ];
    let stored = env.import(&file, &args);
    assert_eq!(stored["classification"], "imported_candidate");
    assert_eq!(stored["engine"], "unreal");
    assert_eq!(
        stored["identity"],
        json!({"kind": "unreal_idamap", "game": GAME, "module": "Game.exe",
               "binary_sha256": binary})
    );
    assert_eq!(
        stored["adapter"],
        json!({"name": "unreal-idamap", "version": "1"})
    );
    let again = env.import(&file, &args);
    assert_eq!(again["created"], false);
    assert_eq!(id(&again), id(&stored));

    let stored_id = id(&stored);
    let list = |section: &str| env.all(&["inspect", &stored_id, "--section", section], "items", 2);
    let nodes = list("nodes");
    assert_eq!(json!(nodes.len()), stored["node_count"]);
    for (key, rva) in [
        ("function:AActor::Fire", 0x1000),
        ("vtable:AActor_VFT", 0x4000),
        ("global:GObjects", 0x5000),
    ] {
        let found = nodes.iter().find(|one| one["node"]["key"] == key);
        assert_eq!(found.unwrap()["node"]["properties"]["rva"], rva, "{key}");
    }
    let edges = json!(list("edges")).to_string();
    assert!(edges.contains("\"has_vtable\""), "{edges}");
    assert!(edges.contains("\"has_function\""), "{edges}");
    let diagnostics = json!(list("diagnostics")).to_string();
    assert!(diagnostics.contains("no_binary_identity"), "{diagnostics}");
    let validations = list("validations");
    assert_eq!(validations.len(), 1);
    let validation = &validations[0]["validation"];
    assert_eq!(validation["check"], "imported_candidate");
    assert_eq!(validation["binary_sha256"], binary);
    assert_eq!(
        env.ok(&["inspect", &stored_id])["dependencies"],
        json!([{"role": "schema", "artifact_id": schema}])
    );
}

#[test]
fn ida_mappings_of_another_binary_than_their_schema_are_refused() {
    let env = Env::new();
    let (own, other) = ("a".repeat(64), "b".repeat(64));
    let schema = env.write("Mappings.usmap", usmap());
    let file = env.write("Game.idmap", idamap());
    let bound = id(&env.import(&schema, &["--binary", &own]));
    let unbound = id(&env.import(&schema, &["--build", "1"]));
    let with = |binary: &str, schema: &str| -> Vec<String> {
        let depends = format!("schema={schema}");
        let args = ["--module", "Game.exe", "--binary", binary, "--depends"];
        args.into_iter().map(Into::into).chain([depends]).collect()
    };
    let refused = |args: Vec<String>, code: &str| {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        env.refused(&import_args(&file, &args), code);
    };
    refused(with(&other, &bound), "ArtifactBinaryConflict");
    refused(with(&own, &"0".repeat(64)), "RegistryDependencyMissing");
    let mut args = with(&own, &bound);
    args.extend(["--game".into(), "other".into()]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    env.refused(
        &[&["import", "--file", &file][..], &args].concat(),
        "InvalidArgument",
    );
    // Mappings that do not say their binary fit any, and each binary is its own artifact.
    let import = |binary: &str| {
        let args = with(binary, &unbound);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        id(&env.import(&file, &args))
    };
    let first = import(&own);
    assert_ne!(first, import(&other));
    // Other IDA mappings are no schema.
    refused(with(&own, &first), "InvalidArgument");
}

#[test]
fn the_format_of_ida_mappings_is_detected_or_given() {
    let env = Env::new();
    let binary = "a".repeat(64);
    for (name, more) in [
        ("a.bin", &[][..]),
        ("b.json", &["--format", "unreal-idamap"]),
        ("c.usmap", &[]),
    ] {
        let file = env.write(name, idamap());
        let args = ["--module", "Game.exe", "--binary", &binary];
        let stored = env.import(&file, &[&args, more].concat());
        assert_eq!(stored["adapter"]["name"], "unreal-idamap", "{name}");
    }
}

#[test]
fn refused_ida_mappings_make_no_db() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let good = env.write("good.idmap", idamap());
    for args in [
        &[][..],
        &["--build", "1", "--asset", "2"],
        &["--module", "Game.exe", "--build", "1"],
        &["--binary", &binary],
    ] {
        env.refused(&import_args(&good, args), "InvalidArgument");
    }
    let args = ["--module", "Game.exe", "--binary", "abc"];
    assert_eq!(env.run(&import_args(&good, &args)).0, 2);

    let changed = |at: usize, to: u8| {
        let mut bytes = idamap();
        bytes[at] = to;
        bytes
    };
    let size = idamap().len();
    for (name, bytes, code) in [
        ("cut.idmap", idamap()[..size - 1].to_vec(), "IdamapInvalid"),
        ("text.idmap", b"{}".to_vec(), "IdamapInvalid"),
        ("empty.idmap", Vec::new(), "IdamapInvalid"),
        ("version.idmap", changed(1, 1), "IdamapUnsupported"),
        // The address of the function, which is 12 bytes before the end.
        ("address.idmap", changed(size - 9, 0x80), "IdamapInvalid"),
        (
            "twice.idmap",
            changed(size - 11, 0x40),
            "IdamapContradictory",
        ),
    ] {
        let file = env.write(name, bytes);
        let args = ["--module", "Game.exe", "--binary", &binary];
        env.refused(&import_args(&file, &args), code);
    }
    assert!(!env.path("binary.db").exists());
}

/// A .jmap file with a class, its base, a property, and a native function.
fn jmap() -> Value {
    let object = |ty: &str, address: &str, outer: Value, more: Value| {
        let mut out = json!({
            "type": ty, "address": address, "vtable": "0x140004000", "object_flags": "",
            "outer": outer, "class": format!("/Script/CoreUObject.{ty}"), "children": [],
            "property_values": {}, "super_struct": null, "properties": [],
            "properties_size": 48, "min_alignment": 8, "script": "", "class_flags": "",
            "class_cast_flags": "", "class_default_object": null, "interfaces": [],
            "instance_vtable": "0x140004000",
        });
        out.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        out
    };
    let health = json!({
        "address": "0x9000", "name": "Health", "offset": 40, "array_dim": 1, "size": 4,
        "type": "FloatProperty", "flags": "",
    });
    json!({
        "metadata": {
            "tool": "UE4SS JMapGenerator", "timestamp": "2026-01-01T00:00:00Z",
            "source": "Game.exe", "engine_version": {"major": 5, "minor": 1},
            "build_change_list": null,
        },
        "image_base_address": "0x140000000",
        "objects": {
            "/Script/Game": object("Package", "0x1000", Value::Null, json!({})),
            "/Script/Game.Base": object("Class", "0x1100", json!("/Script/Game"), json!({})),
            "/Script/Game.Pawn": object("Class", "0x1200", json!("/Script/Game"), json!({
                "super_struct": "/Script/Game.Base", "properties": [health]})),
            "/Script/Game.Pawn:Fire": object("Function", "0x1300", json!("/Script/Game.Pawn"),
                json!({"function_flags": "FUNC_Native", "func": "0x140001000"})),
        },
        "vtables": {"0x140004000": ["0x140001100"]},
    })
}

fn jmap_bytes() -> Vec<u8> {
    serde_json::to_vec_pretty(&jmap()).unwrap()
}

#[test]
fn a_jmap_is_imported_and_inspected_as_a_candidate() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let schema = env.write("Mappings.usmap", usmap());
    let schema = id(&env.import(&schema, &["--binary", &binary]));
    let file = env.write("Game.jmap", jmap_bytes());
    let depends = format!("schema={schema}");
    let args = ["--module", "game.exe", "--binary", &binary];
    let args = [&args[..], &["--depends", &depends]].concat();
    let stored = env.import(&file, &args);
    assert_eq!(stored["classification"], "imported_candidate");
    assert_eq!(
        stored["identity"],
        json!({"kind": "unreal_jmap", "game": GAME, "module": "game.exe",
               "binary_sha256": binary})
    );
    assert_eq!(
        stored["adapter"],
        json!({"name": "ue4ss-jmap", "version": "1"})
    );
    assert_eq!(stored["source"]["tool"], "UE4SS JMapGenerator");
    let again = env.import(&file, &args);
    assert_eq!(again["created"], false);
    assert_eq!(id(&again), id(&stored));

    let stored_id = id(&stored);
    let list = |section: &str| env.all(&["inspect", &stored_id, "--section", section], "items", 2);
    let nodes = list("nodes");
    assert_eq!(json!(nodes.len()), stored["node_count"]);
    let fire = "object:%2FScript%2FGame.Pawn:Fire";
    let fire = nodes.iter().find(|one| one["node"]["key"] == fire);
    let fire = &fire.unwrap()["node"]["properties"];
    assert_eq!(fire["rva"], 0x1000);
    assert_eq!(fire["role"], "exec_thunk");
    let edges = json!(list("edges")).to_string();
    for kind in ["inherits", "contains", "has_vtable"] {
        assert!(edges.contains(&format!("\"{kind}\"")), "{edges}");
    }
    let diagnostics = json!(list("diagnostics")).to_string();
    assert!(diagnostics.contains("no_binary_identity"), "{diagnostics}");
    let validations = list("validations");
    assert_eq!(validations.len(), 1);
    let validation = &validations[0]["validation"];
    assert_eq!(validation["check"], "imported_candidate");
    assert_eq!(validation["binary_sha256"], binary);
    assert_eq!(
        env.ok(&["inspect", &stored_id])["dependencies"],
        json!([{"role": "schema", "artifact_id": schema}])
    );
}

#[test]
fn a_jmap_without_an_image_base_is_stored_without_rvas() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let mut file = jmap();
    file["image_base_address"] = Value::Null;
    let file = env.write("Game.jmap", file.to_string());
    let stored = env.import(&file, &["--module", "Game.exe", "--binary", &binary]);
    let nodes = json!(env.all(&["inspect", &id(&stored)], "items", 50)).to_string();
    assert!(nodes.contains("\"base_unknown\""), "{nodes}");
    assert!(nodes.contains("\"0x140001000\""), "{nodes}");
    assert!(!nodes.contains("\"rva\""), "{nodes}");
}

#[test]
fn a_jmap_of_another_binary_than_its_schema_is_refused() {
    let env = Env::new();
    let (own, other) = ("a".repeat(64), "b".repeat(64));
    let schema = env.write("Mappings.usmap", usmap());
    let schema = id(&env.import(&schema, &["--binary", &own]));
    let file = env.write("Game.jmap", jmap_bytes());
    let refused = |binary: &str, schema: &str, code: &str| {
        let depends = format!("schema={schema}");
        let args = ["--module", "Game.exe", "--binary", binary];
        let args = [&args[..], &["--depends", &depends]].concat();
        env.refused(&import_args(&file, &args), code);
    };
    refused(&other, &schema, "ArtifactBinaryConflict");
    refused(&own, &"0".repeat(64), "RegistryDependencyMissing");
    let stored = env.import(&file, &["--module", "Game.exe", "--binary", &own]);
    refused(&own, &id(&stored), "InvalidArgument");
}

#[test]
fn the_format_of_a_jmap_is_detected_or_given() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let mut without_base = jmap();
    let fields = without_base.as_object_mut().unwrap();
    fields.remove("image_base_address");
    for (name, bytes, more) in [
        ("a.json", jmap_bytes(), &[][..]),
        ("b.txt", jmap_bytes(), &["--format", "ue4ss-jmap"]),
        ("c.JMAP", without_base.to_string().into_bytes(), &[]),
    ] {
        let file = env.write(name, bytes);
        let args = ["--module", "Game.exe", "--binary", &binary];
        let stored = env.import(&file, &[&args, more].concat());
        assert_eq!(stored["adapter"]["name"], "ue4ss-jmap", "{name}");
    }
}

#[test]
fn a_refused_jmap_makes_no_db() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let good = env.write("good.jmap", jmap_bytes());
    for args in [
        &[][..],
        &["--build", "1", "--asset", "2"],
        &["--module", "Game.exe", "--build", "1"],
        &["--binary", &binary],
    ] {
        env.refused(&import_args(&good, args), "InvalidArgument");
    }
    let args = ["--module", "Other.exe", "--binary", &binary];
    env.refused(&import_args(&good, &args), "ArtifactModuleConflict");

    let text = String::from_utf8(jmap_bytes()).unwrap();
    let twice = text.replacen("\"vtables\":", "\"vtables\": {}, \"vtables\":", 1);
    let other = text.replacen("\"Package\"", "\"Other\"", 1);
    for (name, text, code) in [
        ("cut.jmap", &text[..text.len() - 1], "JmapInvalid"),
        ("empty.jmap", "", "JmapInvalid"),
        ("twice.jmap", &twice, "JmapContradictory"),
        ("other.jmap", &other, "JmapUnsupported"),
    ] {
        let file = env.write(name, text);
        let args = ["--module", "Game.exe", "--binary", &binary];
        env.refused(&import_args(&file, &args), code);
    }
    assert!(!env.path("binary.db").exists());
}

/// An object dump of UE4SS with a class, a property, and a function at `address`.
fn objectdump(address: &str) -> String {
    format!(
        "[0000000000001000] Package /Script/Game [n: 1] [c: 0000000000000000] [or: 0000000000000000]\n\
         [0000000000001100] Class /Script/Game.Pawn [n: 2] [c: 0000000000000000] [or: 0000000000001000] [sps: 0000000000000000]\n\
         [0000000000009000] FloatProperty /Script/Game.Pawn:Health [o: 28] [n: 3] [c: 0000000000000077] [owr: 0000000000001100]\n\
         [0000000000001200] Function /Script/Game.Pawn:Fire [n: 4] [c: 0000000000000000] [or: 0000000000001100] [f: {address}]\n"
    )
}

const ABSOLUTE: &str = "00007FF612341000";
const RELATIVE: &str = "0000000000001000";

#[test]
fn an_objectdump_is_imported_and_inspected_as_a_candidate() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let schema = env.write("Mappings.usmap", usmap());
    let schema = id(&env.import(&schema, &["--binary", &binary]));
    let file = env.write("UE4SS_ObjectDump.txt", objectdump(ABSOLUTE));
    let depends = format!("schema={schema}");
    let args = ["--module", "Game.exe", "--binary", &binary];
    let args = [&args[..], &["--depends", &depends]].concat();
    let stored = env.import(&file, &args);
    assert_eq!(stored["classification"], "imported_candidate");
    assert_eq!(
        stored["identity"],
        json!({"kind": "unreal_objectdump", "game": GAME, "module": "Game.exe",
               "binary_sha256": binary})
    );
    assert_eq!(
        stored["adapter"],
        json!({"name": "ue4ss-objectdump", "version": "1"})
    );
    let again = env.import(&file, &args);
    assert_eq!(again["created"], false);
    assert_eq!(id(&again), id(&stored));

    let stored_id = id(&stored);
    let list = |section: &str| env.all(&["inspect", &stored_id, "--section", section], "items", 2);
    let nodes = list("nodes");
    assert_eq!(json!(nodes.len()), stored["node_count"]);
    let properties = |key: &str| {
        let found = nodes.iter().find(|one| one["node"]["key"] == key);
        found.unwrap()["node"]["properties"].clone()
    };
    let health = properties("property:%2FScript%2FGame.Pawn:Health");
    assert_eq!(health["offset"], 0x28);
    assert_eq!(health["offset_status"], "candidate");
    let fire = properties("object:%2FScript%2FGame.Pawn:Fire");
    assert_eq!(fire["role"], "unknown");
    assert_eq!(fire["address_status"], "base_unknown");
    assert_eq!(fire["raw_address"], "0x7ff612341000");
    assert_eq!(fire["rva"], Value::Null);
    assert_eq!(json!(list("edges").len()), stored["edge_count"]);
    let diagnostics = json!(list("diagnostics")).to_string();
    for code in ["no_binary_identity", "address_mode_unknown"] {
        assert!(diagnostics.contains(code), "{diagnostics}");
    }
    assert_eq!(
        list("validations")[0]["validation"]["check"],
        "imported_candidate"
    );
}

#[test]
fn the_address_mode_of_an_objectdump_is_given() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let args = ["--module", "Game.exe", "--binary", &binary];
    let with = |mode| [&args[..], &["--ue4ss-address-mode", mode]].concat();
    let file = env.write("UE4SS_ObjectDump.txt", objectdump(RELATIVE));
    let mut ids = Vec::new();
    for (mode, status) in [
        ("auto", "base_unknown"),
        ("absolute", "base_unknown"),
        ("rva", "image_relative"),
    ] {
        let stored = env.import(&file, &with(mode));
        assert_eq!(stored["created"], true, "{mode}");
        let nodes = json!(env.all(&["inspect", &id(&stored)], "items", 50)).to_string();
        assert!(nodes.contains(&format!("\"{status}\"")), "{nodes}");
        assert_eq!(nodes.contains("\"rva\":4096"), mode == "rva", "{nodes}");
        ids.push(id(&stored));
    }
    ids.dedup();
    assert_eq!(ids.len(), 3);

    let absolute = env.write("other.txt", objectdump(ABSOLUTE));
    env.refused(
        &import_args(&absolute, &with("rva")),
        "ObjectDumpContradictory",
    );
    let jmap = env.write("Game.jmap", jmap_bytes());
    env.refused(&import_args(&jmap, &with("rva")), "InvalidArgument");
}

#[test]
fn the_format_of_an_objectdump_is_detected_or_given() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let args = ["--module", "Game.exe", "--binary", &binary];
    for (name, more) in [
        ("a.log", &[][..]),
        ("b.json", &["--format", "ue4ss-objectdump"]),
    ] {
        let file = env.write(name, objectdump(ABSOLUTE));
        let stored = env.import(&file, &[&args, more].concat());
        assert_eq!(stored["adapter"]["name"], "ue4ss-objectdump", "{name}");
    }
    // By its name alone, and then refused as one.
    let file = env.write("ue4ss_objectdump.TXT", "nothing\n");
    env.refused(&import_args(&file, &args), "ObjectDumpInvalid");
}

#[test]
fn a_refused_objectdump_makes_no_db() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let text = objectdump(ABSOLUTE);
    let good = env.write("good.txt", text.as_str());
    for args in [
        &[][..],
        &["--build", "1"],
        &["--module", "Game.exe", "--build", "1"],
        &["--binary", &binary],
    ] {
        env.refused(&import_args(&good, args), "InvalidArgument");
    }
    let args = ["--module", "Game.exe", "--binary", &binary];
    for cut in [1, 10, text.len()] {
        let file = env.write("UE4SS_ObjectDump.txt", &text[..text.len() - cut]);
        env.refused(&import_args(&file, &args), "ObjectDumpInvalid");
    }
    assert!(!env.path("binary.db").exists());
}

#[test]
fn an_objectdump_without_offsets_needs_no_binary() {
    let env = Env::new();
    let text = objectdump(ABSOLUTE);
    let types: String = text.split_inclusive('\n').take(2).collect();
    let file = env.write("UE4SS_ObjectDump.txt", types);
    env.refused(&import_args(&file, &[]), "InvalidArgument");
    let stored = env.import(&file, &["--build", "1"]);
    assert_eq!(stored["node_count"], 3);
}

/// A schemas.json of DumpSource2 with a class, its base, and an enum.
fn source2_schema() -> String {
    r#"{"generator":"https://github.com/ValveResourceFormat/DumpSource2","revision":7,"classes":[
        {"name":"CEntity","module":"server","size":16,"alignment":8},
        {"name":"CPawn","module":"server","size":32,"alignment":8,
         "parents":[{"name":"CEntity","module":"server"}],
         "fields":[{"name":"m_team","offset":16,
                    "type":{"category":"declared_enum","name":"Team","module":"server"}}]}],
        "enums":[{"name":"Team","module":"server","alignment":"uint8_t",
                  "members":[{"name":"Red","value":1}]}]}"#
        .into()
}

#[test]
fn source2_schemas_are_imported_and_inspected_as_a_layout() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let file = env.write("schemas.json", source2_schema());
    let args = ["--module", "server.dll", "--binary", &binary];
    let stored = env.import(&file, &args);
    assert_eq!(stored["classification"], "generated_layout");
    assert_eq!(stored["engine"], "source2");
    assert_eq!(
        stored["identity"],
        json!({"kind": "source2_schema", "game": GAME, "module": "server.dll",
               "binary_sha256": binary})
    );
    assert_eq!(
        stored["adapter"],
        json!({"name": "source2-schema", "version": "1"})
    );
    assert_eq!(stored["source"]["tool"], "DumpSource2");
    let again = env.import(&file, &args);
    assert_eq!(again["created"], false);
    assert_eq!(id(&again), id(&stored));

    let stored_id = id(&stored);
    let list = |section: &str| env.all(&["inspect", &stored_id, "--section", section], "items", 2);
    let nodes = list("nodes");
    assert_eq!(json!(nodes.len()), stored["node_count"]);
    let team = nodes
        .iter()
        .find(|one| one["node"]["key"] == "module:server/class:CPawn/field:m_team")
        .unwrap();
    assert_eq!(team["node"]["properties"]["offset"], 16);
    assert_eq!(team["node"]["properties"]["type_size"], 1);
    let edges = list("edges");
    assert_eq!(json!(edges.len()), stored["edge_count"]);
    for kind in ["inherits", "references"] {
        assert!(edges.iter().any(|one| one["edge"]["kind"] == kind));
    }
    assert!(
        json!(list("diagnostics"))
            .to_string()
            .contains("no_binary_identity")
    );
    assert_eq!(
        list("validations")[0]["validation"]["check"],
        "generated_layout"
    );
}

#[test]
fn source2_schemas_of_other_binaries_are_other_artifacts() {
    let env = Env::new();
    let file = env.write("schemas.json", source2_schema());
    let (one, two) = ("a".repeat(64), "b".repeat(64));
    let first = env.import(&file, &["--module", "server.dll", "--binary", &one]);
    let args = ["--module", "server.dll", "--binary", &two];
    let second = env.import(&file, &args);
    assert_eq!(second["created"], true);
    assert_ne!(id(&first), id(&second));
    // The check of Unreal mappings is not for these.
    let depends = format!("schema={}", id(&first));
    env.import(&file, &[&args[..], &["--depends", &depends]].concat());
}

#[test]
fn the_format_of_source2_schemas_is_detected_or_given() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let args = ["--module", "server.dll", "--binary", &binary];
    let text = source2_schema();
    let unnamed = text.replacen("DumpSource2\"", "Other\"", 1);
    for (name, text, more, tool) in [
        ("a.txt", &text, &[][..], "DumpSource2"),
        (
            "b.json",
            &unnamed,
            &["--format", "source2-schema"],
            "source2-schema",
        ),
    ] {
        let file = env.write(name, text);
        let stored = env.import(&file, &[&args, more].concat());
        assert_eq!(stored["adapter"]["name"], "source2-schema", "{name}");
        assert_eq!(stored["source"]["tool"], tool, "{name}");
    }
}

#[test]
fn refused_source2_schemas_make_no_db() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let text = source2_schema();
    let good = env.write("good.json", &text);
    for args in [
        &[][..],
        &["--build", "1", "--asset", "2"],
        &["--module", "server.dll", "--build", "1"],
        &["--binary", &binary],
    ] {
        env.refused(&import_args(&good, args), "InvalidArgument");
    }
    let args = ["--module", "server.dll", "--binary", &binary];
    let twice = text.replacen("\"size\":16", "\"size\":16,\"size\":16", 1);
    let partial = text.replacen("\"enums\"", "\"other\"", 1);
    let other = text.replacen("declared_enum", "new", 1);
    for (text, code) in [
        (&text[..text.len() - 1], "Source2SchemaInvalid"),
        (&partial, "Source2SchemaInvalid"),
        (&twice, "Source2SchemaContradictory"),
        (&other, "Source2SchemaUnsupported"),
    ] {
        let file = env.write("schemas.json", text);
        env.refused(&import_args(&file, &args), code);
    }
    assert!(!env.path("binary.db").exists());
}

#[test]
fn source2_schemas_without_offsets_are_a_candidate_that_needs_no_binary() {
    let env = Env::new();
    let text = source2_schema().replacen("\"offset\":16,", "", 1);
    let file = env.write("schemas.json", text);
    env.refused(&import_args(&file, &[]), "InvalidArgument");
    let stored = env.import(&file, &["--build", "1"]);
    assert_eq!(stored["classification"], "imported_candidate");
}

/// An offsets.json of cs2-dumper with the roots of two modules.
const SOURCE2_ROOTS: &str = r#"{"client.dll": {"dwEntityList": 4096, "dwLocalPlayerPawn": 8192,
    "dwSensitivity": 12288, "dwSensitivity_sensitivity": 88, "dwViewMatrix": 16384},
    "engine2.dll": {"dwBuildNumber": 256}}"#;

const SOURCE2_ROOTS_HEADER: &str = "// Generated using https://github.com/a2x/cs2-dumper
// 2026-01-02 03:04:05 UTC

#pragma once

namespace cs2_dumper {
    namespace offsets {
        // Module: client.dll
        namespace client_dll {
            constexpr std::ptrdiff_t dwEntityList = 0x1000;
        }
    }
}
";

#[test]
fn source2_roots_are_candidates_of_one_module() {
    let env = Env::new();
    let (client, engine) = ("a".repeat(64), "b".repeat(64));
    let file = env.write("offsets.json", SOURCE2_ROOTS);
    let args = ["--module", "client.dll", "--binary", &client];
    let stored = env.import(&file, &args);
    assert_eq!(stored["classification"], "imported_candidate");
    assert_eq!(stored["engine"], "source2");
    assert_eq!(
        stored["identity"],
        json!({"kind": "source2_roots", "game": GAME, "module": "client.dll",
               "binary_sha256": client})
    );
    assert_eq!(
        stored["adapter"],
        json!({"name": "source2-roots", "version": "1"})
    );
    let again = env.import(&file, &args);
    assert_eq!(again["created"], false);
    assert_eq!(id(&again), id(&stored));

    let stored_id = id(&stored);
    let list = |section: &str| env.all(&["inspect", &stored_id, "--section", section], "items", 2);
    let nodes = list("nodes");
    assert_eq!(json!(nodes.len()), stored["node_count"]);
    for (name, rva) in [
        ("dwEntityList", 4096),
        ("dwLocalPlayerPawn", 8192),
        ("dwViewMatrix", 16384),
    ] {
        let key = format!("module:client.dll/global:{name}");
        let root = nodes.iter().find(|one| one["node"]["key"] == key).unwrap();
        assert_eq!(
            root["node"]["properties"],
            json!({"module": "client.dll", "rva": rva, "symbol": name})
        );
    }
    assert!(!json!(nodes).to_string().contains("dwBuildNumber"));
    assert_eq!(json!(list("edges").len()), stored["edge_count"]);
    assert!(
        json!(list("diagnostics"))
            .to_string()
            .contains("modules_omitted")
    );
    let validations = list("validations");
    assert_eq!(validations.len(), 1);
    let validation = &validations[0]["validation"];
    assert_eq!(validation["check"], "imported_candidate");
    assert_eq!(validation["binary_sha256"], client);

    // The same file for another module is another artifact, with other roots.
    let args = ["--module", "engine2.dll", "--binary", &engine];
    let other = env.import(&file, &args);
    assert_ne!(id(&other), id(&stored));
    assert_eq!(other["node_count"], 3);
}

#[test]
fn source2_roots_depend_on_schemas_of_the_same_game_only() {
    let env = Env::new();
    let (client, server) = ("a".repeat(64), "b".repeat(64));
    let schemas = env.write("schemas.json", source2_schema());
    let of_server = ["--module", "server.dll", "--binary", &server];
    let schema = id(&env.import(&schemas, &of_server));
    let other_game = ["import", "--file", &schemas, "--game", "other-game"];
    let other_game = id(&env.ok(&[&other_game[..], &of_server].concat()));
    let dump = env.fixture("zircon-mini.json");
    let dump = id(&env.import(&dump, &["--build", "1"]));

    let roots = env.write("offsets.json", SOURCE2_ROOTS);
    let args = ["--module", "client.dll", "--binary", &client];
    let with = |role: &str, id: &str| format!("{role}={id}");
    // That the schemas are stored for another module and hash is right.
    let depends = with("schema", &schema);
    let stored = env.import(&roots, &[&args[..], &["--depends", &depends]].concat());
    let shown = env.ok(&["inspect", &id(&stored)]);
    assert_eq!(
        shown["dependencies"],
        json!([{"role": "schema", "artifact_id": schema}])
    );
    assert_ne!(id(&stored), id(&env.import(&roots, &args)));

    for wrong in [&other_game, &dump, &id(&stored)] {
        let depends = with("schema", wrong);
        let args = [&args[..], &["--depends", &depends]].concat();
        env.refused(&import_args(&roots, &args), "InvalidArgument");
    }
    // Another role can be anything that is stored.
    let depends = with("base", &dump);
    env.import(&roots, &[&args[..], &["--depends", &depends]].concat());
}

#[test]
fn the_format_of_source2_roots_is_detected_or_given() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let args = ["--module", "client.dll", "--binary", &binary];
    for (name, text, more, tool) in [
        ("a.txt", SOURCE2_ROOTS, &[][..], "source2-roots"),
        ("b.txt", SOURCE2_ROOTS_HEADER, &[][..], "cs2-dumper"),
        (
            "c.json",
            SOURCE2_ROOTS,
            &["--format", "source2-roots"],
            "source2-roots",
        ),
    ] {
        let file = env.write(name, text);
        let stored = env.import(&file, &[&args, more].concat());
        assert_eq!(stored["identity"]["kind"], "source2_roots", "{name}");
        assert_eq!(stored["source"]["tool"], tool, "{name}");
    }
    // The name is enough for one that does not begin right.
    for name in ["offsets.json", "OFFSETS.HPP"] {
        let file = env.write(name, "{\"client.dll\": {}}");
        env.refused(&import_args(&file, &args), "Source2RootsInvalid");
    }
}

#[test]
fn refused_source2_roots_make_no_db() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let good = env.write("good.json", SOURCE2_ROOTS);
    for args in [
        &[][..],
        &["--build", "1", "--asset", "2"],
        &["--module", "client.dll", "--build", "1"],
        &["--binary", &binary],
    ] {
        env.refused(&import_args(&good, args), "InvalidArgument");
    }
    let args = ["--module", "server.dll", "--binary", &binary];
    env.refused(&import_args(&good, &args), "ArtifactModuleConflict");
    let args = ["--module", "client.dll", "--binary", &binary];
    let twice = SOURCE2_ROOTS.replacen("dwLocalPlayerPawn", "dwEntityList", 1);
    let absolute = SOURCE2_ROOTS.replacen("8192", "140694538682368", 1);
    let button = SOURCE2_ROOTS.replacen("dwViewMatrix", "attack", 1);
    for (text, code) in [
        (
            &SOURCE2_ROOTS[..SOURCE2_ROOTS.len() - 1],
            "Source2RootsInvalid",
        ),
        (&twice, "Source2RootsContradictory"),
        (&absolute, "Source2RootsAbsolute"),
        (&button, "Source2RootsUnsupported"),
    ] {
        let file = env.write("offsets.json", text);
        env.refused(&import_args(&file, &args), code);
    }
    assert!(!env.path("binary.db").exists());
}

/// A client_dll.json of cs2-dumper.
const CS2_DUMPER: &str = r#"{"client.dll": {"classes": {
    "CBase": {"fields": {}, "metadata": [], "parent": null},
    "CPawn": {"fields": {"m_flags": 16, "m_team": 8}, "metadata": [
        {"name": "m_team", "type": "NetworkVarNames", "type_name": "uint8"}], "parent": "CBase"}},
    "enums": {"Team_t": {"alignment": 4, "members": {"None": -1}, "type": "uint32"}}}}"#;

#[test]
fn a_cs2_dumper_schema_is_a_generated_layout_of_one_binary() {
    let env = Env::new();
    let (one, two) = ("a".repeat(64), "b".repeat(64));
    let file = env.write("client_dll.json", CS2_DUMPER);
    let args = ["--module", "client.dll", "--binary", &one];
    let stored = env.import(&file, &args);
    assert_eq!(stored["classification"], "generated_layout");
    assert_eq!(stored["engine"], "source2");
    assert_eq!(
        stored["identity"],
        json!({"kind": "cs2_dumper_schema", "game": GAME, "module": "client.dll",
               "binary_sha256": one})
    );
    assert_eq!(
        stored["adapter"],
        json!({"name": "cs2-dumper-schema", "version": "1"})
    );
    let again = env.import(&file, &args);
    assert_eq!(again["created"], false);
    assert_eq!(id(&again), id(&stored));

    let stored_id = id(&stored);
    let list = |section: &str| env.all(&["inspect", &stored_id, "--section", section], "items", 2);
    let nodes = list("nodes");
    assert_eq!(json!(nodes.len()), stored["node_count"]);
    let class = "module:client.dll/class:CPawn";
    for (key, properties) in [
        (format!("{class}/field:m_team"), json!({"offset": 8})),
        (
            "module:client.dll/enum:Team_t/value:None".into(),
            json!({"value": -1}),
        ),
        (
            class.into(),
            json!({"module": "client.dll", "parent": "CBase", "parent_resolution": "matching",
                   "metadata": [{"type": "NetworkVarNames", "name": "m_team",
                                 "type_name": "uint8"}]}),
        ),
    ] {
        let found = nodes.iter().find(|one| one["node"]["key"] == key).unwrap();
        assert_eq!(found["node"]["properties"], properties, "{key}");
    }
    assert_eq!(json!(list("edges").len()), stored["edge_count"]);
    assert!(
        json!(list("diagnostics"))
            .to_string()
            .contains("types_omitted")
    );
    let validations = list("validations");
    assert_eq!(validations.len(), 1);
    let validation = &validations[0]["validation"];
    assert_eq!(validation["check"], "generated_layout");
    assert_eq!(validation["binary_sha256"], one);

    // The same file for another binary is another artifact.
    let other = env.import(&file, &["--module", "client.dll", "--binary", &two]);
    assert_eq!(other["created"], true);
    assert_ne!(id(&other), id(&stored));
}

#[test]
fn the_format_of_a_cs2_dumper_schema_is_detected_or_given() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let args = ["--module", "client.dll", "--binary", &binary];
    for (name, more) in [
        ("a.txt", &[][..]),
        ("offsets.json", &[]),
        ("b.json", &["--format", "cs2-dumper-schema"]),
    ] {
        let file = env.write(name, CS2_DUMPER);
        let stored = env.import(&file, &[&args, more].concat());
        assert_eq!(stored["identity"]["kind"], "cs2_dumper_schema", "{name}");
    }
    // Neither format takes the files of the other.
    let schema = env.write("client_dll.json", CS2_DUMPER);
    let given = [&args[..], &["--format", "source2-roots"]].concat();
    env.refused(&import_args(&schema, &given), "Source2RootsUnsupported");
    let roots = env.write("offsets.json", SOURCE2_ROOTS);
    let given = [&args[..], &["--format", "cs2-dumper-schema"]].concat();
    env.refused(&import_args(&roots, &given), "Cs2DumperSchemaInvalid");
}

#[test]
fn refused_cs2_dumper_schemas_make_no_db() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let good = env.write("good.json", CS2_DUMPER);
    for args in [
        &[][..],
        &["--build", "1", "--asset", "2"],
        &["--module", "client.dll", "--build", "1"],
        &["--binary", &binary],
    ] {
        env.refused(&import_args(&good, args), "InvalidArgument");
    }
    let args = ["--module", "server.dll", "--binary", &binary];
    env.refused(&import_args(&good, &args), "ArtifactModuleConflict");
    let args = ["--module", "client.dll", "--binary", &binary];
    let twice = CS2_DUMPER.replacen("m_flags", "m_team", 1);
    let negative = CS2_DUMPER.replacen("16", "-16", 1);
    let partial = CS2_DUMPER.replacen("\"metadata\": [], ", "", 1);
    let other = CS2_DUMPER.replacen("NetworkVarNames", "New", 1);
    for (text, code) in [
        (
            &CS2_DUMPER[..CS2_DUMPER.len() - 1],
            "Cs2DumperSchemaInvalid",
        ),
        (&twice, "Cs2DumperSchemaContradictory"),
        (&negative, "Cs2DumperSchemaInvalid"),
        (&partial, "Cs2DumperSchemaInvalid"),
        (&other, "Cs2DumperSchemaUnsupported"),
    ] {
        let file = env.write("client_dll.json", text);
        env.refused(&import_args(&file, &args), code);
    }
    assert!(!env.path("binary.db").exists());
}

const CS2_BUTTONS: &str = r#"{"client.dll": {"attack": 35842432, "jump": 35843728}}"#;

const CS2_INTERFACES: &str = r#"{"client.dll": {"GameClientExports001": 35827208,
    "Source2Client002": 39159296}, "engine2.dll": {"Source2EngineToClient001": 7036224}}"#;

/// What tells the two flat files of cs2-dumper apart: the format, kind, and text.
const CS2_FLAT: [(&str, &str, &str); 2] = [
    ("cs2-dumper-buttons", "cs2_dumper_buttons", CS2_BUTTONS),
    (
        "cs2-dumper-interfaces",
        "cs2_dumper_interfaces",
        CS2_INTERFACES,
    ),
];

#[test]
fn cs2_dumper_buttons_and_interfaces_are_candidates_of_one_module() {
    let env = Env::new();
    let binary = "a".repeat(64);
    for ((format, kind, text), (key, properties)) in CS2_FLAT.into_iter().zip([
        (
            "module:client.dll/button:attack",
            json!({"module": "client.dll", "rva": 35842432, "symbol": "attack",
                   "target": "KeyButton.state", "type": "u32"}),
        ),
        (
            "module:client.dll/interface:Source2Client002",
            json!({"module": "client.dll", "rva": 39159296, "symbol": "Source2Client002",
                   "target": "resolved_instance"}),
        ),
    ]) {
        let file = env.write("flat.json", text);
        let args = [
            "--module",
            "client.dll",
            "--binary",
            &binary,
            "--format",
            format,
        ];
        let stored = env.import(&file, &args);
        assert_eq!(stored["classification"], "imported_candidate");
        assert_eq!(stored["engine"], "source2");
        assert_eq!(
            stored["identity"],
            json!({"kind": kind, "game": GAME, "module": "client.dll", "binary_sha256": binary})
        );
        assert_eq!(stored["adapter"], json!({"name": format, "version": "1"}));
        let again = env.import(&file, &args);
        assert_eq!(again["created"], false);
        assert_eq!(id(&again), id(&stored));

        let stored_id = id(&stored);
        let list =
            |section: &str| env.all(&["inspect", &stored_id, "--section", section], "items", 2);
        let nodes = list("nodes");
        assert_eq!(nodes.len(), 4);
        let found = nodes.iter().find(|one| one["node"]["key"] == key).unwrap();
        assert_eq!(found["node"]["properties"], properties);
        assert!(nodes.iter().all(|one| one["node"]["name"] != "engine2.dll"));
        assert_eq!(json!(list("edges").len()), stored["edge_count"]);
        let diagnostics = json!(list("diagnostics")).to_string();
        let is_partial = kind == "cs2_dumper_interfaces";
        assert_eq!(diagnostics.contains("modules_omitted"), is_partial);
        let validations = list("validations");
        assert_eq!(validations.len(), 1);
        assert_eq!(validations[0]["validation"]["check"], "imported_candidate");
        assert_eq!(validations[0]["validation"]["binary_sha256"], binary);
    }
    // Another module of the same file is another artifact.
    let file = env.write("interfaces.json", CS2_INTERFACES);
    let args = ["--module", "engine2.dll", "--binary", &binary];
    let args = [&args[..], &["--format", "cs2-dumper-interfaces"]].concat();
    assert_eq!(env.import(&file, &args)["node_count"], 3);
}

#[test]
fn cs2_dumper_buttons_and_interfaces_depend_on_schemas_that_can_be_right() {
    let env = Env::new();
    let (client, server) = ("a".repeat(64), "b".repeat(64));
    let source2 = env.write("schemas.json", source2_schema());
    let dumper = env.write("client_dll.json", CS2_DUMPER);
    let of = |file: &str, game: &str, module: &str, more: &[&str]| {
        let args = ["import", "--file", file, "--game", game, "--module", module];
        id(&env.ok(&[&args[..], more].concat()))
    };
    let right = [
        of(&source2, GAME, "server.dll", &["--binary", &server]),
        of(&source2, GAME, "client.dll", &["--binary", &client]),
        of(&dumper, GAME, "client.dll", &["--binary", &client]),
    ];
    let bare = source2_schema().replacen("\"offset\":16,", "", 1);
    let bare = env.write("bare.json", bare);
    let other_binary = [
        of(&source2, GAME, "CLIENT.dll", &["--binary", &server]),
        of(&dumper, GAME, "client.dll", &["--binary", &server]),
        // It is not known of which binary this one is.
        of(&bare, GAME, "client.dll", &["--build", "1"]),
    ];
    let dump = env.fixture("zircon-mini.json");
    let dump = id(&env.import(&dump, &["--build", "1"]));
    let other = of(&dumper, "other-game", "client.dll", &["--binary", &client]);

    for (format, _, text) in CS2_FLAT {
        let file = env.write("flat.json", text);
        let args = |depends: &str| {
            let args = ["--module", "client.dll", "--binary", &client];
            let more = ["--format", format, "--depends", depends];
            let all = import_args(&file, &[&args[..], &more].concat()).into_iter();
            all.map(String::from).collect::<Vec<_>>()
        };
        let with = |role: &str, id: &str| args(&format!("{role}={id}"));
        let refs = |args: &[String]| -> Vec<String> { args.to_vec() };
        let run = |args: Vec<String>, code: Option<&str>| {
            let args = refs(&args);
            let args: Vec<&str> = args.iter().map(|one| &**one).collect();
            match code {
                Some(code) => env.refused(&args, code),
                None => env.ok(&args),
            }
        };
        for schema in &right {
            let stored = run(with("schema", schema), None);
            let shown = env.ok(&["inspect", &id(&stored)]);
            assert_eq!(
                shown["dependencies"],
                json!([{"role": "schema", "artifact_id": schema}])
            );
        }
        for schema in &other_binary {
            run(with("schema", schema), Some("ArtifactBinaryConflict"));
        }
        for schema in [&dump, &other] {
            run(with("schema", schema), Some("InvalidArgument"));
        }
        // Another role can be anything that is stored.
        run(with("base", &dump), None);
    }
}

#[test]
fn refused_cs2_dumper_buttons_and_interfaces_make_no_db() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let of_client = ["--module", "client.dll", "--binary", &binary];
    for ((format, _, text), prefix) in CS2_FLAT
        .into_iter()
        .zip(["Cs2DumperButtons", "Cs2DumperInterfaces"])
    {
        let good = env.write("good.json", text);
        // Nothing in the file says which of the two it is, and its name is not enough.
        for name in ["buttons.json", "interfaces.json", "a.txt"] {
            let file = env.write(name, text);
            let refused = env.refused(&import_args(&file, &of_client), "InvalidArgument");
            assert!(refused.to_string().contains(format), "{refused}");
        }
        let given = ["--format", format];
        for args in [
            &[][..],
            &["--build", "1", "--asset", "2"],
            &["--module", "client.dll", "--build", "1"],
            &["--binary", &binary],
        ] {
            let args = [&given, args].concat();
            env.refused(&import_args(&good, &args), "InvalidArgument");
        }
        let args = [&given[..], &["--module", "server.dll", "--binary", &binary]].concat();
        env.refused(&import_args(&good, &args), "ArtifactModuleConflict");

        let args = [&given[..], &of_client].concat();
        let first = if format == "cs2-dumper-buttons" {
            "35842432"
        } else {
            "35827208"
        };
        let second = if format == "cs2-dumper-buttons" {
            "35843728"
        } else {
            "39159296"
        };
        let changed = |to: &str| text.replacen(first, to, 1);
        for (text, code) in [
            (text[..text.len() - 1].to_string(), "Invalid"),
            (changed("-16"), "Invalid"),
            (changed(second), "Contradictory"),
            (changed("4294967296"), "Absolute"),
            (changed("140694538682368"), "Absolute"),
            (changed("35827209"), "Outlier"),
            (SOURCE2_ROOTS.into(), "Unsupported"),
            (
                CS2_DUMPER.into(),
                if format == "cs2-dumper-buttons" {
                    "Invalid"
                } else {
                    "Unsupported"
                },
            ),
        ] {
            let file = env.write("flat.json", &text);
            env.refused(&import_args(&file, &args), &format!("{prefix}{code}"));
        }
    }
    // Neither format takes the file of the other.
    for (format, text, code) in [
        (
            "cs2-dumper-buttons",
            CS2_INTERFACES,
            "Cs2DumperButtonsUnsupported",
        ),
        (
            "cs2-dumper-interfaces",
            CS2_BUTTONS,
            "Cs2DumperInterfacesUnsupported",
        ),
    ] {
        let file = env.write("flat.json", text);
        let args = [&of_client[..], &["--format", format]].concat();
        env.refused(&import_args(&file, &args), code);
    }
    assert!(!env.path("binary.db").exists());
}

const NAMED_OFFSETS: &str = "; by hand\nbase = 4096\n[Globals]\nEntityList = 0x2000 ; list\n\
    [Player]\nhealth: 0x3000\nEntityList 12288\n";

/// The arguments that a list of named numbers needs, without the mode.
fn named_args(binary: &str) -> Vec<&str> {
    let args = ["--format", "named-offsets", "--module", "Game.exe"];
    [&args[..], &["--binary", binary]].concat()
}

#[test]
fn named_offsets_are_candidates_in_the_mode_given() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let file = env.write("offsets.ini", NAMED_OFFSETS);
    let mut ids = Vec::new();
    for (mode, class, kind) in [
        ("rva", "global", "global"),
        ("offset", "global_member", "member"),
    ] {
        let args = [&named_args(&binary)[..], &["--offset-mode", mode]].concat();
        let stored = env.import(&file, &args);
        assert_eq!(stored["created"], true);
        assert_eq!(stored["classification"], "imported_candidate");
        assert_eq!(
            stored["identity"],
            json!({"kind": "named_offsets", "game": GAME, "module": "Game.exe",
                   "binary_sha256": binary})
        );
        assert_eq!(
            stored["source"],
            json!({"tool": "named-text", "version": "unknown", "name": "offsets.ini",
                   "sha256": sha256_hex(NAMED_OFFSETS.as_bytes()), "bytes": NAMED_OFFSETS.len()})
        );
        assert_eq!(
            stored["adapter"],
            json!({"name": "named-offsets", "version": "1"})
        );
        let again = env.import(&file, &args);
        assert_eq!(again["created"], false);
        assert_eq!(id(&again), id(&stored));

        let stored_id = id(&stored);
        let list =
            |section: &str| env.all(&["inspect", &stored_id, "--section", section], "items", 2);
        let nodes = list("nodes");
        assert_eq!(nodes.len(), 8);
        // The same name in two sections is two things.
        for (section, value) in [("Globals", 0x2000), ("Player", 12288)] {
            let key = format!("module:Game.exe/section:{section}/{kind}:EntityList");
            let found = nodes.iter().find(|one| one["node"]["key"] == key).unwrap();
            assert_eq!(found["node"]["class"], class);
            let mut properties =
                json!({"module": "Game.exe", "symbol": "EntityList", "section": section});
            properties[mode] = json!(value);
            assert_eq!(found["node"]["properties"], properties);
        }
        assert_eq!(list("edges").len(), 7);
        let diagnostics = json!(list("diagnostics")).to_string();
        assert!(diagnostics.contains("offset_mode_given"), "{diagnostics}");
        let validations = list("validations");
        assert_eq!(validations.len(), 1);
        assert_eq!(validations[0]["validation"]["check"], "imported_candidate");
        assert_eq!(validations[0]["validation"]["binary_sha256"], binary);
        ids.push(stored_id);
    }
    assert_ne!(ids[0], ids[1]);
    let status = env.ok(&["status", "--game", GAME, "--module", "Game.exe"]);
    assert_eq!(status["artifacts"].as_array().unwrap().len(), 2);
}

#[test]
fn named_offsets_keep_the_source_and_binary_given() {
    let env = Env::new();
    let (one, other) = ("a".repeat(64), "b".repeat(64));
    let file = env.write("offsets.txt", NAMED_OFFSETS);
    let mode = ["--offset-mode", "rva"];
    let first = env.import(&file, &[&named_args(&one)[..], &mode].concat());
    let second = env.import(&file, &[&named_args(&other)[..], &mode].concat());
    assert_ne!(id(&first), id(&second));
    assert_eq!(first["graph_id"], second["graph_id"]);

    let source = ["--source-tool", "my-dumper", "--source-version", "2.1"];
    let third = env.import(&file, &[&named_args(&one)[..], &mode, &source].concat());
    assert_eq!(third["source"]["tool"], "my-dumper");
    assert_eq!(third["source"]["version"], "2.1");
    assert_ne!(id(&first), id(&third));
}

#[test]
fn refused_named_offsets_make_no_db() {
    let env = Env::new();
    let binary = "a".repeat(64);
    let good = env.write("offsets.ini", NAMED_OFFSETS);
    let named = named_args(&binary);
    let rva = [&named[..], &["--offset-mode", "rva"]].concat();
    let offset = [&named[..], &["--offset-mode", "offset"]].concat();

    // Neither the mode nor the module is guessed.
    env.refused(&import_args(&good, &named), "InvalidArgument");
    let format = ["--format", "named-offsets", "--offset-mode", "rva"];
    for args in [
        &[][..],
        &["--build", "1", "--asset", "2"],
        &["--module", "Game.exe", "--build", "1"],
        &["--binary", &binary],
        &["--module", "bin/Game.exe", "--binary", &binary],
    ] {
        let args = [&format[..], args].concat();
        env.refused(&import_args(&good, &args), "InvalidArgument");
    }
    // The format is never detected, and the mode is for no other one.
    let of_game = ["--module", "Game.exe", "--binary", &binary];
    let (exit, value) = env.run(&import_args(&good, &of_game));
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);
    let dump = env.fixture("zircon-mini.json");
    let args = ["--build", "1", "--offset-mode", "rva"];
    env.refused(&import_args(&dump, &args), "InvalidArgument");

    for (text, args, code) in [
        ("", &rva, "Invalid"),
        ("; nothing\n[Globals]\n", &rva, "Invalid"),
        ("a = 0x10\nthis is not a value", &rva, "Invalid"),
        ("a = -16", &offset, "Invalid"),
        ("a = 16\na = 32", &rva, "Contradictory"),
        ("a = 0x140001000", &rva, "Absolute"),
        ("a = 0x140001000", &offset, "Overflow"),
        (CS2_BUTTONS, &rva, "Invalid"),
    ] {
        let file = env.write("bad.ini", text);
        env.refused(&import_args(&file, args), &format!("NamedOffsets{code}"));
    }
    let large = env.path("large.ini");
    let file = std::fs::File::create(&large).unwrap();
    file.set_len(64 * 1024 * 1024 + 1).unwrap();
    drop(file);
    env.refused(&import_args(large.to_str().unwrap(), &rva), "FileTooLarge");
    assert!(!env.path("binary.db").exists());
}

#[test]
fn a_read_only_list_of_named_offsets_is_imported_and_not_changed() {
    let binary = "a".repeat(64);
    let args = [&named_args(&binary)[..], &["--offset-mode", "offset"]].concat();
    import_read_only_with("offsets.ini", NAMED_OFFSETS.as_bytes(), &args);

    // Reads change no file either.
    let env = Env::new();
    let file = env.write("offsets.ini", NAMED_OFFSETS);
    let stored = id(&env.import(&file, &args));
    let before = files(env.0.path());
    for section in ["nodes", "edges", "diagnostics", "validations"] {
        env.ok(&["inspect", &stored, "--section", section]);
    }
    env.ok(&["status"]);
    assert!(files(env.0.path()) == before);
}
