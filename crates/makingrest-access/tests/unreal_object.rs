//! Objects of a synthetic Unreal target, by an explicit layout.

#[path = "support/unreal_memory.rs"]
mod unreal_memory;

use makingrest_access::{
    UnrealLayout, UnrealPage, UnrealSessionLayout, inspect_unreal_object, unreal_refs,
};
use makingrest_wbcore::WbResult;
use serde_json::{Value, json};
use unreal_memory::*;

fn page(offset: usize, limit: usize) -> UnrealPage {
    UnrealPage::new(offset, limit).unwrap()
}

fn parsed(layout: &Value) -> UnrealLayout {
    UnrealLayout::parse(&layout.to_string()).unwrap()
}

fn inspect(memory: &UnrealMemory, object: u64, page: UnrealPage) -> WbResult<Value> {
    let layout = parsed(&layout("game.exe", 0x100));
    let report = inspect_unreal_object(memory, &layout, object, page)?;
    Ok(serde_json::to_value(report).unwrap())
}

fn refs(memory: &UnrealMemory, object: u64, page: UnrealPage) -> WbResult<Value> {
    let layout = parsed(&layout("game.exe", 0x100));
    let report = unreal_refs(memory, &layout, object, page)?;
    Ok(serde_json::to_value(report).unwrap())
}

fn hex(address: u64) -> Value {
    json!(format!("0x{address:x}"))
}

fn property<'v>(report: &'v Value, name: &str) -> &'v Value {
    let properties = report["properties"].as_array().unwrap();
    let found = properties.iter().find(|property| property["name"] == name);
    &found.unwrap()["value"]
}

/// The source, label and target of each edge, sorted.
fn edges(list: &Value) -> Vec<(String, String, String)> {
    let name = |end: &Value| {
        let name = end.get("static_root").unwrap_or(&end["name"]);
        name.as_str().unwrap_or("?").to_string()
    };
    let edges = list["edges"].as_array().unwrap().iter();
    let mut edges: Vec<_> = edges
        .map(|edge| {
            let label = edge["label"].as_str().unwrap().to_string();
            (name(&edge["source"]), label, name(&edge["target"]))
        })
        .collect();
    edges.sort();
    edges
}

fn named(edges: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
    let edges = edges.iter();
    edges
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect()
}

