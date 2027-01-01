//! The goals and memory exit test, run against the built binary with the
//! scripted fake model, so it needs no API key.
//!
//! A copy of `fixtures/failing-test` has a failing `cargo test`, which is the run's check.
//! The script first claims it is done (the check fails, so the claim is rejected and the
//! failure goes to memory), then starts a slow shell command. The test kills the process
//! during that command, resumes the run, and expects it to finish only once the check
//! passes after the fix.

mod common;

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn makingrest() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_makingrest"));
    command
        .env_remove("OPENROUTER_API_KEY")
        .env("MAKINGREST_KEY_STORE", "none")
        .env_remove("OPENROUTER_BASE_URL")
        .env_remove("MAKINGREST_CONFIG")
        .env_remove("MAKINGREST_HOME");
    command
}

fn run(args: &[&str], state: &Path) -> Output {
    let mut args = args.to_vec();
    let external = args
        .windows(2)
        .find(|pair| pair[0] == "--mode")
        .is_none_or(|pair| pair[1] == "external");
    if args.first() == Some(&"run") && external {
        args.splice(1..1, ["--runtime-driver", "ironshield"]);
    }
    if args.first() == Some(&"run") {
        common::offline(state);
    }
    makingrest()
        .args(args)
        .arg("--state-dir")
        .arg(state)
        .output()
        .expect("the makingrest binary runs")
}

fn shown(out: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/failing-test")
}

fn copy_fixture(to: &Path) {
    let from = fixture_dir();
    fs::create_dir_all(to.join("src")).unwrap();
    fs::copy(from.join("Cargo.toml"), to.join("Cargo.toml")).unwrap();
    fs::copy(from.join("src/lib.rs"), to.join("src/lib.rs")).unwrap();
}

fn only_run_id(state: &Path) -> Option<String> {
    let runs: Vec<String> = fs::read_dir(state.join("runs"))
        .ok()?
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(runs.len() <= 1, "expected one run, found {runs:?}");
    runs.into_iter().next()
}

