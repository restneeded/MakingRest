//! The core loop exit test, run against the built binary.

mod common;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn makingrest(args: &[&str], state: &Path) -> Output {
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
    let said = String::from_utf8_lossy(&out.stdout);
    // Without executors there is no planner to name.
    assert!(
        said.contains("step budget of 2 used up after 2 tool calls\n"),
        "{said}"
    );
    assert!(said.contains("--max-steps <more than 2>"), "{said}");
    assert!(
        said.contains("calls: 2 model, 2 tool; 0 compactions"),
        "{said}"
    );

    let run_id = only_run_id(state.path());
    let events_path = state.path().join("runs").join(&run_id).join("events.jsonl");
    let inbox = state.path().join("runs").join(&run_id).join("inbox");
    let log = || fs::read_to_string(&events_path).unwrap();
    let before = log();
    let status = makingrest(&["status", "--run", &run_id], state.path());
    let shown = String::from_utf8_lossy(&status.stdout).into_owned();
    assert!(shown.contains("state step limit reached"), "{shown}");

    // Under the limit it used up it would only end again, so it is not started, and the
    // limit is not raised for the person.
    for args in [
        vec!["resume", "--run", &run_id, "--quiet"],
        vec!["resume", "--run", &run_id, "--quiet", "--max-steps", "2"],
        vec!["say", &run_id, "go on", "--quiet"],
    ] {
        let refused = makingrest(&args, state.path());
        assert_eq!(refused.status.code(), Some(1), "{args:?}");
        let why = String::from_utf8_lossy(&refused.stderr);
        assert!(why.contains("--max-steps <more than 2>"), "{args:?}: {why}");
    }
    assert_eq!(log(), before);
    let waiting = fs::read_dir(&inbox).map_or(0, |d| d.count());
    assert_eq!(waiting, 0, "a message that was refused is not left queued");

    // A larger limit counts the two steps already used, so 3 gives it one more.
    let resumed = makingrest(
        &["resume", "--run", &run_id, "--quiet", "--max-steps", "3"],
        state.path(),
    );
    assert_eq!(resumed.status.code(), Some(3));
    let said = String::from_utf8_lossy(&resumed.stdout);
    assert!(said.contains("calls: 3 model"), "{said}");
    assert!(said.contains("2 sessions"), "{said}");

    // A message goes on the same way, and the run reads it.
    let told = makingrest(
        &["say", &run_id, "go on", "--quiet", "--max-steps", "4"],
        state.path(),
    );
    assert_eq!(told.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&told.stdout).contains("calls: 4 model"));
    assert!(log().contains(r#""say":"go on""#));
}

#[test]
fn a_config_with_retired_backend_keys_still_starts_and_resumes_a_run() {
    const OLD: &str = include_str!("../../../fixtures/config/retired-backends.toml");
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let config = state.path().join("config.toml");
    let old = format!("{OLD}\n{}", common::OFFLINE);
    fs::write(&config, &old).unwrap();
    let step = r#"{"tool_calls": [{"name": "read_file", "arguments": {"path": "missing.txt"}}]}"#;
    let script = work.path().join("loop.json");
    fs::write(&script, format!("[{step}, {step}, {step}]")).unwrap();
    let model = format!("fake:{}", script.display());
    let start = [
        "run",
        "--mode",
        "external",
        "--goal",
        "never ends",
        "--model",
        &model,
        "--max-steps",
        "1",
        "--quiet",
        "--workdir",
        work.path().to_str().unwrap(),
    ];
    let shown = |out: &Output| {
        format!(
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    };
    let started = makingrest(&start, state.path());
    assert_eq!(started.status.code(), Some(3), "{}", shown(&started));

    let run_id = only_run_id(state.path());
    let resume = ["resume", "--run", &run_id, "--quiet", "--max-steps", "2"];
    let resumed = makingrest(&resume, state.path());
    assert_eq!(resumed.status.code(), Some(3), "{}", shown(&resumed));
    assert!(
        String::from_utf8_lossy(&resumed.stdout).contains("2 sessions"),
        "{}",
        shown(&resumed)
    );
    assert_eq!(fs::read_to_string(&config).unwrap(), old);

    // A key that was never valid still stops both.
    fs::write(&config, old.replace("[re]\n", "[re]\nunknown = 1\n")).unwrap();
    for args in [&start[..], &resume[..]] {
        let refused = makingrest(args, state.path());
        assert_eq!(refused.status.code(), Some(1), "{}", shown(&refused));
        let why = String::from_utf8_lossy(&refused.stderr);
        assert!(why.contains("unknown field `unknown`"), "{why}");
    }
}

#[test]
fn a_run_and_its_resume_name_their_config_file_to_what_they_start() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let place = tempfile::tempdir().unwrap();
    // The one in the state folder is not the run's.
    for name in ["first.toml", "second.toml"] {
        fs::write(place.path().join(name), common::OFFLINE).unwrap();
    }
    fs::write(state.path().join("config.toml"), "").unwrap();
    let look = if cfg!(windows) {
        "Get-Content env:MAKINGREST_CONFIG"
    } else {
        "printenv MAKINGREST_CONFIG"
    };
    let step =
        serde_json::json!({"tool_calls": [{"name": "shell", "arguments": {"command": look}}]});
    let script = work.path().join("look.json");
    fs::write(&script, serde_json::json!([step, step, step]).to_string()).unwrap();
    let model = format!("fake:{}", script.display());
    let makingrest = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_makingrest"))
            .args(args)
            .arg("--state-dir")
            .arg(state.path())
            .current_dir(place.path())
            .env("MAKINGREST_KEY_STORE", "none")
            .env_remove("MAKINGREST_CONFIG")
            .env_remove("MAKINGREST_HOME")
            .output()
            .expect("the makingrest binary runs");
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{said}");
    };
    makingrest(&[
        "run",
        "--runtime-driver",
        "ironshield",
        "--goal",
        "look",
        "--model",
        &model,
        "--max-steps",
        "1",
        "--quiet",
        "--config",
        "first.toml",
        "--workdir",
        work.path().to_str().unwrap(),
    ]);
    let run_id = only_run_id(state.path());
    makingrest(&[
        "resume",
        "--run",
        &run_id,
        "--max-steps",
        "2",
        "--quiet",
        "--config",
        "second.toml",
    ]);

    let log = state.path().join("runs").join(&run_id).join("events.jsonl");
    let log = fs::read_to_string(log).unwrap();
    let seen: Vec<String> = log
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["kind"] == "tool_result")
        .map(|event| event["data"]["content"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(seen.len(), 2, "{seen:?}");
    for (seen, name) in seen.iter().zip(["first.toml", "second.toml"]) {
        // The whole path, since the run works in another folder.
        let folder = place.path().file_name().unwrap().to_str().unwrap();
        let path = Path::new(folder).join(name);
        assert!(seen.contains(path.to_str().unwrap()), "{seen}");
    }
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
