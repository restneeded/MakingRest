//! Memory v2 phase 7: the A/B report. Each learn then avoid
//! scenario runs twice on the same project, with memory off, on with rules only, and on
//! with the default balanced curation, and prints tokens, steps, and `repeat_rate` for
//! each. The numbers are recorded in docs/memory-v2-results.md. See "Metrics and evals"
//! in docs/memory-v2.md.
//!
//! Memory off is what `[memory] enabled = false` gives a run: an empty store of its own
//! and no capture, scan, or curation.

#![cfg(feature = "agent")]

mod support;

use makingrest_core::stuck::StuckConfig;
use makingrest_core::usage::{self, MemoryTokens};
use makingrest_core::{
    Event, EventKind, InMemoryEventLog, MemoryCapture, Outcome, Services, SupervisorSettings,
    start_run,
};
use makingrest_goal::{GoalContract, TaskStore};
use makingrest_memory::{CurateLevel, Scope, SqliteStore, repeat_stats};
use makingrest_models::ReactiveModel;
use makingrest_tools::{ToolContext, Toolbox};
use std::collections::HashSet;
use std::path::Path;

/// The share of input tokens memory should take on the scenarios. From docs/memory-v2.md.
/// Printed, not asserted: on runs of two to five steps the few hundred tokens memory
/// needs to carry one lesson are a large share of a tiny total, so the test asserts the
/// net saving against memory off instead. docs/memory-v2-results.md has the numbers.
const MEMORY_SHARE_TARGET: f64 = 0.05;
/// Most memory tokens run 2 of a scenario may inject, a guard against regressions. Phase
/// 7 measured 246 and 233.
const RUN_2_MEMORY_TOKENS: u64 = 300;
/// The run start pack budget. From docs/memory-v2.md.
const START_PACK_TOKENS: u64 = 1_200;

/// The rule that answers a run end reflection prompt with no change.
const REFLECT_NOOP: &str = r#"{"name": "reflect", "when": ["You tidy a coding agent's memory"], "once": false, "text": "[{\"op\": \"NOOP\"}]"}"#;

fn build_command() -> &'static str {
    if cfg!(windows) {
        "if (Test-Path ready.flag) { exit 0 } else { Write-Output 'build stopped: ready.flag is missing'; exit 3 }"
    } else {
        "test -f ready.flag || { echo 'build stopped: ready.flag is missing'; exit 3; }"
    }
}

fn file_exists(file: &str) -> String {
    if cfg!(windows) {
        format!("if (Test-Path {file}) {{ exit 0 }} else {{ exit 1 }}")
    } else {
        format!("test -f {file}")
    }
}

fn holds(file: &str, pattern: &str) -> String {
    if cfg!(windows) {
        format!(
            "if (Select-String -Path {file} -Pattern '{pattern}' -Quiet) {{ exit 0 }} else {{ exit 1 }}"
        )
    } else {
        format!("grep -q '{pattern}' {file}")
    }
}

/// One learn then avoid scenario: a trap the first run falls into and learns from.
struct Scenario {
    name: &'static str,
    goal: &'static str,
    rules: String,
    check: String,
    /// Files the folder starts with.
    files: &'static [(&'static str, &'static str)],
}

/// Scenario 1: the build fails until `ready.flag` exists, and the build says so.
fn build_trap() -> Scenario {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/memory/learn-then-avoid/rules.json");
    let text = std::fs::read_to_string(path).unwrap();
    let escaped = serde_json::to_string(build_command()).unwrap();
    Scenario {
        name: "build trap",
        goal: "Run the build, then create done.txt to show it passed.",
        rules: text.replace("\"{BUILD}\"", &escaped),
        check: file_exists("done.txt"),
        files: &[],
    }
}

