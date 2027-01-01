use super::super::tests::{Fixture, call, fixture};
use super::super::{TOOL_NAMES, specs};
use super::*;
use crate::probe::tests::tiny_pe;

fn engine_calls(f: &Fixture) -> Vec<String> {
    f.fake.calls.lock().unwrap().clone()
}

fn compose(f: &Fixture, steps: Value) -> (bool, Value) {
    call(f, COMPOSE, json!({"steps": steps}))
}

/// Every record field named, one row for each step.
fn recorded_steps(f: &Fixture, answer: &Value, select: Value) -> Vec<Value> {
    let handle = &answer["record"]["handle"];
    let (ok, page) = call(
        f,
        "re_evidence_query",
        json!({"handle": handle, "path": "steps[*]", "select": select, "limit": 50}),
    );
    assert!(ok, "{page}");
    page["rows"].as_array().unwrap().clone()
}

fn record(f: &Fixture, answer: &Value) -> Value {
    let handle = answer["record"]["handle"].as_str().unwrap();
    f.kit.stored_json(&mut f.kit.lock(), handle).unwrap().0
}

fn search(query: &str) -> Value {
    json!({"path": "game.exe", "query": query, "kind": "procedures"})
}

#[test]
fn a_search_result_is_decompiled_by_its_rva() {
    let f = fixture(4096);
    for address in [
        json!("$find.procedures[0].rva"),
        // The same place as the tool's own answer shows it, and as an object.
        json!("$find.result.procedures[0].rva"),
        json!({"from": "find", "path": "procedures[0].rva"}),
    ] {
        f.fake.calls.lock().unwrap().clear();
        let (ok, out) = compose(
            &f,
            json!([
                {"id": "find", "op": "re_search", "args": search("damage")},
                {"id": "read", "op": "re_decompile", "args": {"path": "game.exe", "address": address}},
            ]),
        );
        assert!(ok, "{out}");
        assert_eq!(out["ok"], true);
        assert_eq!(out["result_from"], "read");
        assert_eq!(out["result"]["rva"], "0x1010");
        assert!(out["result"]["pseudocode"].is_string(), "{out}");
        assert_eq!(
            engine_calls(&f),
            ["search:procedures", "decompile:pseudocode"]
        );
        // The step gives what the tool gives when it is called alone.
        let (_, alone) = call(
            &f,
            "re_decompile",
            json!({"path": "game.exe", "address": "0x1010"}),
        );
        assert_eq!(out["result"], alone["result"]);

        let kept = record(&f, &out);
        assert_eq!(kept["status"], "completed");
        assert_eq!(kept["steps"][1]["args"]["address"], "0x1010");
        assert_eq!(kept["steps"][1]["references"][0]["arg"], "/address");
        assert_eq!(kept["steps"][1]["references"][0]["from"], "find");
        assert_eq!(kept["steps"][0]["output"]["procedures"][0]["rva"], "0x1010");
    }
}

#[test]
fn a_symbol_is_followed_through_several_steps() {
    let f = fixture(4096);
    let steps = json!([
        {"id": "find", "op": "re_search", "args": search("damage")},
        {"id": "callers", "op": "re_decompile",
            "args": {"path": "game.exe", "address": "$find.procedures[0].rva", "view": "callers"}},
        {"id": "caller", "op": "re_decompile",
            "args": {"path": "game.exe", "address": "$callers.callers[0].from_rva", "view": "assembly"}},
        {"id": "callees", "op": "re_decompile",
            "args": {"path": "game.exe", "address": "$find.procedures[0].rva", "view": "callees"}},
    ]);
    let args = json!({
        "steps": steps,
        "result": {"from": "caller", "select": ["rva", "instructions[0].text", "missing.field"]},
    });
    let (ok, out) = call(&f, COMPOSE, args.clone());
    assert!(ok, "{out}");
    assert_eq!(out["result_from"], "caller");
    assert_eq!(
        out["result"],
        json!({"rva": "0x1020", "instructions[0].text": "mov eax, 1"})
    );
    assert_eq!(out["absent"], json!(["missing.field"]));
    assert_eq!(engine_calls(&f).len(), 4, "one analysis for each step");
    // The same steps with the same outcome are the same evidence.
    let (_, again) = call(&f, COMPOSE, args);
    assert_eq!(again["record"]["handle"], out["record"]["handle"]);
}

