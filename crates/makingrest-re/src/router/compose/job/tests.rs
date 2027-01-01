use super::*;
use crate::failure::classify;
use crate::probe::tests::tiny_pe;
use crate::router::ReConfig;
use crate::router::compose::COMPOSE;
use crate::router::tests::{Fixture, call, fixture};
use makingrest_memory::ManualClock;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

/// Engine calls of `long_request`: a search, eight functions, one large one, and two views.
const CALLS: usize = 12;

fn long_request() -> Value {
    let rvas = (1..=8).map(|i| json!({"rva": format!("{:#x}", 0x1000 + i * 0x10)}));
    let found = json!({"procedures": rvas.collect::<Vec<_>>(), "count": 8}).to_string();
    json!({
        "steps": [
            {"id": "find", "op": "re_search",
                "args": {"path": "game.exe", "query": found, "kind": "procedures"}},
            {"id": "read", "op": "re_decompile", "foreach": "$find.procedures",
                "args": {"path": "game.exe", "address": "$item.rva"}},
            {"id": "big", "op": "re_decompile", "args": {"path": "game.exe", "function": "big"}},
            {"id": "callers", "op": "re_decompile",
                "args": {"path": "game.exe", "address": "$read[7].result.rva", "view": "callers"}},
            {"id": "code", "op": "re_decompile",
                "args": {"path": "game.exe", "address": "$callers.callers[0].from_rva", "view": "assembly"}},
            {"id": "rows", "op": "re_evidence_query",
                "args": {"handle": "$read.handle", "path": "[*]", "limit": 20}},
        ],
        "result": {"from": "rows", "select": ["rows"]},
    })
}

fn engine_calls(f: &Fixture) -> Vec<String> {
    f.fake.calls.lock().unwrap().clone()
}

/// Another process: nothing in memory, a scratch folder of its own, the same store.
fn fresh(f: &Fixture, name: &str) -> ReToolkit {
    let mut cfg = ReConfig::new(f.dir.path().join(name));
    cfg.max_output_bytes = f.kit.config().max_output_bytes;
    cfg.memory_db = Some(db(f));
    cfg.run_id = Some(name.into());
    ReToolkit::with_analysis(cfg, f.fake.clone())
}

fn db(f: &Fixture) -> PathBuf {
    f.dir.path().join("memory.db")
}

fn store(f: &Fixture) -> SqliteStore {
    SqliteStore::open(db(f)).unwrap()
}

/// Calls a tool, and stops the run once the engine was called `calls` times.
fn stopped_at(
    f: &Fixture,
    kit: &ReToolkit,
    calls: usize,
    name: &str,
    args: &Value,
) -> (bool, Value) {
    let out = kit.call(name, args, f.dir.path(), &|| {
        f.fake.calls.lock().unwrap().len() >= calls
    });
    let value = serde_json::from_str(&out.content).unwrap_or(Value::String(out.content));
    (out.ok, value)
}

fn ask(f: &Fixture, kit: &ReToolkit, name: &str, args: &Value) -> (bool, Value) {
    stopped_at(f, kit, usize::MAX, name, args)
}

fn collect(f: &Fixture, kit: &ReToolkit, id: &str) -> (bool, Value) {
    ask(f, kit, COLLECT, &json!({"job_id": id}))
}

fn refused(out: (bool, Value), code: &str) -> String {
    assert!(!out.0, "{}", out.1);
    let message = out.1.as_str().expect("a plain error").to_string();
    assert_eq!(classify(&message).code, code, "{message}");
    message
}

fn job_id(out: &Value) -> String {
    let id = out["job_id"].as_str().unwrap_or_else(|| panic!("{out}"));
    assert!(id.starts_with("job_"));
    id.to_string()
}

/// The result and the record of the same request run by compose, without interruption.
fn composed(request: &Value) -> (Value, Value, Vec<String>) {
    let f = fixture(4096);
    let (ok, out) = call(&f, COMPOSE, request.clone());
    assert!(ok, "{out}");
    let record = record(&f.kit, &out);
    (out, record, engine_calls(&f))
}

