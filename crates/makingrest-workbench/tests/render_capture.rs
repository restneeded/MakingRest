//! `render capture`, `render draw`, and `render pixel`: how the bundled RenderDoc reader is run, what is passed on of its answer, and
//! that each way it can fail has a code of its own.
#![cfg(windows)]

#[path = "support/envelope_check.rs"]
mod envelope_check;

use envelope_check::assert_error;
use makingrest_wbcore::menu::sha256_hex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Stands in for the reader, run as `<capture> <output> <log> <request...>`. It answers with a fixed
/// file, and only for the capture and request it was made for.
const READER: &str = "@echo off\r\n\
    if exist \"%~2\" (echo the output is there already 1>&2 & exit /b 2)\r\n\
    fc /b \"%~1\" \"%~dp0expected.bin\" >nul || (echo other capture 1>&2 & exit /b 3)\r\n\
    set \"out=%~2\"\r\n\
    shift /1\r\nshift /1\r\nshift /1\r\n\
    set \"request=%1 %2 %3 %4 %5 %6 %7 %8 %9\"\r\n\
    shift /1\r\n\
    set \"request=%request% %9\"\r\n\
    shift /1\r\n\
    set \"request=%request% %9\"\r\n\
    if not \"%request%\"==\"REQUEST\" (echo arguments %request% 1>&2 & exit /b 4)\r\n\
    copy /y \"%~dp0answer.json\" \"%out%\" >nul\r\n";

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

    /// With a stand-in that gives `answer` for the first page of the markers.
    fn answering(answer: &Value) -> Self {
        Self::answering_to("markers.rdc", &["0", "50", "all"], answer)
    }

    /// With a stand-in that gives `answer` for the draw that `transforms.json` is of.
    fn drawing(answer: &Value) -> Self {
        let request = ["draw", "19", "0+1", "0", "vs", "0", "256", "0", "16", "64"];
        Self::answering_to("transforms.rdc", &request, answer)
    }

    /// With a stand-in that gives `answer` for one pixel of a draw of `pixel.rdc`.
    fn pixel_answering(event: &str, [x, y]: [&str; 2], answer: &Value) -> Self {
        Self::answering_to("pixel.rdc", &["pixel", event, x, y, "0"], answer)
    }

    fn answering_to(name: &str, request: &[&str], answer: &Value) -> Self {
        let env = Self::new();
        // The stand-in puts spaces between eleven arguments, whether they are there or not.
        let mut request = request.to_vec();
        request.resize(11, "");
        let reader = READER.replace("REQUEST", &request.join(" "));
        std::fs::write(env.tool().join("reader.cmd"), reader).unwrap();
        std::fs::copy(fixture(name), env.tool().join("expected.bin")).unwrap();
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
        let args = ["render", "capture", "--file", file.to_str().unwrap()];
        self.render(&[&args, more].concat())
    }

    /// Asks about a draw of `transforms.rdc`.
    fn draw(&self, event: &str, more: &[&str]) -> (i32, Value) {
        let file = fixture("transforms.rdc");
        let sha256 = sha256_hex(&std::fs::read(&file).unwrap());
        let file = file.to_str().unwrap();
        let args = ["render", "draw", "--file", file, "--event", event];
        self.render(&[&args, &["--capture-sha256", &sha256][..], more].concat())
    }

    /// Describes a draw of `camera.rdc` with what its vertex shader read.
    fn draw_with_inputs(&self, event: &str) -> (i32, Value) {
        let file = fixture("camera.rdc");
        let sha256 = sha256_hex(&std::fs::read(&file).unwrap());
        let file = file.to_str().unwrap();
        let args = ["render", "draw", "--file", file, "--event", event];
        let more = ["--capture-sha256", &sha256, "--instance", "0,1", "--vsin"];
        self.render(&[&args[..], &more].concat())
    }

    /// Asks about a pixel of a draw.
    fn pixel(&self, name: &str, event: &str, [x, y]: [&str; 2], more: &[&str]) -> (i32, Value) {
        let file = fixture(name);
        let sha256 = sha256_hex(&std::fs::read(&file).unwrap());
        let file = file.to_str().unwrap();
        let args = ["render", "pixel", "--file", file, "--event", event];
        let at = ["--capture-sha256", &sha256, "--x", x, "--y", y];
        self.render(&[&args[..], &at, more].concat())
    }

    #[track_caller]
    fn pixel_found(&self, name: &str, event: &str, at: [&str; 2]) -> Value {
        let (exit, value) = self.pixel(name, event, at, &[]);
        assert_eq!(exit, 0, "{value}");
        value
    }

    #[track_caller]
    fn pixel_refused(&self, name: &str, event: &str, at: [&str; 2], more: &[&str], code: &str) {
        let (exit, value) = self.pixel(name, event, at, more);
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
    }

    /// Looks for the camera in `reports`.
    fn camera(&self, reports: &[Value], more: &[&str]) -> (i32, Value) {
        let mut args = vec!["render".to_string(), "camera".into()];
        for (i, report) in reports.iter().enumerate() {
            let file = self.path(&format!("draw-{i}.json"));
            std::fs::write(&file, report.to_string()).unwrap();
            args.extend(["--draw".into(), file.to_str().unwrap().into()]);
        }
        args.extend(more.iter().map(|a| a.to_string()));
        self.render(&args.iter().map(String::as_str).collect::<Vec<_>>())
    }

    #[track_caller]
    fn judged(&self, reports: &[Value], outcome: &str, reason: Option<&str>) -> Value {
        let (exit, value) = self.camera(reports, &[]);
        assert_eq!(exit, 0, "{value}");
        assert_eq!(value["outcome"], outcome, "{value}");
        assert_eq!(value["reason"], json!(reason), "{value}");
        assert_eq!(value["recipe"].is_null(), outcome != "camera", "{value}");
        for candidate in value["candidates"].as_array().unwrap() {
            let score = &candidate["score"];
            assert!(
                score.is_null() || (0.0..=1.0).contains(&score.as_f64().unwrap()),
                "{candidate}"
            );
        }
        value
    }

    #[track_caller]
    fn drawn(&self, event: &str, more: &[&str]) -> Value {
        let (exit, value) = self.draw(event, more);
        assert_eq!(exit, 0, "{value}");
        value
    }

    #[track_caller]
    fn draw_refused(&self, event: &str, more: &[&str], code: &str) -> Value {
        let (exit, value) = self.draw(event, more);
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
        value
    }

    fn render(&self, args: &[&str]) -> (i32, Value) {
        let result = self.run(args);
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

/// What `transforms.json` was asked for.
const DRAW: [&str; 4] = ["--instance", "0,1", "--raw-bytes", "64"];

fn draw_answer() -> Value {
    serde_json::from_slice(&std::fs::read(fixture("transforms.json")).unwrap()).unwrap()
}

/// The vertices of an object of `make_fixture.cpp`, worked out here: the corners of a square, moved
/// by the constants of the draw, then by the matrix of the object, then by that of the camera. Each
/// has its position, texture coordinates, and tint.
fn object(n: f64, offset: [f64; 3]) -> Vec<Value> {
    let corner = |[x, y]: [f64; 2]| {
        let [x, y, z] = [
            (x + offset[0]) * n / 2.0 + n,
            (y + offset[1]) * n / 2.0 - n,
            offset[2] * n / 2.0 + n / 4.0,
        ];
        [x / 2.0, y / 2.0 + 0.125, z / 2.0 + 0.25, z + 2.0]
    };
    let corners = [[-1.0, -1.0], [-1.0, 1.0], [1.0, -1.0], [1.0, 1.0]];
    [0, 1, 2, 2, 1, 3]
        .iter()
        .map(|&i| {
            let [x, y] = corners[i];
            let uv = [(x + 1.0) / 2.0, (1.0 - y) / 2.0];
            json!([corner(corners[i]), uv, [n / 8.0, 0.0, 0.0, 1.0]])
        })
        .collect()
}

/// Compares numbers, since JSON has 1 and 1.0.
#[track_caller]
fn assert_numbers(found: &Value, expected: &Value) {
    match (found, expected) {
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(a.len(), b.len(), "{found} {expected}");
            for (a, b) in a.iter().zip(b) {
                assert_numbers(a, b);
            }
        }
        (Value::Object(a), Value::Object(b)) => {
            assert!(a.keys().eq(b.keys()), "{found} {expected}");
            for (a, b) in a.values().zip(b.values()) {
                assert_numbers(a, b);
            }
        }
        _ => assert_eq!(found.as_f64().unwrap(), expected.as_f64().unwrap()),
    }
}

