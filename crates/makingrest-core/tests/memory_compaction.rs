//! Memory v2 phase 5, scenario 4 from docs/memory-v2.md: compaction survival. A run
//! keeps a scratch note and stages a lesson, the conversation is compacted, and the run
//! crashes on the very next model request. The resumed run's first request still holds
//! both, from the carry block, and a second run on the same project sees the lesson at
//! its start.

#![cfg(feature = "agent")]

mod support;

use makingrest_core::stuck::StuckConfig;
use makingrest_core::{
    EventKind, InMemoryEventLog, MemoryCapture, Outcome, Services, SupervisorSettings, resume_run,
    start_run,
};
use makingrest_goal::{GoalContract, TaskStore};
use makingrest_memory::SqliteStore;
use makingrest_models::{
    Capabilities, ModelError, ModelProvider, ModelRequest, ModelResponse, ReactiveModel,
};
use makingrest_tools::{ToolContext, Toolbox};
use std::panic::{AssertUnwindSafe, catch_unwind};

const PROJECT: &str = "p5";
/// Low enough that the padding step below crosses it.
const COMPACT_AT: usize = 5_000;
/// The header of the brief that replaces a compacted conversation.
const COMPACTED: &str = "The conversation was compacted";

fn settings() -> SupervisorSettings {
    SupervisorSettings {
        project: PROJECT.into(),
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
        game_id: None,
        game_dir: None,
        binary_db: None,
    }
}

fn exists(file: &str) -> String {
    if cfg!(windows) {
        format!("if (Test-Path {file}) {{ exit 0 }} else {{ exit 1 }}")
    } else {
        format!("test -f {file}")
    }
}

/// The rule that answers the run end reflection prompt.
const REFLECT_NOOP: &str = r#"{"name": "reflect", "when": ["You tidy a coding agent's memory"], "once": false, "text": "[{\"op\": \"NOOP\"}]"}"#;

fn model(rules: &str) -> ReactiveModel {
    let mut list: Vec<serde_json::Value> = serde_json::from_str(rules).unwrap();
    list.insert(0, serde_json::from_str(REFLECT_NOOP).unwrap());
    let rules = support::with_audit_rule(&serde_json::to_string(&list).unwrap());
    ReactiveModel::from_json(&rules)
        .unwrap()
        .with_estimated_usage()
}

/// A model that dies the moment a request carries the compaction brief, the way a
/// killed process would: nothing after the last saved step runs.
struct CrashAfterCompaction {
    inner: ReactiveModel,
    /// The text of the request it crashed on.
    seen: Option<String>,
}

