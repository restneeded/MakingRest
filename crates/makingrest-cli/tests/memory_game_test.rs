//! Version 1.3 cheat memory from the command line: game profiles, briefs, stale facts,
//! search, game-scoped notes, --game on run and resume, and `memory why` target details.

mod common;

use makingrest_memory::{ReFactKind, ReStatus, ReTarget, SqliteStore};
use serde_json::Value;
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
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn ok(out: &Output) -> String {
    assert!(out.status.success(), "{}", shown(out));
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn only_run_id(state: &Path) -> String {
    let runs: Vec<_> = fs::read_dir(state.join("runs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(runs.len(), 1, "expected one run, found {runs:?}");
    runs[0].clone()
}

fn events(state: &Path, run: &str) -> Vec<Value> {
    let text = fs::read_to_string(state.join("runs").join(run).join("events.jsonl")).unwrap();
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

fn seed_game(state: &Path) -> (String, String) {
    let store = SqliteStore::open(state.join("memory.db")).unwrap();
    let old = "aa".repeat(32);
    let new = "bb".repeat(32);
    let game_id = store
        .re_upsert_target_linked(
            &ReTarget {
                hash: old.clone(),
                path: "C:\\Games\\Demo\\demo.exe".into(),
                kind: "pe".into(),
                arch: Some("x86_64".into()),
                size: 10,
            },
            None,
        )
        .unwrap()
        .game_id
        .unwrap();
    store
        .re_note_fact(&makingrest_memory::NewFact {
            target_hash: &old,
            kind: ReFactKind::Offset,
            key: "Player.hp",
            value: "+0x10 f32",
            status: ReStatus::Confirmed,
            evidence_id: Some("ev_1"),
            run_id: Some("old-run"),
        })
        .unwrap();
    store
        .re_upsert_target_linked(
            &ReTarget {
                hash: new.clone(),
                path: "C:\\Games\\Demo\\demo.exe".into(),
                kind: "pe".into(),
                arch: Some("x86_64".into()),
                size: 11,
            },
            Some("new-run"),
        )
        .unwrap();
    store
        .re_note_fact(&makingrest_memory::NewFact {
            target_hash: &new,
            kind: ReFactKind::Offset,
            key: "Player.ammo",
            value: "+0x24 i32",
            status: ReStatus::Observed,
            evidence_id: None,
            run_id: Some("new-run"),
        })
        .unwrap();
    (game_id, new)
}

/// Exit code of a run the model finished with nothing to prove it: no checks here.
const NEEDS_REVIEW: Option<i32> = Some(8);

#[test]
fn memory_game_commands_and_run_binding_work_end_to_end() {
    let state = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let (game_id, _new_hash) = seed_game(state.path());

    let listed = ok(&makingrest(&["memory", "games"], state.path()));
    assert!(listed.contains("demo (demo.exe)"), "{listed}");
    assert!(
        listed.contains("old facts") || listed.contains("old version"),
        "{listed}"
    );

    let one = ok(&makingrest(&["memory", "game", "demo"], state.path()));
    assert!(one.contains("game: demo (demo.exe)"), "{one}");
    assert!(one.contains("player.ammo = +0x24 i32"), "{one}");

    let brief = ok(&makingrest(
        &["memory", "brief", "--game", "demo"],
        state.path(),
    ));
    assert!(brief.contains("Game memory: demo (demo.exe)"), "{brief}");
    assert!(brief.contains("player.ammo = +0x24 i32"), "{brief}");

    let stale = ok(&makingrest(&["memory", "stale"], state.path()));
    assert!(stale.contains("demo:"), "{stale}");
    assert!(stale.contains("old version"), "{stale}");

    let found = ok(&makingrest(&["memory", "search", "ammo"], state.path()));
    assert!(found.contains("player.ammo"), "{found}");

    let note = ok(&makingrest(
        &[
            "memory",
            "note",
            "reads ammo at +0x24",
            "--game",
            "demo",
            "--topic",
            "target",
        ],
        state.path(),
    ));
    assert!(note.contains("saved memory"), "{note}");
    let one_after = ok(&makingrest(&["memory", "game", "demo"], state.path()));
    assert!(one_after.contains("reads ammo at +0x24"), "{one_after}");

    // A run with --game preloads the game brief and reports it in run_started.
    let replies = vec![
        serde_json::json!({"tool_calls": [{"name": "finish", "arguments": {"summary": "done"}}]}),
        serde_json::json!({"tool_calls": [{"name": "finish", "arguments": {"summary": "done again"}}]}),
    ];
    let script = work.path().join("script.json");
    fs::write(&script, serde_json::to_string(&replies).unwrap()).unwrap();
    let model = format!("fake:{}", script.display());
    let out = makingrest(
        &[
            "run",
            "--goal",
            "make the demo cheat",
            "--model",
            &model,
            "--workdir",
            work.path().to_str().unwrap(),
            "--game",
            "demo",
            "--quiet",
        ],
        state.path(),
    );
    assert_eq!(out.status.code(), NEEDS_REVIEW, "{}", shown(&out));
    let run_id = only_run_id(state.path());
    let evs = events(state.path(), &run_id);
    let started = evs
        .iter()
        .find(|e| e["kind"] == "run_started")
        .expect("run_started");
    assert_eq!(started["data"]["game_id"], game_id);
    assert_eq!(started["data"]["game"], "demo");
    assert!(started["data"]["target_hash"].is_string());
    assert!(
        evs.iter().any(|e| {
            e["kind"] == "memory"
                && e["data"]["action"] == "injected"
                && e["data"]["phase"] == "game"
                && e["data"]["game"] == "demo"
        }),
        "{evs:?}"
    );

    let why = ok(&makingrest(&["memory", "why", &run_id], state.path()));
    assert!(why.contains("game brief: demo"), "{why}");
    assert!(why.contains("game: 1 records"), "{why}");

    // An unknown game is refused before the run starts.
    let bad = makingrest(
        &[
            "run",
            "--goal",
            "x",
            "--model",
            &model,
            "--workdir",
            work.path().to_str().unwrap(),
            "--game",
            "no-such-game",
            "--quiet",
        ],
        state.path(),
    );
    assert!(!bad.status.success());
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("no game matches"),
        "{}",
        shown(&bad)
    );

    // Resuming keeps the stored game unless --game replaces it.
    let resumed = makingrest(&["resume", "--run", &run_id, "--quiet"], state.path());
    assert_eq!(resumed.status.code(), NEEDS_REVIEW, "{}", shown(&resumed));
    let evs = events(state.path(), &run_id);
    let resumed_event = evs
        .iter()
        .rev()
        .find(|e| e["kind"] == "run_resumed")
        .expect("run_resumed");
    assert_eq!(resumed_event["data"]["game_id"], game_id);
}

#[test]
fn game_none_leaves_the_run_on_workspace_memory() {
    let state = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    seed_game(state.path());
    let replies = vec![
        serde_json::json!({"tool_calls": [{"name": "finish", "arguments": {"summary": "done"}}]}),
    ];
    let script = work.path().join("script.json");
    fs::write(&script, serde_json::to_string(&replies).unwrap()).unwrap();
    let model = format!("fake:{}", script.display());
    let out = makingrest(
        &[
            "run",
            "--goal",
            "make a cheat",
            "--model",
            &model,
            "--workdir",
            work.path().to_str().unwrap(),
            "--game",
            "none",
            "--quiet",
        ],
        state.path(),
    );
    assert_eq!(out.status.code(), NEEDS_REVIEW, "{}", shown(&out));
    let run_id = only_run_id(state.path());
    let evs = events(state.path(), &run_id);
    let started = evs
        .iter()
        .find(|e| e["kind"] == "run_started")
        .expect("run_started");
    assert!(started["data"]["game_id"].is_null());
    assert!(!evs.iter().any(|e| {
        e["kind"] == "memory" && e["data"]["action"] == "injected" && e["data"]["phase"] == "game"
    }));
}

#[test]
fn resume_can_replace_the_game_on_a_run() {
    let state = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let (game_id, _) = seed_game(state.path());
    // A second game profile.
    let other_id = {
        let store = SqliteStore::open(state.path().join("memory.db")).unwrap();
        store
            .re_upsert_target_linked(
                &ReTarget {
                    hash: "cc".repeat(32),
                    path: "C:\\Games\\Other\\other.exe".into(),
                    kind: "pe".into(),
                    arch: None,
                    size: 5,
                },
                None,
            )
            .unwrap()
            .game_id
            .unwrap()
    };
    let replies = vec![
        serde_json::json!({"tool_calls": [{"name": "finish", "arguments": {"summary": "done"}}]}),
        serde_json::json!({"tool_calls": [{"name": "finish", "arguments": {"summary": "done again"}}]}),
    ];
    let script = work.path().join("script.json");
    fs::write(&script, serde_json::to_string(&replies).unwrap()).unwrap();
    let model = format!("fake:{}", script.display());
    let out = makingrest(
        &[
            "run",
            "--goal",
            "make a cheat",
            "--model",
            &model,
            "--workdir",
            work.path().to_str().unwrap(),
            "--game",
            &game_id,
            "--quiet",
        ],
        state.path(),
    );
    assert_eq!(out.status.code(), NEEDS_REVIEW, "{}", shown(&out));
    let run_id = only_run_id(state.path());
    let resumed = makingrest(
        &["resume", "--run", &run_id, "--game", "other", "--quiet"],
        state.path(),
    );
    assert_eq!(resumed.status.code(), NEEDS_REVIEW, "{}", shown(&resumed));
    let evs = events(state.path(), &run_id);
    let resumed_event = evs
        .iter()
        .rev()
        .find(|e| e["kind"] == "run_resumed")
        .expect("run_resumed");
    assert_eq!(resumed_event["data"]["game_id"], other_id);
    assert_eq!(resumed_event["data"]["game"], "other");
}