#[track_caller]
fn check_mesh(mesh: &Value, identity: (u64, u64, &str), expected: &[Value]) {
    let (event, instance, stage) = identity;
    assert_eq!(mesh["event_id"], event);
    assert_eq!(mesh["instance"], instance);
    assert_eq!(mesh["view"], 0);
    assert_eq!(mesh["stage"], stage);
    assert_eq!(mesh["topology"], "triangle_list");
    assert_eq!(mesh["vertex_count"], 6);
    // The shader has the position second.
    let names: Vec<&str> = mesh["attributes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["SV_Position", "TEXCOORD", "COLOR"]);
    let found: Vec<Value> = mesh["vertices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["values"].clone())
        .collect();
    assert_numbers(&json!(found), &json!(expected));
}

#[track_caller]
fn constants<'a>(drawn: &'a Value, stage: &str, name: &str) -> &'a Value {
    let blocks = drawn["constants"].as_array().unwrap();
    blocks
        .iter()
        .find(|b| b["stage"] == stage && b["name"] == name)
        .unwrap()
}

#[test]
fn a_draw_has_its_transformed_vertices_constants_and_viewport() {
    let env = Env::drawing(&draw_answer());
    let drawn = env.drawn("19", &DRAW);
    let bytes = std::fs::read(fixture("transforms.rdc")).unwrap();
    assert_eq!(
        drawn["source"],
        json!({"name": "transforms.rdc", "sha256": sha256_hex(&bytes), "bytes": bytes.len()})
    );
    // Nothing is lost on the way.
    for (key, value) in draw_answer()["result"].as_object().unwrap() {
        assert_eq!(&drawn[key], value, "{key}");
    }

    assert_eq!(parents(&drawn["action"]), ["Crowd"]);
    assert_eq!(
        drawn["viewports"],
        json!([{"index": 0, "enabled": true, "x": 3, "y": 2, "width": 10, "height": 6.5,
            "min_depth": 0.25, "max_depth": 0.75,
            "scissor": {"enabled": true, "x": 4, "y": 3, "width": 8, "height": 5}}])
    );
    for (i, mesh) in drawn["meshes"].as_array().unwrap().iter().enumerate() {
        let expected = object(3.0 + i as f64, [0.5, 0.0, 1.0]);
        check_mesh(mesh, (19, i as u64, "vs"), &expected);
        let shared: Vec<u64> = mesh["vertices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["vertex"].as_u64().unwrap())
            .collect();
        assert_eq!(shared, [0, 1, 2, 2, 1, 3]);
    }

    let per_draw = constants(&drawn, "vertex", "Draw");
    assert_eq!(per_draw["variables"][0]["values"], json!([2]));
    assert_eq!(per_draw["variables"][1]["values"], json!([0.5, 0, 1]));
    assert_eq!(per_draw["raw"]["hex"], "020000000000003f000000000000803f");
    let camera = &constants(&drawn, "vertex", "Camera")["variables"][0];
    assert_eq!(camera["row_major"], true);
    assert_eq!(
        camera["values"],
        json!([0.5, 0, 0, 0, 0, 0.5, 0, 0.125, 0, 0, 0.5, 0.25, 0, 0, 1, 2])
    );
    let objects = constants(&drawn, "vertex", "Objects");
    assert_eq!(
        (&objects["slot"], &objects["register"]),
        (&json!(2), &json!(3))
    );
    assert_eq!(objects["raw"]["truncated"], true);
    assert_eq!(objects["variables"][0]["elements"], 4);
    // Stored in columns, but given in rows like the other.
    let world = &objects["variables"][0]["members"][2]["members"][0];
    assert_eq!(world["row_major"], false);
    assert_eq!(
        world["values"],
        json!([1.5, 0, 0, 3, 0, 1.5, 0, -3, 0, 0, 1.5, 0.75, 0, 0, 0, 1])
    );
    let light = constants(&drawn, "pixel", "Light");
    assert_eq!(light["variables"][1]["values"], json!([-3, 7]));
}

#[test]
fn a_draw_is_only_described_for_the_capture_it_was_listed_in() {
    let env = Env::drawing(&draw_answer());
    let file = fixture("transforms.rdc");
    let args = ["render", "draw", "--file", file.to_str().unwrap()];
    let other = "0".repeat(64);
    let more = ["--event", "19", "--capture-sha256", &other];
    let (exit, value) = env.render(&[&args[..], &more].concat());
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);
    assert_eq!(value["code"], "RenderCaptureMismatch", "{value}");
    let (exit, value) = env.render(&[&args[..], &["--event", "19"]].concat());
    assert_eq!(exit, 2, "{value}");

    // All that was asked for is passed on.
    let more = "--instance 3 --instance 5 --view 1 --stage gs --after 7 --limit 8 --first-element 9 \
                --elements 10 --raw-bytes 11";
    let more: Vec<&str> = more.split_whitespace().collect();
    let refused = env.draw_refused("19", &more, "RenderReaderFailed");
    let request = "draw 19 3+5 1 gs 7 8 9 10 11";
    assert!(refused.to_string().contains(request), "{refused}");
    let many = vec!["1"; 17].join(",");
    env.draw_refused("19", &["--instance", &many], "InvalidArgument");
    for more in [
        ["--limit", "4097"],
        ["--elements", "257"],
        ["--raw-bytes", "16385"],
    ] {
        let (exit, value) = env.draw("19", &more);
        assert_eq!(exit, 2, "{value}");
    }
}

