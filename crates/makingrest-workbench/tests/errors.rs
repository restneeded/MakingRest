//! Every way a workbench command can fail prints the one error envelope.

#[path = "support/envelope_check.rs"]
mod envelope_check;

use envelope_check::{assert_error, assert_failed_result, assert_only_envelopes};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for name in ["home", "wb", "root"] {
            std::fs::create_dir_all(dir.path().join(name)).unwrap();
        }
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn file(&self, name: &str, content: &str) -> String {
        std::fs::write(self.path(name), content).unwrap();
        self.path(name).to_string_lossy().into_owned()
    }

    /// Runs the helper with no payload, session, or agent to find.
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
            .args(args)
            .env("MAKINGREST_HOME", self.path("home"))
            .env("MAKINGREST_WORKBENCH_DIR", self.path("wb"))
            .env("MAKINGREST_DB", self.path("home").join("binary.db"))
            .env("MAKINGREST_ROOT", self.path("root"))
            .env_remove("MAKINGREST_CLANG")
            .env_remove("MAKINGREST_DMA_ROOT")
            .env("PATH", "")
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn json(&self, args: &[&str]) -> (i32, Value) {
        let (exit, stdout, stderr) = self.run(args);
        let value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("{args:?}: {e}\nstdout:\n{stdout}\nstderr:\n{stderr}"));
        (exit, value)
    }

    /// The command prints one bare envelope and exits with `exit`.
    #[track_caller]
    fn fails(&self, args: &[&str], exit: i32, code: &str) -> Value {
        let (got, value) = self.json(args);
        assert_error(&value);
        assert_eq!(value["code"], code, "{args:?}: {value}");
        assert_eq!(got, exit, "{args:?}: {value}");
        value
    }
}

#[test]
fn a_refused_command_line_is_an_envelope_and_still_exits_2() {
    let env = Env::new();
    for args in [
        &[][..],
        &["nope"],
        &["mem"],
        &["static", "sig"],
        &["mem", "read", "--bogus"],
        &["mem", "read", "--pid", "abc"],
        &["mem", "write", "--pid", "1"],
        &["verify", "number", "--expect", "1"],
        &["verify", "number", "--window", "a", "--window-id", "1"],
        &["static", "inspect"],
        &["agent", "approve"],
        &["db", "explain", "x"],
        &["build"],
        &["menu"],
        &["menu", "check", "--bogus"],
        &["mem", "unity-gameobject"],
        &["mem", "compare"],
        &["mem", "compare", "--base", "0x1000", "--samples", "-1"],
        &["mem", "tape"],
        &["mem", "tape", "record"],
        &["mem", "tape", "compare"],
        &["mem", "tape", "tournament"],
        &["mem", "tape", "classify"],
        &["mem", "native"],
        &["mem", "native", "watch", "--access", "jump"],
        &["mem", "native", "watch", "--ttl-ms", "-1"],
        &["mem", "native", "probe", "--module", "a.exe"],
        &["mem", "native", "probe", "--rva", "0x1000"],
        &["mem", "native", "probe", "--ttl-ms", "-1"],
        &["mem", "unity-managed"],
        &["mem", "unity-snapshot", "--tag", "a"],
        &["mem", "unity-snapshot", "--addr", "0x10000"],
        &["mem", "unity-diff", "--before", "a"],
        &["mem", "unity-watch", "--addr", "0x10000"],
        &["mem", "unity-watch", "--frames", "2"],
        &["mem", "unity-refs"],
        &["mem", "unity-paths"],
        &["mem", "unity-paths", "--addr", "0x10000", "--depth", "-1"],
        &["mem", "unity-refs", "--addr", "0x10000", "--depth", "-1"],
        &["mem", "unity-watch", "--addr", "0x10000", "--frames", "-1"],
        &["mem", "unity-gameobjects", "--gom", "1", "--rva", "1"],
        &["mem", "unity-cameras", "--gom", "1", "--rva", "1"],
        &["mem", "unity-texture"],
        &["mem", "unity-texture", "--addr", "0x10000", "--mip", "-1"],
        &["mem", "unity-texture", "--addr", "1", "--managed", "1"],
        &["mem", "unity-mesh", "--part", "vertices"],
        &["mem", "unity-mesh", "--addr", "0x10000"],
        &[
            "mem",
            "unity-mesh",
            "--addr",
            "0x10000",
            "--part",
            "normals",
        ],
        &[
            "mem",
            "unity-mesh",
            "--addr",
            "1",
            "--managed",
            "1",
            "--part",
            "indices",
        ],
        &[
            "mem",
            "unity-mesh",
            "--addr",
            "1",
            "--part",
            "vertices",
            "--stream",
            "0",
            "--submesh",
            "0",
        ],
    ] {
        let value = env.fails(args, 2, "InvalidArgument");
        assert_eq!(value["retryable"], false);
        assert!(env.run(args).2.is_empty(), "{args:?} also wrote to stderr");
    }

    let value = env.fails(&["mem", "read", "--bogus"], 2, "InvalidArgument");
    let text = |key: &str| value[key].as_str().unwrap().to_string();
    assert!(text("message").contains("--bogus"), "{value}");
    assert!(text("fix").contains("makingrest-wb"), "{value}");
    let value = env.fails(&["mem"], 2, "InvalidArgument");
    assert!(
        value["message"].as_str().unwrap().contains("trace-writer"),
        "{value}"
    );
}

