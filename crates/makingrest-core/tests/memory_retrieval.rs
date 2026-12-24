//! Memory v2 phase 4: what the supervisor injects. The project card stays byte identical
//! across the steps of a run, `memory_search` answers from memory, the first touch of a
//! path and the start of a new criterion bring their records, and the run cap holds.

#![cfg(feature = "agent")]

mod support;

use makingrest_core::finish_audit::AUDIT_MARK;
use makingrest_core::stuck::StuckConfig;
use makingrest_core::{
    Event, EventKind, InMemoryEventLog, MemoryCapture, Services, SupervisorSettings, start_run,
};
use makingrest_goal::{GoalContract, TaskStore};
use makingrest_memory::{
    CARD_HEADER, Confidence, FixOutcome, InjectionPhase, Origin, RecordBody, RecordId, RecordKind,
    RecordMeta, Scope, Source, SqliteStore, Topic,
};
use makingrest_models::{ReactiveModel, Role};
use makingrest_tools::{ToolContext, Toolbox};
use std::path::Path;

const PROJECT: &str = "p4";

fn settings(context_window: Option<usize>) -> SupervisorSettings {
    SupervisorSettings {
        project: PROJECT.into(),
        project_id: None,
        // Rules only, so no run end reflection asks the scripted model for one more reply.
        memory: MemoryCapture {
            curate: makingrest_memory::CurateLevel::Rules,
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
        context_window,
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

fn lesson(trigger: &str, action: &str) -> RecordBody {
    RecordBody {
        kind: RecordKind::Lesson,
        source: Source::Runtime,
        scope: Scope::Project(PROJECT.into()),
        platforms: vec![],
        fingerprint: None,
        context: trigger.into(),
        error: None,
        note: action.into(),
        attempted_fix: None,
        outcome: FixOutcome::Untried,
        evidence: vec![],
        linked: vec![],
        meta: RecordMeta::new(Origin::Note),
    }
}

fn add(memory: &mut SqliteStore, body: RecordBody) -> RecordId {
    memory
        .record_with_confidence(body, Confidence::new(0.8))
        .unwrap()
}

/// A check that passes once `file` exists.
fn exists(file: &str) -> String {
    if cfg!(windows) {
        format!("if (Test-Path {file}) {{ exit 0 }} else {{ exit 1 }}")
    } else {
        format!("test -f {file}")
    }
}

struct Ran {
    fired: Vec<String>,
    events: Vec<Event>,
    /// The system message of every request the model got.
    systems: Vec<String>,
}

fn run(
    run_id: &str,
    rules: &str,
    contract: GoalContract,
    dir: &Path,
    memory: &mut SqliteStore,
    context_window: Option<usize>,
) -> Ran {
    let tools = Toolbox::standard();
    let ctx = ToolContext::new(dir.to_path_buf());
    let mut log = InMemoryEventLog::new();
    let mut tasks = TaskStore::in_memory().unwrap();
    let mut model = ReactiveModel::from_json(&support::with_audit_rule(rules)).unwrap();
    {
        let services = Services {
            model: &mut model,
            tools: &tools,
            ctx: &ctx,
            log: &mut log,
            tasks: &mut tasks,
            memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        start_run(services, run_id, contract, &[], settings(context_window)).unwrap();
    }
    Ran {
        fired: model
            .fired()
            .iter()
            .filter(|r| *r != support::AUDIT_RULE)
            .cloned()
            .collect(),
        events: log.events().to_vec(),
        systems: model
            .requests()
            .iter()
            // The finish audit is made outside the conversation, so it has none.
            .filter(|r| !r.messages[0].text().starts_with(AUDIT_MARK))
            .map(|r| {
                assert_eq!(r.messages[0].role, Role::System);
                r.messages[0].text()
            })
            .collect(),
    }
}

/// Tokens of every injection, from the `Memory` events.
fn injected_tokens(events: &[Event]) -> u64 {
    events
        .iter()
        .filter(|e| e.kind == EventKind::Memory && e.data["action"] == "injected")
        .map(|e| e.data["tokens"].as_u64().unwrap())
        .sum()
}

#[test]
fn the_card_is_in_the_system_message_and_byte_identical_across_steps() {
    let dir = tempfile::tempdir().unwrap();
    let mut memory = SqliteStore::in_memory().unwrap();
    let mut fact = lesson("", "cargo test --workspace");
    fact.kind = RecordKind::Fact;
    fact.meta.topic = Some(Topic::Command);
    fact.meta.slot = Some("cmd.test".into());
    let fact = add(&mut memory, fact);

    let rules = r#"[
      {"name": "a", "tool_calls": [{"name": "write_file", "arguments": {"path": "a.txt", "content": "a"}}]},
      {"name": "b", "after": ["a"], "tool_calls": [{"name": "write_file", "arguments": {"path": "b.txt", "content": "b"}}]},
      {"name": "finish", "after": ["b"], "once": false, "tool_calls": [{"name": "finish", "arguments": {"summary": "done"}}]}
    ]"#;
    let mut contract = GoalContract::new("Write the two files a.txt and b.txt.", 10, 600);
    contract.add_command(exists("b.txt"), 0);
    let ran = run("card", rules, contract, dir.path(), &mut memory, None);
    assert_eq!(ran.fired, ["a", "b", "finish"]);
    assert!(ran.systems.len() >= 3);
    assert!(ran.systems[0].contains(CARD_HEADER));
    assert!(ran.systems[0].contains("cmd.test: cargo test --workspace"));
    assert!(
        ran.systems.iter().all(|s| s == &ran.systems[0]),
        "the system message changed between steps"
    );

    // The card is logged once at the start and its record is not repeated in briefings.
    let rows = memory.injections_for_run("card").unwrap();
    let card_rows: Vec<_> = rows.iter().filter(|r| r.record == fact).collect();
    assert_eq!(card_rows.len(), 1, "{rows:?}");
    assert_eq!(card_rows[0].phase, InjectionPhase::Start);
}

#[test]
fn memory_search_answers_from_memory_within_the_pull_budget() {
    let dir = tempfile::tempdir().unwrap();
    let mut memory = SqliteStore::in_memory().unwrap();
    let id = add(
        &mut memory,
        lesson(
            "staging deploys",
            "staging deploys go through the release branch, marker plum",
        ),
    );
    let rules = r#"[
      {"name": "search", "tool_calls": [{"name": "memory_search", "arguments": {"query": "how do staging deploys work"}}]},
      {"name": "found", "when": ["marker plum"], "tool_calls": [{"name": "finish", "arguments": {"summary": "found it"}}]}
    ]"#;
    let contract = GoalContract::new("Answer a question.", 5, 600);
    let ran = run("pull", rules, contract, dir.path(), &mut memory, None);
    assert_eq!(ran.fired, ["search", "found"]);
    let rows = memory.injections_for_run("pull").unwrap();
    let pull: Vec<_> = rows
        .iter()
        .filter(|r| r.phase == InjectionPhase::Pull)
        .collect();
    assert_eq!(pull.len(), 1, "{rows:?}");
    assert_eq!(pull[0].record, id);
    let pulled: u64 = ran
        .events
        .iter()
        .filter(|e| e.kind == EventKind::Memory && e.data["phase"] == "pull")
        .map(|e| e.data["tokens"].as_u64().unwrap())
        .sum();
    assert!(pulled > 0 && pulled <= 400, "{pulled}");
}

#[test]
fn the_first_touch_of_a_path_with_path_records_brings_them() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("docs")).unwrap();
    std::fs::write(dir.path().join("docs/guide.md"), "# Guide\n").unwrap();
    let mut memory = SqliteStore::in_memory().unwrap();
    let mut body = lesson(
        "editing pages here",
        "pages use sentence case headings, marker kiwi",
    );
    body.meta.paths = vec!["docs".into()];
    let id = add(&mut memory, body);
    let rules = r#"[
      {"name": "read", "tool_calls": [{"name": "read_file", "arguments": {"path": "docs/guide.md"}}]},
      {"name": "seen", "when": ["marker kiwi"], "tool_calls": [{"name": "finish", "arguments": {"summary": "done"}}]}
    ]"#;
    let contract = GoalContract::new("Tidy the guide.", 5, 600);
    let ran = run("path", rules, contract, dir.path(), &mut memory, None);
    assert_eq!(ran.fired, ["read", "seen"]);
    let rows = memory.injections_for_run("path").unwrap();
    assert!(
        rows.iter()
            .any(|r| r.record == id && r.phase == InjectionPhase::Step),
        "{rows:?}"
    );
}

