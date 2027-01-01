use super::super::tests::{Fixture, call, fixture};
use super::*;
use crate::failure::classify;
use crate::probe::tests::tiny_pe;
use crate::router::ReConfig;
use makingrest_memory::ReEvidence;

fn case(f: &Fixture, args: Value) -> Value {
    let (ok, out) = call(f, CASE, args);
    assert!(ok, "{out}");
    out
}

fn refused(f: &Fixture, args: Value, code: &str) -> String {
    let (ok, out) = call(f, CASE, args);
    assert!(!ok, "{out}");
    let message = out.as_str().unwrap().to_string();
    assert_eq!(classify(&message).code, code, "{message}");
    message
}

fn create(f: &Fixture, path: &str) -> String {
    let out = case(
        f,
        json!({"action": "create", "path": path, "title": "who writes health"}),
    );
    assert_eq!(out["result"]["revision"], 1);
    let id = out["result"]["case_id"].as_str().unwrap().to_string();
    assert!(id.starts_with("case_"));
    id
}

fn update(id: &str, revision: u64, changes: Value) -> Value {
    json!({"action": "update", "case_id": id, "expected_revision": revision, "changes": changes})
}

/// Stores evidence about a file of the fixture.
fn evidence(f: &Fixture, path: &str, id: &str) {
    let mut inner = f.kit.lock();
    let hash = f
        .kit
        .target_hash(&mut inner, &f.dir.path().join(path))
        .unwrap();
    let evidence = ReEvidence {
        target_hash: hash,
        evidence_id: id.into(),
        tool: "re_inspect".into(),
        summary: "seen".into(),
        handle: None,
        run_id: None,
    };
    f.kit
        .store(&mut inner)
        .unwrap()
        .re_add_evidence(&evidence)
        .unwrap();
}

#[test]
fn a_case_goes_on_in_another_toolkit() {
    let f = fixture(8192);
    evidence(&f, "game.exe", "ev_a");
    evidence(&f, "game.exe", "ev_b");
    let id = create(&f, "game.exe");
    let next = " re_decompile {\"address\": \"0x1010\"} ";
    let changed = case(
        &f,
        update(
            &id,
            1,
            json!([
                {"op": "add_hypothesis", "id": "h1", "text": "take_damage writes it"},
                {"op": "add_candidate", "id": "c1", "text": "0x1010"},
                {"op": "link_evidence", "id": "h1", "evidence": "ev_a", "stance": "support"},
                {"op": "link_evidence", "id": "h1", "evidence": "ev_b", "stance": "refute"},
                {"op": "link_evidence", "id": "h1", "evidence": "ev_a", "stance": "refute"},
                {"op": "set_status", "id": "h1", "status": "refuted"},
                {"op": "set_status", "id": "c1", "status": "eliminated"},
                {"op": "complete_stage", "stage": "triage"},
                {"op": "set_next_action", "text": next},
            ]),
        ),
    );
    let result = &changed["result"];
    assert_eq!(result["revision"], 2);
    assert_eq!(
        result["hypotheses"],
        json!([{"id": "h1", "text": "take_damage writes it", "status": "refuted",
                "supports": ["ev_a"], "refutes": ["ev_b", "ev_a"]}])
    );
    assert_eq!(
        result["candidates"],
        json!([{"id": "c1", "text": "0x1010", "status": "eliminated"}])
    );
    assert_eq!(result["completed_stages"], json!(["triage"]));
    assert_eq!(result["next_action"], next);

    // Another run with its own scratch folder and only the database in common.
    let mut cfg = ReConfig::new(f.dir.path().join("scratch-2"));
    cfg.memory_db = Some(f.dir.path().join("memory.db"));
    cfg.run_id = Some("run-2".into());
    let kit = ReToolkit::with_analysis(cfg, f.fake.clone());
    let ask = |args: Value| -> Value {
        let out = kit.call(CASE, &args, f.dir.path(), &|| false);
        assert!(out.ok, "{}", out.content);
        serde_json::from_str(&out.content).unwrap()
    };
    assert_eq!(ask(json!({"action": "show", "case_id": id})), changed);
    let listed = ask(json!({"action": "list", "path": "game.exe"}));
    assert_eq!(listed["result"]["cases"][0]["case_id"], json!(id));
    assert_eq!(listed["result"]["cases"][0]["open"], 0);
    let clear = json!([{"op": "set_next_action", "text": ""}]);
    assert!(ask(update(&id, 2, clear.clone()))["result"]["next_action"].is_null());

    // The first toolkit's view is now old.
    let message = refused(&f, update(&id, 2, clear), "StaleRevision");
    assert!(message.contains("revision 3"), "{message}");
}

#[test]
fn cases_are_listed_by_binary_and_take_only_its_evidence() {
    let f = fixture(8192);
    std::fs::write(f.dir.path().join("other.dll"), tiny_pe(true)).unwrap();
    evidence(&f, "other.dll", "ev_other");
    let id = create(&f, "game.exe");
    let other = create(&f, "other.dll");
    for (path, held) in [("game.exe", &id), ("other.dll", &other)] {
        let out = case(&f, json!({"action": "list", "path": path}));
        let cases = out["result"]["cases"].as_array().unwrap();
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[0]["case_id"], json!(held));
    }
    for evidence in ["ev_other", "ev_none", "rs_0123456789ab"] {
        let changes = json!([
            {"op": "add_hypothesis", "id": "h1", "text": "t"},
            {"op": "link_evidence", "id": "h1", "evidence": evidence, "stance": "support"},
        ]);
        let message = refused(&f, update(&id, 1, changes), "NotFound");
        assert!(message.contains(evidence), "{message}");
    }
    let shown = case(&f, json!({"action": "show", "case_id": id}));
    assert_eq!(shown["result"]["revision"], 1);
    assert_eq!(shown["result"]["hypotheses"], json!([]));
}