#[test]
fn text_with_a_dollar_sign_is_literal_unless_it_names_a_step() {
    let f = fixture(4096);
    for (query, sent) in [
        (json!("$5.00"), "$5.00"),
        (json!("$HOME"), "$HOME"),
        (json!("$find"), "$find"),
        (json!("$.rows[*]"), "$.rows[*]"),
        (json!("cost $find.count"), "cost $find.count"),
        (json!({"literal": "$find.count"}), "$find.count"),
    ] {
        let (ok, out) = compose(
            &f,
            json!([
                {"id": "find", "op": "re_search", "args": search("damage")},
                {"id": "text", "op": "re_search",
                    "args": {"path": "game.exe", "kind": "strings", "query": query}},
            ]),
        );
        assert!(ok, "{out}");
        assert_eq!(out["result"]["strings"], format!("0x00001010 {sent}"));
    }
    // What looks like a reference but names no step is refused, with the way to send it.
    let (ok, out) = compose(
        &f,
        json!([{"id": "text", "op": "re_search",
            "args": {"path": "game.exe", "kind": "strings", "query": "$HOME.path"}}]),
    );
    assert!(!ok);
    assert!(out.as_str().unwrap().contains("literal"), "{out}");
}

#[test]
fn references_carry_arrays_scalars_and_handles_into_nested_arguments() {
    let f = fixture(4096);
    let (ok, out) = compose(
        &f,
        json!([
            {"id": "types", "op": "re_inspect", "args": {"path": "game.exe", "view": "types"}},
            {"id": "count", "op": "re_search", "args": search("damage")},
            {"id": "names", "op": "re_evidence_query", "args": {
                "handle": "$types.handle",
                "path": "types[*].members[*]",
                "select": {"from": "types", "path": "types[*].members[*].kind"},
                "limit": "$count.count",
            }},
            {"id": "one", "op": "re_evidence_query", "args": {
                "handle": "$types.handle",
                "path": "types[*].members[*]",
                "where": [{"path": "name", "eq": "$types.types[0].members[0].name"}],
            }},
        ]),
    );
    assert!(ok, "{out}");
    assert_eq!(out["result"]["total"], 1, "{out}");
    let kept = record(&f, &out);
    let args = &kept["steps"][2]["args"];
    assert_eq!(args["select"], json!(["method"]));
    assert_eq!(args["limit"], 1);
    assert!(spill::valid_handle(args["handle"].as_str().unwrap()));
    let args = &kept["steps"][3]["args"];
    assert_eq!(args["where"][0]["eq"], "TakeDamage");
    assert_eq!(
        kept["steps"][3]["references"][1]["arg"], "/where/0/eq",
        "{kept}"
    );
}

#[test]
fn a_bad_plan_is_refused_before_anything_runs() {
    let f = fixture(4096);
    let first = json!({"id": "a", "op": "re_search", "args": search("x")});
    let after =
        |id: &str, op: &str, args: Value| json!([first, {"id": id, "op": op, "args": args}]);
    let at = |address: Value| {
        after(
            "b",
            "re_decompile",
            json!({"path": "game.exe", "address": address}),
        )
    };
    for (steps, says) in [
        (json!([]), "1 to 32 steps"),
        (after("a", "re_probe", json!({"path": "x"})), "used twice"),
        (after("1", "re_probe", json!({"path": "x"})), "step id"),
        (after("b c", "re_probe", json!({"path": "x"})), "step id"),
        (after("b", "re_nope", json!({})), "unknown operation"),
        (after("b", "shell", json!({})), "unknown operation"),
        (
            after("b", COMPOSE, json!({"steps": []})),
            "unknown operation",
        ),
        (after("b", SCHEMA, json!({})), "unknown operation"),
        (after("b", "re_probe", json!({})), "missing argument `path`"),
        (
            after("b", "re_probe", json!({"path": "x", "fast": true})),
            "unknown argument `fast`",
        ),
        (after("b", "re_probe", json!({"path": 3})), "type string"),
        (
            after("b", "re_inspect", json!({"path": "x", "view": "rea"})),
            "not one of",
        ),
        (
            after(
                "b",
                "re_evidence_query",
                json!({"handle": "rs_000000000000", "path": "a[?]"}),
            ),
            "malformed",
        ),
        (at(json!("$nobody.rva")), "unknown step `nobody`"),
        (at(json!("$b.rva")), "cycle"),
        (at(json!("$a.rows[")), "malformed JSON path"),
        (at(json!("$a.rows[-1]")), "malformed JSON path"),
        (at(json!({"from": "a", "path": 3})), "malformed reference"),
        (
            at(json!({"from": "a", "path": "b", "else": 1})),
            "malformed reference",
        ),
        (
            json!([
                {"id": "a", "op": "re_probe", "args": {"path": "$b.path"}},
                {"id": "b", "op": "re_probe", "args": {"path": "$a.path"}},
            ]),
            "runs after it",
        ),
    ] {
        let (ok, out) = compose(&f, steps.clone());
        assert!(!ok, "{steps}");
        let out = out.as_str().unwrap();
        assert!(out.contains(says), "{steps}: {out}");
        assert_eq!(failure::classify(out).code, "InvalidArgument", "{out}");
    }
    for result in [
        json!({"from": "z"}),
        json!({"select": ["a["]}),
        json!({"pick": 1}),
    ] {
        let (ok, out) = call(&f, COMPOSE, json!({"steps": [first], "result": result}));
        assert!(!ok, "{out}");
        assert!(out.as_str().unwrap().starts_with("malformed compose"));
    }
    assert!(engine_calls(&f).is_empty());
}