#[test]
fn a_new_criterion_brings_what_memory_knows_about_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut memory = SqliteStore::in_memory().unwrap();
    let id = add(
        &mut memory,
        lesson(
            "the zeppelin check",
            "the zeppelin file must say yes, marker fig",
        ),
    );
    let rules = r#"[
      {"name": "alpha", "tool_calls": [{"name": "write_file", "arguments": {"path": "alpha", "content": "a"}}]},
      {"name": "check", "after": ["alpha"], "tool_calls": [{"name": "verify", "arguments": {}}]},
      {"name": "seen", "after": ["check"], "when": ["marker fig"], "tool_calls": [{"name": "write_file", "arguments": {"path": "zeppelin", "content": "yes"}}]},
      {"name": "finish", "after": ["seen"], "once": false, "tool_calls": [{"name": "finish", "arguments": {"summary": "done"}}]}
    ]"#;
    let mut contract = GoalContract::new("Make two files.", 10, 600);
    contract.add_command(exists("alpha"), 0);
    contract.add_command(exists("zeppelin"), 0);
    let ran = run("criterion", rules, contract, dir.path(), &mut memory, None);
    assert_eq!(ran.fired, ["alpha", "check", "seen", "finish"]);
    let rows = memory.injections_for_run("criterion").unwrap();
    let shown: Vec<_> = rows.iter().filter(|r| r.record == id).collect();
    assert_eq!(shown.len(), 1, "{rows:?}");
    assert_eq!(shown[0].phase, InjectionPhase::Step);
}