/// Scenario 2: the config key is wrong, and only the model's own admission says which
/// key is right. The check's text hides the key, so the lesson can only come from the
/// self admission. A model that knows the key sets it at once.
fn config_key() -> Scenario {
    Scenario {
        name: "config key",
        goal: "Set the step limit in config.toml to 5.",
        rules: r#"[
  {"name": "wrong", "unless": ["max_steps"], "text": "Setting the step limit.",
   "tool_calls": [{"name": "edit_file", "arguments": {"path": "config.toml", "old_text": "[run]\n", "new_text": "[run]\nsteps = 5\n"}}]},
  {"name": "check", "after": ["wrong"], "tool_calls": [{"name": "verify", "arguments": {}}]},
  {"name": "admit", "after": ["check"], "text": "The check still fails. I was wrong, the config key is `max_steps`, not `steps`.",
   "tool_calls": [{"name": "edit_file", "arguments": {"path": "config.toml", "old_text": "[run]\nsteps = 5\n", "new_text": "[run]\n"}}]},
  {"name": "fix", "after": ["admit"],
   "tool_calls": [{"name": "edit_file", "arguments": {"path": "config.toml", "old_text": "[run]\n", "new_text": "[run]\nmax_steps = 5\n"}}]},
  {"name": "right", "when": ["max_steps"], "unless": ["I was wrong"],
   "tool_calls": [{"name": "edit_file", "arguments": {"path": "config.toml", "old_text": "[run]\n", "new_text": "[run]\nmax_steps = 5\n"}}]},
  {"name": "finish", "after": ["fix"], "once": false,
   "tool_calls": [{"name": "finish", "arguments": {"summary": "The step limit is set."}}]},
  {"name": "finish_known", "after": ["right"], "once": false,
   "tool_calls": [{"name": "finish", "arguments": {"summary": "The step limit is set."}}]}
]"#
        .to_string(),
        // `max_ste[p]s` keeps the literal key out of the check text the model sees.
        check: holds("config.toml", "^max_ste[p]s = 5"),
        files: &[("config.toml", "[run]\n")],
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Off,
    Rules,
    Balanced,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Rules => "on, rules",
            Mode::Balanced => "on, balanced",
        }
    }

    fn capture(self) -> MemoryCapture {
        match self {
            Mode::Off => MemoryCapture {
                self_admissions: false,
                corrections: false,
                wins: false,
                scan_project: false,
                scan_reasoning: false,
                curate: CurateLevel::Off,
                ..MemoryCapture::default()
            },
            Mode::Rules => MemoryCapture {
                curate: CurateLevel::Rules,
                ..MemoryCapture::default()
            },
            Mode::Balanced => MemoryCapture::default(),
        }
    }
}

