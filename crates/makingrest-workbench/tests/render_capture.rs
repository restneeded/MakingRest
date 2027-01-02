//! `render capture`: how the bundled RenderDoc reader is run, what is passed on of its answer, and
//! that each way it can fail has a code of its own.
#![cfg(windows)]

#[path = "support/envelope_check.rs"]
mod envelope_check;

use envelope_check::assert_error;
use makingrest_wbcore::menu::sha256_hex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Stands in for the reader, run as `<capture> <output> <log> <after> <limit> <filter>`. It
/// answers with a fixed file, and only for the capture it was made for.
const READER: &str = "@echo off\r\n\
    if exist \"%~2\" (echo the output is there already 1>&2 & exit /b 2)\r\n\
    fc /b \"%~1\" \"%~dp0expected.bin\" >nul || (echo other capture 1>&2 & exit /b 3)\r\n\
    if not \"%4 %5 %6\"==\"0 50 all\" (echo arguments %4 %5 %6 1>&2 & exit /b 4)\r\n\
    copy /y \"%~dp0answer.json\" \"%~2\" >nul\r\n";

struct Env(tempfile::TempDir);

impl Env {
    /// With no bundled tools at all.
    fn new() -> Self {
        let env = Self(tempfile::tempdir().unwrap());
        for dir in ["root/payload/tools/renderdoc", "temp"] {
            std::fs::create_dir_all(env.path(dir)).unwrap();
        }
        env
    }

    /// With a stand-in that gives `answer` for the fixture.
    fn answering(answer: &Value) -> Self {
        let env = Self::new();
        std::fs::write(env.tool().join("reader.cmd"), READER).unwrap();
        std::fs::copy(fixture("markers.rdc"), env.tool().join("expected.bin")).unwrap();
        std::fs::write(env.tool().join("answer.json"), answer.to_string()).unwrap();
        env.stage("reader.cmd");
        env
    }