#[test]
fn each_refusal_of_a_draw_has_its_own_code() {
    for (reason, code) in [
        ("no_event", "RenderEventNotFound"),
        ("not_draw", "RenderEventNotDraw"),
        ("mesh_shader", "RenderMeshShaderUnsupported"),
        ("tessellation", "RenderTessellationUnsupported"),
        ("instance_range", "RenderInstanceNotFound"),
        ("view_range", "RenderViewNotFound"),
        ("stage_missing", "RenderStageNotBound"),
        ("mesh_data", "RenderMeshUnavailable"),
    ] {
        let env = Env::drawing(&json!({"schema": 1, "tool": "x",
            "error": {"code": reason, "message": "why"}}));
        env.draw_refused("19", &DRAW, code);
    }
}

#[test]
fn a_description_of_another_draw_or_instance_is_not_passed_on() {
    for (path, value) in [
        ("/action/event_id", json!(17)),
        ("/action/draw", Value::Null),
        ("/meshes/1/event_id", json!(17)),
        ("/meshes/1/instance", json!(0)),
        ("/meshes/1/view", json!(1)),
        ("/meshes/1/stage", json!("gs")),
        ("/meshes/1", json!({})),
        ("/meshes", json!([])),
        ("/meshes/0/vertex_count", json!(5)),
        ("/meshes/0/next", json!(6)),
        ("/meshes/0/vertices/2/element", json!(1)),
        ("/meshes/0/vertices/2/values/0", json!([1, 2, 3])),
        ("/meshes/0/vertices/2/values/0/0", json!("much")),
    ] {
        let mut answer = draw_answer();
        *answer["result"].pointer_mut(path).unwrap() = value;
        let env = Env::drawing(&answer);
        env.draw_refused("19", &DRAW, "RenderReaderFailed");
    }
}

/// What the real reader answers for the first or second draw of `camera.rdc`.
fn camera_answer(n: u32) -> Value {
    let name = format!("camera-{n}.json");
    serde_json::from_slice(&std::fs::read(fixture(&name)).unwrap()).unwrap()
}

/// What `render draw --vsin` prints for both draws of `camera.rdc`.
fn reports() -> Vec<Value> {
    let bytes = std::fs::read(fixture("camera.rdc")).unwrap();
    let source = json!({"name": "camera.rdc", "sha256": sha256_hex(&bytes), "bytes": bytes.len()});
    [1, 2]
        .map(|n| {
            let answer = camera_answer(n);
            let mut report = answer["result"].clone();
            report["source"] = source.clone();
            report["tool"] = answer["tool"].clone();
            report
        })
        .into()
}