#[test]
fn an_object_has_its_typed_properties_and_nested_containers() {
    let (memory, game, _) = mounted();
    let report = inspect(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(report["address"], hex(game.hero));
    assert_eq!(report["name"], "Hero");
    assert_eq!(report["class"]["name"], "Actor");
    assert_eq!(report["class"]["address"], hex(game.actor_class));
    assert_eq!(report["outer"]["name"], "Main");
    assert_eq!(report["outer"]["class"]["name"], "Level");
    assert_eq!(report["complete"], true, "{report:#}");
    let index = memory.objects.iter().position(|at| *at == game.hero);
    assert_eq!(report["index"], json!(index));

    assert_eq!(
        property(&report, "Health"),
        &json!({"kind": "int", "value": -5})
    );
    assert_eq!(
        property(&report, "Speed"),
        &json!({"kind": "float", "value": 1.5})
    );
    assert_eq!(
        property(&report, "Tag"),
        &json!({"kind": "name", "value": "player"})
    );
    // A name in UTF-16.
    assert_eq!(property(&report, "Target")["target"]["name"], "Rivalin ä");

    let squads = property(&report, "Squads");
    assert_eq!(
        (&squads["container"], &squads["count"]),
        (&json!("map"), &json!(3))
    );
    assert_eq!(squads["free_slots"], 1);
    let slots = squads["elements"].as_array().unwrap();
    assert_eq!(slots.len(), 2);
    assert_eq!(
        (&slots[1]["ordinal"], &slots[1]["key"]["value"]),
        (&json!(2), &json!(9))
    );
    assert_eq!(slots[1]["value"]["count"], 0);
    let members = &slots[0]["value"]["elements"];
    assert_eq!(members[0]["value"]["target"]["address"], hex(game.rival));
    assert_eq!(members[1]["ordinal"], 1);
    assert_eq!(members[1]["value"]["target"]["address"], hex(game.hero));

    let friends = property(&report, "Friends");
    assert_eq!(friends["elements"].as_array().unwrap().len(), 1);
    assert_eq!(friends["elements"][0]["ordinal"], 1);
    assert_eq!(
        friends["elements"][0]["value"]["target"]["name"],
        "Rivalin ä"
    );
}

#[test]
fn references_go_through_containers_and_cycles_up_to_the_world() {
    let (memory, game, _) = mounted();
    let report = refs(&memory, game.hero, page(0, 64)).unwrap();
    let rival = "Rivalin ä";
    let outgoing = [
        ("Hero", "Friends[1]", rival),
        ("Hero", "Squads[0].value[0]", rival),
        ("Hero", "Squads[0].value[1]", "Hero"),
        ("Hero", "Target", rival),
        ("Hero", "class", "Actor"),
        ("Hero", "outer", "Main"),
    ];
    assert_eq!(edges(&report["outgoing"]), named(&outgoing));
    let incoming = [
        ("Hero", "Squads[0].value[1]", "Hero"),
        ("Main", "Actors[0]", "Hero"),
        (rival, "Target", "Hero"),
    ];
    assert_eq!(edges(&report["incoming"]), named(&incoming));
    assert_eq!(report["complete"], true, "{report:#}");
    assert_eq!(report["objects_scanned"], memory.objects.len());

    let ancestry = &report["ancestry"];
    assert_eq!(ancestry["outers"][0]["name"], "Main");
    assert_eq!(ancestry["outers"][1]["name"], "Arena");
    assert_eq!(ancestry["end"], "root");
    assert_eq!(ancestry["world"]["address"], hex(game.world));

    let edge = report["outgoing"]["edges"].as_array().unwrap().iter();
    let edge = edge.clone().find(|e| e["label"] == "Squads[0].value[0]");
    assert_eq!(
        edge.unwrap()["path"],
        json!([
            {"property": "Squads"},
            {"container": "map", "ordinal": 0, "side": "value"},
            {"container": "array", "ordinal": 0},
        ])
    );
}

#[test]
fn a_static_root_refers_to_the_world() {
    let (memory, game, _) = mounted();
    let report = refs(&memory, game.world, page(0, 64)).unwrap();
    let incoming = [("GWorld", "GWorld", "Arena"), ("Main", "outer", "Arena")];
    assert_eq!(edges(&report["incoming"]), named(&incoming));
    let first = &report["incoming"]["edges"][0];
    assert_eq!(first["kind"], "static_root");
    assert_eq!(first["slot"], hex(memory.statics_at + 0x60));
    assert_eq!(report["ancestry"]["world"]["name"], "Arena");

    // Edges have pages too, which go on after the static roots.
    let second = refs(&memory, game.world, page(1, 1)).unwrap();
    assert_eq!(edges(&second["incoming"]), named(&incoming[1..]));
    assert_eq!(second["incoming"]["next_offset"], Value::Null);
    let first = refs(&memory, game.world, page(0, 1)).unwrap();
    assert_eq!(first["incoming"]["next_offset"], 1);
}

#[test]
fn outers_in_a_circle_end() {
    let (mut memory, game, _) = mounted();
    memory.set_outer(game.world, game.level);
    let report = refs(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(report["ancestry"]["end"], "cycle");
    assert_eq!(report["ancestry"]["outers"].as_array().unwrap().len(), 2);
}

#[test]
fn a_large_array_has_pages_and_is_searched_in_few_requests() {
    let (mut memory, game, _) = mounted();
    let mut pointers = vec![game.rival; 3000];
    pointers[2999] = game.hero;
    let data = memory.array_of(game.level + VALUES, &pointers);

    let report = inspect(&memory, game.level, page(2990, 1024)).unwrap();
    let actors = property(&report, "Actors");
    assert_eq!(
        (&actors["offset"], &actors["next_offset"]),
        (&json!(2990), &Value::Null)
    );
    assert_eq!(actors["elements"].as_array().unwrap().len(), 10);
    assert_eq!(actors["elements"][9]["ordinal"], 2999);
    assert_eq!(actors["elements"][9]["address"], hex(data + 2999 * 8));
    assert_eq!(report["complete"], false);
    let report = inspect(&memory, game.level, page(0, 1024)).unwrap();
    assert_eq!(property(&report, "Actors")["next_offset"], 1024);

    memory.requests.borrow_mut().clear();
    let report = refs(&memory, game.hero, page(0, 64)).unwrap();
    assert!(edges(&report["incoming"]).contains(&named(&[("Main", "Actors[2999]", "Hero")])[0]));
    let requests = memory.requests.borrow().len();
    assert!(requests < 100, "{requests} requests");

    // An unreadable page of the block is a gap, and nothing else is lost.
    memory.hole.set(Some((data + 0x1000, data + 0x2000)));
    let report = refs(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(report["complete"], false);
    assert_eq!(report["gaps"][0]["label"], "Actors");
    assert_eq!(report["gap_count"], 1);
    assert_eq!(report["incoming"]["total"], 2);
}

#[test]
fn a_block_of_huge_elements_is_cut_by_its_bytes() {
    let (mut memory, game, _) = mounted();
    let inner = memory.property("", "ObjectProperty", 0);
    let huge = memory.container("Huge", "ArrayProperty", VALUES, 0x1_0000, &[inner]);
    let class = memory.class("Huge", &[huge]);
    let object = memory.object("Huge", class, 0);
    memory.pointer(object + VALUES, game.hero);
    memory.int(object + VALUES + 8, 1 << 24);
    memory.finish(game.world);
    let report = refs(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(report["truncated"], true);
    assert!(report["elements_scanned"].as_u64().unwrap() < 1000);
}

#[test]
fn a_wrong_layout_is_refused_before_anything_is_read() {
    let good = layout("game.exe", 0x100);
    for (pointer, value) in [
        ("/schema", json!(2)),
        ("/module", json!("")),
        ("/object_array/rva", json!(0)),
        ("/object_array/rva", json!("0x104")),
        ("/object_array/stride", json!(0)),
        ("/object_array/item_object", json!(0x18)),
        ("/object_array/max_objects", json!(1u64 << 40)),
        ("/object_array/max_objects", json!("many")),
        ("/object/outer", json!(0x10)),
        ("/object/class", json!(0x11)),
        ("/object/class", json!(-8)),
        ("/class/properties", json!(0x10)),
        ("/property/next", json!("0xffffffffffffffff")),
        ("/property/inner", json!(0x38)),
        ("/container/count", json!(4)),
        ("/name/encoding", json!("name_pool")),
        ("/name/max_length", json!(0)),
        ("/static_roots/0/rva", json!(3)),
        ("/static_roots/0/name", json!("")),
    ] {
        let mut wrong = good.clone();
        *wrong.pointer_mut(pointer).unwrap() = value.clone();
        let error = UnrealLayout::parse(&wrong.to_string()).unwrap_err();
        assert_eq!(error.code, "UnrealLayoutInvalid", "{pointer} = {value}");
    }
    let mut unknown = good.clone();
    unknown["object"]["key"] = json!(1);
    assert!(UnrealLayout::parse(&unknown.to_string()).is_err());
    assert!(UnrealLayout::parse("{").is_err());

    // An RVA outside the module is only known with the target, but before a read.
    let (memory, game, _) = mounted();
    let outside = parsed(&layout("game.exe", 0x1000));
    let error = inspect_unreal_object(&memory, &outside, game.hero, page(0, 1)).unwrap_err();
    assert_eq!(error.code, "UnrealLayoutMismatch");
    let other = parsed(&layout("other.exe", 0x100));
    assert!(unreal_refs(&memory, &other, game.hero, page(0, 1)).is_err());
    assert!(memory.requests.borrow().is_empty());
}

#[test]
fn a_session_layout_is_only_for_its_build_and_session() {
    let (memory, game, inner) = mounted();
    let build = "ab".repeat(32);
    let envelope = |session: &str| json!({"schema": 2, "binary_sha256": build, "runtime_session": session, "layout": inner});
    let code = |text: &str, build: &str, session: &str| {
        let error = UnrealSessionLayout::parse(text, build, session).unwrap_err();
        error.code.to_string()
    };
    const BUILD: &str = "UnrealLayoutBuildMismatch";
    const SESSION: &str = "UnrealLayoutSessionMismatch";

    // The same layout in two sessions, where each file is only good for its own.
    let (one, two) = (envelope("one").to_string(), envelope("two").to_string());
    assert_eq!(code(&one, &build, "two"), SESSION);
    assert_eq!(code(&two, &build, "one"), SESSION);
    assert_eq!(code(&one, &build, "One"), SESSION);
    assert_eq!(code(&one, &build, " "), SESSION);
    assert_eq!(code(&one, &"cd".repeat(32), "one"), BUILD);
    assert_eq!(code(&one, &build.to_uppercase(), "one"), BUILD);
    assert_eq!(code(&one, "", "one"), BUILD);

    for (key, expected) in [("binary_sha256", BUILD), ("runtime_session", SESSION)] {
        let mut wrong = envelope("one");
        for value in [json!(null), json!(1), json!(["one", build]), json!("")] {
            wrong[key] = value;
            assert_eq!(code(&wrong.to_string(), &build, "one"), expected);
        }
        wrong.as_object_mut().unwrap().remove(key);
        assert_eq!(code(&wrong.to_string(), &build, "one"), expected);
        // Twice is ambiguous, even with the same value.
        let twice = format!("{{\"{key}\": {}, {}", envelope("one")[key], &one[1..]);
        assert_eq!(code(&twice, &build, "one"), expected);
        // The pins are checked before the layout.
        wrong["layout"] = json!({});
        assert_eq!(code(&wrong.to_string(), &build, "one"), expected);
    }

    for (pointer, value) in [
        ("/schema", json!(1)),
        ("/schema", json!(3)),
        ("/layout/schema", json!(2)),
        ("/layout/object/outer", json!(0x10)),
        ("/layout", envelope("one")),
    ] {
        let mut wrong = envelope("one");
        *wrong.pointer_mut(pointer).unwrap() = value;
        assert_eq!(
            code(&wrong.to_string(), &build, "one"),
            "UnrealLayoutInvalid"
        );
    }
    let mut unknown = envelope("one");
    unknown["key"] = json!(1);
    assert_eq!(
        code(&unknown.to_string(), &build, "one"),
        "UnrealLayoutInvalid"
    );
    assert_eq!(code("[]", &build, "one"), "UnrealLayoutInvalid");

    // Neither file is taken for the other.
    assert_eq!(code(&inner.to_string(), &build, "one"), BUILD);
    let error = UnrealLayout::parse(&one).unwrap_err();
    assert_eq!(error.code, "UnrealLayoutInvalid");
    assert!(memory.requests.borrow().is_empty());

    let report = |layout: &UnrealLayout| {
        let report = inspect_unreal_object(&memory, layout, game.hero, page(0, 64)).unwrap();
        serde_json::to_value(report).unwrap()
    };
    let plain = report(&parsed(&inner));
    assert_eq!(plain["name"], "Hero");
    for (text, session) in [(&one, "one"), (&two, "two")] {
        let layout = UnrealSessionLayout::parse(text, &build, session).unwrap();
        assert_eq!(report(&layout), plain);
    }
}

#[test]
fn a_minidump_is_unsupported_and_not_read() {
    let (mut memory, game, _) = mounted();
    memory.kind = "minidump";
    for result in [
        inspect(&memory, game.hero, page(0, 1)),
        refs(&memory, game.hero, page(0, 1)),
    ] {
        assert_eq!(result.unwrap_err().code, "UnrealMinidumpUnsupported");
    }
    assert!(memory.requests.borrow().is_empty());
}

#[test]
fn bad_data_is_an_error_where_it_is() {
    // More objects than the layout allows: only the head of the array is read.
    let (mut memory, game, _) = mounted();
    memory.int(memory.statics_at + 0x28, 5000);
    let error = refs(&memory, game.hero, page(0, 1)).unwrap_err();
    assert_eq!(error.code, "UnrealLayoutMismatch");
    assert_eq!(memory.requests.borrow().len(), 1);

    let (mut memory, game, _) = mounted();
    memory.int(game.hero + SQUADS + 8, -1);
    let report = inspect(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(property(&report, "Squads")["kind"], "unreadable");
    assert_eq!(property(&report, "Health")["value"], -5);
    assert_eq!(report["complete"], false);

    // A class whose properties go round.
    let (mut memory, game, _) = mounted();
    let first = memory.property("First", "IntProperty", HEALTH);
    memory.pointer(first, first);
    memory.pointer(game.actor_class + 0x60, first);
    let report = inspect(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(report["properties"].as_array().unwrap().len(), 1);
    assert_eq!(report["properties_error"]["code"], "UnrealDataInvalid");

    // A type that is not read.
    let (mut memory, game, _) = mounted();
    let odd = memory.property("Odd", "StructProperty", HEALTH);
    memory.pointer(game.actor_class + 0x60, odd);
    let report = inspect(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(property(&report, "Odd")["kind"], "unsupported");
    let report = refs(&memory, game.hero, page(0, 64)).unwrap();
    assert_eq!(report["gaps"][0]["label"], "Odd");

    let (memory, game, _) = mounted();
    let error = inspect(&memory, game.hero + 8, page(0, 64)).unwrap_err();
    assert_eq!(error.code, "UnrealObjectNotFound");
}

#[test]
fn an_object_that_is_replaced_meanwhile_is_no_result() {
    let (memory, game, _) = mounted();
    inspect(&memory, game.hero, page(0, 64)).unwrap();
    let requests = memory.requests.take().len();
    memory
        .change
        .set(Some((requests - 1, game.hero + 0x18, game.world)));
    let error = inspect(&memory, game.hero, page(0, 64)).unwrap_err();
    assert_eq!(error.code, "UnrealObjectChanged");
}