#[test]
fn help_and_version_are_answers_not_errors() {
    let env = Env::new();
    for args in [&["--help"][..], &["--version"], &["mem", "read", "--help"]] {
        let (exit, stdout, _) = env.run(args);
        assert_eq!(exit, 0, "{args:?}");
        assert!(stdout.contains("makingrest-wb"), "{args:?}: {stdout}");
        assert!(serde_json::from_str::<Value>(&stdout).is_err());
    }
    let (_, stdout, _) = env.run(&["mem", "unity-gameobjects", "--help"]);
    for text in [
        "--module",
        "--rva",
        "--gom",
        "--list",
        "--name",
        "0x18 0x28 0x8 0x20 0x30",
    ] {
        assert!(stdout.contains(text), "{text}: {stdout}");
    }
}

#[test]
fn every_command_family_fails_with_the_envelope() {
    let env = Env::new();
    let gone = env.path("gone").to_string_lossy().into_owned();
    let gone = gone.as_str();
    let exe = env.file("not-a-pe.exe", "plain text");
    let exe = exe.as_str();
    let hash = "0".repeat(64);
    let hash = hash.as_str();

    let cases: &[(&[&str], &str)] = &[
        // mem
        (&["mem", "read", "--addr", "1"], "InvalidArgument"),
        (&["mem", "read", "--session"], "SessionMissing"),
        (
            &["mem", "read", "--pid", "1", "--root", "x"],
            "InvalidArgument",
        ),
        (
            &["mem", "regions", "--pid", "1", "--root", "dma"],
            "DmaUnavailable",
        ),
        (&["mem", "write", "--value", "1"], "InvalidArgument"),
        (&["mem", "ptr", "--base", "0x1"], "InvalidArgument"),
        (&["mem", "struct"], "InvalidArgument"),
        (&["mem", "unity-gameobjects"], "InvalidArgument"),
        (&["mem", "unity-cameras"], "InvalidArgument"),
        (
            &[
                "mem",
                "unity-mesh",
                "--pid",
                "1",
                "--addr",
                "0x10004",
                "--part",
                "vertices",
            ],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-mesh",
                "--session",
                "--managed",
                "zz",
                "--part",
                "vertices",
            ],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-mesh",
                "--session",
                "--addr",
                "0x10000",
                "--part",
                "vertices",
                "--stream",
                "4",
            ],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-mesh",
                "--session",
                "--addr",
                "0x10000",
                "--part",
                "vertices",
                "--submesh",
                "0",
            ],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-mesh",
                "--session",
                "--addr",
                "0x10000",
                "--part",
                "indices",
                "--stream",
                "0",
            ],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-mesh",
                "--session",
                "--addr",
                "0x10000",
                "--part",
                "indices",
                "--max-bytes",
                "0",
            ],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-mesh",
                "--session",
                "--addr",
                "0x10000",
                "--part",
                "indices",
                "--max-bytes",
                "16777217",
            ],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-mesh",
                "--session",
                "--addr",
                "0x10000",
                "--part",
                "indices",
                "--submesh",
                "0",
                "--max-bytes",
                "16777216",
            ],
            "SessionMissing",
        ),
        (
            &["mem", "unity-texture", "--pid", "1", "--addr", "0x10004"],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-texture", "--session", "--managed", "zz"],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-texture",
                "--session",
                "--addr",
                "0x10000",
                "--max-bytes",
                "0",
            ],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-texture",
                "--session",
                "--addr",
                "0x10000",
                "--max-bytes",
                "16777217",
            ],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-texture",
                "--session",
                "--addr",
                "0x10000",
                "--max-bytes",
                "16777216",
            ],
            "SessionMissing",
        ),
        (
            &["mem", "unity-gameobject", "--addr", "1"],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-managed", "--pid", "1", "--addr", "zz"],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-managed", "--pid", "1", "--addr", "0x10004"],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-snapshot",
                "--tag",
                "../x",
                "--addr",
                "0x10000",
            ],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-snapshot", "--tag", "a", "--addr", "0x10004"],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-snapshot",
                "--tag",
                "a",
                "--addr",
                "0x10000",
                "--select",
                "fields[*].value",
            ],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-snapshot",
                "--tag",
                "a",
                "--addr",
                "0x10000",
                "--select",
                "type",
                "type",
            ],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-diff", "--before", "../x", "--after", "b"],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-diff", "--before", "a", "--after", "b"],
            "SnapshotReadFailed",
        ),
        (
            &["mem", "unity-watch", "--addr", "0x10000", "--frames", "0"],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-watch", "--addr", "0x10000", "--frames", "65"],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-watch",
                "--addr",
                "0x10000",
                "--frames",
                "2",
                "--interval-ms",
                "60001",
            ],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-watch", "--addr", "0x10004", "--frames", "2"],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-watch",
                "--addr",
                "0x10000",
                "--frames",
                "2",
                "--select",
                "fields[",
            ],
            "InvalidArgument",
        ),
        (
            &[
                "mem",
                "unity-watch",
                "--session",
                "--addr",
                "0x10000",
                "--frames",
                "2",
            ],
            "SessionMissing",
        ),
        (
            &["mem", "unity-refs", "--addr", "0x10000", "--depth", "0"],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-refs", "--addr", "0x10000", "--depth", "5"],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-refs", "--addr", "0x10004"],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-refs", "--session", "--addr", "0x10000"],
            "SessionMissing",
        ),
        (
            &["mem", "unity-paths", "--addr", "0x10000", "--depth", "0"],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-paths", "--addr", "0x10000", "--depth", "5"],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-paths", "--addr", "0x10004"],
            "InvalidArgument",
        ),
        (
            &["mem", "unity-paths", "--session", "--addr", "0x10000"],
            "SessionMissing",
        ),
        (&["mem", "scan", "--value", "1"], "InvalidArgument"),
        (&["mem", "snap", "--tag", "../x"], "InvalidArgument"),
        (
            &["mem", "diff", "--before", "../x", "--after", "b"],
            "InvalidArgument",
        ),
        (
            &["mem", "diff", "--before", "a", "--after", "b"],
            "SnapshotReadFailed",
        ),
        (&["mem", "trace-writer", "--addr", "1"], "InvalidArgument"),
        (
            &["mem", "native", "watch", "--addr", "0x10000"],
            "InvalidArgument",
        ),
        (
            &[
                "mem", "native", "watch", "--addr", "0x10000", "--pid", "4", "--root", "dma",
            ],
            "Unsupported",
        ),
        (
            &[
                "mem", "native", "probe", "--module", "a.exe", "--rva", "0x1000",
            ],
            "InvalidArgument",
        ),
        (
            &[
                "mem", "native", "probe", "--module", "a.exe", "--rva", "0x1000", "--pid", "4",
                "--root", "dma",
            ],
            "Unsupported",
        ),
        // static
        (&["static", "inspect", "--binary", gone], "FileReadFailed"),
        (&["static", "inspect", "--binary", exe], "InvalidPe"),
        (
            &[
                "static", "sig", "make", "--binary", gone, "--at", "1", "--len", "4",
            ],
            "FileReadFailed",
        ),
        (
            &[
                "static", "sig", "make", "--binary", exe, "--at", "z", "--len", "4",
            ],
            "InvalidArgument",
        ),
        (&["static", "sig", "find"], "InvalidArgument"),
        (&["static", "sig", "find", "--name", "x"], "SessionMissing"),
        (
            &["static", "sig", "find", "--name", "x", "--binary", hash],
            "SignatureNotFound",
        ),
        // verify
        (&["verify", "number", "--window", "x"], "InvalidArgument"),
        (
            &["verify", "number", "--window", "x", "--range", "1"],
            "InvalidArgument",
        ),
        (
            &[
                "verify",
                "number",
                "--window",
                "x",
                "--expect",
                "1",
                "--timeout",
                "z",
            ],
            "InvalidArgument",
        ),
        (
            &[
                "verify", "number", "--window", "x", "--expect", "1", "--remote",
            ],
            "AgentUnpaired",
        ),
        // payload
        (&["payload", "path", "llvm"], "PayloadNotInstalled"),
        (&["payload", "verify", "llvm"], "PayloadNotInstalled"),
        (&["payload", "verify-all"], "PayloadNotInstalled"),
        (&["payload", "list"], "PayloadNotInstalled"),
        (&["payload", "pins", "--pins", gone], "PinsInvalid"),
        (
            &[
                "payload", "manifest", "--pins", gone, "--stage", gone, "--out", gone,
            ],
            "PinsInvalid",
        ),
        // session and mode
        (&["session", "show"], "SessionMissing"),
        (&["session", "attach", "--pid", "1"], "SessionMissing"),
        (&["session", "init"], "InvalidArgument"),
        (&["session", "init", "--mode", "x"], "InvalidArgument"),
        (
            &["session", "init", "--name", "no-such-game.exe"],
            "ProcessNotRunning",
        ),
        (&["mode", "show", "--mode", "x"], "InvalidArgument"),
        // dump, goal, db
        (&["dump", "import", "--file", exe], "DumpImportInvalid"),
        (&["dump", "show"], "SessionMissing"),
        (&["dump", "run", "x"], "EngineUnknown"),
        (&["dump", "x"], "EngineUnknown"),
        (
            &["dump", "run", exe, "--engine", "unity"],
            "DumpUnavailable",
        ),
        (
            &["goal", "plan", "--goal", "hp", "--binary", "x"],
            "InvalidArgument",
        ),
        (
            &[
                "goal",
                "bind",
                "--struct",
                "A",
                "--field",
                "b",
                "--address",
                "1",
                "--evidence",
                "x",
            ],
            "SessionMissing",
        ),
        (&["db", "brief", "--binary", "x"], "InvalidArgument"),
        (&["db", "stale", "--binary", "x"], "InvalidArgument"),
        (&["db", "explain", "999"], "FactNotFound"),
        (
            &["db", "export", "--format", "x", "--out", gone],
            "InvalidArgument",
        ),
        (&["db", "import", "--file", gone], "ImportReadFailed"),
        (&["db", "import", "--file", exe], "DbImportInvalid"),
        (
            &["db", "carry", "--from", "x", "--to", exe],
            "InvalidArgument",
        ),
        (
            &["db", "carry", "--from", hash, "--to", gone],
            "FileReadFailed",
        ),
        // build, launch, agent
        (&["build", "--spec", gone], "BuildSpecInvalid"),
        (&["build", "--spec", exe], "BuildSpecInvalid"),
        (
            &["menu", "check", "--template", "nope"],
            "MenuTemplateMissing",
        ),
        (
            &["menu", "check", "--template", gone],
            "MenuTemplateMissing",
        ),
        (&["menu", "check", "--template", exe], "MenuTemplateInvalid"),
        (
            &["menu", "generate", "--template", exe],
            "MenuTemplateInvalid",
        ),
        (&["menu", "generate"], "BuildToolMissing"),
        (&["launch"], "InvalidArgument"),
        (&["launch", "--capture-card"], "LaunchUnsupported"),
        (&["launch", "--exe", gone], "FileNotFound"),
        (&["launch", "--manifest", gone], "BuildManifestMissing"),
        (&["launch", "--manifest", exe], "BuildManifestInvalid"),
        (&["launch", "--exe", exe, "--remote"], "AgentUnpaired"),
        (&["agent", "probe"], "AgentUnpaired"),
        (&["agent", "unpair"], "AgentUnpaired"),
        (&["agent", "approve", "--window", "1"], "AgentUnpaired"),
        (&["agent", "copy", "--dest", gone], "PayloadNotInstalled"),
        (
            &[
                "agent",
                "pair",
                "--endpoint",
                "127.0.0.1:1",
                "--timeout",
                "z",
            ],
            "InvalidArgument",
        ),
    ];
    for (args, code) in cases {
        let value = env.fails(args, 1, code);
        assert_eq!(value["retryable"], false, "{args:?}: {value}");
    }
}

