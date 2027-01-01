//! Desktop/CLI run binding for overlay menu templates: the saved template is snapshotted
//! into the run, resume keeps that snapshot even after the saved template changes, and a
//! missing snapshot or override fails with `MenuTemplateMissing`.

mod common;

use serde_json::{Value, json};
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

fn shown(out: &Output) -> String {
    format!(
        "status: {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn only_run_id(state: &Path) -> String {
    let runs: Vec<_> = fs::read_dir(state.join("runs"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(runs.len(), 1, "expected one run, found {runs:?}");
    runs[0].clone()
}

fn finish_script(work: &Path, steps: usize) -> String {
    let replies: Vec<Value> = (0..steps)
        .map(|n| json!({"tool_calls": [{"name": "finish", "arguments": {"summary": format!("done {n}")}}]}))
        .collect();
    let script = work.join("finish.json");
    fs::write(&script, serde_json::to_string(&replies).unwrap()).unwrap();
    format!("fake:{}", script.display())
}

/// Exit code of a run the model finished with nothing to prove it: no checks here.
const NEEDS_REVIEW: Option<i32> = Some(8);

#[test]
fn a_run_pins_the_menu_snapshot_and_resume_keeps_it() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let model = finish_script(work.path(), 3);
    let out = makingrest(
        &[
            "run",
            "--goal",
            "pin a menu",
            "--model",
            &model,
            "--workdir",
            work.path().to_str().unwrap(),
            "--mode",
            "dma",
            "--menu-template",
            "default",
            "--quiet",
        ],
        state.path(),
    );
    assert_eq!(out.status.code(), NEEDS_REVIEW, "{}", shown(&out));

    let run_id = only_run_id(state.path());
    let snapshot = state
        .path()
        .join("runs")
        .join(&run_id)
        .join("workbench")
        .join("menu.json");
    assert!(snapshot.is_file());
    let pinned: Value = serde_json::from_str(&fs::read_to_string(&snapshot).unwrap()).unwrap();
    assert_eq!(pinned["id"], "default");
    assert_eq!(pinned["name"], "Default menu");

    let saved = state.path().join("menu-templates").join("default.json");
    assert!(saved.is_file());
    let mut edited: Value = serde_json::from_str(&fs::read_to_string(&saved).unwrap()).unwrap();
    edited["name"] = json!("Edited after start");
    fs::write(&saved, serde_json::to_string_pretty(&edited).unwrap()).unwrap();

    // Resume without a flag: the snapshot stays authoritative.
    let resumed = makingrest(&["resume", "--run", &run_id, "--quiet"], state.path());
    assert_eq!(resumed.status.code(), NEEDS_REVIEW, "{}", shown(&resumed));
    let still: Value = serde_json::from_str(&fs::read_to_string(&snapshot).unwrap()).unwrap();
    assert_eq!(still["name"], "Default menu");

    // Deleting the saved template later still leaves this run's pinned copy intact.
    fs::remove_file(&saved).unwrap();
    let resumed = makingrest(&["resume", "--run", &run_id, "--quiet"], state.path());
    assert_eq!(resumed.status.code(), NEEDS_REVIEW, "{}", shown(&resumed));
    assert!(snapshot.is_file());

    // Removing the run's snapshot is a typed failure with a concrete fix.
    fs::remove_file(&snapshot).unwrap();
    let failed = makingrest(&["resume", "--run", &run_id, "--quiet"], state.path());
    assert_eq!(failed.status.code(), Some(1), "{}", shown(&failed));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr)
    );
    assert!(text.contains("MenuTemplateMissing"), "{text}");
    assert!(text.contains("fix:"), "{text}");
    assert!(text.contains("Menus"), "{text}");
}

#[test]
fn a_missing_template_at_start_or_on_resume_is_a_typed_failure() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let model = finish_script(work.path(), 2);
    let out = makingrest(
        &[
            "run",
            "--goal",
            "missing menu",
            "--model",
            &model,
            "--workdir",
            work.path().to_str().unwrap(),
            "--menu-template",
            "not-here",
            "--quiet",
        ],
        state.path(),
    );
    assert_eq!(out.status.code(), Some(1), "{}", shown(&out));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("MenuTemplateMissing"), "{text}");
    assert!(text.contains("not-here"), "{text}");
    assert!(!state.path().join("runs").exists());

    let out = makingrest(
        &[
            "run",
            "--goal",
            "with menu",
            "--model",
            &model,
            "--workdir",
            work.path().to_str().unwrap(),
            "--menu-template",
            "default",
            "--quiet",
        ],
        state.path(),
    );
    assert_eq!(out.status.code(), NEEDS_REVIEW, "{}", shown(&out));
    let run_id = only_run_id(state.path());
    let failed = makingrest(
        &[
            "resume",
            "--run",
            &run_id,
            "--menu-template",
            "gone",
            "--quiet",
        ],
        state.path(),
    );
    assert_eq!(failed.status.code(), Some(1), "{}", shown(&failed));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr)
    );
    assert!(text.contains("MenuTemplateMissing"), "{text}");
    assert!(text.contains("gone"), "{text}");
}

#[test]
fn a_menu_replaced_on_resume_stays_pinned_for_later_resumes() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let model = finish_script(work.path(), 4);
    let out = makingrest(
        &[
            "run",
            "--goal",
            "swap a menu",
            "--model",
            &model,
            "--workdir",
            work.path().to_str().unwrap(),
            "--menu-template",
            "default",
            "--quiet",
        ],
        state.path(),
    );
    assert_eq!(out.status.code(), NEEDS_REVIEW, "{}", shown(&out));
    let run_id = only_run_id(state.path());
    let snapshot = state
        .path()
        .join("runs")
        .join(&run_id)
        .join("workbench")
        .join("menu.json");

    let templates = state.path().join("menu-templates");
    let mut second: Value =
        serde_json::from_str(&fs::read_to_string(templates.join("default.json")).unwrap()).unwrap();
    second["id"] = json!("second");
    second["name"] = json!("Second menu");
    let saved = templates.join("second.json");
    fs::write(&saved, serde_json::to_string_pretty(&second).unwrap()).unwrap();
    let bytes = fs::read(&saved).unwrap();

    let resumed = makingrest(
        &[
            "resume",
            "--run",
            &run_id,
            "--menu-template",
            "second",
            "--quiet",
        ],
        state.path(),
    );
    assert_eq!(resumed.status.code(), NEEDS_REVIEW, "{}", shown(&resumed));
    assert_eq!(fs::read(&snapshot).unwrap(), bytes);

    // The new snapshot is the run's own now, whatever becomes of the saved template.
    fs::remove_file(&saved).unwrap();
    let resumed = makingrest(&["resume", "--run", &run_id, "--quiet"], state.path());
    assert_eq!(resumed.status.code(), NEEDS_REVIEW, "{}", shown(&resumed));
    assert_eq!(fs::read(&snapshot).unwrap(), bytes);

    // A snapshot changed behind the run's back is still refused.
    second["name"] = json!("Edited in the run folder");
    fs::write(&snapshot, serde_json::to_string_pretty(&second).unwrap()).unwrap();
    let failed = makingrest(&["resume", "--run", &run_id, "--quiet"], state.path());
    assert_eq!(failed.status.code(), Some(1), "{}", shown(&failed));
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("MenuTemplateChanged"),
        "{}",
        shown(&failed)
    );
}
