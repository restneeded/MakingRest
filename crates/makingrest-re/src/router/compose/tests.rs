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
    assert_eq!(names, TOOL_NAMES[..10]);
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

/// A search step that finds exactly these procedures.
fn found(procedures: Value) -> Value {
    let result = json!({"procedures": procedures});
    json!({"id": "find", "op": "re_search", "args": search(&result.to_string())})
}

fn at_rvas(rvas: &[&str]) -> Value {
    found(rvas.iter().map(|rva| json!({"rva": rva})).collect())
}

fn read_each(foreach: Value, address: Value) -> Value {
    json!({"id": "read", "op": "re_decompile", "foreach": foreach,
        "args": {"path": "game.exe", "address": address}})
}

fn decompiles(f: &Fixture) -> usize {
    let calls = engine_calls(f);
    calls.iter().filter(|c| c.starts_with("decompile")).count()
}

#[test]
fn foreach_decompiles_the_first_five_of_a_search() {
    let f = fixture(4096);
    let rvas = [
        "0x1010", "0x1020", "0x1030", "0x1040", "0x1050", "0x1060", "0x1070", "0x1080", "0x1090",
    ];
    let args = json!({
        "steps": [
            at_rvas(&rvas),
            {"id": "first", "op": "re_evidence_query",
                "args": {"handle": "$find.handle", "path": "procedures[*]", "limit": 5}},
            read_each(json!("$first.rows"), json!("$item.rva")),
        ],
        "result": {"select": ["rva", "function"]},
    });
    let (ok, out) = call(&f, COMPOSE, args.clone());
    assert!(ok, "{out}");
    let expected: Vec<Value> = rvas[..5]
        .iter()
        .enumerate()
        .map(|(i, rva)| json!({"index": i, "ok": true, "result": {"rva": rva, "function": "take_damage"}}))
        .collect();
    assert_eq!(out["result"], json!(expected));
    assert_eq!(decompiles(&f), 5);
    assert_eq!(engine_calls(&f).len(), 6);
    let kept = record(&f, &out);
    assert_eq!(kept["status"], "completed");
    let step = &kept["steps"][2];
    assert_eq!(step["foreach"]["from"], "first");
    assert_eq!(step["counts"]["ok"], 5);
    for (i, rva) in rvas[..5].iter().enumerate() {
        assert_eq!(step["items"][i]["args"]["address"], *rva);
        assert_eq!(step["items"][i]["output"]["rva"], *rva);
    }
    // The same work is the same record.
    let (_, again) = call(&f, COMPOSE, args);
    assert_eq!(again["record"]["handle"], out["record"]["handle"]);
    assert_eq!(again["result"], out["result"]);
}

#[test]
fn foreach_takes_objects_scalars_nested_fields_and_whole_items() {
    let f = fixture(4096);
    for (items, foreach, address) in [
        (
            json!([{"rva": "0x1010"}, {"rva": "0x1020"}]),
            json!({"from": "find", "path": "procedures"}),
            json!({"item": "rva"}),
        ),
        (
            json!(["0x1010", "0x1020"]),
            json!("$find.procedures"),
            json!("$item"),
        ),
        (
            json!([{"rva": "0x1010"}, {"rva": "0x1020"}]),
            json!("$find.procedures[*].rva"),
            json!({"item": "$"}),
        ),
        (
            json!([{"at": [{"rva": "0x1010"}]}, {"at": [{"rva": "0x1020"}]}]),
            json!("$find.procedures"),
            json!("$item.at[0].rva"),
        ),
    ] {
        let (ok, out) = compose(&f, json!([found(items), read_each(foreach, address)]));
        assert!(ok, "{out}");
        assert_eq!(out["result"][0]["result"]["rva"], "0x1010", "{out}");
        assert_eq!(out["result"][1]["result"]["rva"], "0x1020", "{out}");
    }

    // A whole object, inside an argument that is itself nested.
    let (ok, out) = compose(
        &f,
        json!([
            {"id": "types", "op": "re_inspect", "args": {"path": "game.exe", "view": "types"}},
            found(json!([{"path": "name", "eq": "TakeDamage"}, {"path": "name", "eq": null}])),
            {"id": "match", "op": "re_evidence_query", "foreach": "$find.procedures", "args": {
                "handle": "$types.handle", "path": "types[*].members[*]", "where": ["$item"]}},
        ]),
    );
    assert!(ok, "{out}");
    assert_eq!(out["result"][0]["result"]["total"], 1, "{out}");
    assert_eq!(out["result"][1]["result"]["total"], 0, "{out}");
    let items = &record(&f, &out)["steps"][2]["items"];
    assert_eq!(
        items[1]["args"]["where"],
        json!([{"path": "name", "eq": null}])
    );
}

