//! `artifact import` of Unity bundles and serialized files: how the bundled decoder is run, what is
//! stored of its answer, and that nothing is stored when it fails.
#![cfg(windows)]

#[path = "support/envelope_check.rs"]
mod envelope_check;

use envelope_check::assert_error;
use makingrest_wbcore::menu::sha256_hex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Stands in for the embedded Python, run as `-I -B <script> <input> <output>`. It answers with a
/// fixed file, and only for the input it was made for.
const DECODER: &str = "@echo off\r\n\
    if not \"%1 %2\"==\"-I -B\" (echo wrong flags 1>&2 & exit /b 2)\r\n\
    if not exist \"%~3\" (echo no script 1>&2 & exit /b 2)\r\n\
    if exist \"%~5\" (echo the output is there already 1>&2 & exit /b 2)\r\n\
    fc /b \"%~4\" \"%~dp0expected.bin\" >nul || (echo other input 1>&2 & exit /b 3)\r\n\
    copy /y \"%~dp0answer.json\" \"%~5\" >nul\r\n";

struct Env(tempfile::TempDir);

impl Env {
    /// With no bundled tools at all.
    fn new() -> Self {
        let env = Self(tempfile::tempdir().unwrap());
        for dir in ["root/payload/tools/unitypy", "temp"] {
            std::fs::create_dir_all(env.path(dir)).unwrap();
        }
        env
    }

    /// With a stand-in that gives the committed answer for the fixture.
    fn with_decoder(fixture: &str) -> Self {
        let env = Self::new();
        let tool = env.tool();
        std::fs::write(tool.join("python.cmd"), DECODER).unwrap();
        std::fs::write(tool.join("unity_assets.py"), "").unwrap();
        std::fs::copy(unity(fixture), tool.join("expected.bin")).unwrap();
        std::fs::copy(unity(&format!("{fixture}.json")), tool.join("answer.json")).unwrap();
        env.stage("python.cmd");
        env
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn tool(&self) -> PathBuf {
        self.path("root/payload/tools/unitypy")
    }

    /// Writes the manifest of the tool as it is now.
    fn stage(&self, entry: &str) {
        let pins = self.path("pins.toml");
        let text = format!(
            "schema = 1\npayload_revision = 1\n[entries.unitypy]\nversion = \"1.0\"\n\
             kind = \"tree\"\npath = \"tools/unitypy\"\nentry = \"tools/unitypy/{entry}\"\n"
        );
        std::fs::write(&pins, text).unwrap();
        let payload = self.path("root/payload");
        let (exit, value) = self.run(&[
            "payload",
            "manifest",
            "--pins",
            pins.to_str().unwrap(),
            "--stage",
            payload.to_str().unwrap(),
            "--out",
            payload.join("manifest.json").to_str().unwrap(),
        ]);
        assert_eq!(exit, 0, "{value}");
    }

    fn run(&self, args: &[&str]) -> (i32, Value) {
        let out = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
            .args(args)
            .current_dir(self.0.path())
            .env("MAKINGREST_HOME", self.0.path())
            .env("MAKINGREST_WORKBENCH_DIR", self.0.path())
            .env("MAKINGREST_DB", self.path("binary.db"))
            .env("MAKINGREST_ROOT", self.path("root"))
            .env("TEMP", self.path("temp"))
            .env("TMP", self.path("temp"))
            .env_remove("MAKINGREST_CONFIG")
            .env_remove("MAKINGREST_GAME_ID")
            .env_remove("MAKINGREST_RUN_ID")
            .output()
            .unwrap();
        let value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
        (out.status.code().unwrap(), value)
    }

    fn import(&self, file: &Path, more: &[&str]) -> (i32, Value) {
        let file = file.to_str().unwrap();
        let mut args = vec![
            "artifact",
            "import",
            "--file",
            file,
            "--game",
            "example-game",
        ];
        args.extend(more);
        let result = self.run(&args);
        // Whatever came of it, the working folder is gone.
        let left = std::fs::read_dir(self.path("temp")).unwrap().count();
        assert_eq!(left, 0, "{}", result.1);
        result
    }

    #[track_caller]
    fn imported(&self, file: &Path, more: &[&str]) -> Value {
        let (exit, value) = self.import(file, more);
        assert_eq!(exit, 0, "{value}");
        value
    }

    #[track_caller]
    fn refused(&self, file: &Path, more: &[&str], code: &str) -> Value {
        let (exit, value) = self.import(file, more);
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
        assert!(!self.path("binary.db").exists(), "{value}");
        value
    }

    #[track_caller]
    fn section(&self, import: &Value, section: &str) -> Vec<Value> {
        let id = import["artifact_id"].as_str().unwrap();
        let args = ["artifact", "inspect", id, "--section", section];
        let (exit, value) = self.run(&args);
        assert_eq!(exit, 0, "{value}");
        assert!(value["next"].is_null(), "{value}");
        value["items"].as_array().unwrap().clone()
    }
}

fn unity(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/unity")
        .join(name)
}

const BUILD: &[&str] = &["--build", "1.2"];

#[test]
fn a_bundle_is_found_by_its_header_and_stored_as_asset_topology() {
    let env = Env::with_decoder("rig.bundle");
    // Neither the name nor an extension says what it is.
    let file = env.path("hero");
    std::fs::copy(unity("rig.bundle"), &file).unwrap();
    let bytes = std::fs::read(&file).unwrap();

    let first = env.imported(&file, BUILD);
    assert_eq!(first["created"], true);
    assert_eq!(first["classification"], "asset_topology");
    assert_eq!(first["engine"], "unity");
    assert_eq!(
        first["identity"],
        json!({"kind": "unity_bundle", "game": "example-game", "build": "1.2"})
    );
    assert_eq!(
        first["source"],
        json!({"tool": "unity-assets", "version": "2022.3.10f1", "sha256": sha256_hex(&bytes),
               "name": "hero", "bytes": bytes.len()})
    );
    assert_eq!(first["adapter"]["name"], "unity-assets");
    assert_eq!(
        first["adapter"]["version"],
        "5+unitypy-a1144d091088ccdb3f137c7071b9664735c8fbad"
    );

    // The only check is of what the file has, and none of a running game.
    let validations = env.section(&first, "validations");
    assert_eq!(validations.len(), 1, "{validations:?}");
    assert_eq!(validations[0]["validation"]["check"], "asset_topology");

    let explicit = [BUILD, &["--format", "unity-assets"]].concat();
    let again = env.imported(&file, &explicit);
    assert_eq!(again["created"], false);
    assert_eq!(again["artifact_id"], first["artifact_id"]);
}

#[test]
fn a_serialized_file_keeps_what_it_could_not_resolve() {
    let env = Env::with_decoder("stripped.assets");
    let import = env.imported(&unity("stripped.assets"), &["--asset", "level0"]);
    assert_eq!(import["identity"]["kind"], "unity_serialized_file");
    assert_eq!(import["identity"]["asset"], "level0");
    assert_eq!(import["classification"], "asset_topology");
    let count = import["diagnostic_count"].as_u64().unwrap();
    assert!(count > 0, "{import}");
    let stored = env.section(&import, "diagnostics");
    assert_eq!(stored.len() as u64, count, "{stored:?}");
}

#[test]
fn what_cannot_be_imported_stores_nothing() {
    let env = Env::with_decoder("rig.bundle");
    let bundle = unity("rig.bundle");
    // Nothing says which version of the game it is from.
    env.refused(&bundle, &[], "InvalidArgument");

    // The reason of the decoder is passed on.
    let answer = json!({"schema": 1, "decoder": "x",
                        "error": {"code": "unsupported", "message": "it is encrypted"}});
    std::fs::write(env.tool().join("answer.json"), answer.to_string()).unwrap();
    env.stage("python.cmd");
    let refused = env.refused(&bundle, BUILD, "UnityAssetsUnsupported");
    assert!(refused.to_string().contains("it is encrypted"), "{refused}");

    // A decoder that ends with an error is not one that refused the file.
    let refused = env.refused(&unity("partial.bundle"), BUILD, "UnityDecoderFailed");
    assert!(refused.to_string().contains("other input"), "{refused}");

    std::fs::write(env.tool().join("python.cmd"), "@exit /b 0\r\n").unwrap();
    env.stage("python.cmd");
    env.refused(&bundle, BUILD, "UnityDecoderFailed");
}

#[test]
fn without_the_bundled_decoder_no_other_python_is_used() {
    let env = Env::new();
    let (exit, value) = env.import(&unity("rig.bundle"), BUILD);
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);
    assert!(
        value["code"].as_str().unwrap().starts_with("Payload"),
        "{value}"
    );
    assert!(!env.path("binary.db").exists());
}