#[test]
fn a_bad_request_is_refused_with_its_reason() {
    let f = fixture(8192);
    let id = create(&f, "game.exe");
    let changes = |change: Value| update(&id, 1, json!([change]));
    for args in [
        json!({"action": "delete"}),
        json!({"action": "update", "case_id": id, "changes": [{"op": "complete_stage", "stage": "s"}]}),
        update(&id, 1, json!([])),
        changes(json!({"op": "add_hypothesis", "id": "h1"})),
        changes(json!({"op": "remove", "id": "h1"})),
        changes(json!({"op": "add_hypothesis", "id": "h1", "text": 5})),
        changes(json!({"op": "set_status", "id": "h1", "status": "maybe"})),
        changes(json!("complete_stage")),
        changes(json!({"op": "complete_stage", "stage": "s", "text": "t"})),
        changes(json!({"op": "add_hypothesis", "id": "a b", "text": "t"})),
        changes(json!({"op": "complete_stage", "stage": "s".repeat(81)})),
    ] {
        refused(&f, args, "InvalidArgument");
    }
    refused(
        &f,
        json!({"action": "show", "case_id": "case_x"}),
        "NotFound",
    );
    let status = json!({"op": "set_status", "id": "h9", "status": "open"});
    refused(&f, changes(status), "NotFound");
}

#[test]
fn a_case_over_the_output_cap_still_gives_what_the_next_update_needs() {
    let f = fixture(2048);
    let id = create(&f, "game.exe");
    let text = "x".repeat(300);
    let mut changes: Vec<Value> = (0..20)
        .map(|i| json!({"op": "add_hypothesis", "id": format!("h{i}"), "text": text}))
        .collect();
    changes.push(json!({"op": "set_next_action", "text": "go on"}));
    let out = case(&f, update(&id, 1, json!(changes)));
    assert_eq!(out["case_id"], json!(id));
    assert_eq!(out["revision"], 2);
    assert_eq!(out["next_action"], "go on");
    let handle = out["result"]["handle"].as_str().unwrap();
    let whole = f.kit.stored_json(&mut f.kit.lock(), handle).unwrap().0;
    assert_eq!(whole["hypotheses"].as_array().unwrap().len(), 20);
}

#[test]
fn a_composition_can_open_and_change_a_case() {
    let f = fixture(8192);
    let (ok, out) = call(
        &f,
        compose::COMPOSE,
        json!({"steps": [
            {"id": "open", "op": CASE, "args": {"action": "create", "path": "game.exe", "title": "t"}},
            {"id": "note", "op": CASE, "args": {
                "action": "update",
                "case_id": "$open.case_id",
                "expected_revision": "$open.revision",
                "changes": [{"op": "complete_stage", "stage": "triage"}],
            }},
        ]}),
    );
    assert!(ok, "{out}");
    assert_eq!(out["result"]["revision"], 2);
    assert_eq!(out["result"]["completed_stages"], json!(["triage"]));
}

#[test]
fn a_fresh_toolkit_recovers_the_case_from_a_probe_without_analysis() {
    let f = fixture(8192);
    std::fs::write(f.dir.path().join("other.dll"), tiny_pe(true)).unwrap();
    evidence(&f, "game.exe", "ev_a");
    let older = create(&f, "game.exe");
    let id = create(&f, "game.exe");
    let next = "re_decompile {\"address\": \"0x1020\"}";
    let changes = json!([
        {"op": "add_candidate", "id": "c1", "text": "0x1010"},
        {"op": "link_evidence", "id": "c1", "evidence": "ev_a", "stance": "refute"},
        {"op": "set_status", "id": "c1", "status": "eliminated"},
        {"op": "set_next_action", "text": next},
    ]);
    case(&f, update(&id, 1, changes));
    let db = f.dir.path().join("memory.db");
    let digest = || {
        let store = SqliteStore::open(&db).unwrap();
        store.re_digest_lines("run-1", None, 24).unwrap().join("\n")
    };
    let checkpoint = digest();
    assert!(
        checkpoint.contains(&format!("case {id} revision 2")),
        "{checkpoint}"
    );
    assert!(
        checkpoint.contains(&format!("next_action: {next}")),
        "{checkpoint}"
    );
    assert!(
        checkpoint.contains("eliminated candidate c1: 0x1010 [refuted by ev_a]"),
        "{checkpoint}"
    );

    let mut cfg = ReConfig::new(f.dir.path().join("scratch-2"));
    cfg.memory_db = Some(db.clone());
    cfg.run_id = Some("run-2".into());
    let kit = ReToolkit::with_analysis(cfg, f.fake.clone());
    let ask = |name: &str, args: Value| -> Value {
        let out = kit.call(name, &args, f.dir.path(), &|| false);
        assert!(out.ok, "{}", out.content);
        serde_json::from_str(&out.content).unwrap()
    };
    let probe = ask("re_probe", json!({"path": "game.exe"}));
    let known = probe.to_string();
    assert!(known.contains(&id) && !known.contains(&older), "{known}");
    assert!(known.contains("\"other_cases\":1"), "{known}");
    assert!(known.contains(&json!(next).to_string()), "{known}");
    let other = ask("re_probe", json!({"path": "other.dll"})).to_string();
    assert!(!other.contains("case_"), "{other}");

    // Showing a case takes it up for that run, and for no other.
    ask(CASE, json!({"action": "show", "case_id": older}));
    let probe = ask("re_probe", json!({"path": "game.exe"})).to_string();
    assert!(probe.contains(&older) && !probe.contains(&id), "{probe}");
    assert_eq!(digest(), checkpoint);
    assert!(f.fake.calls.lock().unwrap().is_empty());
}