/// Sets what is at `path` in both reports.
fn edited(path: &str, value: &Value) -> Vec<Value> {
    let mut reports = reports();
    for report in &mut reports {
        *report.pointer_mut(path).unwrap() = value.clone();
    }
    reports
}

/// The verdicts on a constant, in any orientation.
fn verdicts<'a>(judged: &'a Value, name: &str) -> Vec<&'a str> {
    let candidates = judged["candidates"].as_array().unwrap();
    candidates
        .iter()
        .filter(|c| c["constant"]["name"] == name)
        .map(|c| c["verdict"].as_str().unwrap())
        .collect()
}

const PREVIOUS: &str = "/constants/1/variables/0/values";
const CAMERA: &str = "/constants/1/variables/1/values";

/// The camera of `make_fixture.cpp` for vectors on the right.
const WORLD_TO_CLIP: [[f64; 4]; 4] = [
    [0.5, 0.0, 0.25, 1.0],
    [0.0, 0.75, 0.0, -0.5],
    [0.25, 0.0, 0.5, 2.0],
    [0.5, 0.0, 1.0, 8.0],
];

#[test]
fn a_draw_has_what_its_vertex_shader_read_for_the_same_elements() {
    let request = [
        "draw", "12", "0+1", "0", "vs", "0", "256", "0", "16", "0", "vsin",
    ];
    let env = Env::answering_to("camera.rdc", &request, &camera_answer(1));
    let (exit, drawn) = env.draw_with_inputs("12");
    assert_eq!(exit, 0, "{drawn}");
    assert_eq!(drawn, reports()[0]);

    let mesh = &drawn["meshes"][1];
    // The draw starts at the fourth index, and adds 1 to each.
    let corners = [[-1, -1, 0], [-1, 1, 0], [1, -1, 0], [0, 0, 2]];
    let order = [0, 1, 2, 2, 1, 3, 1, 0, 3, 0, 2, 3];
    for (element, corner) in order.into_iter().enumerate() {
        let read = &mesh["vsin"]["vertices"][element];
        assert_eq!(read["element"], element);
        assert_eq!(read["index"], corner + 1);
        let [x, y, z] = corners[corner];
        assert_numbers(&read["values"][0], &json!([x, y, z, 1]));
        // Of the instance, and not of the vertex.
        assert_eq!(read["values"][2], json!([1]));
        // The second object is twice as large as the first, and at (2, -2, 0.5).
        let world = [x + 2, y - 2, z].map(f64::from);
        let world = [world[0], world[1], world[2] + 0.5, 1.0];
        let clip = WORLD_TO_CLIP.map(|row| row.iter().zip(world).map(|(a, b)| a * b).sum::<f64>());
        assert_numbers(&mesh["vertices"][element]["values"][0], &json!(clip));
    }

    for (path, value) in [
        ("/meshes/0/vsin", Value::Null),
        ("/meshes/0/vsin/vertices/2/element", json!(1)),
        ("/meshes/0/vsin/vertices/2/index", Value::Null),
        ("/meshes/0/vsin/vertices/2/values", json!([])),
        ("/meshes/0/vsin/vertices/2/values/0", json!([1, 2])),
        ("/meshes/0/vsin/vertices", json!([])),
    ] {
        let mut answer = camera_answer(1);
        *answer["result"].pointer_mut(path).unwrap() = value;
        let env = Env::answering_to("camera.rdc", &request, &answer);
        let (exit, value) = env.draw_with_inputs("12");
        assert_eq!(
            (exit, &value["code"]),
            (1, &json!("RenderReaderFailed")),
            "{path} {value}"
        );
    }
    env.draw_refused("19", &["--vsin", "--stage", "gs"], "InvalidArgument");
}

#[test]
fn the_one_shared_matrix_that_explains_all_draws_is_the_camera() {
    let judged = Env::new().judged(&reports(), "camera", None);
    let recipe = &judged["recipe"];
    assert_eq!(
        recipe["constant"],
        json!({"block": "Frame", "space": 0, "register": 1, "array_element": 0,
            "name": "viewProjection"})
    );
    assert_eq!(recipe["orientation"], "transposed");
    assert_eq!(
        recipe["layout"],
        json!({"flip_y": false, "remap_depth": false})
    );
    assert_eq!(recipe["row_major"], false);
    assert_eq!(recipe["memory_order"], "rows");
    assert_eq!(recipe["perspective"], true);
    assert_numbers(&recipe["world_to_clip"], &json!(WORLD_TO_CLIP));
    // The viewport is 10 by 6.5 at (3, 2), with depths from 0.25 to 0.75.
    assert_numbers(
        &recipe["screen"],
        &json!({"offset": [8, 5.25, 0.25], "scale": [5, -3.25, 0.5]}),
    );
    assert_eq!(recipe["max_pixel_error"], 0.0);

    // Where it is from: each draw, and the matrix of each instance.
    let reports = reports();
    for (binding, report) in recipe["bindings"].as_array().unwrap().iter().zip(&reports) {
        let block = &report["constants"][1];
        assert_eq!(binding["event_id"], report["action"]["event_id"]);
        for key in ["shader", "slot", "buffer", "byte_offset"] {
            assert_eq!(binding[key], block[key]);
        }
    }
    let models: Vec<Value> = recipe["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            let names = m["constants"].as_array().unwrap().iter();
            let names: Vec<&Value> = names.map(|c| &c["name"]).collect();
            assert_eq!(m["orientation"], "as_given");
            json!([m["event_id"], m["instance"], names])
        })
        .collect();
    assert_eq!(
        models,
        [
            json!([12, 0, ["objects[0]", "model"]]),
            json!([12, 1, ["objects[1]"]]),
            json!([14, 0, ["objects[2]", "model"]]),
            json!([14, 1, ["objects[3]"]]),
        ]
    );
    assert_eq!(judged["vertices"], 4 * 4);
    assert_eq!(judged["constants_omitted"], 0);
    assert_eq!(judged["candidates"][0]["constant"], recipe["constant"]);
    assert_eq!(judged["candidates"][0]["score"], 1.0);
}