#[test]
fn an_agent_that_does_not_answer_is_retryable_but_a_bad_endpoint_is_not() {
    let env = Env::new();
    // A port that was free a moment ago, so nothing answers on it.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let pair = |endpoint: &str| {
        env.fails(
            &["agent", "pair", "--endpoint", endpoint, "--yes"],
            1,
            "AgentUnreachable",
        )
    };
    assert_eq!(pair(&format!("127.0.0.1:{port}"))["retryable"], true);
    assert_eq!(pair("127.0.0.1:notaport")["retryable"], false);
}

#[test]
fn damaged_saved_state_fails_with_the_envelope() {
    let env = Env::new();
    std::fs::write(env.path("wb").join("session.json"), "{").unwrap();
    env.fails(&["session", "show"], 1, "SessionInvalid");
    std::fs::write(
        env.path("home").join("binary.db"),
        "not a database".repeat(100),
    )
    .unwrap();
    let (exit, value) = env.json(&["db", "stats"]);
    assert_eq!(exit, 1);
    assert_error(&value);
}

#[test]
fn probes_that_fail_inside_a_report_are_envelopes_and_the_report_exits_0() {
    let env = Env::new();
    for (args, failure) in [
        (&["target", "probe"][..], "/target/failure"),
        (&["target", "probe"], "/arch/failure"),
        (&["target", "probe"], "/agent/failure"),
        (&["agent", "status"], "/failure"),
        // The app asks with `--json`.
        (&["agent", "status", "--json"], "/failure"),
        (&["dma", "probe"], "/failure"),
    ] {
        let (exit, report) = env.json(args);
        assert_eq!(exit, 0, "{args:?}: {report}");
        assert_error(report.pointer(failure).unwrap());
        assert_only_envelopes(&report);
    }
}