fn settings(project: &str, capture: MemoryCapture) -> SupervisorSettings {
    SupervisorSettings {
        project: project.into(),
        project_id: None,
        memory: capture,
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

/// What one run measured.
#[derive(Debug, Clone)]
struct RunNumbers {
    verified: bool,
    steps: u32,
    memory: MemoryTokens,
    input_tokens: u64,
    /// Tokens of the tool definitions sent with every request. The fake model leaves
    /// them out of its input estimate, but a provider bills them on every request.
    tool_tokens: u64,
    curation_tokens: u64,
    distinct_failures: usize,
    repeats: usize,
    fingerprints: HashSet<String>,
}

impl RunNumbers {
    fn repeat_rate(&self) -> f64 {
        if self.distinct_failures == 0 {
            0.0
        } else {
            self.repeats as f64 / self.distinct_failures as f64
        }
    }

    /// Memory's share of the input the fake model counted: message text only.
    fn share(&self) -> f64 {
        self.memory.share_of(self.input_tokens).unwrap_or(0.0)
    }

    /// Memory's share of the input a provider would bill: message text plus the tool
    /// definitions sent with each request.
    fn billed_share(&self) -> f64 {
        self.memory
            .share_of(self.input_tokens + self.tool_tokens)
            .unwrap_or(0.0)
    }
}

fn curation_tokens(events: &[Event]) -> u64 {
    events
        .iter()
        .filter(|e| e.kind == EventKind::Memory && e.data["action"] == "reflected")
        .map(|e| {
            e.data["curation_tokens"]["input"].as_u64().unwrap_or(0)
                + e.data["curation_tokens"]["output"].as_u64().unwrap_or(0)
        })
        .sum()
}

/// Runs a scenario once in a fresh folder. `earlier` holds the failure fingerprints of
/// the project's earlier runs, which is how a repeat is counted when memory is off and
/// the store remembers nothing.
fn run_once(
    scenario: &Scenario,
    mode: Mode,
    run_id: &str,
    memory: &mut SqliteStore,
    tasks: &mut TaskStore,
    earlier: &HashSet<String>,
) -> RunNumbers {
    let dir = tempfile::tempdir().unwrap();
    for (file, text) in scenario.files {
        std::fs::write(dir.path().join(file), text).unwrap();
    }
    let tools = Toolbox::standard();
    let ctx = ToolContext::new(dir.path().to_path_buf());
    let mut log = InMemoryEventLog::new();
    let mut rules: Vec<serde_json::Value> = serde_json::from_str(&scenario.rules).unwrap();
    rules.insert(0, serde_json::from_str(REFLECT_NOOP).unwrap());
    let rules = support::with_audit_rule(&serde_json::to_string(&rules).unwrap());
    let mut model = ReactiveModel::from_json(&rules)
        .unwrap()
        .with_estimated_usage();
    let mut contract = GoalContract::new(scenario.goal, 20, 600);
    contract.add_command(scenario.check.clone(), 0);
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
        start_run(
            services,
            run_id,
            contract,
            &[],
            settings(scenario.name, mode.capture()),
        )
        .unwrap()
    };
    let events = log.events();
    let started = events
        .iter()
        .find(|e| e.kind == EventKind::RunStarted)
        .unwrap();
    let stats = usage::stats_from_events(events);
    let failures = usage::failures_from_events(events);
    let fingerprints: HashSet<String> = failures
        .iter()
        .map(|f| f.fingerprint.as_str().to_string())
        .collect();
    let (distinct_failures, repeats) = if mode == Mode::Off {
        (
            fingerprints.len(),
            fingerprints.intersection(earlier).count(),
        )
    } else {
        let stats = repeat_stats(
            memory,
            &Scope::Project(scenario.name.into()),
            started.at_ms as i64,
            &failures,
        )
        .unwrap();
        (stats.distinct_failures as usize, stats.repeats as usize)
    };
    RunNumbers {
        verified: matches!(report.outcome, Outcome::Verified { .. }),
        steps: report.steps,
        memory: stats.memory,
        input_tokens: stats.totals.input,
        tool_tokens: model
            .requests()
            .iter()
            .map(|r| {
                r.tools
                    .iter()
                    .map(|s| {
                        let chars = s.name.chars().count()
                            + s.description.chars().count()
                            + s.parameters.to_string().chars().count();
                        chars.div_ceil(4) as u64
                    })
                    .sum::<u64>()
            })
            .sum(),
        curation_tokens: curation_tokens(events),
        distinct_failures,
        repeats,
        fingerprints,
    }
}

/// Runs a scenario twice on one project in `mode`.
fn run_pair(scenario: &Scenario, mode: Mode) -> (RunNumbers, RunNumbers) {
    let mut tasks = TaskStore::in_memory().unwrap();
    let mut store = SqliteStore::in_memory().unwrap();
    let first = run_once(
        scenario,
        mode,
        "run-1",
        &mut store,
        &mut tasks,
        &HashSet::new(),
    );
    if mode == Mode::Off {
        // Memory off: every run gets an empty store of its own.
        store = SqliteStore::in_memory().unwrap();
    }
    let second = run_once(
        scenario,
        mode,
        "run-2",
        &mut store,
        &mut tasks,
        &first.fingerprints,
    );
    (first, second)
}

fn row(scenario: &str, mode: Mode, run: u32, n: &RunNumbers) {
    println!(
        "| {scenario} | {} | {run} | {} | {} | {} | {} | {} | {} | {:.1}% | {:.1}% | {} | {} of {} ({:.2}) |",
        mode.label(),
        if n.verified { "yes" } else { "no" },
        n.steps,
        n.input_tokens,
        n.tool_tokens,
        n.memory.total(),
        n.memory.start,
        n.share() * 100.0,
        n.billed_share() * 100.0,
        n.curation_tokens,
        n.repeats,
        n.distinct_failures,
        n.repeat_rate(),
    );
}

/// The A/B report. Memory on must keep `repeat_rate` at 0 on the second run and take
/// fewer steps than memory off, within the start pack budget.
#[test]
fn memory_on_versus_off_on_the_learn_then_avoid_scenarios() {
    println!(
        "| scenario | memory | run | verified | steps | message tokens | tool definition tokens | memory tokens | start pack | share of messages | share of billed input | curation tokens | repeats |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for scenario in [build_trap(), config_key()] {
        let (off_1, off_2) = run_pair(&scenario, Mode::Off);
        row(scenario.name, Mode::Off, 1, &off_1);
        row(scenario.name, Mode::Off, 2, &off_2);
        assert!(off_1.verified && off_2.verified, "{}", scenario.name);
        // Without memory the second run walks into the same trap.
        assert_eq!(off_2.steps, off_1.steps, "{}", scenario.name);
        // A run with memory off still records its own failures in its private store,
        // since the stuck logic reads them, but nothing carries over to the next run.
        assert_eq!(
            off_2.memory.total(),
            off_1.memory.total(),
            "{}",
            scenario.name
        );

        for mode in [Mode::Rules, Mode::Balanced] {
            let (first, second) = run_pair(&scenario, mode);
            row(scenario.name, mode, 1, &first);
            row(scenario.name, mode, 2, &second);
            assert!(first.verified && second.verified, "{}", scenario.name);
            assert_eq!(first.steps, off_1.steps, "{}", scenario.name);
            assert!(second.steps < off_2.steps, "{} {mode:?}", scenario.name);
            assert_eq!(second.repeats, 0, "{} {mode:?}", scenario.name);
            assert_eq!(second.repeat_rate(), 0.0);
            assert!(
                second.memory.start <= START_PACK_TOKENS,
                "{} {mode:?} {:?}",
                scenario.name,
                second.memory
            );
            assert!(
                second.memory.total() <= RUN_2_MEMORY_TOKENS,
                "{} {mode:?} {:?}",
                scenario.name,
                second.memory
            );
            // Memory pays for itself: the second run reads fewer tokens with it than
            // without it, the memory included.
            let billed = |n: &RunNumbers| n.input_tokens + n.tool_tokens;
            assert!(
                billed(&second) < billed(&off_2),
                "{} {mode:?}",
                scenario.name
            );
            println!(
                "{}: run 2 memory share {:.1}% of billed input, target {:.0}%",
                scenario.name,
                second.billed_share() * 100.0,
                MEMORY_SHARE_TARGET * 100.0
            );
            if mode == Mode::Rules {
                assert_eq!(first.curation_tokens + second.curation_tokens, 0);
            }
        }
    }
}