#[test]
fn model_matrices_are_never_the_camera() {
    let env = Env::new();
    let judged = env.judged(&reports(), "camera", None);
    // One is set for each draw. The others are in all draws, but each is of one instance.
    assert_eq!(verdicts(&judged, "model"), ["per_draw"]);
    for i in 0..4 {
        let found = verdicts(&judged, &format!("objects[{i}]"));
        assert_eq!(found, ["model", "model"], "{judged}");
    }
    assert_eq!(verdicts(&judged, "previous"), ["mismatch", "mismatch"]);

    // Without the camera, nothing takes its place.
    let without = edited("/constants/1/variables", &json!([]));
    let judged = env.judged(&without, "insufficient", Some("no_fit"));
    assert!(
        judged["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["matched"] == 0)
    );

    // A matrix of the camera and the model together is another one for each draw. An identity that
    // all share does not make a camera of it.
    let mut whole = edited(
        PREVIOUS,
        &json!([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]),
    );
    for (report, x) in whole.iter_mut().zip([1, 2]) {
        *report.pointer_mut(CAMERA).unwrap() =
            json!([1, 0, 0, x, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1]);
        for mesh in report["meshes"].as_array_mut().unwrap() {
            for i in 0..12 {
                let p = mesh["vsin"]["vertices"][i]["values"][0].clone();
                let moved = json!([p[0].as_f64().unwrap() + f64::from(x), p[1], p[2], 1]);
                mesh["vertices"][i]["values"][0] = moved;
            }
        }
    }
    let judged = env.judged(&whole, "insufficient", Some("no_fit"));
    assert_eq!(verdicts(&judged, "previous"), ["identity"]);
    assert_eq!(verdicts(&judged, "viewProjection"), ["per_draw"]);
}

#[test]
fn two_constants_that_fit_are_ambiguous() {
    // As when the camera did not move since the last frame.
    let camera = reports()[0].pointer(CAMERA).unwrap().clone();
    let judged = Env::new().judged(&edited(PREVIOUS, &camera), "ambiguous", Some("several_fit"));
    // What a report leaves out is not hidden.
    let omitted = Env::new().judged(&edited("/constants_omitted", &json!(3)), "camera", None);
    assert_eq!(omitted["constants_omitted"], 6);
    for name in ["previous", "viewProjection"] {
        assert!(verdicts(&judged, name).contains(&"ambiguous"), "{judged}");
    }
    assert_eq!(judged["candidates"][0]["score"], 1.0);
    assert_eq!(judged["candidates"][1]["score"], 1.0);
}

#[test]
fn too_little_evidence_is_insufficient() {
    let env = Env::new();
    // The same draw twice is still one.
    let one = reports().remove(0);
    for reports in [vec![one.clone()], vec![one.clone(), one]] {
        let judged = env.judged(&reports, "insufficient", Some("too_few_draws"));
        assert!(judged["candidates"][0]["score"].is_null());
    }
    let mut other = reports();
    other[1]["viewports"][0]["width"] = json!(20);
    env.judged(&other, "insufficient", Some("viewports"));

    // Both draws have the same objects, one of them in each.
    let mut single = reports();
    let (constants, meshes) = (single[0]["constants"].clone(), single[0]["meshes"].clone());
    single[1]["constants"] = constants;
    single[1]["meshes"] = meshes;
    for report in &mut single {
        let event = report["action"]["event_id"].clone();
        report["meshes"].as_array_mut().unwrap().truncate(1);
        report["meshes"][0]["event_id"] = event;
    }
    env.judged(&single, "insufficient", Some("single_model"));

    // One vertex that is somewhere else, by more than rounding.
    let mut off = reports();
    let x = &mut off[1]["meshes"][0]["vertices"][5]["values"][0][0];
    *x = json!(x.as_f64().unwrap() + 0.001);
    let judged = env.judged(&off, "insufficient", Some("no_fit"));
    assert!(verdicts(&judged, "viewProjection").contains(&"partial"));
    assert_eq!(judged["candidates"][0]["matched"], 15);
}

#[test]
fn what_the_shader_does_after_the_camera_is_part_of_the_recipe() {
    let mut flipped = reports();
    for report in &mut flipped {
        for mesh in report["meshes"].as_array_mut().unwrap() {
            for vertex in mesh["vertices"].as_array_mut().unwrap() {
                let p = vertex["values"][0].clone();
                let p: Vec<f64> = (0..4).map(|i| p[i].as_f64().unwrap()).collect();
                vertex["values"][0] = json!([p[0], -p[1], (p[2] + p[3]) / 2.0, p[3]]);
            }
        }
    }
    let judged = Env::new().judged(&flipped, "camera", None);
    let recipe = &judged["recipe"];
    assert_eq!(
        recipe["layout"],
        json!({"flip_y": true, "remap_depth": true})
    );
    assert_numbers(
        &recipe["world_to_clip"],
        &json!([
            WORLD_TO_CLIP[0],
            [0.0, -0.75, 0.0, 0.5],
            [0.375, 0.0, 0.75, 5.0],
            WORLD_TO_CLIP[3]
        ]),
    );
}

#[test]
fn reports_that_do_not_belong_together_are_refused() {
    let env = Env::new();
    let refused = |reports: &[Value], more: &[&str], code: &str| {
        let (exit, value) = env.camera(reports, more);
        assert_eq!(exit, 1, "{value}");
        assert_error(&value);
        assert_eq!(value["code"], code, "{value}");
    };
    let mut other = reports();
    other[1]["source"]["sha256"] = json!("0".repeat(64));
    refused(&other, &[], "RenderReportMismatch");
    let mut other = reports();
    other[1]["meshes"][0]
        .as_object_mut()
        .unwrap()
        .remove("vsin");
    refused(&other, &[], "RenderReportInvalid");
    refused(&[json!({})], &[], "RenderReportInvalid");
    refused(
        &edited("/capture/api", &json!("opengl")),
        &[],
        "RenderCaptureBackendUnsupported",
    );
    refused(
        &reports(),
        &["--position", "OBJECT"],
        "RenderPositionNotFound",
    );
    let (exit, value) = env.camera(&reports(), &["--position", "position", "--limit", "1"]);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["candidates"].as_array().unwrap().len(), 1);
    assert_eq!(value["candidates_omitted"], 2 + 2 + 1 + 4 * 2 - 1);
}

