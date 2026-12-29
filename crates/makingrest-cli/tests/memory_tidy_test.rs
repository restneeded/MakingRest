//! Memory v2 phase 3 from the command line: `makingrest memory tidy` settles candidates
//! a crashed run left behind and sweeps the store, and a bad `[memory] curate` value is
//! refused before a run starts.

use makingrest_memory::{Evidence, NewCandidate, Origin, ProjectIdentity, RecordKind, SqliteStore};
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
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn tidy_settles_leftover_candidates_and_sweeps_every_project() {
    let state = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    {
        let mut store = SqliteStore::open(state.path().join("memory.db")).unwrap();
        let project = ProjectIdentity::resolve(work.path());
        store.upsert_project(&project).unwrap();
        let candidate = |action: &str, weight: f64| NewCandidate {
            run_id: "crashed-run".into(),
            project_id: Some(project.id.clone()),
            game_id: None,
            target_hash: None,
            step: 3,
            origin: Origin::SelfAdmission,
            kind: RecordKind::Mistake,
            topic: None,
            slot: None,
            trigger: "editing the config".into(),
            action: action.into(),
            why: None,
            paths: vec![],
            weight,
            evidence: vec![Evidence::Event(7)],
        };
        store
            .stage_candidate(candidate("the key is max_steps", 0.8))
            .unwrap();
        store
            .stage_candidate(candidate("maybe the port is wrong", 0.4))
            .unwrap();
    }
    let out = makingrest(&["memory", "tidy"], state.path());
    assert!(out.status.success(), "{}", shown(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("candidates left by 1 unfinished run: 1 kept, 0 merged, 1 dropped"),
        "{}",
        shown(&out)
    );
    assert!(stdout.contains("global:"), "{}", shown(&out));
    let store = SqliteStore::open(state.path().join("memory.db")).unwrap();
    assert!(store.candidate_runs().unwrap().is_empty());
    assert_eq!(store.all(false).unwrap().len(), 1);
    assert!(store.last_tidy().unwrap().is_some());
}

#[test]
fn a_bad_curate_level_is_refused_before_the_run() {
    let state = tempfile::tempdir().unwrap();
    let config = state.path().join("config.toml");
    fs::write(&config, "[memory]\ncurate = \"sometimes\"\n").unwrap();
    let out = makingrest(
        &[
            "run",
            "--goal",
            "say done",
            "--model",
            "fake",
            "--quiet",
            "--config",
            config.to_str().unwrap(),
        ],
        state.path(),
    );
    assert!(!out.status.success(), "{}", shown(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("curate must be off, rules, balanced, or model"),
        "{}",
        shown(&out)
    );
}