#[test]
fn verify_all_reports_each_failed_entry_and_the_whole_in_the_envelope() {
    let env = Env::new();
    let payload = env.path("root").join("payload");
    std::fs::create_dir_all(payload.join("bin")).unwrap();
    for name in ["good", "bad"] {
        std::fs::write(payload.join("bin").join(name), name).unwrap();
    }
    let pins = env.file(
        "pins.toml",
        &format!(
            "schema = 1\npayload_revision = 1\n{}",
            ["good", "bad"]
                .map(|n| format!(
                    "[entries.{n}]\nversion = \"1\"\nkind = \"file\"\npath = \"bin/{n}\"\nentry = \"bin/{n}\"\n"
                ))
                .concat()
        ),
    );
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let (exit, made) = env.json(&[
        "payload",
        "manifest",
        "--pins",
        &pins,
        "--stage",
        &path(&payload),
        "--out",
        &path(&payload.join("manifest.json")),
    ]);
    assert_eq!(exit, 0, "{made}");
    let (exit, all) = env.json(&["payload", "verify-all"]);
    assert_eq!(exit, 0, "{all}");
    assert_eq!(all["ok"], true);

    std::fs::write(payload.join("bin").join("bad"), "tampered").unwrap();
    let (exit, all) = env.json(&["payload", "verify-all"]);
    assert_eq!(exit, 1, "{all}");
    assert_failed_result(&all);
    assert_eq!(all["code"], "PayloadVerifyFailed");
    assert_eq!(all["entries"]["good"]["ok"], true);
    assert_error(&all["entries"]["bad"]);
    assert_eq!(all["entries"]["bad"]["code"], "PayloadHashMismatch");
}