    /// With the output of `scripts/build-renderdoc.ps1 -Out <dir>`.
    fn real() -> Self {
        let built =
            std::env::var_os("MAKINGREST_TEST_RENDERDOC").expect("MAKINGREST_TEST_RENDERDOC");
        let env = Self::new();
        copy_tree(Path::new(&built), &env.tool());
        env.stage("render_capture.exe");
        env
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn tool(&self) -> PathBuf {
        self.path("root/payload/tools/renderdoc")
    }

    /// Writes the manifest of the tool as it is now.
    fn stage(&self, entry: &str) {
        let pins = self.path("pins.toml");
        let text = format!(
            "schema = 1\npayload_revision = 1\n[entries.renderdoc]\nversion = \"1.0\"\n\
             kind = \"tree\"\npath = \"tools/renderdoc\"\nentry = \"tools/renderdoc/{entry}\"\n"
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

    fn capture(&self, file: &Path, more: &[&str]) -> (i32, Value) {
        let mut args = vec!["render", "capture", "--file", file.to_str().unwrap()];
        args.extend(more);
        let result = self.run(&args);
        // Whatever came of it, the working folder is gone, and nothing is stored.
        let left = std::fs::read_dir(self.path("temp")).unwrap().count();
        assert_eq!(left, 0, "{}", result.1);
        assert!(!self.path("binary.db").exists());
        result
    }

    #[track_caller]
    fn listed(&self, file: &Path, more: &[&str]) -> Value {
        let (exit, value) = self.capture(file, more);
        assert_eq!(exit, 0, "{value}");
        value
    }

    #[track_caller]
    fn refused(&self, file: &Path, more: &[&str], code: &str) -> Value {
        let (exit, value) = self.capture(file, more);
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
        value
    }

    /// Lists what `bytes` are as a file.
    #[track_caller]
    fn refused_bytes(&self, bytes: &[u8], code: &str) {
        let file = self.path("bad.rdc");
        std::fs::write(&file, bytes).unwrap();
        self.refused(&file, &[], code);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/renderdoc")
        .join(name)
}

/// What the real reader answers for the fixture.
fn answer() -> Value {
    serde_json::from_slice(&std::fs::read(fixture("markers.json")).unwrap()).unwrap()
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

/// The names of what an item is in, outermost first.
fn parents(item: &Value) -> Vec<&str> {
    let parents = item["parents"].as_array().unwrap();
    parents
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect()
}

#[track_caller]
fn check_fixture(listed: &Value) {
    let bytes = std::fs::read(fixture("markers.rdc")).unwrap();
    assert_eq!(
        listed["source"],
        json!({"name": "markers.rdc", "sha256": sha256_hex(&bytes), "bytes": bytes.len()})
    );
    let answer = answer();
    assert_eq!(listed["tool"], answer["tool"]);
    assert_eq!(listed["capture"], answer["result"]["capture"]);
    assert_eq!(listed["items"], answer["result"]["items"]);
    assert!(listed["next"].is_null());
}

#[test]
fn draws_keep_their_instances_and_markers() {
    let env = Env::answering(&answer());
    let listed = env.listed(&fixture("markers.rdc"), &[]);
    check_fixture(&listed);
    assert_eq!(listed["capture"]["api"], "d3d11");
    assert_eq!(listed["capture"]["draws"], 4);
    assert_eq!(listed["capture"]["draw_instances"], 3 + 4 + 5 + 1);

    let items = listed["items"].as_array().unwrap();
    let draws: Vec<&Value> = items.iter().filter(|i| !i["draw"].is_null()).collect();
    assert_eq!(draws.len(), 4);
    // The first two are alike but for their instances.
    let scene = ["Scene", "Characters \u{e9}\""];
    for (draw, (indexed, indirect, count, instances, first, markers)) in draws.iter().zip([
        (true, false, 6, 3, 0, &scene[..]),
        (true, false, 6, 4, 3, &scene[..]),
        (false, true, 3, 5, 2, &scene[..1]),
        (false, false, 3, 1, 0, &[][..]),
    ]) {
        assert_eq!(draw["draw"]["indexed"], indexed, "{draw}");
        assert_eq!(draw["draw"]["indirect"], indirect, "{draw}");
        assert_eq!(draw["draw"]["count"], count, "{draw}");
        assert_eq!(draw["draw"]["instances"], instances, "{draw}");
        assert_eq!(draw["draw"]["first_instance"], first, "{draw}");
        assert_eq!(parents(draw), markers, "{draw}");
    }
    let events: Vec<u64> = items
        .iter()
        .map(|i| i["event_id"].as_u64().unwrap())
        .collect();
    assert!(events.is_sorted_by(|a, b| a < b), "{events:?}");
}

#[test]
fn each_refusal_of_the_reader_has_its_own_code() {
    for (reason, code) in [
        ("not_capture", "RenderCaptureInvalid"),
        ("malformed", "RenderCaptureMalformed"),
        ("version", "RenderCaptureVersionUnsupported"),
        ("backend", "RenderCaptureBackendUnsupported"),
        ("embedded_runtime", "RenderCaptureEmbeddedRuntime"),
        ("replay_unavailable", "RenderCaptureReplayUnavailable"),
        ("replay_failed", "RenderCaptureReplayFailed"),
        ("something new", "RenderReaderFailed"),
    ] {
        let env = Env::answering(&json!({"schema": 1, "tool": "x",
            "error": {"code": reason, "message": "this is\n\nwhy"}}));
        let refused = env.refused(&fixture("markers.rdc"), &[], code);
        if code != "RenderReaderFailed" {
            assert!(refused.to_string().contains("this is why"), "{refused}");
        }
    }
}

#[test]
fn an_answer_that_cannot_be_right_is_not_passed_on() {
    let edit = |path: &str, value: Value| {
        let mut answer = answer();
        *answer.pointer_mut(path).unwrap() = value;
        answer
    };
    for answer in [
        json!({}),
        edit("/schema", json!(2)),
        edit("/result", Value::Null),
        // The cursor goes back, or past the end.
        edit("/result/next", json!(3)),
        edit("/result/next", json!(14)),
        edit("/result/items/5/position", json!(0)),
        edit("/result/items/5/draw", json!({"count": 1})),
    ] {
        let env = Env::answering(&answer);
        env.refused(&fixture("markers.rdc"), &[], "RenderReaderFailed");
    }
}

#[test]
fn a_reader_that_fails_is_not_a_capture_that_is_refused() {
    let env = Env::answering(&answer());
    let other = env.path("other.rdc");
    std::fs::write(&other, "RDOC").unwrap();
    let refused = env.refused(&other, &[], "RenderReaderFailed");
    assert!(refused.to_string().contains("other capture"), "{refused}");
    env.refused(&env.path("none.rdc"), &[], "FileReadFailed");

    // The page and the filter are passed on.
    let more = ["--draws", "--after", "4", "--limit", "2"];
    let refused = env.refused(&fixture("markers.rdc"), &more, "RenderReaderFailed");
    assert!(refused.to_string().contains("4 2 draws"), "{refused}");
    let (exit, value) = env.capture(&fixture("markers.rdc"), &["--limit", "201"]);
    assert_eq!(exit, 2, "{value}");

    // It left no answer.
    std::fs::write(env.tool().join("reader.cmd"), "@exit /b 0\r\n").unwrap();
    env.stage("reader.cmd");
    env.refused(&fixture("markers.rdc"), &[], "RenderReaderFailed");
}

#[test]
fn without_the_bundled_reader_no_other_renderdoc_is_used() {
    let env = Env::new();
    let (exit, value) = env.capture(&fixture("markers.rdc"), &[]);
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);
    let code = value["code"].as_str().unwrap();
    assert!(code.starts_with("Payload"), "{value}");
}

/// Run by hand with the output of `scripts/build-renderdoc.ps1 -Out <dir>`:
/// `MAKINGREST_TEST_RENDERDOC=<dir> cargo test -p makingrest-workbench --test render_capture -- --ignored`.
#[test]
#[ignore = "needs the reader that scripts/build-renderdoc.ps1 puts together"]
fn the_real_reader_lists_the_fixture_in_pages() {
    let env = Env::real();
    let file = fixture("markers.rdc");
    let all = env.listed(&file, &[]);
    check_fixture(&all);
    let all = all["items"].as_array().unwrap();

    for (filter, limit) in [
        (&[][..], "5"),
        (&["--draws"][..], "3"),
        (&["--draws"][..], "4"),
    ] {
        let (mut found, mut after) = (Vec::new(), 0);
        loop {
            let after_text = after.to_string();
            let more = [filter, &["--after", &after_text, "--limit", limit]].concat();
            let page = env.listed(&file, &more);
            found.extend(page["items"].as_array().unwrap().clone());
            match page["next"].as_u64() {
                Some(next) => after = next,
                None => break,
            }
        }
        let expected = all
            .iter()
            .filter(|i| filter.is_empty() || !i["draw"].is_null());
        assert!(found.iter().eq(expected), "{filter:?}");
    }
    let past = env.listed(&file, &["--after", "1000"]);
    assert_eq!(past["items"], json!([]));
    assert!(past["next"].is_null());
}

#[test]
#[ignore = "needs the reader that scripts/build-renderdoc.ps1 puts together"]
fn the_real_reader_refuses_what_it_cannot_replay() {
    let env = Env::real();
    let good = std::fs::read(fixture("markers.rdc")).unwrap();
    let edited = |at: usize, bytes: &[u8]| {
        let mut edited = good.clone();
        edited[at..at + bytes.len()].copy_from_slice(bytes);
        edited
    };
    env.refused_bytes(b"", "RenderCaptureMalformed");
    env.refused_bytes(
        b"this is a text and not a capture of a frame",
        "RenderCaptureInvalid",
    );
    for size in [20, 60, 100, 300, good.len() - 1] {
        env.refused_bytes(&good[..size], "RenderCaptureMalformed");
    }
    // A version of the file after and before those that are known.
    for version in [0x103_u32, 0x31] {
        env.refused_bytes(
            &edited(8, &version.to_le_bytes()),
            "RenderCaptureVersionUnsupported",
        );
    }
    // The ID of the driver, before the length of its name and the name.
    let name = good.windows(6).position(|w| w == b"D3D11\0").unwrap();
    for driver in [6_u32, 9999] {
        env.refused_bytes(
            &edited(name - 5, &driver.to_le_bytes()),
            "RenderCaptureBackendUnsupported",
        );
    }
    // In the packed calls of the frame.
    env.refused_bytes(&edited(600, &[0xff; 16]), "RenderCaptureMalformed");
}
