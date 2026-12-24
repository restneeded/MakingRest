//! A check's result is kept while nothing could have changed it, so looking around
//! between two checks does not run it again. The kept results share a counter with every
//! run in the process, so this has a test binary of its own.

#![cfg(feature = "agent")]

use makingrest_core::stuck::StuckConfig;
use makingrest_core::{
    EventKind, InMemoryEventLog, MemoryCapture, Services, SupervisorSettings, start_run,
};
use makingrest_goal::{GoalContract, TaskStore};
use makingrest_memory::{CurateLevel, SqliteStore};
use makingrest_models::FakeModel;
use makingrest_tools::{ToolContext, Toolbox};
use serde_json::json;

fn settings() -> SupervisorSettings {
    SupervisorSettings {
        project: "check-reuse".into(),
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

#[test]
fn searching_listing_and_comparing_keep_check_results() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "needle\n").unwrap();
    let steps = json!([
        {"tool_calls": [{"name": "verify", "arguments": {}}]},
        {"tool_calls": [
            {"name": "grep", "arguments": {"pattern": "needle"}},
            {"name": "list_dir", "arguments": {}},
            {"name": "diff_since", "arguments": {"step": 1}},
        ]},
        {"tool_calls": [{"name": "verify", "arguments": {}}]},
        // The same text again: only the call itself puts the result out of date.
        {"tool_calls": [{"name": "write_file", "arguments": {"path": "a.txt", "content": "needle\n"}}]},
        {"tool_calls": [{"name": "verify", "arguments": {}}]},
    ]);
    let mut model = FakeModel::new(serde_json::from_value(steps).unwrap());
    let mut contract = GoalContract::new("never done", 5, 600);
    contract.add_command("exit 1", 0);
    let mut log = InMemoryEventLog::new();
    let mut tasks = TaskStore::in_memory().unwrap();
    let mut memory = SqliteStore::in_memory().unwrap();
    let services = Services {
        model: &mut model,
        tools: &Toolbox::standard(),
        ctx: &ToolContext::new(dir.path()),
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
    start_run(services, "run-1", contract, &[], settings()).unwrap();
    let reused: Vec<(u64, bool)> = log
        .events()
        .iter()
        .filter(|e| e.kind == EventKind::Verification)
        .filter_map(|e| Some((e.data["step"].as_u64()?, e.data["reused"] == true)))
        .filter(|(step, _)| [3, 5].contains(step))
        .collect();
    assert_eq!(reused.first(), Some(&(3, true)), "{reused:?}");
    assert!(reused.contains(&(5, false)), "{reused:?}");
}
