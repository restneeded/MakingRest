//! `db reconcile`: two synthetic builds with their dumps, from the files to the DB.

#[path = "support/envelope_check.rs"]
mod envelope_check;

use envelope_check::assert_error;
use makingrest_bindb::{BinaryDb, FactWrite};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{BinaryId, Confidence, FactStatus, Source};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;

const PATTERN: [u8; 8] = [0x48, 0x8b, 0x05, 0x11, 0x22, 0x33, 0x44, 0xc3];

/// A PE32+ file with one code section, which has the pattern at each RVA.
fn pe(stamp: u32, at: &[usize]) -> Vec<u8> {
    let mut f = vec![0u8; 0x600];
    let mut put = |at: usize, bytes: &[u8]| f[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, b"MZ");
    put(0x3c, &0x80u32.to_le_bytes());
    put(0x80, b"PE\0\0");
    put(0x84, &0x8664u16.to_le_bytes());
    put(0x86, &1u16.to_le_bytes());
    put(0x88, &stamp.to_le_bytes());
    put(0x94, &240u16.to_le_bytes());
    put(0x96, &0x2022u16.to_le_bytes());
    let opt = 0x98;
    put(opt, &0x20bu16.to_le_bytes());
    put(opt + 16, &0x1000u32.to_le_bytes());
    put(opt + 24, &0x1_8000_0000u64.to_le_bytes());
    put(opt + 32, &0x1000u32.to_le_bytes());
    put(opt + 36, &0x200u32.to_le_bytes());
    put(opt + 56, &0x2000u32.to_le_bytes());
    put(opt + 60, &0x200u32.to_le_bytes());
    put(opt + 108, &16u32.to_le_bytes());
    let section = opt + 240;
    put(section, b".text");
    put(section + 8, &0x400u32.to_le_bytes());
    put(section + 12, &0x1000u32.to_le_bytes());
    put(section + 16, &0x400u32.to_le_bytes());
    put(section + 20, &0x200u32.to_le_bytes());
    put(section + 36, &0x6000_0020u32.to_le_bytes());
    for rva in at {
        put(rva - 0x1000 + 0x200, &PATTERN);
    }
    f
}

/// A client_dll.json of cs2-dumper.
fn dump(health: u64) -> String {
    json!({"client.dll": {"classes": {
        "CBase": {"fields": {}, "metadata": [], "parent": null},
        "CPawn": {"fields": {"m_health": health, "m_team": 8}, "metadata": [], "parent": "CBase"}},
        "enums": {}}})
    .to_string()
}

struct Env {
    dir: tempfile::TempDir,
    old: String,
    new: String,
}

impl Env {
    fn new() -> Self {
        let (old, new) = (pe(1, &[0x1040]), pe(2, &[0x1080]));
        let env = Self {
            dir: tempfile::tempdir().unwrap(),
            old: BinaryId::of_bytes(&old).0,
            new: BinaryId::of_bytes(&new).0,
        };
        env.write("old/client.dll", old);
        env.write("new/client.dll", new);
        env.write("old/dumps/sub/client_dll.json", dump(16));
        env.write("new/dumps/client_dll.json", dump(24));
        env
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn facts(&self) {
        let mut db = BinaryDb::open(&self.path("binary.db")).unwrap();
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        for (kind, key, value) in [
            (
                "signature",
                "reader",
                json!({"bytes": hex(&PATTERN), "mask": "ff".repeat(8),
                       "module_hint": "client.dll", "anchor_rva": 0x1040}),
            ),
            (
                "field",
                "CPawn::m_health",
                json!({"class": "CPawn", "field": "m_health", "offset": 16}),
            ),
        ] {
            db.record_fact(&FactWrite {
                binary_id: self.old.clone(),
                kind: kind.into(),
                key: key.into(),
                value,
                status: FactStatus::Observed,
                confidence: Confidence::High,
                source: Source::new("test", "1", Provenance::Derived),
                evidence: None,
                carried_from: None,
            })
            .unwrap();
        }
    }

    fn run(&self, old: &str, new: &str, more: &[&str]) -> (i32, Value) {
        let out = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
            .args(["db", "reconcile", "--from", "old/client.dll"])
            .args(["--to", "new/client.dll"])
            .args(["--from-artifacts", "old/dumps"])
            .args(["--to-artifacts", "new/dumps"])
            .args([old, new].iter().filter(|pin| !pin.is_empty()))
            .args(more)
            .current_dir(self.dir.path())
            .env("MAKINGREST_HOME", self.dir.path())
            .env("MAKINGREST_WORKBENCH_DIR", self.dir.path())
            .env("MAKINGREST_DB", self.path("binary.db"))
            // No bundled tools, so nothing of this PC is run.
            .env("MAKINGREST_ROOT", self.path("root"))
            .env_remove("MAKINGREST_CONFIG")
            .env_remove("MAKINGREST_GAME_ID")
            .env_remove("MAKINGREST_RUN_ID")
            .output()
            .unwrap();
        let value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            let error = String::from_utf8_lossy(&out.stderr);
            panic!("{e}: {} {error}", String::from_utf8_lossy(&out.stdout))
        });
        (out.status.code().unwrap(), value)
    }

    fn pins(&self) -> (String, String) {
        (
            format!("--from-sha256={}", self.old),
            format!("--to-sha256={}", self.new),
        )
    }

    #[track_caller]
    fn answer(&self, more: &[&str]) -> Value {
        let (old, new) = self.pins();
        let (exit, value) = self.run(&old, &new, more);
        assert_eq!(exit, 0, "{value}");
        value
    }

    #[track_caller]
    fn refused(&self, old: &str, new: &str, more: &[&str], code: &str) {
        let (exit, value) = self.run(old, new, more);
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
    }

    fn export(&self) -> String {
        let db = BinaryDb::open(&self.path("binary.db")).unwrap();
        db.export_jsonl().unwrap()
    }
}

