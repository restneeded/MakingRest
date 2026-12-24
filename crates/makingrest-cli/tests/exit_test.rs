//! The core loop exit test, run against the built binary.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn makingrest(args: &[&str], state: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_makingrest"))
        .args(args)
        .arg("--state-dir")
        .arg(state)
        .env_remove("OPENROUTER_API_KEY")
        .env("MAKINGREST_KEY_STORE", "none")
        .env_remove("OPENROUTER_BASE_URL")
        .env_remove("MAKINGREST_CONFIG")
        .env_remove("MAKINGREST_HOME")
        .output()
        .expect("the makingrest binary runs")
}

fn only_run_id(state: &Path) -> String {
    let runs: Vec<_> = fs::read_dir(state.join("runs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(runs.len(), 1, "expected one run, found {runs:?}");
    runs[0].clone()
}

#[test]
fn fake_model_creates_hello_txt_and_the_log_shows_it() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let goal = "Create a file named hello.txt containing the word hello";
    let out = makingrest(
        &[
            "run",
            "--goal",
            goal,
            "--model",
            "fake",
            "--workdir",
            work.path().to_str().unwrap(),
        ],
        state.path(),
    );
    // Nothing checks the goal, so the run ends for the person to look at.
    assert_eq!(
        out.status.code(),
        Some(8),
        "run failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(work.path().join("hello.txt")).unwrap(),
        "hello"
    );

    let run_id = only_run_id(state.path());
    let events_path = state.path().join("runs").join(&run_id).join("events.jsonl");
    let raw = fs::read_to_string(&events_path).unwrap();
    let kinds: Vec<String> = raw
        .lines()
        .map(|l| {
            serde_json::from_str::<serde_json::Value>(l).unwrap()["kind"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(kinds.first().map(String::as_str), Some("run_started"));
    assert_eq!(kinds.last().map(String::as_str), Some("run_ended"));

    let log = makingrest(&["log", "--run", &run_id], state.path());
    assert!(log.status.success());
    let text = String::from_utf8_lossy(&log.stdout);
    assert!(text.contains(goal), "{text}");
    assert!(text.contains("call write_file"), "{text}");
    assert!(
        text.contains("ok write_file: wrote 5 bytes to hello.txt"),
        "{text}"
    );
    assert!(text.contains("run ended: needs review"), "{text}");

    let runs = makingrest(&["runs"], state.path());
    assert!(String::from_utf8_lossy(&runs.stdout).contains(&run_id));

    // The person looks and takes it. Only that makes it finished, and it happens once.
    let status = || {
        let out = makingrest(&["status", "--run", &run_id], state.path());
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let shown = status();
    assert!(shown.contains("state needs review"), "{shown}");
    assert!(
        shown.contains(&format!("requirement {goal} [open, needs a command")),
        "{shown}"
    );
    let accepted = makingrest(&["accept", "--run", &run_id], state.path());
    assert!(
        accepted.status.success(),
        "{}",
        String::from_utf8_lossy(&accepted.stderr)
    );
    let shown = status();
    assert!(shown.contains("state finished"), "{shown}");
    assert!(
        shown.contains(&format!("requirement {goal} [accepted,")),
        "{shown}"
    );
    let log = makingrest(&["log", "--run", &run_id], state.path());
    let text = String::from_utf8_lossy(&log.stdout);
    assert!(text.contains("the person accepted the run"), "{text}");
    let again = makingrest(&["accept", "--run", &run_id], state.path());
    assert_eq!(again.status.code(), Some(1));
}

#[test]
fn step_budget_ends_the_run_with_exit_code_3() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let step = r#"{"tool_calls": [{"name": "read_file", "arguments": {"path": "missing.txt"}}]}"#;
    let script = work.path().join("loop.json");
    fs::write(&script, format!("[{step}, {step}, {step}, {step}, {step}]")).unwrap();
    let model = format!("fake:{}", script.display());
    let out = makingrest(
        &[
            "run",
            "--goal",
            "never ends",
            "--model",
            &model,
            "--max-steps",
            "2",
            "--quiet",
            "--workdir",
            work.path().to_str().unwrap(),
        ],
        state.path(),
    );
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stdout).contains("step budget"));
}

#[test]
fn openrouter_without_a_key_fails_before_creating_a_run() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let out = makingrest(
        &[
            "run",
            "--goal",
            "g",
            "--model",
            "openrouter:openai/gpt-4o-mini",
            "--workdir",
            work.path().to_str().unwrap(),
        ],
        state.path(),
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("OPENROUTER_API_KEY"));
    assert!(!state.path().join("runs").exists());
}
