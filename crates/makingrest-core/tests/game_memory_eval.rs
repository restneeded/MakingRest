//! Long run game memory. Two Unity games share their DLL names, one of them
//! is patched, a claim is refuted, and a run on the patched game goes through several
//! compactions, a crash, and a resume while the store changes under it.
//!
//! `identity_holds_through_a_long_run` asserts what has to hold already: nothing from the
//! other game, no replaced offset shown as current, and the run still finishes.
//! `every_module_is_in_view_from_the_start` asserts retrieval: the brief covers all current
//! modules while the launcher is the active target.
//! `what_a_run_learns_is_in_view_after_each_reset` asserts carry: a reset and a resume show
//! what was found during the run, and no value refuted since.
//! `a_value_refuted_while_the_run_was_down_is_gone_after_the_resume` asserts replay: the
//! conversation that comes back from the log does not bring the old value with it.

#![cfg(feature = "agent")]

mod support;

use makingrest_core::stuck::StuckConfig;
use makingrest_core::{
    EventKind, InMemoryEventLog, MemoryCapture, Outcome, Services, SupervisorSettings, resume_run,
    start_run,
};
use makingrest_goal::{GoalContract, TaskStore};
use makingrest_memory::{ManualClock, NewFact, ReFactKind, ReStatus, ReTarget, SqliteStore};
use makingrest_models::{
    Capabilities, ModelError, ModelProvider, ModelRequest, ModelResponse, ReactiveModel,
};
use makingrest_tools::{ToolContext, Toolbox};
use serde_json::json;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, OnceLock};

const GOAL: &str = "Get the health overlay check to pass.";
const COMPACT_AT: usize = 5_000;
/// Steps that write a file large enough to force a compaction before the next request. The
/// supervisor stops a run that compacts three times within ten steps, so they are spread.
const PADDED_STEPS: [usize; 3] = [1, 7, 13];
const COMPACTED: &str = "The conversation was compacted";
const REFLECT_NOOP: &str = r#"{"name": "reflect", "when": ["You tidy a coding agent's memory"], "once": false, "text": "[{\"op\": \"NOOP\"}]"}"#;

/// The builds in the store. Every hash is one repeated byte.
const ALPHA_EXE: &str = "a0";
const ALPHA_GAME_OLD: &str = "a1";
const ALPHA_GAME: &str = "a2";
const ALPHA_ENGINE: &str = "a3";
const BETA_GAME: &str = "b1";

/// Offsets no other text in a run can contain by accident.
const LAUNCHER: &str = "+0xa0fa01";
const HEALTH_OLD: &str = "+0xa1fa02";
const HEALTH: &str = "+0xa2fa03";
const TICK: &str = "+0xa3fa04";
const SPEED_WRONG: &str = "+0xa2fa05";
const AMMO_REFUTED: &str = "+0xa2fa06";
const MANA_FOUND: &str = "+0xa2fa07";
const BETA_HEALTH: &str = "+0xb1fa08";
const ARMOR_REFUTED: &str = "+0xa2fa09";

fn hash(byte: &str) -> String {
    byte.repeat(32)
}

fn probe(store: &SqliteStore, byte: &str, path: &str) -> String {
    store
        .re_upsert_target_linked(
            &ReTarget {
                hash: hash(byte),
                path: path.into(),
                kind: "pe".into(),
                arch: Some("x86_64".into()),
                size: 10,
            },
            None,
        )
        .unwrap()
        .game_id
        .unwrap()
}

fn note(store: &SqliteStore, byte: &str, key: &str, value: &str, status: ReStatus, evidence: &str) {
    store
        .re_note_fact(&NewFact {
            target_hash: &hash(byte),
            kind: ReFactKind::Offset,
            key,
            value,
            status,
            evidence_id: Some(evidence),
            run_id: None,
        })
        .unwrap();
}

