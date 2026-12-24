//! The memory v2 baseline: the learn then avoid scenario run against the current memory
//! code, with the numbers docs/memory-v2-baseline.md records. See
//! fixtures/memory/learn-then-avoid/README.md for how the scenario works.
//!
//! The assertions pin today's behavior. When a later phase changes what memory injects,
//! these numbers are expected to move and the test is updated on purpose, together with
//! the baseline and results documents.

#![cfg(feature = "agent")]

mod support;

use makingrest_core::stuck::StuckConfig;
use makingrest_core::usage::{self, MemoryTokens};
use makingrest_core::{
    EventKind, InMemoryEventLog, MemoryCapture, Outcome, Services, SupervisorSettings, start_run,
};
use makingrest_goal::{GoalContract, TaskStore};
use makingrest_memory::{CurateLevel, RepeatStats, Scope, SqliteStore, repeat_stats};
use makingrest_models::ReactiveModel;
use makingrest_tools::{ToolContext, Toolbox};
use std::path::Path;

const PROJECT: &str = "learn-then-avoid";
const GOAL: &str = "Run the build, then create done.txt to show it passed.";

fn build_command() -> &'static str {
    if cfg!(windows) {
        "if (Test-Path ready.flag) { exit 0 } else { Write-Output 'build stopped: ready.flag is missing'; exit 3 }"
    } else {
        "test -f ready.flag || { echo 'build stopped: ready.flag is missing'; exit 3; }"
    }
}

fn done_check() -> &'static str {
    if cfg!(windows) {
        "if (Test-Path done.txt) { exit 0 } else { exit 1 }"
    } else {
        "test -f done.txt"
    }
}

fn model() -> ReactiveModel {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/memory/learn-then-avoid/rules.json");
    let text = std::fs::read_to_string(path).unwrap();
    let escaped = serde_json::to_string(build_command()).unwrap();
    let text = text.replace("\"{BUILD}\"", &escaped);
    ReactiveModel::from_json(&support::with_audit_rule(&text))
        .unwrap()
        .with_estimated_usage()
}

fn settings() -> SupervisorSettings {
    SupervisorSettings {
        project: PROJECT.into(),
        project_id: None,
        // Rules only: a run end reflection would make the scripted model answer one more
        // request, which is noise for this measurement. Reflection has its own tests.
        memory: MemoryCapture {
            curate: CurateLevel::Rules,
            ..MemoryCapture::default()
        },
        compact_at_tokens: 256_000,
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
        game_id: None,
        game_dir: None,
        binary_db: None,
    }
}

/// What one run of the scenario measured.
#[derive(Debug)]
struct RunNumbers {
    verified: bool,
    steps: u32,
    fired: Vec<String>,
    memory: MemoryTokens,
    input_tokens: u64,
    repeats: RepeatStats,
}

/// Runs the scenario once in a fresh folder, against `memory`.
fn run_once(run_id: &str, memory: &mut SqliteStore, tasks: &mut TaskStore) -> RunNumbers {
    let dir = tempfile::tempdir().unwrap();
    let tools = Toolbox::standard();
    let ctx = ToolContext::new(dir.path().to_path_buf());
    let mut log = InMemoryEventLog::new();
    let mut model = model();
    let mut contract = GoalContract::new(GOAL, 20, 600);
    contract.add_command(done_check(), 0);
    let report = {
        let services = Services {
            model: &mut model,
            tools: &tools,
            ctx: &ctx,
            log: &mut log,
            tasks,
            memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        start_run(services, run_id, contract, &[], settings()).unwrap()
    };
    let events = log.events();
    let started = events
        .iter()
        .find(|e| e.kind == EventKind::RunStarted)
        .unwrap();
    let stats = usage::stats_from_events(events);
    let failures = usage::failures_from_events(events);
    let repeats = repeat_stats(
        memory,
        &Scope::Project(PROJECT.into()),
        started.at_ms as i64,
        &failures,
    )
    .unwrap();
    RunNumbers {
        verified: matches!(report.outcome, Outcome::Verified { .. }),
        steps: report.steps,
        fired: model
            .fired()
            .iter()
            .filter(|r| *r != support::AUDIT_RULE)
            .cloned()
            .collect(),
        memory: stats.memory,
        input_tokens: stats.totals.input,
        repeats,
    }
}

fn print(label: &str, n: &RunNumbers) {
    println!(
        "{label}: verified {}, steps {}, rules {:?}, memory_tokens {} (start {}, step {}, stuck {}, compaction {}), {} injections, input tokens {}, memory share {:.2}%, distinct failures {}, repeats {}, warned repeats {}",
        n.verified,
        n.steps,
        n.fired,
        n.memory.total(),
        n.memory.start,
        n.memory.step,
        n.memory.stuck,
        n.memory.compaction,
        n.memory.injections,
        n.input_tokens,
        n.memory.share_of(n.input_tokens).unwrap_or(0.0) * 100.0,
        n.repeats.distinct_failures,
        n.repeats.repeats,
        n.repeats.warned_repeats,
    );
}

/// Memory tokens run 2 injected in phase 0, on Windows. See docs/memory-v2-baseline.md.
const PHASE0_RUN2_MEMORY_TOKENS: u64 = 1_035;

#[test]
fn learn_then_avoid_baseline() {
    let mut memory = SqliteStore::in_memory().unwrap();
    let mut tasks = TaskStore::in_memory().unwrap();

    let first = run_once("run-1", &mut memory, &mut tasks);
    print("run 1", &first);
    let second = run_once("run-2", &mut memory, &mut tasks);
    print("run 2", &second);

    // Run 1 knows nothing, hits the trap once, fixes it, and finishes.
    assert!(first.verified);
    assert_eq!(first.fired, ["trap", "flag", "build", "done", "finish"]);
    assert_eq!(first.repeats.distinct_failures, 1);
    assert_eq!(first.repeats.repeats, 0);

    // Run 2 was the baseline for memory v2: in phase 0 its start briefing carried the
    // failure, its lesson, and every other record that shared a word with the goal, for
    // 1,035 memory tokens on Windows. With v2 retrieval it gets the exact match for the
    // failing check, a short start pack, and step briefings within their budgets, and it
    // still avoids the trap.
    assert!(second.verified);
    assert_eq!(second.fired, ["flag", "build", "done", "finish"]);
    assert_eq!(second.steps, 4);
    assert!(second.steps < first.steps);
    assert_eq!(
        second.repeats,
        RepeatStats {
            distinct_failures: 0,
            repeats: 0,
            warned_repeats: 0,
        }
    );
    // Four in phase 4. Phase 7 stopped showing advice that only echoes the action about
    // to run, which drops one step briefing (docs/memory-v2-results.md).
    assert_eq!(second.memory.injections, 3);
    assert_eq!(second.memory.stuck + second.memory.compaction, 0);
    // The exact token counts depend on the length of the shell command, which differs
    // between PowerShell and sh, so they are held to the budgets and the phase 0 number
    // rather than pinned.
    assert!(second.memory.start <= 1_200, "{:?}", second.memory);
    assert!(
        second.memory.total() < PHASE0_RUN2_MEMORY_TOKENS,
        "{:?}",
        second.memory
    );
    assert!(second.memory.total() > first.memory.total());
    // Memory costs input on each request. The second run takes a step fewer, and the
    // system prompt is sent with every step, so its total can come out lower: the cost
    // shows per step.
    assert!(
        second.input_tokens as f64 / second.steps as f64
            > first.input_tokens as f64 / first.steps as f64
    );
}