impl ModelProvider for CrashAfterCompaction {
    fn name(&self) -> &str {
        "crashing"
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn complete(&mut self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
        let text: String = request
            .messages
            .iter()
            .map(|m| m.text())
            .collect::<Vec<_>>()
            .join("\n");
        if text.contains(COMPACTED) {
            self.seen = Some(text);
            panic!("simulated crash right after the compaction");
        }
        self.inner.complete(request)
    }
}

#[test]
fn a_lesson_and_the_scratch_survive_compaction_a_crash_and_a_resume() {
    let dir = tempfile::tempdir().unwrap();
    let tools = Toolbox::standard();
    let ctx = ToolContext::new(dir.path().to_path_buf());
    let mut log = InMemoryEventLog::new();
    let mut tasks = TaskStore::in_memory().unwrap();
    let mut memory = SqliteStore::in_memory().unwrap();

    let padding = "filler text for the padding file. ".repeat(600);
    let rules = format!(
        r#"[
      {{"name": "notes", "tool_calls": [
        {{"name": "memory_note", "arguments": {{"kind": "scratch", "text": "the widget port is 4417, marker lark"}}}},
        {{"name": "memory_note", "arguments": {{"kind": "lesson", "text": "when the widget check fails, write the widget file with the word ready, marker owl"}}}}
      ]}},
      {{"name": "pad", "after": ["notes"], "tool_calls": [{{"name": "write_file", "arguments": {{"path": "pad.txt", "content": "{padding}"}}}}]}}
    ]"#
    );
    let mut crashing = CrashAfterCompaction {
        inner: model(&rules),
        seen: None,
    };
    let mut contract = GoalContract::new("Get the widget check to pass.", 20, 600);
    contract.add_command(exists("widget"), 0);
    // The crash is expected, so its panic message is kept out of the test output.
    let quiet = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let crashed = catch_unwind(AssertUnwindSafe(|| {
        let services = Services {
            model: &mut crashing,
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
        start_run(services, "run-1", contract, &[], settings())
    }));
    std::panic::set_hook(quiet);
    assert!(
        crashed.is_err(),
        "the run should have crashed after compacting"
    );

    // The request right after the reset carried both notes, from the carry block.
    let seen = crashing.seen.expect("no request after the compaction");
    assert!(seen.contains("marker lark"), "{seen}");
    assert!(seen.contains("marker owl"), "{seen}");
    let compaction = log
        .events()
        .iter()
        .find(|e| e.kind == EventKind::Compaction)
        .expect("no compaction");
    assert_eq!(compaction.data["reason"], "token_limit");
    let carried: Vec<_> = log
        .events()
        .iter()
        .filter(|e| {
            e.kind == EventKind::Memory
                && e.data["action"] == "injected"
                && e.data["phase"] == "compaction"
        })
        .map(|e| e.data["tokens"].as_u64().unwrap())
        .collect();
    assert!(!carried.is_empty());
    assert!(carried.iter().all(|t| *t <= 1_500), "{carried:?}");

    // Resume after the crash: the rebuilt conversation still has the notes, and the
    // model acts on them.
    let events = log.events().to_vec();
    let mut resumed_model = model(
        r#"[
      {"name": "widget", "when": ["marker lark", "marker owl"], "tool_calls": [{"name": "write_file", "arguments": {"path": "widget", "content": "ready"}}]},
      {"name": "finish", "after": ["widget"], "once": false, "tool_calls": [{"name": "finish", "arguments": {"summary": "the widget file is there"}}]}
    ]"#,
    );
    let report = {
        let services = Services {
            model: &mut resumed_model,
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
        resume_run(services, "run-1", &events, settings(), None, None).unwrap()
    };
    assert!(
        matches!(report.outcome, Outcome::Verified { .. }),
        "{:?}",
        report.outcome
    );
    let fired: Vec<&str> = resumed_model
        .fired()
        .iter()
        .map(String::as_str)
        .filter(|r| !matches!(*r, "reflect" | support::AUDIT_RULE))
        .collect();
    assert_eq!(fired, ["widget", "finish"]);
    // The scratch note came back with the run state on resume: the run end staged it
    // as a candidate, which only happens if the resumed run still had it.
    let scratch_staged = log.events().iter().any(|e| {
        e.kind == EventKind::Memory
            && e.data["action"] == "candidate_staged"
            && e.data["signal"] == "scratch"
    });
    assert!(scratch_staged, "the scratch note was lost across the crash");

    // The lesson outlived the reset and the crash: it is in the store, active, and
    // found for its own words.
    let lesson = memory
        .all(false)
        .unwrap()
        .into_iter()
        .find(|r| r.body.note.contains("marker owl"))
        .expect("the lesson was not kept");
    let query = makingrest_memory::Query {
        text: "widget check fails".into(),
        scope: Some(makingrest_memory::Scope::Project(PROJECT.into())),
        ..makingrest_memory::Query::default()
    };
    assert!(
        memory
            .retrieve(&query)
            .unwrap()
            .iter()
            .any(|s| s.record.id == lesson.id)
    );

    // A second run on the same project starts with what the first one learned and goes
    // straight to the fix.
    let dir2 = tempfile::tempdir().unwrap();
    let ctx2 = ToolContext::new(dir2.path().to_path_buf());
    let mut log2 = InMemoryEventLog::new();
    let mut second = model(
        r#"[
      {"name": "seen", "when": ["write_file widget"], "tool_calls": [{"name": "write_file", "arguments": {"path": "widget", "content": "ready"}}]},
      {"name": "blind", "unless": ["write_file widget"], "tool_calls": [{"name": "write_file", "arguments": {"path": "other", "content": "x"}}]},
      {"name": "finish", "after": ["seen"], "once": false, "tool_calls": [{"name": "finish", "arguments": {"summary": "done"}}]}
    ]"#,
    );
    let mut contract = GoalContract::new("Get the widget check to pass.", 20, 600);
    contract.add_command(exists("widget"), 0);
    let report = {
        let services = Services {
            model: &mut second,
            tools: &tools,
            ctx: &ctx2,
            log: &mut log2,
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
        start_run(services, "run-2", contract, &[], settings()).unwrap()
    };
    assert!(
        matches!(report.outcome, Outcome::Verified { .. }),
        "{:?}",
        report.outcome
    );
    let fired: Vec<&str> = second
        .fired()
        .iter()
        .map(String::as_str)
        .filter(|r| !matches!(*r, "reflect" | support::AUDIT_RULE))
        .collect();
    assert_eq!(fired, ["seen", "finish"]);
    let rows = memory.injections_for_run("run-2").unwrap();
    assert!(
        rows.iter()
            .any(|r| r.phase == makingrest_memory::InjectionPhase::Start),
        "{rows:?}"
    );
}