#[test]
fn a_failed_step_stops_the_rest_and_keeps_what_succeeded() {
    let f = fixture(4096);
    let (ok, out) = compose(
        &f,
        json!([
            {"id": "find", "op": "re_search", "args": search("damage")},
            {"id": "gone", "op": "re_probe", "args": {"path": "none.exe"}},
            {"id": "read", "op": "re_decompile",
                "args": {"path": "game.exe", "address": "$find.procedures[0].rva"}},
        ]),
    );
    assert!(!ok);
    assert_eq!(out["ok"], false);
    assert_eq!(out["code"], "StepFailed");
    assert_eq!(out["steps"][0]["status"], "ok");
    assert_eq!(out["steps"][1]["status"], "failed");
    assert_eq!(out["steps"][1]["failure"]["code"], "NotFound", "{out}");
    assert_eq!(out["steps"][2]["status"], "not_run");
    assert_eq!(out["result_from"], "find");
    assert_eq!(out["result"]["procedures"][0]["rva"], "0x1010");
    assert_eq!(engine_calls(&f), ["search:procedures"]);
    let kept = record(&f, &out);
    assert_eq!(kept["status"], "failed");
    assert_eq!(kept["failed_step"], "gone");
    assert_eq!(kept["steps"][0]["output"]["procedures"][0]["rva"], "0x1010");
    assert_eq!(kept["steps"][1]["failure"]["retryable"], false);
    assert!(kept["steps"][2].get("output").is_none());

    // A result asked of a step that never ran is not taken from another.
    let (ok, out) = call(
        &f,
        COMPOSE,
        json!({"steps": [
            {"id": "find", "op": "re_search", "args": search("damage")},
            {"id": "gone", "op": "re_probe", "args": {"path": "none.exe"}},
        ], "result": {"from": "gone"}}),
    );
    assert!(!ok);
    assert!(out.get("result").is_none(), "{out}");
}

#[test]
fn a_reference_that_finds_nothing_or_null_fails_its_step() {
    let f = fixture(4096);
    std::fs::write(f.dir.path().join("managed.dll"), tiny_pe(true)).unwrap();
    for (path, field, says) in [
        ("game.exe", "$find.procedures[5].rva", "an array of 1"),
        ("game.exe", "$find.symbols[0]", "an object with"),
        ("managed.dll", "$find.procedures[0].rva", "gives null"),
        // The value is there but is not what the argument takes.
        ("game.exe", "$find.count", "type string"),
    ] {
        f.fake.calls.lock().unwrap().clear();
        let (ok, out) = compose(
            &f,
            json!([
                {"id": "find", "op": "re_search",
                    "args": {"path": path, "query": "damage", "kind": "procedures"}},
                {"id": "read", "op": "re_decompile", "args": {"path": path, "address": field}},
            ]),
        );
        assert!(!ok, "{out}");
        let error = &out["steps"][1]["failure"];
        assert!(error["message"].as_str().unwrap().contains(says), "{out}");
        let code = if says == "type string" {
            "InvalidArgument"
        } else {
            "BadReference"
        };
        assert_eq!(error["code"], code, "{out}");
        assert_eq!(engine_calls(&f), ["search:procedures"]);
    }
}

#[test]
fn a_composition_has_at_most_32_steps() {
    let f = fixture(4096);
    let steps = |count: usize| -> Value {
        (0..count)
            .map(|i| json!({"id": format!("step_{i}"), "op": "re_search", "args": search("x")}))
            .collect()
    };
    let (ok, out) = compose(&f, steps(33));
    assert!(!ok);
    assert!(out.as_str().unwrap().contains("not 33"), "{out}");
    assert!(engine_calls(&f).is_empty());
    let (ok, out) = compose(&f, steps(32));
    assert!(ok, "{out}");
    assert!(out.to_string().len() <= query::MAX_INLINE_BYTES);
    assert_eq!(out["step_counts"]["ok"], 32);
    assert_eq!(engine_calls(&f).len(), 32);
    let rows = recorded_steps(&f, &out, json!(["id", "status"]));
    assert_eq!(rows.len(), 32);
}