fn record(kit: &ReToolkit, out: &Value) -> Value {
    let handle = out["record"]["handle"].as_str().unwrap();
    kit.stored_json(&mut kit.lock(), handle).unwrap().0
}

#[test]
fn an_uninterrupted_job_answers_as_compose_does() {
    let (plain, kept, calls) = composed(&long_request());
    assert_eq!(calls.len(), CALLS);
    let f = fixture(4096);
    let (ok, mut out) = call(&f, START, long_request());
    assert!(ok, "{out}");
    assert_eq!(engine_calls(&f), calls);
    assert_eq!(record(&f.kit, &out), kept);
    assert_eq!(out["status"], "completed");
    assert_eq!(out["resume_count"], 0);
    assert_eq!(
        out["completed"],
        json!({"steps": 6, "of": 6, "calls": 13, "failed_calls": 0})
    );
    let id = job_id(&out);
    let fields = out.as_object_mut().unwrap();
    for name in ["job_id", "status", "resume_count", "completed"] {
        fields.remove(name);
    }
    assert_eq!(out, plain);

    // Collecting it again makes no call and gives the same.
    let kit = fresh(&f, "later");
    let (ok, again) = collect(&f, &kit, &id);
    assert!(ok, "{again}");
    assert_eq!(again["result"], plain["result"]);
    assert_eq!(again["record"], plain["record"]);
    assert_eq!(again["resume_count"], 0);
    assert_eq!(engine_calls(&f).len(), CALLS);
}

#[test]
fn an_interrupted_job_goes_on_in_another_process_without_repeating_a_call() {
    let (plain, kept, calls) = composed(&long_request());
    // A quarter and a half are inside the foreach step, three quarters right after it.
    for (at, steps, next_step, next_item) in [(3, 1, 1, 2), (6, 1, 1, 5), (9, 2, 2, 0)] {
        let f = fixture(4096);
        let (ok, out) = stopped_at(&f, &f.kit, at, START, &long_request());
        assert!(!ok, "{out}");
        let id = job_id(&out);
        assert_eq!(out["status"], "cancelled", "{out}");
        assert_eq!(out["resume_count"], 0);
        assert_eq!(out["completed"]["steps"], steps);
        assert_eq!(out["completed"]["calls"], at);
        assert!(out["record"]["handle"].is_string(), "{out}");
        assert!(out.get("result").is_none(), "{out}");
        assert_eq!(engine_calls(&f).len(), at);
        let job = store(&f).re_job(&id).unwrap();
        assert_eq!(
            (job.progress.next_step, job.progress.next_item),
            (next_step, next_item)
        );
        assert_eq!(job.progress.calls_ok, at);

        // What it has so far can be read in a process that never ran it.
        let kit = fresh(&f, "second");
        let partial = record(&kit, &out);
        let read = partial["steps"][1]["items"].as_array().unwrap();
        let done = read.iter().filter(|item| item["status"] == "ok").count();
        assert_eq!(done, at - 1);

        // It is stopped once more, one call later, and then left to finish.
        let (ok, out) = stopped_at(&f, &kit, at + 1, COLLECT, &json!({"job_id": id}));
        assert!(!ok, "{out}");
        assert_eq!(out["status"], "cancelled");
        assert_eq!(out["resume_count"], 1);
        assert_eq!(out["completed"]["calls"], at + 1);

        let kit = fresh(&f, "third");
        let (ok, out) = collect(&f, &kit, &id);
        assert!(ok, "{out}");
        assert_eq!(out["status"], "completed");
        assert_eq!(out["resume_count"], 2);
        assert_eq!(out["result"], plain["result"]);
        assert_eq!(record(&kit, &out), kept);
        assert_eq!(engine_calls(&f), calls, "stopped at {at}");
        let job = store(&f).re_job(&id).unwrap();
        assert_eq!(job.status, ReJobStatus::Completed);
        assert_eq!(
            job.record_handle.as_deref(),
            out["record"]["handle"].as_str()
        );
    }
}