/// A pixel of `pixel.rdc`, with the draw that is asked about and what each of its fragments there
/// is: the primitive, instance, visibility, and failed test.
struct Pixel {
    name: &'static str,
    event: &'static str,
    at: [&'static str; 2],
    visibility: &'static str,
    fragments: &'static [(Option<u32>, Option<u32>, &'static str, Option<&'static str>)],
}

/// Those with an expected answer next to the capture. The draw 24 has pixels of all kinds.
#[rustfmt::skip]
const PIXELS: [Pixel; 7] = [
    Pixel { name: "visible", event: "24", at: ["1", "1"], visibility: "visible",
        fragments: &[(Some(0), Some(0), "visible", None)] },
    Pixel { name: "depth", event: "24", at: ["5", "1"], visibility: "depth_rejected",
        fragments: &[(Some(0), Some(0), "depth_rejected", Some("depth_test"))] },
    Pixel { name: "stencil", event: "24", at: ["9", "1"], visibility: "stencil_rejected",
        fragments: &[(Some(0), Some(0), "stencil_rejected", Some("stencil_test"))] },
    Pixel { name: "discarded", event: "24", at: ["13", "1"], visibility: "shader_discarded",
        fragments: &[(Some(1), Some(0), "shader_discarded", Some("shader_discard"))] },
    Pixel { name: "clipped", event: "24", at: ["1", "9"], visibility: "clipped",
        fragments: &[(None, Some(0), "clipped", Some("scissor"))] },
    Pixel { name: "empty", event: "24", at: ["15", "1"], visibility: "not_submitted",
        fragments: &[] },
    // The second rectangle of the draw is behind the first.
    Pixel { name: "overlap", event: "28", at: ["1", "1"], visibility: "visible",
        fragments: &[(Some(0), Some(0), "visible", None),
            (Some(2), Some(0), "depth_rejected", Some("depth_test"))] },
];

/// Others, which only the real reader is asked about.
#[rustfmt::skip]
const MORE_PIXELS: [Pixel; 4] = [
    // What hid the draw 24.
    Pixel { name: "before", event: "13", at: ["5", "1"], visibility: "visible",
        fragments: &[(Some(0), Some(0), "visible", None)] },
    // Two instances, and RenderDoc does not say which is which.
    Pixel { name: "instances", event: "31", at: ["1", "5"], visibility: "visible",
        fragments: &[(Some(0), None, "visible", None), (Some(0), None, "visible", None)] },
    // Behind the far plane.
    Pixel { name: "far", event: "34", at: ["1", "1"], visibility: "clipped",
        fragments: &[(None, Some(0), "clipped", Some("depth_clip"))] },
    // Other draws cover this pixel, but this one does not.
    Pixel { name: "elsewhere", event: "28", at: ["5", "1"], visibility: "not_submitted",
        fragments: &[] },
];

fn pixel_answer(name: &str) -> Value {
    let file = fixture(&format!("pixel-{name}.json"));
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
}

#[track_caller]
fn check_pixel(found: &Value, pixel: &Pixel) {
    let name = pixel.name;
    let [x, y] = pixel.at.map(|n| n.parse::<u32>().unwrap());
    let event: u32 = pixel.event.parse().unwrap();
    assert_eq!(found["action"]["event_id"], event, "{name}");
    assert_eq!(found["pixel"], json!([x, y]), "{name}");
    assert_eq!(found["target"]["slot"], 0, "{name}");
    assert_eq!(found["visibility"], pixel.visibility, "{name}: {found}");
    let action = &found["action"]["action_id"];
    let mut counts = json!({"not_submitted": 0, "clipped": 0, "shader_discarded": 0,
        "depth_rejected": 0, "stencil_rejected": 0, "visible": 0});
    let mut expected = Vec::new();
    for (i, (primitive, instance, visibility, failed)) in pixel.fragments.iter().enumerate() {
        counts[visibility] = json!(counts[visibility].as_u64().unwrap() + 1);
        expected.push(json!({"index": i, "event_id": event, "action_id": action,
            "primitive": primitive, "instance": instance, "visibility": visibility,
            "failed": failed.iter().collect::<Vec<_>>()}));
    }
    assert_eq!(found["fragments"], json!(expected), "{name}");
    assert_eq!(found["counts"], counts, "{name}");
    assert_eq!(found["fragments_omitted"], 0, "{name}");
    assert_eq!(found["saturated"], false, "{name}");
}

#[test]
fn a_pixel_tells_what_became_of_each_fragment_of_the_draw() {
    for pixel in &PIXELS {
        let answer = pixel_answer(pixel.name);
        let env = Env::pixel_answering(pixel.event, pixel.at, &answer);
        let found = env.pixel_found("pixel.rdc", pixel.event, pixel.at);
        check_pixel(&found, pixel);
        // Nothing is lost on the way.
        for (key, value) in answer["result"].as_object().unwrap() {
            assert_eq!(&found[key], value, "{key}");
        }
    }
}

#[test]
fn a_pixel_is_only_looked_up_as_it_was_asked_for() {
    let env = Env::pixel_answering("24", ["1", "1"], &pixel_answer("visible"));
    let file = fixture("pixel.rdc");
    let args = ["render", "pixel", "--file", file.to_str().unwrap()];
    let other = "0".repeat(64);
    let at = ["--event", "24", "--x", "1", "--y", "1"];
    let (exit, value) = env.render(&[&args[..], &at, &["--capture-sha256", &other]].concat());
    assert_eq!(exit, 1, "{value}");
    assert_error(&value);
    assert_eq!(value["code"], "RenderCaptureMismatch", "{value}");
    let (exit, value) = env.render(&[&args[..], &at].concat());
    assert_eq!(exit, 2, "{value}");

    let (exit, value) = env.pixel("pixel.rdc", "9", ["7", "8"], &["--target", "3"]);
    assert_eq!(exit, 1, "{value}");
    assert!(value.to_string().contains("pixel 9 7 8 3"), "{value}");
    for (at, target) in [(["1", "1"], "8"), (["-1", "1"], "0"), (["1", "x"], "0")] {
        let (exit, value) = env.pixel("pixel.rdc", "24", at, &["--target", target]);
        assert_eq!(exit, 2, "{value}");
    }
}

#[test]
fn each_refusal_of_a_pixel_has_its_own_code() {
    for (reason, code) in [
        ("no_event", "RenderEventNotFound"),
        ("not_draw", "RenderEventNotDraw"),
        ("mesh_shader", "RenderMeshShaderUnsupported"),
        ("tessellation", "RenderTessellationUnsupported"),
        ("pixel_backend", "RenderPixelBackendUnsupported"),
        ("target_missing", "RenderTargetNotBound"),
        ("target_unwritten", "RenderTargetNotWritten"),
        ("target_unsupported", "RenderTargetUnsupported"),
        ("pixel_range", "RenderPixelOutOfRange"),
        ("history_limit", "RenderPixelHistoryTooLong"),
        ("pixel_ambiguous", "RenderPixelAmbiguous"),
        ("pixel_data", "RenderPixelHistoryUnavailable"),
    ] {
        let answer = json!({"schema": 1, "tool": "x",
            "error": {"code": reason, "message": "why"}});
        let env = Env::pixel_answering("24", ["1", "1"], &answer);
        env.pixel_refused("pixel.rdc", "24", ["1", "1"], &[], code);
    }
}

#[test]
fn a_pixel_that_does_not_fit_is_not_passed_on() {
    for (path, value) in [
        ("/action/event_id", json!(24)),
        ("/action/draw", Value::Null),
        ("/pixel", json!([1, 2])),
        ("/target/slot", json!(1)),
        ("/target/width", json!(1)),
        ("/history", json!(4097)),
        ("/visibility", json!("depth_rejected")),
        ("/visibility", json!("occluded")),
        ("/counts/visible", json!(2)),
        ("/counts/depth_rejected", json!(0)),
        ("/counts/visible", json!(u64::MAX)),
        ("/fragments_omitted", json!(1)),
        ("/fragments", json!([])),
        ("/fragments/0/event_id", json!(24)),
        ("/fragments/0/action_id", json!(5)),
        ("/fragments/0/instance", json!(1)),
        ("/fragments/1/index", json!(0)),
        ("/fragments/1/visibility", json!("visible")),
        ("/fragments/1/failed", json!([])),
        ("/fragments/1/failed/0", json!("stencil_test")),
        ("/fragments/1/failed/0", json!("bad luck")),
    ] {
        let mut answer = pixel_answer("overlap");
        *answer["result"].pointer_mut(path).unwrap() = value;
        let env = Env::pixel_answering("28", ["1", "1"], &answer);
        env.pixel_refused("pixel.rdc", "28", ["1", "1"], &[], "RenderReaderFailed");
    }
}

#[test]
#[ignore = "needs the reader that scripts/build-renderdoc.ps1 puts together"]
fn the_real_reader_tells_why_a_pixel_is_or_is_not_visible() {
    let env = Env::real();
    for pixel in PIXELS.iter().chain(&MORE_PIXELS) {
        check_pixel(&env.pixel_found("pixel.rdc", pixel.event, pixel.at), pixel);
    }
    // A draw with two instances over each other, next to a pixel that it does not reach.
    let found = env.pixel_found("transforms.rdc", "19", ["10", "6"]);
    assert_eq!(found["counts"]["visible"], 2, "{found}");
    let found = env.pixel_found("transforms.rdc", "19", ["11", "6"]);
    assert_eq!(found["visibility"], "not_submitted", "{found}");
}

#[test]
#[ignore = "needs the reader that scripts/build-renderdoc.ps1 puts together"]
fn the_real_reader_refuses_pixels_it_cannot_judge() {
    let env = Env::real();
    for (name, event, at, more, code) in [
        (
            "pixel.rdc",
            "23",
            ["1", "1"],
            &[][..],
            "RenderEventNotFound",
        ),
        ("pixel.rdc", "8", ["1", "1"], &[], "RenderEventNotDraw"),
        ("pixel.rdc", "24", ["16", "1"], &[], "RenderPixelOutOfRange"),
        ("pixel.rdc", "24", ["1", "16"], &[], "RenderPixelOutOfRange"),
        (
            "pixel.rdc",
            "24",
            ["1", "1"],
            &["--target", "1"],
            "RenderTargetNotBound",
        ),
        // It only sets the stencil buffer.
        ("pixel.rdc", "18", ["9", "1"], &[], "RenderTargetNotWritten"),
        (
            "transforms.rdc",
            "27",
            ["1", "1"],
            &[],
            "RenderTessellationUnsupported",
        ),
        // Two fragments after a geometry shader.
        (
            "transforms.rdc",
            "22",
            ["5", "6"],
            &[],
            "RenderPixelAmbiguous",
        ),
    ] {
        env.pixel_refused(name, event, at, more, code);
    }
}

#[test]
#[ignore = "needs the reader that scripts/build-renderdoc.ps1 puts together"]
fn the_camera_is_found_in_what_the_real_reader_gives() {
    let env = Env::real();
    let drawn = ["12", "14"].map(|event| {
        let (exit, value) = env.draw_with_inputs(event);
        assert_eq!(exit, 0, "{value}");
        value
    });
    assert_eq!(drawn[..], reports()[..]);
    let judged = env.judged(&drawn, "camera", None);
    assert_eq!(judged["recipe"]["constant"]["name"], "viewProjection");
}

#[test]
#[ignore = "needs the reader that scripts/build-renderdoc.ps1 puts together"]
fn the_real_reader_keeps_the_draws_and_instances_of_a_mesh_apart() {
    let env = Env::real();
    let listed = env.listed(&fixture("transforms.rdc"), &["--draws"]);
    let events: Vec<u64> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["event_id"].as_u64().unwrap())
        .collect();
    assert_eq!(events, [17, 19, 22, 27]);

