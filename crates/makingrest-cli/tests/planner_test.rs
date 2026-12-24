//! A planner model handing the work to an executor model, run against the built binary,
//! across a stop at the step limit and a resume.

use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn makingrest(args: &[&str], state: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_makingrest"))
        .args(args)
        .arg("--state-dir")
        .arg(state)
        .env_remove("MAKINGREST_CONFIG")
        .env_remove("MAKINGREST_HOME")
        .output()
        .expect("the makingrest binary runs")
}

fn shown(out: &Output) -> String {
    format!(
        "status {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn exists_check(name: &str) -> String {
    if cfg!(windows) {
        format!("if (Test-Path {name}) {{ exit 0 }} else {{ exit 1 }}")
    } else {
        format!("test -f {name}")
    }
}

fn call(name: &str, arguments: Value) -> Value {
    json!({"tool_calls": [{"name": name, "arguments": arguments}]})
}

fn only_run_id(state: &Path) -> String {
    let runs: Vec<_> = fs::read_dir(state.join("runs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(runs.len(), 1, "expected one run folder, found {runs:?}");
    runs[0].clone()
}

/// A precise handoff that makes `<name>.txt`, for plan step a = 1 or b = 2.
fn handoff(name: &str) -> Value {
    let step = if name == "a" { 1 } else { 2 };
    json!({
        "task": format!("Create {name}.txt containing {name}."),
        "step": step,
        "owns": [format!("{name}.txt")],
        "detail": format!("{name}.txt is one of two fixture files in the folder's top; only the checks read it, so write nothing else and touch no other file."),
        "actions": [
            format!("Create {name}.txt in the top of the working folder"),
            format!("In {name}.txt, write the single line {name} and nothing else"),
        ],
    })
}

/// The planner's answer to the finish audit: both checks show the goal is met.
fn audit_passes() -> Value {
    let entry = json!({"id": 1, "met": true, "evidence": ["C1", "C2"]});
    json!({"text": json!({"requirements": [entry], "missing": []}).to_string()})
}

#[test]
fn a_planner_hands_off_two_steps_across_a_resume() {
    let work = tempfile::tempdir().unwrap();
    let scripts = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let planner = scripts.path().join("planner.json");
    let executor = scripts.path().join("executor.json");
    fs::write(
        &planner,
        serde_json::to_string(&json!([
            call(
                "update_plan",
                json!({"brief": "Two plain text files in an empty test folder. Each holds one short line; nothing reads them but the checks, and b.txt is made only after a.txt.", "steps": [
                    {"title": "Make a.txt", "checks": [exists_check("a.txt")]},
                    {"title": "Make b.txt", "checks": [exists_check("b.txt")]},
                ]})
            ),
            // A lone handoff is sent back once, in case it splits; sent again, it goes.
            call("delegate", handoff("a")),
            call("delegate", handoff("a")),
            call("delegate", handoff("b")),
            call("delegate", handoff("b")),
            call("finish", json!({"summary": "both files are there"})),
            audit_passes(),
        ]))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &executor,
        serde_json::to_string(&json!([
            call("write_file", json!({"path": "a.txt", "content": "a"})),
            call("finish", json!({"summary": "made a.txt"})),
            call("write_file", json!({"path": "b.txt", "content": "b"})),
            call("finish", json!({"summary": "made b.txt"})),
        ]))
        .unwrap(),
    )
    .unwrap();
    let planner_spec = format!("fake:{}", planner.display());
    let executor_spec = format!("fake:{}", executor.display());
    let a = exists_check("a.txt");
    let b = exists_check("b.txt");
    let out = makingrest(
        &[
            "run",
            "--goal",
            "make a.txt and b.txt",
            "--model",
            &planner_spec,
            "--executor",
            &executor_spec,
            "--verify",
            &a,
            "--verify",
            &b,
            "--max-steps",
            "3",
            "--workdir",
            work.path().to_str().unwrap(),
        ],
        state.path(),
    );
    // The plan and the first handoff, then the planner's step limit.
    assert_eq!(out.status.code(), Some(3), "{}", shown(&out));
    assert!(work.path().join("a.txt").exists());
    assert!(!work.path().join("b.txt").exists());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("the model above plans"), "{}", shown(&out));
    assert!(
        stderr.contains("executor 1 |   call write_file"),
        "{}",
        shown(&out)
    );

    let run_id = only_run_id(state.path());
    let resumed = makingrest(
        &["resume", "--run", &run_id, "--max-steps", "5"],
        state.path(),
    );
    assert!(resumed.status.success(), "{}", shown(&resumed));
    // The resumed executor picked up its script after the replies it had used.
    assert_eq!(fs::read_to_string(work.path().join("b.txt")).unwrap(), "b");
    assert!(String::from_utf8_lossy(&resumed.stdout).contains("verified"));

    let log = makingrest(&["log", "--run", &run_id], state.path());
    let text = String::from_utf8_lossy(&log.stdout);
    assert!(
        text.contains("plan (planner): 1. Make a.txt [pending]"),
        "{text}"
    );
    assert!(text.contains("[done]; 2. Make b.txt [done]"), "{text}");
    assert!(text.contains("executor 2 | run ended: verified"), "{text}");
    // Executor runs live inside the planner's run, not as runs of their own.
    assert_eq!(only_run_id(state.path()), run_id);
}

#[test]
fn a_stopped_run_resumes_with_the_executor_it_was_changed_to() {
    let work = tempfile::tempdir().unwrap();
    let scripts = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let planner = scripts.path().join("planner.json");
    let first = scripts.path().join("first.json");
    let second = scripts.path().join("second.json");
    fs::write(
        &planner,
        serde_json::to_string(&json!([
            call(
                "update_plan",
                json!({"brief": "Two plain text files in an empty test folder. Each holds one short line; nothing reads them but the checks, and b.txt is made only after a.txt.", "steps": [
                    {"title": "Make a.txt", "checks": [exists_check("a.txt")]},
                    {"title": "Make b.txt", "checks": [exists_check("b.txt")]},
                ]})
            ),
            call("delegate", handoff("a")),
            call("delegate", handoff("a")),
            call("delegate", handoff("b")),
            call("delegate", handoff("b")),
            call("finish", json!({"summary": "both files are there"})),
            audit_passes(),
        ]))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &first,
        serde_json::to_string(&json!([
            call("write_file", json!({"path": "a.txt", "content": "a"})),
            call("finish", json!({"summary": "made a.txt"})),
            call(
                "write_file",
                json!({"path": "b.txt", "content": "from the first"})
            ),
            call("finish", json!({"summary": "made b.txt"})),
        ]))
        .unwrap(),
    )
    .unwrap();
    // A fake script resumes after the replies the run already used, so the new one
    // starts with two it skips.
    fs::write(
        &second,
        serde_json::to_string(&json!([
            {"text": "skipped"},
            {"text": "skipped"},
            call("write_file", json!({"path": "b.txt", "content": "from the second"})),
            call("finish", json!({"summary": "made b.txt"})),
        ]))
        .unwrap(),
    )
    .unwrap();
    let planner_spec = format!("fake:{}", planner.display());
    let first_spec = format!("fake:{}", first.display());
    let second_spec = format!("fake:{}", second.display());
    let a = exists_check("a.txt");
    let b = exists_check("b.txt");
    let out = makingrest(
        &[
            "run",
            "--goal",
            "make a.txt and b.txt",
            "--model",
            &planner_spec,
            "--executor",
            &first_spec,
            "--verify",
            &a,
            "--verify",
            &b,
            "--max-steps",
            "3",
            "--workdir",
            work.path().to_str().unwrap(),
        ],
        state.path(),
    );
    assert_eq!(out.status.code(), Some(3), "{}", shown(&out));
    let run_id = only_run_id(state.path());

    let changed = makingrest(
        &["set-executor", "--run", &run_id, "--model", &second_spec],
        state.path(),
    );
    assert!(changed.status.success(), "{}", shown(&changed));
    assert!(
        String::from_utf8_lossy(&changed.stdout).contains("when it is resumed"),
        "{}",
        shown(&changed)
    );
    // Changed again and back: the last change is the one the resume uses.
    let other = makingrest(
        &["set-executor", "--run", &run_id, "--model", "fake"],
        state.path(),
    );
    assert!(other.status.success(), "{}", shown(&other));
    let stored = || {
        let tasks = makingrest_goal::TaskStore::open(&state.path().join("goals.db")).unwrap();
        tasks.run(&run_id).unwrap().unwrap().settings["executor_spec"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(stored(), "fake");
    // Changed back while the run is going, here a live marker for this test's own
    // process: stored at once, so the run view shows it and a resume uses it even if the
    // planner stops before it takes the request.
    let run_dir = state.path().join("runs").join(&run_id);
    let live = json!({"pid": std::process::id(), "at_ms": std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64});
    fs::write(run_dir.join("live.json"), live.to_string()).unwrap();
    let back = makingrest(
        &["set-executor", "--run", &run_id, "--model", &second_spec],
        state.path(),
    );
    assert!(back.status.success(), "{}", shown(&back));
    assert!(
        String::from_utf8_lossy(&back.stdout).contains("next handoff"),
        "{}",
        shown(&back)
    );
    assert_eq!(stored(), second_spec);
    fs::remove_file(run_dir.join("live.json")).unwrap();
    fs::remove_file(run_dir.join("executor_model.request")).unwrap();

    let resumed = makingrest(
        &["resume", "--run", &run_id, "--max-steps", "5"],
        state.path(),
    );
    assert!(resumed.status.success(), "{}", shown(&resumed));
    assert_eq!(
        fs::read_to_string(work.path().join("b.txt")).unwrap(),
        "from the second"
    );

    let unknown = makingrest(
        &[
            "set-executor",
            "--run",
            "20200101T000000Z-0000",
            "--model",
            &second_spec,
        ],
        state.path(),
    );
    assert!(!unknown.status.success());
}
