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
        .env_remove("MAKINGREST_WB")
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
fn the_shell_starts_after_the_run_environment_on_start_and_resume() {
    let [work, game, scripts, state] = [(); 4].map(|()| tempfile::tempdir().unwrap());
    let client = game.path().join("client.dll");
    fs::write(&client, "selected game bytes").unwrap();
    let planner = scripts.path().join("planner.json");
    let executor = scripts.path().join("executor.json");
    let look = |name: &str| {
        let command = if cfg!(windows) {
            format!("Get-Content env:{name}")
        } else {
            format!("printenv {name}")
        };
        call("shell", json!({"command": command}))
    };
    let session = |summary: &str| {
        [
            look("MAKINGREST_RUN_ID"),
            look("MAKINGREST_GAME_DIR"),
            look("MAKINGREST_WORKBENCH_DIR"),
            call("read_file", json!({"path": client.to_string_lossy()})),
            call("finish", json!({"summary": summary})),
        ]
    };
    // Between the two, the finish audit has its one question for the planner's model.
    let mut replies = session("started").to_vec();
    replies.push(json!({"text": "nothing to add"}));
    replies.extend(session("resumed"));
    fs::write(&planner, serde_json::to_string(&replies).unwrap()).unwrap();
    fs::write(&executor, "[]").unwrap();
    let out = makingrest(
        &[
            "run",
            "--goal",
            "check the workbench helper",
            "--model",
            &format!("fake:{}", planner.display()),
            "--executor",
            &format!("fake:{}", executor.display()),
            "--workdir",
            work.path().to_str().unwrap(),
            "--game-dir",
            game.path().to_str().unwrap(),
        ],
        state.path(),
    );
    // It has no checks, so the person has the last word.
    assert_eq!(out.status.code(), Some(8), "{}", shown(&out));
    let run = only_run_id(state.path());
    let resumed = makingrest(&["resume", "--run", &run], state.path());
    assert_eq!(resumed.status.code(), Some(8), "{}", shown(&resumed));

    let run_dir = state.path().join("runs").join(&run);
    let events: Vec<Value> = fs::read_to_string(run_dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let results = |name: &str| -> Vec<&str> {
        events
            .iter()
            .filter(|e| e["kind"] == "tool_result" && e["data"]["name"] == name)
            .map(|e| e["data"]["content"].as_str().unwrap())
            .collect()
    };
    let shell = results("shell");
    assert_eq!(shell.len(), 6, "{shell:?}");
    let workbench = run_dir.join("workbench");
    for seen in shell.chunks(3) {
        assert!(seen[0].contains(&run), "{seen:?}");
        assert!(seen[1].contains(game.path().to_str().unwrap()), "{seen:?}");
        assert!(seen[2].contains(workbench.to_str().unwrap()), "{seen:?}");
    }
    let read = results("read_file");
    assert_eq!(read.len(), 2, "{read:?}");
    assert!(read.iter().all(|r| r.contains("selected game bytes")));
    let tools = events[0]["data"]["tools"].as_array().unwrap();
    assert!(tools.contains(&json!("workbench")), "{tools:?}");
    assert!(tools.contains(&json!("re_probe")), "{tools:?}");
    assert!(!tools.contains(&json!("write_file")), "{tools:?}");
}
#[test]
fn a_run_reads_the_selected_game_folder_and_never_writes_there() {
    let [work, game, scripts, state] = [(); 4].map(|()| tempfile::tempdir().unwrap());
    let ini = game.path().join("game.ini");
    fs::write(&ini, "selected game text").unwrap();
    let script = scripts.path().join("model.json");
    let replies = json!([
        call("read_file", json!({"path": ini})),
        call("write_file", json!({"path": ini, "content": "changed"})),
        call("finish", json!({"summary": "read the game"})),
    ]);
    fs::write(&script, replies.to_string()).unwrap();
    let model = format!("fake:{}", script.display());
    let run = |game_dir: &Path| {
        makingrest(
            &[
                "run",
                "--goal",
                "read the game's settings",
                "--model",
                &model,
                "--workdir",
                work.path().to_str().unwrap(),
                "--game-dir",
                game_dir.to_str().unwrap(),
            ],
            state.path(),
        )
    };
    let missing = run(&game.path().join("nope"));
    assert!(!missing.status.success());
    assert!(shown(&missing).contains("does not exist"));
    let _ = fs::remove_dir_all(state.path().join("runs"));

    let out = run(game.path());
    let log = state.path().join("runs").join(only_run_id(state.path()));
    let events = fs::read_to_string(log.join("events.jsonl")).unwrap();
    let results: Vec<Value> = events
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["kind"] == "tool_result")
        .collect();
    let content = |i: usize| results[i]["data"]["content"].as_str().unwrap();
    assert!(content(0).contains("selected game text"), "{}", shown(&out));
    assert!(content(1).contains("PathOutsideWorkdir"), "{}", content(1));
    assert_eq!(fs::read_to_string(&ini).unwrap(), "selected game text");
    // The folder is kept with the run's settings, which is where a resume finds it.
    let started: Value = serde_json::from_str(events.lines().next().unwrap()).unwrap();
    assert_eq!(started["data"]["settings"]["game_dir"], json!(game.path()));
}
#[test]
fn a_resume_goes_on_in_another_work_folder_and_keeps_it() {
    let [old, new, scripts, state] = [(); 4].map(|()| tempfile::tempdir().unwrap());
    let script = scripts.path().join("model.json");
    let session = |name: &str| {
        let command = format!("echo {name} > from-shell.txt");
        [
            call("write_file", json!({"path": name, "content": name})),
            call("shell", json!({"command": command})),
            call("finish", json!({"summary": name})),
        ]
    };
    // After each session, the finish audit has its one question.
    let mut replies = Vec::new();
    for name in ["one.txt", "two.txt", "three.txt"] {
        replies.extend(session(name));
        replies.push(json!({"text": "nothing to add"}));
    }
    fs::write(&script, serde_json::to_string(&replies).unwrap()).unwrap();
    let out = makingrest(
        &[
            "run",
            "--goal",
            "write some files",
            "--model",
            &format!("fake:{}", script.display()),
            "--workdir",
            old.path().to_str().unwrap(),
        ],
        state.path(),
    );
    assert_eq!(out.status.code(), Some(8), "{}", shown(&out));
    let run = only_run_id(state.path());
    let stored = || {
        let tasks = makingrest_goal::TaskStore::open(&state.path().join("goals.db")).unwrap();
        tasks.run(&run).unwrap().unwrap().workdir
    };
    let before = stored();
    let resume = |more: &[&str]| {
        let mut args = vec!["resume", "--run", &run];
        args.extend(more);
        makingrest(&args, state.path())
    };

    let new_dir = new.path().to_str().unwrap();
    let gone = new.path().join("gone");
    let gone = gone.to_str().unwrap();
    for (more, why) in [
        (vec!["--workdir", "somewhere"], "has to be a full path"),
        (vec!["--workdir", gone], "does not exist"),
        // Refused only after the new folder was stored.
        (
            vec!["--workdir", new_dir, "--game-dir", gone],
            "does not exist",
        ),
    ] {
        let refused = resume(&more);
        assert!(!refused.status.success(), "{}", shown(&refused));
        assert!(shown(&refused).contains(why), "{}", shown(&refused));
        assert_eq!(stored(), before, "{more:?}");
    }

    let moved = resume(&["--workdir", new_dir]);
    assert_eq!(moved.status.code(), Some(8), "{}", shown(&moved));
    assert_eq!(stored(), new.path());
    // The next resume names no folder and stays in the new one.
    let stayed = resume(&[]);
    assert_eq!(stayed.status.code(), Some(8), "{}", shown(&stayed));
    assert_eq!(stored(), new.path());
    for name in ["two.txt", "three.txt", "from-shell.txt"] {
        assert!(new.path().join(name).exists(), "{name}");
    }
    let log = state.path().join("runs").join(&run).join("events.jsonl");
    let resumed_in: Vec<Value> = fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|event| event["kind"] == "run_resumed")
        .map(|event| event["data"]["workdir"].clone())
        .collect();
    assert_eq!(resumed_in, [json!(new.path()), json!(new.path())]);
    // No files are moved, in either direction.
    assert!(old.path().join("one.txt").exists());
    assert!(!new.path().join("one.txt").exists());
    assert!(!old.path().join("two.txt").exists());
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
        &["resume", "--run", &run_id, "--max-steps", "6"],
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
    // The result of each session says so too, above the line that counts everyone's calls.
    let started = String::from_utf8_lossy(&out.stdout);
    assert!(
        started.contains("step budget of 3 used up after 3 tool calls by the planner\n"),
        "{started}"
    );
    assert!(started.contains(", 5 tool (2 by executors);"), "{started}");
    let went_on = String::from_utf8_lossy(&resumed.stdout);
    assert!(
        went_on.contains("shown after 6 steps, 6 tool calls by the planner, "),
        "{went_on}"
    );
    assert!(went_on.contains(", 10 tool (4 by executors);"), "{went_on}");
    // The end of the run says its count leaves the executors out, in the log and as it goes.
    for shown in [&text, &String::from_utf8_lossy(&resumed.stderr)] {
        let ends: Vec<&str> = shown.lines().filter(|l| l.contains("run ended:")).collect();
        let (executors, own): (Vec<&str>, Vec<&str>) =
            ends.iter().partition(|l| l.contains("executor "));
        assert!(!executors.is_empty() && !own.is_empty(), "{shown}");
        assert!(
            own.iter().all(|l| l.contains(" tool calls by the planner")),
            "{shown}"
        );
        assert!(
            !executors.iter().any(|l| l.contains("by the planner")),
            "{shown}"
        );
    }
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
        &["resume", "--run", &run_id, "--max-steps", "6"],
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