#[test]
fn a_killed_job_is_found_from_its_case_and_goes_on() {
    let (plain, _, calls) = composed(&long_request());
    let f = fixture(4096);
    let (_, case) = call(
        &f,
        CASE,
        json!({"action": "create", "path": "game.exe", "title": "who writes health"}),
    );
    let case_id = case["result"]["case_id"].as_str().unwrap();
    let next = "read the eight functions";
    let (ok, out) = call(
        &f,
        CASE,
        json!({"action": "update", "case_id": case_id, "expected_revision": 1,
            "changes": [{"op": "set_next_action", "text": next}]}),
    );
    assert!(ok, "{out}");
    let mut request = long_request();
    request["case_id"] = json!(case_id);
    // The process dies in the middle of the foreach step, and nothing ends the job.
    let killed = catch_unwind(AssertUnwindSafe(|| {
        f.kit.call(START, &request, f.dir.path(), &|| {
            assert!(f.fake.calls.lock().unwrap().len() < 6, "killed");
            false
        })
    }));
    assert!(killed.is_err());
    assert_eq!(engine_calls(&f).len(), 6);

    // After a compaction the digest alone names the job and how far it got.
    let digest = store(&f).re_digest_lines("run-1", None, 24).unwrap();
    let digest = digest.join("\n");
    let job = store(&f).re_unfinished_job(case_id).unwrap().unwrap();
    assert_eq!(job.status, ReJobStatus::Running);
    assert!(
        digest.contains(&format!("job {} running, 1 of 6 steps done", job.job_id)),
        "{digest}"
    );
    assert!(digest.contains(&format!("next_action: {next}")), "{digest}");
    let kit = fresh(&f, "second");
    let show = json!({"action": "show", "case_id": case_id});
    let (_, shown) = ask(&f, &kit, CASE, &show);
    assert_eq!(shown["result"]["job"]["job_id"], job.job_id.as_str());
    let (_, probed) = ask(&f, &kit, "re_probe", &json!({"path": "game.exe"}));
    assert_eq!(probed["known"]["case"]["job"]["status"], "running");

    // Its heartbeat is still fresh, so it may be running.
    let busy = refused(collect(&f, &kit, &job.job_id), "JobBusy");
    assert!(classify(&busy).retryable);
    let long_ago = ManualClock::new(job.heartbeat_at - 60_000);
    let old = store(&f).with_clock(Arc::new(long_ago));
    old.re_beat_job(&job.job_id, 0).unwrap();

    let (ok, out) = collect(&f, &kit, &job.job_id);
    assert!(ok, "{out}");
    assert_eq!(out["resume_count"], 1);
    assert_eq!(out["result"], plain["result"]);
    assert_eq!(engine_calls(&f), calls);
    let job = store(&f).re_job(&job.job_id).unwrap();
    assert!(job.heartbeat_at >= job.created_at);

    // A finished job is no longer shown, and the case was left as it was.
    let (_, shown) = ask(&f, &kit, CASE, &show);
    assert!(shown["result"].get("job").is_none(), "{shown}");
    assert_eq!(shown["result"]["next_action"], next);
    assert_eq!(shown["result"]["revision"], 2);
}

#[test]
fn a_failed_step_is_tried_again_alone() {
    let f = fixture(4096);
    f.fake.broken.lock().unwrap().push(0x1020);
    let request = json!({"steps": [
        {"id": "a", "op": "re_decompile", "args": {"path": "game.exe", "address": "0x1010"}},
        {"id": "b", "op": "re_decompile", "args": {"path": "game.exe", "address": "0x1020"}},
        {"id": "c", "op": "re_decompile", "args": {"path": "game.exe", "address": "$b.rva", "view": "callers"}},
    ]});
    let (ok, out) = call(&f, START, request);
    assert!(!ok, "{out}");
    let id = job_id(&out);
    assert_eq!(out["status"], "failed");
    assert_eq!(out["code"], "StepFailed");
    assert_eq!(out["completed"]["steps"], 1);
    assert!(out["fix"].as_str().unwrap().contains(COLLECT), "{out}");

    // It fails again, and only that step is called.
    let kit = fresh(&f, "second");
    let (ok, out) = collect(&f, &kit, &id);
    assert!(!ok, "{out}");
    assert_eq!(out["resume_count"], 1);
    assert_eq!(engine_calls(&f).len(), 3);

    f.fake.broken.lock().unwrap().clear();
    let (ok, out) = collect(&f, &kit, &id);
    assert!(ok, "{out}");
    assert_eq!(out["status"], "completed");
    assert_eq!(out["resume_count"], 2);
    assert_eq!(out["completed"]["failed_calls"], 0);
    assert_eq!(engine_calls(&f).len(), 5);
}