#[test]
fn a_batch_read_with_no_valid_entry_fails_before_the_target_is_opened() {
    let env = Env::new();
    // No target is given, which would be the failure if one was looked for.
    let (exit, value) = env.json(&["mem", "read", "--entry", "nope:0x10", "--entry", "u32"]);
    assert_eq!(exit, 1, "{value}");
    assert_failed_result(&value);
    assert_eq!(value["code"], "InvalidArgument");
    assert_eq!(value["message"], "no --entry is valid");
    assert_eq!(value["failed"], 2);
    for (index, entry) in ["nope:0x10", "u32"].iter().enumerate() {
        assert_failed_result(&value["entries"][index]);
        assert_eq!(value["entries"][index]["entry"], *entry);
    }

    // One valid entry is enough to look for the target.
    let args = ["mem", "read", "--entry", "nope:0x10", "--entry", "u32:0x10"];
    let value = env.fails(&args, 1, "InvalidArgument");
    assert!(value["message"].as_str().unwrap().contains("pid"));

    // The two forms do not mix.
    for single in [
        ["--addr", "0x10"],
        ["--rva", "0x10"],
        ["--module", "a.dll"],
        ["--type", "u8"],
        ["--len", "4"],
    ] {
        let mut args = vec!["mem", "read", "--pid", "1", "--entry", "u32:0x10"];
        args.extend(single);
        env.fails(&args, 2, "InvalidArgument");
    }
}