#[test]
fn the_run_cap_limits_what_memory_injects() {
    let rules = r#"[
      {"name": "w1", "tool_calls": [{"name": "write_file", "arguments": {"path": "build1.txt", "content": "x"}}]},
      {"name": "w2", "after": ["w1"], "tool_calls": [{"name": "write_file", "arguments": {"path": "build2.txt", "content": "x"}}]},
      {"name": "w3", "after": ["w2"], "tool_calls": [{"name": "write_file", "arguments": {"path": "build3.txt", "content": "x"}}]},
      {"name": "finish", "after": ["w3"], "once": false, "tool_calls": [{"name": "finish", "arguments": {"summary": "done"}}]}
    ]"#;
    // Distinct words per lesson, so the diversity rule keeps them apart.
    const WORDS: &[&str] = &[
        "amber", "basalt", "cobalt", "dune", "ember", "fjord", "garnet", "harbor", "indigo",
        "jasper", "kelp", "lagoon", "marble", "nectar", "onyx", "pebble", "quartz", "rapids",
        "sierra", "tundra", "umber", "violet", "willow", "xenon", "yarrow", "zinc", "acorn",
        "birch", "cedar", "delta", "estuary", "fern", "glacier", "heath", "iris", "juniper",
        "knoll", "lichen", "meadow", "nettle",
    ];
    let seed = |memory: &mut SqliteStore| {
        for i in 0..20 {
            let (a, b) = (WORDS[2 * i], WORDS[2 * i + 1]);
            add(
                memory,
                lesson(
                    &format!("writing build output {a}"),
                    &format!("put the {a} {b} output in its own {b} folder"),
                ),
            );
        }
    };
    let measure = |window: Option<usize>| {
        let dir = tempfile::tempdir().unwrap();
        let mut memory = SqliteStore::in_memory().unwrap();
        seed(&mut memory);
        let contract = GoalContract::new("Write the build output files.", 10, 600);
        let ran = run("cap", rules, contract, dir.path(), &mut memory, window);
        assert_eq!(ran.fired, ["w1", "w2", "w3", "finish"]);
        injected_tokens(&ran.events)
    };
    let free = measure(None);
    // A 2,000 token window gives a cap of 5 percent: 100 tokens.
    let capped = measure(Some(2_000));
    assert!(
        free > 100,
        "the scenario must inject more than the cap: {free}"
    );
    assert!(capped <= 100, "{capped}");
}