#[test]
fn item_text_is_literal_outside_foreach() {
    let f = fixture(4096);
    let text = |query: Value| {
        json!([{"id": "text", "op": "re_search",
            "args": {"path": "game.exe", "kind": "strings", "query": query}}])
    };
    let (ok, out) = compose(&f, text(json!("$item")));
    assert!(ok, "{out}");
    assert_eq!(out["result"]["strings"], "0x00001010 $item");
    // A step may still be called `item` when nothing loops.
    let (ok, out) = compose(
        &f,
        json!([
            {"id": "item", "op": "re_search", "args": search("damage")},
            {"id": "read", "op": "re_decompile",
                "args": {"path": "game.exe", "address": "$item.procedures[0].rva"}},
        ]),
    );
    assert!(ok, "{out}");
}

#[test]
fn a_bad_foreach_is_refused_before_anything_runs() {
    let f = fixture(4096);
    let first = at_rvas(&["0x1010"]);
    for (step, says) in [
        (read_each(json!(3), json!("$item")), "cannot be a number"),
        (
            read_each(json!(["0x1010"]), json!("$item")),
            "cannot be an array",
        ),
        (
            read_each(json!("procedures"), json!("$item")),
            "not an array",
        ),
        (read_each(json!(null), json!("$item")), "not an array"),
        (
            read_each(json!("$nope.rows"), json!("$item")),
            "unknown step",
        ),
        (read_each(json!("$read.rows"), json!("$item")), "cycle"),
        (read_each(json!("$find.rows["), json!("$item")), "malformed"),
        (read_each(json!("$item.rows"), json!("$item")), "foreach"),
        (
            read_each(json!("$find.procedures"), json!("0x1010")),
            "no argument uses",
        ),
        (
            read_each(json!("$find.procedures"), json!("$item.rva[")),
            "malformed JSON path",
        ),
        (
            read_each(json!("$find.procedures"), json!({"item": 1})),
            "malformed reference",
        ),
        (
            json!({"id": "read", "op": "re_decompile",
                "args": {"path": "game.exe", "address": "$item.rva"}}),
            "needs `foreach`",
        ),
        // What no item can put right is found before the search runs.
        (
            json!({"id": "read", "op": "re_decompile", "foreach": "$find.procedures",
                "args": {"path": "game.exe", "address": "$item.rva", "view": "nope"}}),
            "not one of",
        ),
        (
            json!({"id": "item", "op": "re_decompile", "foreach": "$find.procedures",
                "args": {"path": "game.exe", "address": "$item.rva"}}),
            "is taken",
        ),
    ] {
        let (ok, out) = compose(&f, json!([first, step]));
        assert!(!ok, "{step}");
        let out = out.as_str().unwrap_or_else(|| panic!("{step}: {out}"));
        assert!(out.contains(says), "{step}: {out}");
        assert_eq!(failure::classify(out).code, "InvalidArgument", "{out}");
    }
    assert!(engine_calls(&f).is_empty());
}

#[test]
fn a_foreach_source_that_is_not_a_short_array_fails_the_step() {
    let f = fixture(4096);
    let nine = json!(["1", "2", "3", "4", "5", "6", "7", "8", "9"]);
    for (items, foreach, code, says) in [
        (json!(null), "$find.procedures", "BadReference", "null"),
        (json!("text"), "$find.procedures", "BadReference", "array"),
        (json!({"a": 1}), "$find.procedures", "BadReference", "array"),
        (json!([]), "$find.symbols", "BadReference", "found nothing"),
        (nine, "$find.procedures", "TooManyItems", "at most 8"),
    ] {
        let (ok, out) = compose(
            &f,
            json!([found(items), read_each(json!(foreach), json!("$item"))]),
        );
        assert!(!ok, "{out}");
        assert_eq!(out["code"], "StepFailed");
        let error = &out["steps"][1]["failure"];
        assert_eq!(error["code"], code, "{out}");
        assert!(error["message"].as_str().unwrap().contains(says), "{out}");
        assert_eq!(out["result_from"], "find");
    }
    assert_eq!(decompiles(&f), 0);
}