#[test]
fn failed_items_of_the_last_step_are_tried_again_in_place() {
    let request = json!({
        "steps": [{"id": "read", "op": "re_decompile", "foreach": "$list.procedures",
            "args": {"path": "game.exe", "address": "$item.rva"}}],
    });
    let mut steps = vec![long_request()["steps"][0].clone()];
    steps[0]["id"] = json!("list");
    steps.push(request["steps"][0].clone());
    let request = json!({"steps": steps});
    let (_, kept, _) = composed(&request);

    let f = fixture(4096);
    f.fake.broken.lock().unwrap().extend([0x1020, 0x1050]);
    let (ok, out) = call(&f, START, request);
    assert!(!ok, "{out}");
    assert_eq!(out["status"], "partial");
    assert_eq!(out["completed"]["calls"], 7);
    assert_eq!(out["completed"]["failed_calls"], 2);
    assert!(out.get("result").is_some(), "{out}");
    let id = job_id(&out);
    f.fake.broken.lock().unwrap().clear();
    let kit = fresh(&f, "second");
    let (ok, out) = collect(&f, &kit, &id);
    assert!(ok, "{out}");
    assert_eq!(engine_calls(&f).len(), 9 + 2);
    assert_eq!(
        record(&kit, &out),
        kept,
        "the items are in their own places"
    );
}

#[test]
fn a_changed_target_is_refused_until_it_is_back() {
    let f = fixture(4096);
    let (_, out) = stopped_at(&f, &f.kit, 3, START, &long_request());
    let id = job_id(&out);
    let exe = f.dir.path().join("game.exe");
    std::fs::write(&exe, tiny_pe(true)).unwrap();
    // The toolkit that ran it has the old hash in memory, and looks at the file again.
    for kit in [&f.kit, &fresh(&f, "second")] {
        let message = refused(collect(&f, kit, &id), "TargetChanged");
        assert!(message.contains(out["record"]["handle"].as_str().unwrap()));
    }
    std::fs::remove_file(&exe).unwrap();
    refused(collect(&f, &f.kit, &id), "TargetChanged");
    assert_eq!(engine_calls(&f).len(), 3);
    assert_eq!(store(&f).re_job(&id).unwrap().resume_count, 0);

    std::fs::write(&exe, tiny_pe(false)).unwrap();
    let (ok, out) = collect(&f, &f.kit, &id);
    assert!(ok, "{out}");
    assert_eq!(engine_calls(&f).len(), CALLS);

    // A finished job does not speak for another file either.
    std::fs::write(&exe, tiny_pe(true)).unwrap();
    refused(collect(&f, &f.kit, &id), "TargetChanged");
}