    let drawn = env.drawn("19", &DRAW);
    for (key, value) in draw_answer()["result"].as_object().unwrap() {
        assert_eq!(&drawn[key], value, "{key}");
    }
    // The draw before it has the same mesh and other constants. Also in another order.
    let drawn = env.drawn("17", &["--instance", "1,0"]);
    let per_draw = constants(&drawn, "vertex", "Draw");
    assert_eq!(per_draw["variables"][0]["values"], json!([0]));
    assert!(per_draw["raw"].is_null());
    check_mesh(&drawn["meshes"][0], (17, 1, "vs"), &object(2.0, [0.0; 3]));
    check_mesh(&drawn["meshes"][1], (17, 0, "vs"), &object(1.0, [0.0; 3]));

    // The geometry shader mirrors them. Before it, they are as they were.
    let before = object(4.0, [0.5, 0.0, 1.0]);
    let mut after = before.clone();
    for vertex in &mut after {
        vertex[0][0] = json!(-vertex[0][0].as_f64().unwrap());
    }
    for (stage, expected) in [("vs", before), ("gs", after)] {
        let drawn = env.drawn("22", &["--instance", "1", "--stage", stage]);
        check_mesh(&drawn["meshes"][0], (22, 1, stage), &expected);
    }
}

#[test]
#[ignore = "needs the reader that scripts/build-renderdoc.ps1 puts together"]
fn the_real_reader_keeps_to_the_limits_of_a_draw() {
    let env = Env::real();
    let whole = env.drawn("19", &["--instance", "1"]);
    let whole = whole["meshes"][0]["vertices"].as_array().unwrap();
    let (mut found, mut after) = (Vec::new(), 0);
    loop {
        let after_text = after.to_string();
        let more = ["--instance", "1", "--after", &after_text, "--limit", "4"];
        let page = env.drawn("19", &more);
        found.extend(page["meshes"][0]["vertices"].as_array().unwrap().clone());
        match page["meshes"][0]["next"].as_u64() {
            Some(next) => after = next,
            None => break,
        }
    }
    assert_eq!(&found, whole);

    let more = "--limit 0 --first-element 3 --elements 2 --raw-bytes 8";
    let drawn = env.drawn("19", &more.split(' ').collect::<Vec<_>>());
    let mesh = &drawn["meshes"][0];
    assert_eq!(
        (&mesh["vertex_count"], &mesh["vertices"]),
        (&json!(6), &json!([]))
    );
    assert!(mesh["next"].is_null());
    let objects = constants(&drawn, "vertex", "Objects");
    let array = &objects["variables"][0];
    assert_eq!(array["members"].as_array().unwrap().len(), 1);
    assert_eq!(array["members"][0]["name"], "objects[3]");
    assert_eq!(
        (&array["elements"], &array["members_omitted"]),
        (&json!(4), &json!(3))
    );
    assert_eq!(
        objects["raw"],
        json!({"hex": "0000003f00000000", "truncated": true})
    );
}

#[test]
#[ignore = "needs the reader that scripts/build-renderdoc.ps1 puts together"]
fn the_real_reader_refuses_draws_it_cannot_describe() {
    let env = Env::real();
    for (event, more, code) in [
        ("18", &[][..], "RenderEventNotFound"),
        ("14", &[], "RenderEventNotDraw"),
        ("27", &[], "RenderTessellationUnsupported"),
        ("19", &["--instance", "0,2"], "RenderInstanceNotFound"),
        ("19", &["--view", "1"], "RenderViewNotFound"),
        ("19", &["--stage", "gs"], "RenderStageNotBound"),
    ] {
        env.draw_refused(event, more, code);
    }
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