#[test]
fn eight_items_run_and_none_is_a_success() {
    let f = fixture(4096);
    let eight = ["0x1010"; 8];
    let (ok, out) = compose(
        &f,
        json!([
            at_rvas(&eight),
            read_each(json!("$find.procedures"), json!("$item.rva"))
        ]),
    );
    assert!(ok, "{out}");
    assert_eq!(decompiles(&f), 8);
    assert!(out.to_string().len() <= query::MAX_INLINE_BYTES);

    for source in ["$find.procedures", "$find.procedures[*].rva"] {
        let (ok, out) = compose(
            &f,
            json!([at_rvas(&[]), read_each(json!(source), json!("$item"))]),
        );
        assert!(ok, "{out}");
        assert_eq!(out["result"], json!([]));
        let kept = record(&f, &out);
        assert_eq!(kept["steps"][1]["status"], "ok");
        assert_eq!(kept["steps"][1]["counts"]["all"], 0);
    }
    assert_eq!(decompiles(&f), 8);
}

#[test]
fn failed_items_are_kept_and_later_steps_read_only_the_good_ones() {
    let f = fixture(4096);
    let items = json!([
        {"rva": "0x1010"}, {"rva": "0xdead"}, {"rva": 7}, {"rva": null}, {}, {"rva": "0x1020"},
    ]);
    let (ok, out) = compose(
        &f,
        json!([
            found(items),
            read_each(json!("$find.procedures"), json!("$item.rva")),
            {"id": "callers", "op": "re_decompile", "foreach": "$read[*].result.rva",
                "args": {"path": "game.exe", "address": "$item", "view": "callers"}},
            {"id": "rows", "op": "re_evidence_query", "foreach": "$read[*].handle",
                "args": {"handle": "$item", "path": "$", "select": ["rva"]}},
        ]),
    );
    assert!(!ok);
    assert_eq!(out["code"], "ItemsFailed", "{out}");
    let message = out["message"].as_str().unwrap();
    assert!(message.contains("2 of 6 items"), "{message}");
    assert!(message.contains("item 1"), "{message}");
    assert_eq!(out["steps"][1]["status"], "partial");
    assert_eq!(out["steps"][1]["items"]["failed"], 4);
    assert_eq!(out["result_from"], "rows");
    assert_eq!(out["result"].as_array().unwrap().len(), 2, "{out}");
    assert_eq!(out["result"][1]["result"]["rows"][0]["rva"], "0x1020");
    // Three reads reached the engine, and two reads of callers.
    assert_eq!(decompiles(&f), 5);

    let kept = record(&f, &out);
    assert_eq!(kept["status"], "partial");
    let items = &kept["steps"][1]["items"];
    let codes: Vec<&Value> = (1..5).map(|i| &items[i]["failure"]["code"]).collect();
    assert_eq!(
        codes,
        [
            "AnalysisFailed",
            "InvalidArgument",
            "BadReference",
            "BadReference"
        ]
    );
    assert!((1..5).all(|i| items[i].get("output").is_none()));
    assert_eq!(items[5]["output"]["rva"], "0x1020");

    // An error is not data: naming a failed item's result finds nothing.
    let (ok, out) = compose(
        &f,
        json!([
            at_rvas(&["0xdead", "0x1010"]),
            read_each(json!("$find.procedures"), json!("$item.rva")),
            {"id": "next", "op": "re_decompile",
                "args": {"path": "game.exe", "address": "$read[0].result.rva"}},
        ]),
    );
    assert!(!ok);
    assert_eq!(out["code"], "StepFailed");
    assert_eq!(out["steps"][2]["failure"]["code"], "BadReference", "{out}");
}

#[test]
fn a_foreach_whose_items_all_fail_stops_the_composition() {
    let f = fixture(4096);
    let (ok, out) = compose(
        &f,
        json!([
            at_rvas(&["0xdead", "0xdead"]),
            read_each(json!("$find.procedures"), json!("$item.rva")),
            {"id": "next", "op": "re_search", "args": search("x")},
        ]),
    );
    assert!(!ok);
    assert_eq!(out["code"], "StepFailed", "{out}");
    assert_eq!(out["steps"][1]["status"], "failed");
    assert_eq!(out["steps"][2]["status"], "not_run");
    assert_eq!(decompiles(&f), 2, "every item is tried");
    assert_eq!(record(&f, &out)["failed_step"], "read");
}