#[test]
fn the_same_request_has_the_same_hash_however_it_is_written() {
    let f = fixture(4096);
    let step = r#"{"id":"a","op":"re_probe","args":{"path":"game.exe"}}"#;
    let hash = |text: String| {
        let (ok, out) = call(&f, START, serde_json::from_str(&text).unwrap());
        assert!(ok, "{out}");
        store(&f).re_job(&job_id(&out)).unwrap().request_hash
    };
    let first = hash(format!(r#"{{"steps":[{step}],"result":{{"from":"a"}}}}"#));
    let turned = r#"{"args":{"path":"game.exe"},"op":"re_probe","id":"a"}"#;
    let same = hash(format!(
        r#"{{"case_id":null,"result":{{"from":"a"}},"steps":[{turned}]}}"#
    ));
    assert_eq!(first, same);
    assert_eq!(first.len(), 64);
    assert_ne!(first, hash(format!(r#"{{"steps":[{step}]}}"#)));
}

#[test]
fn nothing_is_resumed_from_a_damaged_checkpoint() {
    let f = fixture(4096);
    let (_, out) = stopped_at(&f, &f.kit, 10, START, &long_request());
    let id = job_id(&out);
    // The large function is a file of its own.
    let handle = out["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .find(|handle| {
            let path = f.kit.find_spill(&mut f.kit.lock(), handle).unwrap();
            std::fs::read_to_string(path).unwrap().contains("xxxx")
        })
        .unwrap();
    let path = f.kit.find_spill(&mut f.kit.lock(), handle).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("xxxx", "yyyy")).unwrap();
    let message = refused(collect(&f, &f.kit, &id), "CorruptCheckpoint");
    assert!(message.contains(handle), "{message}");
    std::fs::remove_file(&path).unwrap();
    refused(collect(&f, &f.kit, &id), "CorruptCheckpoint");
    std::fs::write(&path, &text).unwrap();

    // States that pass the store's checksum and still do not fit the request.
    let job = store(&f).re_job(&id).unwrap();
    let plan = job_plan(&serde_json::from_str(&job.request).unwrap()).unwrap();
    let units = store(&f).re_job_units(&job).unwrap();
    assert!(read_runs(&plan, &units).is_ok());
    let changed = |change: &dyn Fn(&mut Vec<ReJobUnit>)| {
        let mut units = units.clone();
        change(&mut units);
        assert!(read_runs(&plan, &units).is_err());
    };
    changed(&|units| units[0].state = "{".into());
    changed(&|units| units[0].state = "{}".into());
    changed(&|units| drop(units.remove(0)));
    changed(&|units| drop(units.remove(4)));
    changed(&|units| units[1].state = units[0].state.clone());
    changed(&|units| units[3].state = units[3].state.replace("\"ok\"", "\"okay\""));
    changed(&|units| {
        let (at, hash) = units[3].state.split_once("\"files\":{").unwrap();
        let (path, rest) = hash.split_once("\":\"").unwrap();
        units[3].state = format!("{at}\"files\":{{{path}\":\"0{}", &rest[1..]);
    });
    assert_eq!(engine_calls(&f).len(), 10);

    let (ok, out) = collect(&f, &f.kit, &id);
    assert!(ok, "{out}");
    assert_eq!(engine_calls(&f).len(), CALLS);
}

#[test]
fn malformed_requests_make_no_job_and_no_call() {
    let f = fixture(4096);
    let step = json!({"id": "a", "op": "re_probe", "args": {"path": "game.exe"}});
    for bad in [
        json!({}),
        json!({"steps": []}),
        json!({"steps": [step], "x": 1}),
        json!({"steps": [step], "case_id": 1}),
        json!({"steps": [step], "result": {"from": "b"}}),
        json!({"steps": [step, step]}),
        json!({"steps": [{"id": "a", "op": START, "args": {}}]}),
        json!({"steps": [{"id": "a", "op": COLLECT, "args": {"job_id": "job_x"}}]}),
        json!({"steps": [step, {"id": "b", "op": "re_probe", "args": {"path": "$c.path"}}]}),
    ] {
        refused(call(&f, START, bad), "InvalidArgument");
    }
    let unknown = json!({"steps": [step], "case_id": "case_x"});
    refused(call(&f, START, unknown), "NotFound");
    refused(call(&f, COLLECT, json!({})), "InvalidArgument");
    refused(
        call(&f, COLLECT, json!({"job_id": "job_x", "steps": []})),
        "InvalidArgument",
    );
    refused(call(&f, COLLECT, json!({"job_id": "job_x"})), "NotFound");
    assert!(engine_calls(&f).is_empty());
}

#[test]
fn an_unfinished_answer_stays_small() {
    let f = fixture(4096);
    let (_, out) = stopped_at(&f, &f.kit, 10, START, &long_request());
    let bytes = out.to_string().len();
    assert!(bytes < 1_200, "{bytes}: {out}");
}