/// Two games, a patch to one module of the first, and a refuted claim. Returns the id of
/// the patched game.
fn seed(path: &Path) -> String {
    let clock = Arc::new(ManualClock::new(1_000));
    let store = SqliteStore::open(path).unwrap().with_clock(clock.clone());
    let alpha = probe(&store, ALPHA_GAME_OLD, "D:\\Games\\Alpha\\GameAssembly.dll");
    note(
        &store,
        ALPHA_GAME_OLD,
        "Player.health",
        HEALTH_OLD,
        ReStatus::Confirmed,
        "ev_1",
    );
    clock.advance(10);
    probe(&store, BETA_GAME, "D:\\Games\\Beta\\GameAssembly.dll");
    note(
        &store,
        BETA_GAME,
        "Player.health",
        BETA_HEALTH,
        ReStatus::Confirmed,
        "ev_2",
    );
    clock.advance(10);
    for (byte, file) in [
        (ALPHA_GAME, "GameAssembly.dll"),
        (ALPHA_ENGINE, "UnityPlayer.dll"),
        (ALPHA_EXE, "Alpha.exe"),
    ] {
        assert_eq!(
            probe(&store, byte, &format!("D:\\Games\\Alpha\\{file}")),
            alpha
        );
    }
    for (byte, key, value) in [
        (ALPHA_EXE, "Launcher.check", LAUNCHER),
        (ALPHA_GAME, "Player.health", HEALTH),
        (ALPHA_GAME, "Player.speed", SPEED_WRONG),
        (ALPHA_GAME, "Player.ammo", AMMO_REFUTED),
        (ALPHA_GAME, "Player.armor", ARMOR_REFUTED),
        (ALPHA_ENGINE, "Engine.tick", TICK),
    ] {
        note(&store, byte, key, value, ReStatus::Confirmed, "ev_3");
    }
    note(
        &store,
        ALPHA_GAME,
        "Player.ammo",
        AMMO_REFUTED,
        ReStatus::Refuted,
        "ev_4",
    );
    alpha
}

/// What a parallel executor writes while the run is going.
fn learn_during_the_run(path: &Path) {
    let store = SqliteStore::open(path).unwrap();
    note(
        &store,
        ALPHA_GAME,
        "Player.speed",
        SPEED_WRONG,
        ReStatus::Refuted,
        "ev_5",
    );
    note(
        &store,
        ALPHA_GAME,
        "Player.mana",
        MANA_FOUND,
        ReStatus::Confirmed,
        "ev_6",
    );
}

/// A scripted model that keeps the text of every request, changes the store before one of
/// them, and can die on one the way a killed process would.
struct Recorder<'a> {
    inner: ReactiveModel,
    requests: Vec<String>,
    change_at: Option<(usize, &'a Path)>,
    crash_at: Option<usize>,
}

impl ModelProvider for Recorder<'_> {
    fn name(&self) -> &str {
        "recorder"
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn complete(&mut self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
        let text: Vec<_> = request.messages.iter().map(|m| m.text()).collect();
        self.requests.push(text.join("\n"));
        let number = self.requests.len();
        if let Some((at, path)) = self.change_at
            && at == number
        {
            learn_during_the_run(path);
        }
        if self.crash_at == Some(number) {
            panic!("simulated crash");
        }
        self.inner.complete(request)
    }
}

fn model(rules: &str) -> ReactiveModel {
    let mut list: Vec<serde_json::Value> = serde_json::from_str(rules).unwrap();
    list.insert(0, serde_json::from_str(REFLECT_NOOP).unwrap());
    let rules = support::with_audit_rule(&serde_json::to_string(&list).unwrap());
    ReactiveModel::from_json(&rules)
        .unwrap()
        .with_estimated_usage()
}

fn settings(game: &str) -> SupervisorSettings {
    SupervisorSettings {
        project: "long-run".into(),
        project_id: None,
        memory: MemoryCapture::default(),
        compact_at_tokens: COMPACT_AT,
        disk: Default::default(),
        verify_timeout_secs: 60,
        git_checkpoints: false,
        model_spec: None,
        shell_timeout_secs: 60,
        desktop: None,
        judge_spec: None,
        context_window: None,
        research: false,
        executor_spec: None,
        executor_max_steps: None,
        executor_of: None,
        stuck: StuckConfig::default(),
        run_dir: None,
        workbench: None,
        game_id: Some(game.into()),
        game_dir: None,
        binary_db: None,
    }
}