#[test]
fn a_foreach_result_can_select_from_the_array_or_from_each_item() {
    let f = fixture(4096);
    let steps = json!([
        at_rvas(&["0x1010", "0xdead", "0x1020"]),
        read_each(json!("$find.procedures"), json!("$item.rva")),
    ]);
    let ask = |select: Value| {
        let args = json!({"steps": steps, "result": {"from": "read", "select": select}});
        call(&f, COMPOSE, args).1
    };
    let out = ask(json!(["rva", "nope"]));
    assert_eq!(out["result"][0]["result"], json!({"rva": "0x1010"}));
    assert_eq!(
        out["result"][1]["failure"]["code"], "AnalysisFailed",
        "{out}"
    );
    assert!(out["result"][1].get("result").is_none());
    assert_eq!(out["result"][2]["result"], json!({"rva": "0x1020"}));
    assert_eq!(out["absent"], json!(["nope"]));
    let out = ask(json!(["[*].result.rva", "[2].index"]));
    assert_eq!(
        out["result"],
        json!({"[*].result.rva": ["0x1010", "0x1020"], "[2].index": 2})
    );
}

#[test]
fn cancelling_a_foreach_keeps_the_finished_items() {
    let f = fixture(4096);
    let steps = json!([
        at_rvas(&["0x1010", "0x1020", "0x1030", "0x1040"]),
        read_each(json!("$find.procedures"), json!("$item.rva")),
        {"id": "next", "op": "re_search", "args": search("x")},
    ]);
    let cancel = || decompiles(&f) >= 2;
    let out = f
        .kit
        .call(COMPOSE, &json!({"steps": steps}), f.dir.path(), &cancel);
    assert!(!out.ok && out.is_envelope());
    let out: Value = serde_json::from_str(&out.content).unwrap();
    assert_eq!(out["code"], "StepFailed");
    assert!(out["message"].as_str().unwrap().contains("cancelled"));
    assert_eq!(decompiles(&f), 2);
    let kept = record(&f, &out);
    assert_eq!(kept["steps"][2]["status"], "not_run");
    let items = &kept["steps"][1]["items"];
    assert_eq!(items[0]["output"]["rva"], "0x1010", "{kept}");
    assert_eq!(items[2]["failure"]["code"], "Cancelled");
    assert_eq!(items[3]["status"], "not_run");

    // An engine that gives up because of the cancellation ends the loop too.
    f.fake.calls.lock().unwrap().clear();
    let (ok, out) = compose(
        &f,
        json!([
            at_rvas(&["0x1010", "0xcace", "0x1030"]),
            read_each(json!("$find.procedures"), json!("$item.rva")),
        ]),
    );
    assert!(!ok);
    assert_eq!(decompiles(&f), 2);
    assert_eq!(out["steps"][1]["items"]["not_run"], 1, "{out}");
    assert_eq!(out["result"][0]["result"]["rva"], "0x1010", "{out}");
}

#[test]
fn large_item_results_are_stored_one_by_one_and_can_be_queried() {
    let f = fixture(4096);
    let (ok, out) = compose(
        &f,
        json!([
            found(json!([{"name": "big"}, {"name": "small"}, {"name": "big"}])),
            {"id": "read", "op": "re_decompile", "foreach": "$find.procedures",
                "args": {"path": "game.exe", "function": "$item.name"}},
        ]),
    );
    assert!(ok, "{out}");
    assert!(out.to_string().len() <= query::MAX_INLINE_BYTES, "{out}");
    let kept = record(&f, &out);
    let items = &kept["steps"][1]["items"];
    assert!(items[0].get("output").is_none(), "{kept}");
    assert!(items[1]["output"].is_object());
    assert_eq!(out["steps"][1]["item_handles"]["0"], items[0]["handle"]);
    let whole = |handle: &Value| {
        let handle = handle.as_str().unwrap();
        f.kit.stored_json(&mut f.kit.lock(), handle).unwrap().0
    };
    assert_eq!(
        whole(&items[0]["handle"])["pseudocode"]
            .as_str()
            .unwrap()
            .len(),
        12_000
    );
    // The whole array is stored as well, with every item in full.
    let all = whole(&out["result"]["handle"]);
    assert_eq!(
        all[2]["result"]["pseudocode"].as_str().unwrap().len(),
        12_000
    );

    // Pages of it do not depend on which call reads them.
    let page = json!({"handle": out["result"]["handle"], "path": "[*]",
        "select": ["index", "result.function"], "limit": 2});
    let read = |args: &Value| {
        let out = f
            .kit
            .call("re_evidence_query", args, f.dir.path(), &|| false);
        assert!(out.ok, "{}", out.content);
        out.content
    };
    let first = read(&page);
    assert_eq!(first, read(&page));
    let value: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(value["rows"][1]["index"], 1, "{value}");
    assert!(first.contains("cursor"), "{first}");
    assert_eq!(specs(), specs());
}
