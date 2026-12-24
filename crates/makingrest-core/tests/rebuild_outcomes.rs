//! A task store that is lost is rebuilt from the event logs real runs write: an executor
//! that ended keeps its outcome, and a run that was cut off can still be resumed.

#![cfg(feature = "agent")]

mod support;

use makingrest_core::eventlog::read_events;
use makingrest_core::stuck::StuckConfig;
use makingrest_core::{
    JsonlEventLog, MemoryCapture, Outcome, Services, SupervisedReport, SupervisorSettings,
    resume_run, start_run,
};
use makingrest_goal::{GoalContract, RunStatus, TaskStatus, TaskStore};
use makingrest_memory::{CurateLevel, SqliteStore};
use makingrest_models::FakeModel;
use makingrest_tools::{ToolContext, Toolbox};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn settings() -> SupervisorSettings {
    SupervisorSettings {
        project: "rebuild".into(),
        project_id: None,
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

fn script(steps: Value) -> FakeModel {
    FakeModel::new(serde_json::from_value(steps).unwrap())
}

fn call(name: &str, arguments: Value) -> Value {
    json!({"tool_calls": [{"name": name, "arguments": arguments}]})
}

fn done_check() -> &'static str {
    if cfg!(windows) {
        "if (Test-Path done.txt) { exit 0 } else { exit 1 }"
    } else {
        "test -f done.txt"
    }
}

struct State {
    dir: tempfile::TempDir,
    work: tempfile::TempDir,
}

impl State {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            work: tempfile::tempdir().unwrap(),
        }
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("goals.db")
    }

    fn log(&self) -> PathBuf {
        self.dir
            .path()
            .join("runs")
            .join("run-1")
            .join("events.jsonl")
    }

    fn open(&self) -> TaskStore {
        TaskStore::open(&self.db()).unwrap()
    }

    /// Loses the database and its backup.
    fn lose_store(&self) {
        std::fs::remove_file(self.db()).unwrap();
        std::fs::remove_file(self.db().with_extension("bak")).unwrap();
    }

    /// A planner hands making done.txt to an executor, whose run ends verified.
    fn plan_and_delegate(&self) -> SupervisedReport {
        let mut planner = script(json!([
            call(
                "update_plan",
                json!({"steps": [{"title": "Create done.txt", "checks": [done_check()]}]})
            ),
            call(
                "delegate",
                json!({"task": "Create done.txt containing yes.", "step": 1})
            ),
            call("finish", json!({"summary": "done.txt is in place"})),
            support::audit_passes(),
        ]));
        let mut executor = script(json!([
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            call("finish", json!({"summary": "wrote done.txt"})),
        ]));
        let mut contract = GoalContract::new("create done.txt", 20, 600);
        contract.add_command(done_check(), 0);
        let mut tasks = self.open();
        let mut log = JsonlEventLog::create(&self.log()).unwrap();
        let services = Services {
            model: &mut planner,
            tools: &Toolbox::standard(),
            ctx: &ToolContext::new(self.work.path()),
            log: &mut log,
            tasks: &mut tasks,
            memory: &mut SqliteStore::in_memory().unwrap(),
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        start_run(services, "run-1", contract, &[], settings()).unwrap()
    }

    fn resume(&self, tasks: &mut TaskStore) -> SupervisedReport {
        let events = read_events(&self.log()).unwrap();
        let mut log = JsonlEventLog::open(&self.log()).unwrap();
        let mut model = script(json!([support::audit_passes()]));
        let services = Services {
            model: &mut model,
            tools: &Toolbox::standard(),
            ctx: &ToolContext::new(self.work.path()),
            log: &mut log,
            tasks,
            memory: &mut SqliteStore::in_memory().unwrap(),
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        resume_run(services, "run-1", &events, settings(), None, None).unwrap()
    }
}

/// Cuts the log off before the first line `at` picks, as a kill at that moment would.
fn cut_log(path: &Path, at: impl Fn(&Value) -> bool) {
    let text = std::fs::read_to_string(path).unwrap();
    let kept: Vec<&str> = text
        .lines()
        .take_while(|line| !at(&serde_json::from_str(line).unwrap()))
        .collect();
    assert!(kept.len() < text.lines().count(), "nothing was cut");
    std::fs::write(path, format!("{}\n", kept.join("\n"))).unwrap();
}

#[test]
fn a_verified_executor_is_still_verified_after_the_store_is_rebuilt() {
    let state = State::new();
    let report = state.plan_and_delegate();
    assert!(matches!(report.outcome, Outcome::Verified { .. }));
    let store = state.open();
    let before: Vec<_> = ["run-1", "run-1-x1"]
        .map(|id| (store.run(id).unwrap().unwrap(), store.tasks(id).unwrap()))
        .into();
    drop(store);

    state.lose_store();
    let store = state.open();
    for (run, tasks) in &before {
        let rebuilt = store.run(&run.run_id).unwrap().unwrap();
        assert_eq!(rebuilt.status, RunStatus::Verified, "{}", run.run_id);
        assert_eq!(rebuilt.detail, run.detail);
        assert_eq!(rebuilt.contract, run.contract);
        assert_eq!(rebuilt.settings, run.settings);
        assert_eq!(&store.tasks(&run.run_id).unwrap(), tasks);
    }
}

#[test]
fn a_run_cut_off_while_its_executor_worked_is_resumed_from_a_rebuilt_store() {
    let state = State::new();
    state.plan_and_delegate();
    cut_log(&state.log(), |e| {
        e["kind"] == "executor" && e["data"]["kind"] == "run_ended"
    });
    state.lose_store();
    let mut store = state.open();
    for id in ["run-1", "run-1-x1"] {
        assert_eq!(
            store.run(id).unwrap().unwrap().status,
            RunStatus::Running,
            "{id}"
        );
    }
    // The executor had made the file, so the resumed run finds its check passing.
    let report = state.resume(&mut store);
    assert!(matches!(report.outcome, Outcome::Verified { .. }));
    assert_eq!(
        store.run("run-1").unwrap().unwrap().status,
        RunStatus::Verified
    );
    assert_eq!(
        store.tasks("run-1").unwrap()[0].status,
        TaskStatus::Verified
    );
}

#[test]
fn resuming_the_planner_does_not_stop_an_executor_that_had_verified() {
    let state = State::new();
    state.plan_and_delegate();
    // Killed after the executor ended and before the planner wrote down how it went.
    let mut saved = state.open().run("run-1").unwrap().unwrap().state;
    saved["delegations"][0]["outcome"] = Value::Null;
    cut_log(&state.log(), |e| {
        e["kind"] == "tool_result" && e["data"]["name"] == "delegate"
    });
    state.lose_store();
    let mut store = state.open();
    assert_eq!(
        store.run("run-1").unwrap().unwrap().status,
        RunStatus::Running
    );
    store.save_state("run-1", &saved).unwrap();
    state.resume(&mut store);
    let settled = store.run("run-1").unwrap().unwrap().state;
    assert_eq!(settled["delegations"][0]["outcome"], "interrupted");
    assert_eq!(
        store.run("run-1-x1").unwrap().unwrap().status,
        RunStatus::Verified
    );
}

#[test]
fn every_outcome_is_read_back_from_its_label_as_the_status_it_had() {
    let text = String::new;
    for outcome in [
        Outcome::Verified { summary: text() },
        Outcome::Finished { summary: text() },
        Outcome::NeedsReview { report: text() },
        Outcome::StepBudgetExhausted,
        Outcome::WallClockExhausted,
        Outcome::ModelStopped { last_text: text() },
        Outcome::ModelFailed { message: text() },
        Outcome::Stuck { report: text() },
        Outcome::ContextExhausted {
            tokens: 0,
            detail: text(),
        },
        Outcome::Stopped { reason: text() },
    ] {
        assert_eq!(
            RunStatus::from_end(outcome.label()),
            outcome.run_status(),
            "{}",
            outcome.label()
        );
    }
}