#[test]
fn a_bad_comparison_fails_before_the_target_is_opened() {
    let env = Env::new();
    let many = vec!["0x1000"; 17];
    for (more, why) in [
        (&many[..], "17 bases"),
        (&["nope"], "nope"),
        (&["0x2000", "--len", "4104"], "4104 bytes"),
        (&["0x2000", "--len", "12"], "12 bytes"),
        (&["0x2000", "--width", "3"], "width of 3"),
        (&["0x2000", "--samples", "0"], "0 samples"),
        (&["0x2000", "--samples", "9"], "9 samples"),
        (&["0x2000", "--interval-ms", "5001"], "5001 ms"),
        (&["0x2000", "--from", "0x100"], "0x100"),
        (&["0x2000", "--limit", "65"], "65 rows"),
    ] {
        let args = [&["mem", "compare", "--base"], more].concat();
        // No target is given, which would be the failure if one was looked for.
        let value = env.fails(&args, 1, "InvalidArgument");
        let message = value["message"].as_str().unwrap();
        assert!(message.contains(why), "{args:?}: {message}");
    }
    env.fails(
        &["mem", "compare", "--session", "--base", "0x1000", "0x2000"],
        1,
        "SessionMissing",
    );
}

#[test]
fn a_bad_tape_is_refused_without_a_target() {
    let env = Env::new();
    for (more, why) in [
        (&["--samples", "9"][..], "9 samples"),
        (&["--len", "4104"], "4104 bytes"),
        (&["--base-label", "before"], "no `=`"),
        (&["--base-label", "2=x"], "known index"),
        (&["--sample-label", "0=a", "--sample-label", "0=b"], "again"),
    ] {
        let args = [
            &["mem", "tape", "record", "--base", "0x1000", "0x2000"],
            more,
        ]
        .concat();
        // No target is given, which would be the failure if one was looked for.
        let value = env.fails(&args, 1, "InvalidArgument");
        let message = value["message"].as_str().unwrap();
        assert!(message.contains(why), "{args:?}: {message}");
    }

    let id = "0123456789abcdef0123456789abcdef";
    let compare = ["mem", "tape", "compare", id];
    env.fails(&compare, 1, "TapeReadFailed");
    env.fails(
        &["mem", "tape", "compare", "../session"],
        1,
        "InvalidArgument",
    );
    std::fs::create_dir_all(env.path("home/tapes")).unwrap();
    let file = format!("home/tapes/{id}.json");
    env.file(&file, "{\"schema\":1");
    env.fails(&compare, 1, "TapeInvalid");
    env.file(&file, &" ".repeat(4 * 1024 * 1024 + 1));
    env.fails(&compare, 1, "TapeTooLarge");
}