/// Run by hand with the output of `scripts/build-unitypy.ps1 -Out <dir>`:
/// `MAKINGREST_TEST_UNITYPY=<dir> cargo test -p makingrest-workbench --test artifact_unity -- --ignored`.
#[test]
#[ignore = "needs the decoder that scripts/build-unitypy.ps1 puts together"]
fn the_real_decoder_gives_what_the_fixtures_say() {
    let built = std::env::var_os("MAKINGREST_TEST_UNITYPY").expect("MAKINGREST_TEST_UNITYPY");
    let real = Env::new();
    copy_tree(Path::new(&built), &real.tool());
    real.stage("python.exe");
    for name in [
        "rig.bundle",
        "stripped.assets",
        "partial.bundle",
        "conflict.assets",
        "skinned.assets",
        "avatars.assets",
        "clips.assets",
        "clip_only.assets",
    ] {
        let found = real.imported(&unity(name), BUILD);
        let expected = Env::with_decoder(name).imported(&unity(name), BUILD);
        // The IDs are made from the content.
        assert_eq!(found, expected, "{name}");
    }

    let fresh = Env::new();
    copy_tree(Path::new(&built), &fresh.tool());
    fresh.stage("python.exe");
    let text = fresh.path("notes.txt");
    std::fs::write(&text, "not of Unity").unwrap();
    let explicit = [BUILD, &["--format", "unity-assets"]].concat();
    fresh.refused(&text, &explicit, "UnityAssetsInvalid");
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}
