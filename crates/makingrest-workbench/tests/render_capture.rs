//! `render capture` and `render draw`: how the bundled RenderDoc reader is run, what is passed on of its answer, and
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

    fn answering_to(name: &str, request: &[&str], answer: &Value) -> Self {
        let env = Self::new();
        // The stand-in puts spaces between ten arguments, whether they are there or not.
        let mut request = request.to_vec();
        request.resize(10, "");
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