const SKIP: &str = "--skip-native-diff";

#[test]
fn nothing_is_written_until_apply_and_then_only_once() {
    let env = Env::new();
    env.facts();
    let before = env.export();
    let dry = env.answer(&[SKIP]);
    assert_eq!(dry["applied"], false);
    assert_eq!(dry["writes"], 2, "{dry}");
    assert_eq!(dry["carried"]["count"], 2);
    assert_eq!(dry["functions"], Value::Null);
    assert_eq!(dry["joints"]["status"], "not_checked");
    assert_eq!(env.export(), before);

    let applied = env.answer(&[SKIP, "--apply"]);
    assert_eq!(applied["applied"], true);
    assert_eq!(applied["carried"], dry["carried"]);
    let db = BinaryDb::open(&env.path("binary.db")).unwrap();
    let get = |kind: &str, key: &str| db.find_fact(&env.new, kind, key).unwrap().unwrap();
    assert_eq!(get("signature", "reader").value["anchor_rva"], 0x1080);
    let field = get("field", "CPawn::m_health");
    assert_eq!(field.value["offset"], 24);
    // This dump has no types to compare.
    assert_eq!(field.confidence, Confidence::Low);
    drop(db);

    let stored = env.export();
    assert_eq!(env.answer(&[SKIP, "--apply"])["writes"], 0);
    assert_eq!(env.export(), stored);

    let short = env.answer(&[SKIP, "--limit", "1"]);
    assert_eq!(short["carried"]["omitted"], 1);
    assert_eq!(short["carried"]["items"].as_array().unwrap().len(), 1);
}

#[test]
fn a_dry_run_makes_no_db() {
    let env = Env::new();
    let value = env.answer(&[SKIP]);
    assert_eq!(value["changed"]["items"][0]["key"], "CPawn::m_health");
    assert!(!env.path("binary.db").exists());
}

#[test]
fn builds_and_files_that_are_not_the_right_ones_are_refused() {
    let env = Env::new();
    env.facts();
    let before = env.export();
    let (old, new) = env.pins();
    let more = [SKIP, "--apply"];
    env.refused("", &new, &more, "BuildPinMissing");
    env.refused(&old, "", &more, "BuildPinMissing");
    let wrong = format!("--to-sha256={}", env.old);
    env.refused(&old, &wrong, &more, "BuildPinMismatch");

    // Without the analyzer the builds are not compared, which is not the same as no changes.
    env.refused(&old, &new, &["--apply"], "AnalyzerUnavailable");

    env.write("new/dumps/second.json", dump(32));
    env.refused(&old, &new, &more, "ArtifactSourceConflict");
    std::fs::remove_dir_all(env.path("new/dumps")).unwrap();
    env.refused(&old, &new, &more, "ArtifactDirectoryUnreadable");
    std::fs::create_dir(env.path("new/dumps")).unwrap();
    env.refused(&old, &new, &more, "ArtifactDirectoryEmpty");
    assert_eq!(env.export(), before);
}

#[test]
fn model_directories_are_read_for_unity_files_alone() {
    let env = Env::new();
    for side in ["old", "new"] {
        env.write(&format!("{side}/models/readme.txt"), "not a model");
    }
    let value = env.answer(&[
        SKIP,
        "--from-models",
        "old/models",
        "--to-models",
        "new/models",
    ]);
    assert_eq!(value["skipped_model_files"]["count"], 2);
    assert_eq!(value["joints"]["status"], "not_checked");
}
