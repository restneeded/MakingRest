//! What the planner is told an executor run recorded in the fact stores.

use super::*;
use makingrest_bindb::{BinaryDb, FactWrite};
use makingrest_memory::{NewFact, ReFactKind, ReStatus, ReTarget};
use makingrest_tools::re::{ReConfig, ReToolkit};

/// A harness whose memory is a file, so another connection can write to it.
fn on_disk() -> Harness {
    let mut h = Harness::new();
    h.memory = SqliteStore::open(h.path("memory.db")).unwrap();
    h
}

/// Records one evidence fact as `run`, over a connection of its own as another process has.
fn evidence(h: &Harness, run: &str, key: &str) {
    let store = SqliteStore::open(h.path("memory.db")).unwrap();
    store
        .re_upsert_target(
            &ReTarget {
                hash: "t1".into(),
                path: "game.exe".into(),
                kind: "pe".into(),
                arch: None,
                size: 1,
            },
            None,
        )
        .unwrap();
    store
        .re_note_fact(&NewFact {
            target_hash: "t1",
            kind: ReFactKind::Offset,
            key,
            value: "the value stays in the store",
            status: ReStatus::Confirmed,
            evidence_id: None,
            run_id: Some(run),
        })
        .unwrap();
}

/// The same for facts in `binary.db`.
fn binary(h: &Harness, run: &str, keys: &[String]) {
    let writes: Vec<FactWrite> = keys
        .iter()
        .map(|key| {
            serde_json::from_value(json!({
                "binary_id": "a".repeat(64), "kind": "field", "key": key,
                "value": {"offset": 16}, "status": "observed",
                "source": {"tool": "read", "version": "1", "run_id": run, "at": 1},
            }))
            .unwrap()
        })
        .collect();
    let mut db = BinaryDb::open(&h.path("binary.db")).unwrap();
    db.record_facts(&writes).unwrap();
}

fn index_of(h: &mut Harness, run: &str) -> String {
    let mut setup = Setup::new(h.dir.path());
    setup.settings.run_dir = Some(h.path("rd"));
    setup.with(h, |sup| sup.child_facts(run))
}

#[test]
fn facts_a_child_wrote_over_another_connection_are_listed_without_its_siblings() {
    let mut h = on_disk();
    evidence(&h, "run-1-x1", "player.hp");
    evidence(&h, "run-1-x2", "sibling.hp");
    evidence(&h, "run-1", "planner.hp");
    binary(&h, "run-1-x1", &["Player::mana".into()]);
    binary(&h, "run-1-x2", &["Sibling::mana".into()]);
    let index = index_of(&mut h, "run-1-x1");
    assert!(
        index.starts_with("Facts it recorded (2), already saved under run run-1-x1"),
        "{index}"
    );
    let listed: Vec<&str> = index.lines().skip(1).collect();
    assert_eq!(
        listed,
        [
            "- evidence | offset | player.hp | confirmed",
            "- binary.db | field | Player::mana | observed",
        ]
    );

    // A fact that no longer holds is not listed as if it did.
    h.memory
        .re_mark_target_facts_stale("t1", "the game was updated")
        .unwrap();
    let index = index_of(&mut h, "run-1-x1");
    assert!(index.contains("player.hp | confirmed, stale"), "{index}");
}

#[test]
fn a_store_that_cannot_be_read_is_not_an_empty_one() {
    let mut h = on_disk();
    assert_eq!(index_of(&mut h, "run-1-x1"), "Facts it recorded: none.");
    assert!(!h.path("binary.db").exists(), "looking made a store");

    std::fs::write(h.path("binary.db"), "not a database ".repeat(100)).unwrap();
    let index = index_of(&mut h, "run-1-x1");
    assert!(
        index.starts_with("Facts it recorded: not known.\nCOULD NOT BE READ"),
        "{index}"
    );
    assert!(index.contains("binary.db: "), "{index}");
    assert!(!index.contains("evidence store"), "{index}");

    // What the other store has is still listed beside the failure.
    evidence(&h, "run-1-x1", "player.hp");
    let index = index_of(&mut h, "run-1-x1");
    assert!(
        index.contains("player.hp") && index.contains("binary.db: "),
        "{index}"
    );

    std::fs::remove_file(h.path("binary.db")).unwrap();
    binary(&h, "run-1-x1", &["Player::mana".into()]);
    let db = BinaryDb::open_in_memory().unwrap();
    db.conn()
        .execute_batch(&format!(
            "ATTACH '{}' AS m; DROP TABLE m.re_fact_observations;",
            h.path("memory.db").display()
        ))
        .unwrap();
    let index = index_of(&mut h, "run-1-x1");
    assert!(
        index.contains("Player::mana") && index.contains("evidence store: "),
        "{index}"
    );
}