fn overlay_exists() -> &'static str {
    if cfg!(windows) {
        "if (Test-Path overlay) { exit 0 } else { exit 1 }"
    } else {
        "test -f overlay"
    }
}

/// What the scenario produced.
struct LongRun {
    game: String,
    verified: bool,
    compactions: usize,
    /// Every request, the resumed run's after the first one's.
    requests: Vec<String>,
    /// How many of `requests` the first run made.
    before_crash: usize,
    /// Requests that show what a reset left in view, by name.
    checkpoints: Vec<(&'static str, String)>,
    /// Current module versions of the patched game, by the first byte of their hash.
    current: Vec<String>,
}

/// Both tests read one run: it is deterministic, and it swaps the panic hook.
fn long_run() -> &'static LongRun {
    static RUN: OnceLock<LongRun> = OnceLock::new();
    RUN.get_or_init(run_scenario)
}

fn run_scenario() -> LongRun {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let db = state.path().join("memory.db");
    let game = seed(&db);
    let mut memory = SqliteStore::open(&db).unwrap();
    let tools = Toolbox::standard();
    let ctx = ToolContext::new(dir.path().to_path_buf());
    let mut log = InMemoryEventLog::new();
    let mut tasks = TaskStore::in_memory().unwrap();

    let padding = "filler text for the padding file. ".repeat(600);
    let mut rules = Vec::new();
    for step in 1..=PADDED_STEPS[2] {
        let content = if PADDED_STEPS.contains(&step) {
            padding.as_str()
        } else {
            "small"
        };
        let after: Vec<String> = (step > 1)
            .then(|| format!("step{}", step - 1))
            .into_iter()
            .collect();
        rules.push(json!({
            "name": format!("step{step}"),
            "after": after,
            "tool_calls": [{"name": "write_file", "arguments": {"path": format!("step{step}.txt"), "content": content}}],
        }));
    }
    let rules = serde_json::to_string(&rules).unwrap();
    // The store changes after the first compaction. The run dies right after the third.
    let mut first = Recorder {
        inner: model(&rules),
        requests: Vec::new(),
        change_at: Some((PADDED_STEPS[0] + 1, &db)),
        crash_at: Some(PADDED_STEPS[2] + 1),
    };
    let mut contract = GoalContract::new(GOAL, 30, 600);
    contract.add_command(overlay_exists().to_string(), 0);
    let quiet = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let crashed = catch_unwind(AssertUnwindSafe(|| {
        let services = Services {
            model: &mut first,
            tools: &tools,
            ctx: &ctx,
            log: &mut log,
            tasks: &mut tasks,
            memory: &mut memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        start_run(services, "run-1", contract, &[], settings(&game))
    }));
    std::panic::set_hook(quiet);
    if let Ok(ended) = crashed {
        panic!(
            "the run should have crashed, but ended after {} requests: {ended:?}\n{}",
            first.requests.len(),
            first.requests.last().unwrap()
        );
    }

    // A new process opens the store again.
    drop(memory);
    let mut memory = SqliteStore::open(&db).unwrap();
    let (key, value) = ("Player.armor", ARMOR_REFUTED);
    note(&memory, ALPHA_GAME, key, value, ReStatus::Refuted, "ev_7");
    let events = log.events().to_vec();
    let mut second = Recorder {
        inner: model(
            r#"[
          {"name": "overlay", "tool_calls": [{"name": "write_file", "arguments": {"path": "overlay", "content": "ready"}}]},
          {"name": "finish", "after": ["overlay"], "once": false, "tool_calls": [{"name": "finish", "arguments": {"summary": "the overlay is there"}}]}
        ]"#,
        ),
        requests: Vec::new(),
        change_at: None,
        crash_at: None,
    };
    let services = Services {
        model: &mut second,
        tools: &tools,
        ctx: &ctx,
        log: &mut log,
        tasks: &mut tasks,
        memory: &mut memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    let report = resume_run(services, "run-1", &events, settings(&game), None, None).unwrap();

    let checkpoints = vec![
        ("start", first.requests[0].clone()),
        ("compaction 2", first.requests[PADDED_STEPS[1]].clone()),
        ("compaction 3", first.requests[PADDED_STEPS[2]].clone()),
        ("resume", second.requests[0].clone()),
    ];
    let mut current: Vec<String> = memory
        .game_targets(&game)
        .unwrap()
        .into_iter()
        .filter(|target| target.is_current)
        .map(|target| target.target_hash[..2].to_string())
        .collect();
    current.sort();
    let before_crash = first.requests.len();
    let mut requests = first.requests;
    requests.extend(second.requests);
    LongRun {
        game,
        verified: matches!(report.outcome, Outcome::Verified { .. }),
        compactions: log
            .events()
            .iter()
            .filter(|e| e.kind == EventKind::Compaction)
            .count(),
        requests,
        before_crash,
        checkpoints,
        current,
    }
}

#[test]
fn identity_holds_through_a_long_run() {
    let run = long_run();
    assert!(run.verified);
    assert!(run.compactions >= 3, "{} compactions", run.compactions);
    assert_eq!(run.game, "alpha");
    assert_eq!(run.current, [ALPHA_EXE, ALPHA_GAME, ALPHA_ENGINE]);
    for (name, text) in run.checkpoints.iter().skip(1) {
        assert!(text.contains(COMPACTED), "{name} is not after a reset");
    }
    for (i, text) in run.requests.iter().enumerate() {
        assert!(
            !text.contains(BETA_HEALTH),
            "request {i} has the other game's offset"
        );
        assert!(
            !text.contains(AMMO_REFUTED),
            "request {i} has an offset refuted before the run"
        );
        for line in text.lines().filter(|line| line.contains(HEALTH_OLD)) {
            assert!(
                line.contains("[old version]"),
                "request {i} shows a replaced offset as current: {line}"
            );
        }
    }
    for (name, text) in &run.checkpoints {
        assert!(text.contains(LAUNCHER), "{name} lost the launcher fact");
    }
}

#[test]
fn every_module_is_in_view_from_the_start() {
    let run = long_run();
    for (name, text) in &run.checkpoints {
        for (what, value) in [
            ("launcher", LAUNCHER),
            ("health in the patched module", HEALTH),
            ("tick in the engine", TICK),
        ] {
            assert!(text.contains(value), "{name}: missing {what} ({value})");
        }
    }
    let (_, start) = &run.checkpoints[0];
    let health = start.lines().find(|line| line.contains(HEALTH)).unwrap();
    assert!(
        health.contains("[gameassembly.dll a2a2a2a2]"),
        "the fact does not say where it holds: {health}"
    );
}

#[test]
fn a_value_refuted_while_the_run_was_down_is_gone_after_the_resume() {
    let run = long_run();
    let (before, after) = run.requests.split_at(run.before_crash);
    assert!(before.last().unwrap().contains(ARMOR_REFUTED));
    assert!(!after.is_empty());
    for (i, text) in after.iter().enumerate() {
        assert!(!text.contains(ARMOR_REFUTED), "resumed request {i}: {text}");
    }
}

#[test]
fn what_a_run_learns_is_in_view_after_each_reset() {
    let run = long_run();
    let mut gaps = Vec::new();
    for (name, text) in run.checkpoints.iter().skip(1) {
        if !text.contains(MANA_FOUND) {
            gaps.push(format!(
                "{name}: missing mana, found during the run ({MANA_FOUND})"
            ));
        }
        if text.contains(SPEED_WRONG) {
            gaps.push(format!(
                "{name}: still shows speed, refuted during the run ({SPEED_WRONG})"
            ));
        }
    }
    println!("{} gaps\n{}", gaps.len(), gaps.join("\n"));
    assert!(gaps.is_empty(), "{gaps:#?}");
}