#[test]
fn a_bad_tournament_is_refused_without_a_target() {
    let env = Env::new();
    let id = "0123456789abcdef0123456789abcdef";
    let missing = env.path("missing.json");
    let args = |file: &str| ["mem", "tape", "tournament", id, file].map(String::from);
    let fails = |file: &str, code: &str| {
        let args = args(file);
        env.fails(&args.each_ref().map(String::as_str), 1, code)
    };
    fails(missing.to_str().unwrap(), "FileReadFailed");
    for text in [
        "nope",
        "{}",
        r#"{"candidates":[{"base_index":0,"kind":"quaternion","stride":16,"space":"world"}]}"#,
        r#"{"candidates":[{"base_index":0,"kind":"matrix","stride":64,"space":"moon"}]}"#,
        r#"{"candidates":[],"budget":1}"#,
    ] {
        let value = fails(&env.file("request.json", text), "InvalidArgument");
        let message = value["message"].as_str().unwrap();
        assert!(message.contains("not a tournament request"), "{message}");
    }
    fails(
        &env.file("request.json", r#"{"candidates":[]}"#),
        "TapeReadFailed",
    );
}

#[test]
fn a_bad_property_request_is_refused_without_a_target() {
    let env = Env::new();
    let id = "0123456789abcdef0123456789abcdef";
    let fails = |file: &str, code: &str| {
        let value = env.fails(&["mem", "tape", "classify", id, file], 1, code);
        value["message"].as_str().unwrap().to_string()
    };
    fails(env.path("missing.json").to_str().unwrap(), "FileReadFailed");
    for text in [
        "nope",
        "{}",
        r#"{"candidates":[{"base_index":0,"offset":0,"value_type":"u8","semantic":"team"}]}"#,
        r#"{"candidates":[{"base_index":0,"offset":0,"value_type":"u32","semantic":"ammo"}]}"#,
        r#"{"candidates":[],"actions":[{"sample":1,"direction":"up"}]}"#,
        r#"{"candidates":[],"budget":1}"#,
    ] {
        let message = fails(&env.file("request.json", text), "InvalidArgument");
        assert!(message.contains("not a property request"), "{message}");
    }
    fails(
        &env.file("request.json", r#"{"candidates":[]}"#),
        "TapeReadFailed",
    );
}

#[test]
fn a_bad_memory_batch_fails_before_the_target_is_opened() {
    let env = Env::new();
    let run = |text: &str| {
        let file = env.file("ops.json", text);
        // No target is given, which would be the failure if one was looked for.
        let value = env.fails(
            &["mem", "batch", "--batch-file", &file],
            1,
            "InvalidArgument",
        );
        value["message"].as_str().unwrap().to_string()
    };
    assert!(run("nope").contains("not a JSON array"));
    assert!(run("[]").contains("no operations"));
    let write = r#"[{"op":"modules"},{"op":"write","addr":"0x10"}]"#;
    assert!(run(write).contains("batch operation 1: unknown variant"));
    let many = vec![r#"{"op":"modules"}"#; 33].join(",");
    assert!(run(&format!("[{many}]")).contains("33 operations"));
    for (second, why) in [
        (
            r#"{"id":"a","op":"modules"}"#,
            "already that of operation 0",
        ),
        (
            r#"{"op":"read","addr":"$x.value"}"#,
            "no operation has the id `x`",
        ),
        (r#"{"id":"b","op":"read","addr":"$b.value"}"#, "its own"),
        (r#"{"op":"read","addr":"$c.value"}"#, "runs later"),
        (r#"{"op":"read","addr":"$a.value[*]"}"#, "index"),
        (
            r#"{"op":"unity_object","addr":"$a.objects[*].view"}"#,
            "a `read` operation has no list",
        ),
        (
            r#"{"op":"unity_object","addr":"$a.x[*].y[*]"}"#,
            "more than one index [*]",
        ),
        (r#"{"op":"modules","select":[]}"#, "`select` has no paths"),
        (
            r#"{"op":"modules","select":["count","a["]}"#,
            "select[1] `a[` has an index",
        ),
        (r#"{"op":"unity_objects","limit":257}"#, "limit 257"),
        (r#"{"op":"compare","bases":[]}"#, "0 bases"),
        (
            r#"{"op":"compare","bases":["0x10",32],"len":4104}"#,
            "4104 bytes",
        ),
        (
            r#"{"op":"compare","bases":["$x.value",32]}"#,
            "no operation has the id `x`",
        ),
        (r#"{"op":"unity_objects","limit":0}"#, "limit 0"),
        (r#"{"op":"unity_object"}"#, "missing field `addr`"),
        (r#"{"op":"unity_object","addr":"zz"}"#, "zz"),
        (r#"{"op":"unity_gameobjects"}"#, "GameObjectManager"),
        (
            r#"{"op":"unity_gameobjects","gom":8,"limit":257}"#,
            "limit 257",
        ),
        (r#"{"op":"unity_cameras"}"#, "GameObjectManager"),
        (r#"{"op":"unity_cameras","gom":8,"limit":257}"#, "limit 257"),
        (r#"{"op":"unity_gameobject"}"#, "missing field `addr`"),
        (r#"{"op":"unity_gameobject","addr":"zz"}"#, "zz"),
        (
            r#"{"op":"unity_gameobject","addr":"$a.objects[*].object"}"#,
            "a `read` operation has no list",
        ),
        (r#"{"op":"unity_managed"}"#, "missing field `addr`"),
        (r#"{"op":"unity_managed","addr":"zz"}"#, "zz"),
        (
            r#"{"op":"unity_managed","addr":"0x10004"}"#,
            "0x10004 is not an aligned user-space address",
        ),
        (
            r#"{"op":"unity_managed","addr":"$a.objects[*].view"}"#,
            "a `read` operation has no list",
        ),
        (
            r#"{"op":"unity_object","addr":"$x.objects[0].view"}"#,
            "no operation has the id `x`",
        ),
    ] {
        let message = run(&format!(
            r#"[{{"id":"a","op":"read","addr":"0x10"}},{second},{{"id":"c","op":"modules"}}]"#
        ));
        assert!(message.starts_with("batch operation 1: "), "{message}");
        assert!(message.contains(why), "{message}");
    }
    let slow = r#"[{"op":"compare","bases":[16,32],"samples":8,"interval_ms":5000},{"op":"compare","bases":[16,32]}]"#;
    assert!(run(slow).contains("35200 ms"));
    // A good batch is what gets the target looked for.
    assert!(run(r#"[{"op":"modules"}]"#).contains("pid"));
    let linked = r#"[{"id":"a","op":"read","addr":"0x10"},{"op":"read","addr":"$a.value"}]"#;
    assert!(run(linked).contains("pid"));

    let gone = env.path("gone.json").to_string_lossy().into_owned();
    env.fails(
        &["mem", "batch", "--batch-file", &gone],
        1,
        "FileReadFailed",
    );
    env.fails(&["mem", "batch", "--pid", "1"], 2, "InvalidArgument");
}

/// Reads this test's own process, so no target has to be started.
#[test]
#[cfg(windows)]
fn live_memory_failures_use_the_envelope_and_empty_scans_do_not() {
    let env = Env::new();
    let pid = std::process::id().to_string();
    let live = |command: &str, rest: &[&str]| {
        let mut args = vec!["mem", command, "--pid", &pid, "--root", "process"];
        args.extend(rest);
        env.json(&args)
    };
    for (command, rest) in [
        ("read", &["--addr", "0x10"][..]),
        ("read", &["--addr", "0x10", "--type", "nope"]),
        ("read", &["--addr", "zz"]),
        ("read", &["--module", "no-such.dll", "--rva", "1"]),
        ("write", &["--addr", "0x10", "--value", "1"]),
        ("write", &["--addr", "0x10", "--value", "nope"]),
        ("ptr", &["--base", "0x10", "--offsets", "1"]),
        ("struct", &["--addr", "0x10"]),
        ("struct", &["--addr", "0x10", "--layout", "a"]),
        ("struct", &["--addr", "0x10", "--struct", "A"]),
        ("scan", &["--value", "nope"]),
        ("scan", &["--value", "1", "--module", "no-such.dll"]),
        ("trace-writer", &["--addr", "0x10"]),
    ] {
        let (exit, value) = live(command, rest);
        assert_error(&value);
        assert_eq!(exit, 1, "{command} {rest:?}: {value}");
    }

    // A struct with an unreadable field is still a report on all of them.
    let (exit, report) = live("struct", &["--addr", "0x10", "--layout", "a=0:u32"]);
    assert_eq!(exit, 0, "{report}");
    assert_eq!(report["ok"], true);
    assert_failed_result(&report["fields"][0]);
    assert_eq!(report["fields"][0]["name"], "a");

    // Matching nothing is a result: exit 0, `empty`, and none of the error fields.
    let exe = std::env::current_exe().unwrap();
    let module = exe.file_name().unwrap().to_str().unwrap();
    let value = "0xfedcba9876543217";
    let (exit, none) = live(
        "scan",
        &["--module", module, "--type", "u64", "--value", value],
    );
    assert_eq!(exit, 0, "{none}");
    assert_eq!(none["ok"], false);
    assert_eq!(none["empty"], true);
    for field in ["code", "message", "fix", "retryable"] {
        assert!(none.get(field).is_none(), "{none}");
    }
}