#[test]
fn a_large_output_is_read_in_full_by_later_steps_and_by_handle() {
    let f = fixture(4096);
    let big = json!({"id": "big", "op": "re_decompile",
        "args": {"path": "game.exe", "function": "big"}});
    let (ok, out) = compose(
        &f,
        json!([
            big,
            {"id": "again", "op": "re_search", "args": {"path": "game.exe", "kind": "strings",
                "query": "$big.pseudocode"}},
        ]),
    );
    assert!(ok, "{out}");
    assert!(out.to_string().len() <= query::MAX_INLINE_BYTES, "{out}");
    // The whole 12,000 characters were passed on, not the outline's preview.
    let result = out["result"]["handle"].as_str().unwrap();
    let whole = f.kit.stored_json(&mut f.kit.lock(), result).unwrap().0;
    assert!(
        whole["strings"]
            .as_str()
            .unwrap()
            .ends_with(&"x".repeat(12_000))
    );
    let rows = recorded_steps(&f, &out, json!(["id", "handle"]));
    let handle = rows[0]["handle"].as_str().unwrap();
    let (ok, page) = call(
        &f,
        "re_evidence_query",
        json!({"handle": handle, "path": "$", "select": ["function"]}),
    );
    assert!(ok, "{page}");
    assert_eq!(page["rows"][0]["function"], "take_damage");

    // A large result answered whole is the step's own stored result.
    let (ok, out) = compose(&f, json!([big]));
    assert!(ok, "{out}");
    assert!(out.to_string().len() <= query::MAX_INLINE_BYTES);
    assert_eq!(out["steps"][0]["handle"], handle);

    // A value past the limit for one reference is refused, not cut.
    let (ok, out) = compose(
        &f,
        json!([
            big,
            {"id": "two", "op": "re_search", "args": {"path": "game.exe", "kind": "strings",
                "query": "$big.pseudocode"}},
            {"id": "three", "op": "re_evidence", "args": {"path": "game.exe", "record": [
                {"kind": "note", "key": "a", "value": "$big.pseudocode"},
                {"kind": "note", "key": "b", "value": "$two.strings"},
                {"kind": "note", "key": "c", "value": {"from": "two", "path": "$"}},
            ]}},
        ]),
    );
    assert!(!ok, "{out}");
    assert_eq!(out["steps"][2]["status"], "failed", "{out}");
}

#[test]
fn schemas_are_the_tools_own() {
    let f = fixture(64 * 1024);
    let all = specs();
    let (ok, list) = call(&f, SCHEMA, json!({}));
    assert!(ok, "{list}");
    let names: Vec<&str> = list["operations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|op| op["op"].as_str().unwrap())
        .collect();
    assert_eq!(names, TOOL_NAMES[..9]);
    for name in names {
        let args = json!({"op": name});
        let out = f.kit.call(SCHEMA, &args, f.dir.path(), &|| false);
        assert!(out.ok, "{}", out.content);
        let spec = all.iter().find(|spec| spec.name == name).unwrap();
        // The same bytes the model is offered the tool with, in every call.
        assert!(
            out.content.contains(&spec.parameters.to_string()),
            "{name}: {}",
            out.content
        );
        let again = f.kit.call(SCHEMA, &args, f.dir.path(), &|| false);
        assert_eq!(out.content, again.content);
        let out: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(out["description"], spec.description);
    }
    for bad in [
        json!({"op": "re_nope"}),
        json!({"op": COMPOSE}),
        json!({"x": 1}),
    ] {
        let (ok, out) = call(&f, SCHEMA, bad);
        assert!(!ok);
        assert!(out.as_str().unwrap().starts_with("malformed"), "{out}");
    }
}

#[test]
fn a_cancelled_composition_says_so() {
    let f = fixture(4096);
    let steps = json!({"steps": [{"id": "a", "op": "re_search", "args": search("x")}]});
    let out = f.kit.call(COMPOSE, &steps, f.dir.path(), &|| true);
    assert!(!out.ok && out.is_envelope());
    let out: Value = serde_json::from_str(&out.content).unwrap();
    assert_eq!(out["steps"][0]["failure"]["code"], "Cancelled");
    assert!(engine_calls(&f).is_empty());
}