/// The planner's run id, beside the runs of executors in processes of their own.
fn planner_run_id(state: &Path) -> String {
    fs::read_dir(state.join("runs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .find(|id| !id.contains("-x"))
        .expect("the planner has a run folder")
}

/// Writes the scripts of a planner that has a.txt made in the background, with `rest`
/// after the handoff, and of an executor that takes `secs` seconds over it. Returns the
/// arguments of the run.
fn background_run(scripts: &Path, work: &Path, rest: &[Value], secs: u32) -> Vec<String> {
    let mut steps = vec![
        call(
            "update_plan",
            json!({"steps": [{"title": "Make a.txt", "owns": ["a.txt"], "checks": [exists_check("a.txt")]}]}),
        ),
        call("delegate", {
            let mut args = handoff("a");
            args["background"] = json!(true);
            args
        }),
    ];
    steps.extend_from_slice(rest);
    let sleep = if cfg!(windows) {
        format!("Start-Sleep -Seconds {secs}")
    } else {
        format!("sleep {secs}")
    };
    let executor = json!([
        call("shell", json!({"command": sleep})),
        call("write_file", json!({"path": "a.txt", "content": "a"})),
        call("finish", json!({"summary": "made a.txt"})),
    ]);
    let spec = |name: &str, script: &Value| {
        let path = scripts.join(name);
        fs::write(&path, script.to_string()).unwrap();
        format!("fake:{}", path.display())
    };
    let work = work.to_str().unwrap().to_string();
    vec![
        "run".into(),
        "--goal".into(),
        "make a.txt".into(),
        "--model".into(),
        spec("planner.json", &Value::Array(steps)),
        "--executor".into(),
        spec("executor.json", &executor),
        "--verify".into(),
        exists_check("a.txt"),
        "--workdir".into(),
        work,
    ]
}

fn collect(args: Value) -> Value {
    call("delegate_collect", args)
}

#[test]
fn an_executor_works_in_the_background_while_the_planner_goes_on() {
    let work = tempfile::tempdir().unwrap();
    let scripts = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let finish = call("finish", json!({"summary": "a.txt is there"}));
    let args = background_run(
        scripts.path(),
        work.path(),
        &[
            call("delegate_status", json!({})),
            finish.clone(),
            collect(json!({"wait": true})),
            finish,
            audit_passes(),
        ],
        3,
    );
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = makingrest(&args, state.path());
    assert!(out.status.success(), "{}", shown(&out));
    assert_eq!(fs::read_to_string(work.path().join("a.txt")).unwrap(), "a");

    let run = state.path().join("runs").join(planner_run_id(state.path()));
    let events = makingrest_core::eventlog::read_events(&run.join("events.jsonl")).unwrap();
    let result = |name: &str| {
        let found = events
            .iter()
            .find(|e| e.data["name"] == name && e.data["content"].is_string());
        let found = found.unwrap_or_else(|| panic!("no result of {name}: {}", shown(&out)));
        (
            found.seq,
            found.data["content"].as_str().unwrap().to_string(),
        )
    };
    let status = result("delegate_status").1;
    assert!(status.contains("job-1: still working"), "{status}");
    let refused = result("finish").1;
    assert!(refused.contains("job-1 is still working"), "{refused}");
    // The planner had gone on before the executor made the file.
    let wrote = events
        .iter()
        .find(|e| e.data["data"]["name"] == "write_file")
        .unwrap();
    assert!(result("finish").0 < wrote.seq);
    let report = result("delegate_collect").1;
    assert!(
        report.contains("Executor run 1 ended as verified"),
        "{report}"
    );
}

#[test]
fn a_killed_planner_finds_its_background_executor_at_work_when_it_is_resumed() {
    let work = tempfile::tempdir().unwrap();
    let scripts = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let wait = collect(json!({"wait": true}));
    let args = background_run(
        scripts.path(),
        work.path(),
        &[
            // The kill cuts this one off, and the resumed planner goes on after it.
            wait.clone(),
            wait,
            call("finish", json!({"summary": "a.txt is there"})),
            audit_passes(),
        ],
        8,
    );
    let mut planner = Command::new(env!("CARGO_BIN_EXE_makingrest"))
        .args(&args)
        .arg("--state-dir")
        .arg(state.path())
        .env_remove("MAKINGREST_CONFIG")
        .env_remove("MAKINGREST_HOME")
        .env_remove("MAKINGREST_WB")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // Until the planner waits and the executor is at its slow command.
    let logged = |id: &str, what: &str| {
        let path = state.path().join("runs").join(id).join("events.jsonl");
        fs::read_to_string(path).is_ok_and(|text| text.contains(what))
    };
    let started = std::time::Instant::now();
    let id = loop {
        assert!(
            started.elapsed().as_secs() < 60,
            "the executor never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
        if !state.path().join("runs").is_dir() {
            continue;
        }
        let Some(id) = fs::read_dir(state.path().join("runs"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .find(|id| !id.contains("-x"))
        else {
            continue;
        };
        if logged(&id, "\"delegate_collect\"") && logged(&format!("{id}-x1"), "\"tool_call\"") {
            break id;
        }
    };
    planner.kill().unwrap();
    planner.wait().unwrap();
    let child = state.path().join("runs").join(format!("{id}-x1"));
    assert!(
        makingrest_core::inbox::is_live(&child),
        "the executor outlives its planner"
    );
    assert!(!work.path().join("a.txt").exists());

    let resumed = makingrest(&["resume", "--run", &id], state.path());
    assert!(resumed.status.success(), "{}", shown(&resumed));
    assert_eq!(fs::read_to_string(work.path().join("a.txt")).unwrap(), "a");
    // The executor it had was followed to its end: its whole log is there once, and no
    // second one was started.
    let run = state.path().join("runs").join(&id);
    let events = makingrest_core::eventlog::read_events(&run.join("events.jsonl")).unwrap();
    let copied = events.iter().filter(|e| e.data["executor"] == 1).count();
    let own = makingrest_core::eventlog::read_events(&child.join("events.jsonl")).unwrap();
    assert_eq!(copied, own.len());
    assert_eq!(fs::read_dir(state.path().join("runs")).unwrap().count(), 2);
}
