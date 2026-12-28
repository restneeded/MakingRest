//! A run stored before live tracking had a proof of its own is held to it when resumed:
//! one still picture no longer ends an ESP complaint.

#![cfg(feature = "agent")]

use makingrest_core::eventlog::read_events;
use makingrest_core::stuck::StuckConfig;
use makingrest_core::{
    JsonlEventLog, MemoryCapture, Outcome, Services, SupervisedReport, SupervisorSettings,
    resume_run,
};
use makingrest_goal::{Proof, RequirementStatus, TaskStore};
use makingrest_memory::{CurateLevel, SqliteStore};
use makingrest_models::FakeModel;
use makingrest_tools::{ToolContext, Toolbox};
use serde_json::{Value, json};
use std::path::PathBuf;

const COMPLAINT: &str = "This is a previous cheat for rob run that needs to be fixed, im having esp issues not attaching to players";
const MENU: &str = "The menu matches the mockup";

fn settings() -> SupervisorSettings {
    SupervisorSettings {
        project: "tracking".into(),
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

struct State {
    dir: tempfile::TempDir,
    work: tempfile::TempDir,
}

impl State {
    /// The log of a stopped run with one still screenshot, as an older version left it.
    fn stopped(goal: &str, items: &[(&str, &str)]) -> Self {
        let state = Self {
            dir: tempfile::tempdir().unwrap(),
            work: tempfile::tempdir().unwrap(),
        };
        let requirements: Vec<Value> = items
            .iter()
            .enumerate()
            .map(|(at, (text, proof))| {
                json!({"id": at + 1, "text": text, "kind": "deliverable", "proof": proof})
            })
            .collect();
        let contract = json!({
            "goal": goal, "requirements": requirements,
            // It passes, so only the ledger can keep the run from ending verified.
            "criteria": [{"id": 1, "description": "it builds",
                "verifier": {"kind": "command", "command": "exit 0"}}],
            "max_steps": 20, "max_wall_secs": 600,
        });
        let lines = [
            (
                "run_started",
                json!({
                    "goal": goal, "contract": contract, "system": "sys", "model": "fake",
                    "project": "tracking", "workdir": state.work.path(),
                    "max_steps": 20, "max_wall_secs": 600,
                }),
            ),
            (
                "tool_call",
                json!({"step": 1, "id": "c1", "name": "screenshot", "arguments": "{}"}),
            ),
            (
                "tool_result",
                json!({
                    "step": 1, "id": "c1", "name": "screenshot", "ok": true,
                    "content": "the game with boxes on players", "screenshot": "shot-1.jpg",
                }),
            ),
        ];
        let text: String = lines
            .iter()
            .enumerate()
            .map(|(seq, (kind, data))| {
                // Far ahead of any file change, so the picture is fresh.
                let event =
                    json!({"seq": seq, "at_ms": 4_000_000_000_000u64, "kind": kind, "data": data});
                format!("{event}\n")
            })
            .collect();
        std::fs::create_dir_all(state.log().parent().unwrap()).unwrap();
        std::fs::write(state.log(), text).unwrap();
        state
    }

    fn log(&self) -> PathBuf {
        self.dir
            .path()
            .join("runs")
            .join("run-1")
            .join("events.jsonl")
    }

    /// Opens the store, which is built from the log when there is none.
    fn open(&self) -> TaskStore {
        TaskStore::open(&self.dir.path().join("goals.db")).unwrap()
    }

    /// Resumes with an audit that takes the still and the build for everything, and a model that only
    /// claims to be done when the first audit does not end the run.
    fn resume(&self, tasks: &mut TaskStore) -> SupervisedReport {
        let events = read_events(&self.log()).unwrap();
        let entries: Vec<Value> = (1..=3)
            .map(|id| json!({"id": id, "met": true, "evidence": ["E2", "C1"], "why": "boxes on"}))
            .collect();
        let audit = json!({"requirements": entries, "missing": []}).to_string();
        let steps = json!([
            {"text": audit},
            {"tool_calls": [{"name": "finish", "arguments": {"summary": "the esp is fixed"}}]},
            {"text": audit},
        ]);
        let mut model = FakeModel::new(serde_json::from_value(steps).unwrap());
        let mut log = JsonlEventLog::open(&self.log()).unwrap();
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

fn ledger(store: &TaskStore) -> Vec<(u32, Proof, RequirementStatus)> {
    store
        .requirements("run-1")
        .unwrap()
        .into_iter()
        .map(|item| (item.requirement.id, item.requirement.proof, item.status))
        .collect()
}

#[test]
fn an_older_esp_run_does_not_pass_on_one_still_when_resumed() {
    use RequirementStatus::Open;
    for proof in ["command", "screenshot"] {
        let state = State::stopped(COMPLAINT, &[(COMPLAINT, proof)]);
        let before = std::fs::read_to_string(state.log()).unwrap();
        let mut store = state.open();
        assert_eq!(ledger(&store)[0].1.as_str(), proof);

        let report = state.resume(&mut store);
        assert!(
            !matches!(
                report.outcome,
                Outcome::Verified { .. } | Outcome::Finished { .. }
            ),
            "{proof}: {:?}",
            report.outcome
        );
        assert_eq!(ledger(&store), [(1, Proof::VisualTracking, Open)]);
        let item = &store.requirements("run-1").unwrap()[0];
        assert_eq!(
            item.note.as_deref(),
            Some("E2, C1 is not timed visual tracking evidence from after the last change")
        );
        let contract = store.run("run-1").unwrap().unwrap().contract;
        assert_eq!(contract.goal, COMPLAINT);
        assert_eq!(contract.requirements[0].text, COMPLAINT);

        // What was logged stays, and the change is logged once.
        let logged = || {
            read_events(&state.log())
                .unwrap()
                .iter()
                .filter(|e| e.data["action"] == "derived")
                .count()
        };
        assert!(
            std::fs::read_to_string(state.log())
                .unwrap()
                .starts_with(&before)
        );
        assert_eq!(logged(), 1);
        state.resume(&mut store);
        assert_eq!(logged(), 1);
        assert_eq!(ledger(&store), [(1, Proof::VisualTracking, Open)]);

        // A store rebuilt from the log has it too.
        drop(store);
        for name in ["goals.db", "goals.bak"] {
            std::fs::remove_file(state.dir.path().join(name)).unwrap();
        }
        assert_eq!(ledger(&state.open()), [(1, Proof::VisualTracking, Open)]);
    }
}

#[test]
fn an_older_screenshot_run_still_passes_on_one_still_when_resumed() {
    let state = State::stopped(MENU, &[(MENU, "screenshot")]);
    let mut store = state.open();
    let report = state.resume(&mut store);
    assert!(
        matches!(report.outcome, Outcome::Verified { .. }),
        "{:?}",
        report.outcome
    );
    assert_eq!(
        ledger(&store),
        [(1, Proof::Screenshot, RequirementStatus::Met)]
    );
    let events = read_events(&state.log()).unwrap();
    assert!(events.iter().all(|e| e.data["action"] != "derived"));
}