fn events(state: &Path, run_id: &str) -> Vec<Value> {
    let path = state.join("runs").join(run_id).join("events.jsonl");
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn has_event(events: &[Value], kind: &str, test: impl Fn(&Value) -> bool) -> bool {
    events.iter().any(|e| e["kind"] == kind && test(&e["data"]))
}

#[test]
fn failing_test_is_recorded_survives_a_kill_and_ends_verified() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    copy_fixture(work.path());
    let script = fixture_dir().join("script.json");
    let model = format!("fake:{}", script.display());

    common::offline(state.path());
    let mut child = makingrest()
        .args([
            "run",
            "--runtime-driver",
            "ironshield",
            "--goal",
            "Make the tests in this crate pass",
            "--verify",
            "cargo test",
            "--model",
            &model,
            "--project",
            "phase2-exit-test",
            "--quiet",
            "--workdir",
        ])
        .arg(work.path())
        .arg("--state-dir")
        .arg(state.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the makingrest binary starts");

    // Wait until the slow shell call is in the log, then kill the process mid run.
    let deadline = Instant::now() + Duration::from_secs(300);
    let run_id = loop {
        if let Some(id) = only_run_id(state.path()) {
            let log = events(state.path(), &id);
            let sleeping = has_event(&log, "tool_call", |d| {
                d["name"] == "shell"
                    && d["arguments"]
                        .as_str()
                        .is_some_and(|a| a.contains("sleep 3"))
            });
            if sleeping {
                break id;
            }
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("the run ended before it could be killed: {status:?}");
        }
        assert!(
            Instant::now() < deadline,
            "the run never reached the slow call"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    child.kill().unwrap();
    child.wait().unwrap();

    let before = events(state.path(), &run_id);
    assert!(
        has_event(&before, "verification", |d| d["trigger"] == "start"
            && d["passed"] == false),
        "the first check should fail"
    );
    assert!(
        has_event(&before, "verification", |d| d["trigger"] == "claim"
            && d["passed"] == false),
        "the early finish should be checked and rejected"
    );
    assert!(
        // The check failing before the work is kept as not passing yet; failing again
        // after the early finish, it is the same failure repeated.
        has_event(&before, "memory", |d| d["action"]
            == "check_not_passing_yet")
            && has_event(&before, "memory", |d| d["action"] == "failure_repeated"),
        "the failure should be in memory before the kill"
    );
    assert!(!has_event(&before, "run_ended", |_| true));

    // The failure is in memory and can be listed for the run.
    let listed = run(&["memory", "--run", &run_id], state.path());
    assert!(listed.status.success(), "{}", shown(&listed));
    let listed_text = String::from_utf8_lossy(&listed.stdout);
    assert!(listed_text.contains("failure"), "{listed_text}");
    assert!(
        listed_text.contains("project:phase2-exit-test"),
        "{listed_text}"
    );

    // Resume uses the stored model spec and skips the replies already used.
    let resumed = run(&["resume", "--run", &run_id, "--quiet"], state.path());
    assert_eq!(resumed.status.code(), Some(0), "{}", shown(&resumed));
    assert!(
        String::from_utf8_lossy(&resumed.stdout).contains("verified: every check passed"),
        "{}",
        shown(&resumed)
    );
    assert!(
        fs::read_to_string(work.path().join("src/lib.rs"))
            .unwrap()
            .contains("a + b")
    );

    let after = events(state.path(), &run_id);
    assert!(has_event(&after, "run_resumed", |d| d["interrupted"]
        .as_array()
        .is_some_and(|a| a.len() == 1)));
    assert!(has_event(&after, "tool_result", |d| d["interrupted"] == true));
    assert!(
        has_event(&after, "verification", |d| d["trigger"] == "resume"
            && d["passed"] == false),
        "the resume should check again before going on"
    );
    assert!(has_event(&after, "verification", |d| d["trigger"]
        == "claim"
        && d["passed"] == true));
    assert!(has_event(&after, "checkpoint", |d| d["task"] == 1));
    assert!(has_event(&after, "memory", |d| d["action"] == "lesson_recorded"));
    assert!(has_event(&after, "memory", |d| d["action"] == "note_saved"));
    assert!(has_event(&after, "run_ended", |d| d["end"] == "verified"));

    let log = run(&["log", "--run", &run_id], state.path());
    let log_text = String::from_utf8_lossy(&log.stdout);
    assert!(log_text.contains("run resumed"), "{log_text}");
    assert!(log_text.contains("check #1 (claim): passed"), "{log_text}");
    assert!(log_text.contains("run ended: verified"), "{log_text}");

    // A finished run can be resumed again, to carry it on: it goes back to the model
    // rather than ending at once on its passing check. The script has no replies left.
    let again = run(&["resume", "--run", &run_id, "--quiet"], state.path());
    assert_ne!(again.status.code(), Some(1), "{}", shown(&again));
    assert!(
        String::from_utf8_lossy(&again.stdout).contains("no scripted replies left"),
        "{}",
        shown(&again)
    );
}

#[test]
fn tiny_context_limit_compacts_and_keeps_the_goal() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let big: String = (0..1_200)
        .map(|i| format!("line {i} of filler text\n"))
        .collect();
    fs::write(work.path().join("big.txt"), big).unwrap();
    let read = r#"{"tool_calls": [{"name": "read_file", "arguments": {"path": "big.txt"}}]}"#;
    let finish = r#"{"tool_calls": [{"name": "finish", "arguments": {"summary": "read it"}}]}"#;
    let script = work.path().join("script.json");
    fs::write(&script, format!("[{read}, {finish}]")).unwrap();
    let model = format!("fake:{}", script.display());
    let goal = "Read big.txt and remember this goal sentence";
    let out = run(
        &[
            "run",
            "--goal",
            goal,
            "--model",
            &model,
            "--compact-at",
            "8000",
            "--quiet",
            "--workdir",
            work.path().to_str().unwrap(),
        ],
        state.path(),
    );
    // It has no checks, so the person has the last word.
    assert_eq!(out.status.code(), Some(8), "{}", shown(&out));
    let run_id = only_run_id(state.path()).unwrap();
    let log = events(state.path(), &run_id);
    let compaction = log
        .iter()
        .find(|e| e["kind"] == "compaction")
        .expect("the run compacted");
    assert_eq!(compaction["data"]["reason"], "token_limit");
    let brief = compaction["data"]["messages"][0].as_str().unwrap();
    assert!(brief.contains(goal), "{brief}");
    assert!(brief.contains("read_file big.txt"), "{brief}");
    assert!(
        compaction["data"]["after_tokens"].as_u64().unwrap() < 8000,
        "{compaction}"
    );
    assert!(has_event(&log, "run_ended", |d| d["end"] == "needs_review"));
}