#[test]
fn a_long_index_goes_behind_a_handle_the_planner_can_read() {
    let mut h = on_disk();
    let keys: Vec<String> = (0..300).map(|i| format!("Player::field_{i:03}")).collect();
    binary(&h, "run-1-x1", &keys);
    let index = index_of(&mut h, "run-1-x1");
    assert!(index.len() < 2048, "{}", index.len());
    assert!(index.contains("(300)") && index.contains("and 292 more"));
    assert!(!index.contains("field_299"));
    let handle = index
        .split("{\"handle\": \"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap();
    // The planner's own toolkit keeps its results in the same folder.
    let kit = ReToolkit::new(ReConfig::new(h.path("rd").join("re")));
    let page = kit.call(
        "re_evidence",
        &json!({"handle": handle, "grep": "field_299"}),
        h.dir.path(),
        &|| false,
    );
    assert!(page.ok, "{}", page.content);
    assert!(
        page.content
            .contains("binary.db | field | Player::field_299 | observed"),
        "{}",
        page.content
    );

    // Without a folder to save it in, the rest is said to be unsaved.
    let index = Setup::new(h.dir.path()).with(&mut h, |sup| sup.child_facts("run-1-x1"));
    assert!(index.contains("could not be saved"), "{index}");
}

#[test]
fn what_an_executor_found_is_in_its_report_however_it_ended() {
    let show = if cfg!(windows) {
        "Write-Output \"run=$env:MAKINGREST_RUN_ID\""
    } else {
        "echo \"run=$MAKINGREST_RUN_ID\""
    };
    for (last, finished) in [
        (call("finish", json!({"summary": "wrote done.txt"})), true),
        (json!({"text": "The parser is in lexer.rs."}), false),
    ] {
        let mut h = on_disk();
        evidence(&h, "run-1-x1", "player.hp");
        let mut planner = plan_and_delegate();
        let mut executor = script(json!([
            call("shell", json!({"command": show})),
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            last.clone(),
            last,
        ]));
        let mut contract = GoalContract::new("create done.txt", 12, 600);
        contract.add_command(file_exists_check(), 0);
        h.start_planning(&mut planner, &mut executor, contract);
        let (_, report) = results_of(&h, "delegate").remove(0);
        assert!(
            report.contains("- evidence | offset | player.hp | confirmed"),
            "{report}"
        );
        if !finished {
            // What is kept of a run without a report is still there.
            assert!(report.contains("The parser is in lexer.rs."), "{report}");
            assert!(first_handoff(&h).unreported.is_some());
        }
        // What its commands record goes under its own id.
        let shell = executor_events(&h, EventKind::ToolResult)
            .into_iter()
            .find(|e| e["name"] == "shell")
            .unwrap();
        assert!(
            shell["content"].as_str().unwrap().contains("run=run-1-x1"),
            "{shell}"
        );
    }
}

#[test]
fn a_killed_planner_is_told_what_its_executor_had_found() {
    let mut h = on_disk();
    evidence(&h, "run-1-x1", "player.hp");
    let mut setup = Setup::new(h.dir.path());
    setup.state.delegations = vec![Delegation {
        number: 1,
        run_id: "run-1-x1".into(),
        ..Delegation::default()
    }];
    let notes = setup.with(&mut h, |sup| {
        sup.settle_interrupted_delegation().unwrap();
        sup.pending_notes.clone()
    });
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with("Executor run 1 left no report."));
    assert!(notes[0].contains("player.hp | confirmed"), "{}", notes[0]);
}

#[test]
fn each_side_by_side_task_lists_its_own_facts() {
    let mut h = on_disk();
    let ignored = "memory.db*\nbinary.db*\n";
    if !git_repo(&h, &[(".gitignore", ignored)]) {
        eprintln!("git is not available, skipping");
        return;
    }
    evidence(&h, "run-1-x1", "first.hp");
    binary(&h, "run-1-x2", &["Second::hp".into()]);
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![("a.txt", "A\n"), ("b.txt", "B\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let mut planner = script(json!([
        briefed(&["Fixtures"]),
        call(
            "delegate_parallel",
            json!({"tasks": [
                xtask("Write line A in a.txt.", "a.txt"),
                xtask("Write line B in b.txt.", "b.txt"),
            ]})
        ),
        call("finish", json!({"summary": "both done"})),
    ]));
    run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    let (_, report) = results_of(&h, "delegate_parallel").remove(0);
    let (first, second) = report.split_once("Task 2:").expect(&report);
    assert!(
        first.contains("first.hp") && !first.contains("Second::hp"),
        "{first}"
    );
    assert!(
        second.contains("Second::hp") && !second.contains("first.hp"),
        "{second}"
    );
}
