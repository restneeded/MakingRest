//! The graph of a .jmap file. Every file is made here, and none is of a game.

use makingrest_bindb::registry::{Edge, Node};
use makingrest_dump::jmap::{MAX_FILE_BYTES, is_jmap, parse};
use makingrest_dump::registry::Projection;
use serde_json::{Value, json};

const BASE: u64 = 0x1_4000_0000;

fn hex(address: u64) -> String {
    format!("0x{address:x}")
}

fn object(ty: &str, address: u64, outer: Option<&str>, class: &str, more: Value) -> Value {
    let mut out = json!({
        "type": ty, "address": hex(address), "vtable": hex(BASE + 0x4000), "object_flags": "RF_Public | 0x80",
        "outer": outer, "class": class, "children": [], "property_values": {},
    });
    let more = more.as_object().unwrap().clone();
    out.as_object_mut().unwrap().extend(more);
    out
}

fn structure(parent: Option<&str>, size: u32, properties: Value) -> Value {
    json!({
        "super_struct": parent, "properties": properties, "properties_size": size,
        "min_alignment": 8, "script": "",
    })
}

fn join(mut left: Value, right: Value) -> Value {
    let right = right.as_object().unwrap().clone();
    left.as_object_mut().unwrap().extend(right);
    left
}

fn property(name: &str, ty: &str, address: u64, offset: u32, size: u32, more: Value) -> Value {
    let base = json!({
        "address": hex(address), "name": name, "offset": offset, "array_dim": 1, "size": size,
        "type": ty, "flags": "CPF_Edit",
    });
    join(base, more)
}

fn function(address: u64, outer: &str, flags: &str, func: u64, properties: Value) -> Value {
    let more = json!({"function_flags": flags, "func": hex(func)});
    let more = join(structure(None, 8, properties), more);
    object(
        "Function",
        address,
        Some(outer),
        "/Script/CoreUObject.Function",
        more,
    )
}

fn class(address: u64, name_outer: &str, parent: Option<&str>, size: u32, props: Value) -> Value {
    let more = json!({
        "class_flags": "CLASS_Native", "class_cast_flags": "", "class_default_object": null,
        "instance_vtable": null, "interfaces": [],
    });
    let more = join(structure(parent, size, props), more);
    object(
        "Class",
        address,
        Some(name_outer),
        "/Script/CoreUObject.Class",
        more,
    )
}

const PACKAGE: &str = "/Script/Game";
const THING: &str = "/Script/Game.Thing";
const PAWN: &str = "/Script/Game.Pawn";
const FIRE: &str = "/Script/Game.Pawn:Fire";
const SCRIPTED: &str = "/Script/Game.Pawn:Scripted";

/// A package with two classes, a struct, an enum, and functions.
fn file() -> Value {
    let inner = property(
        "Targets",
        "ObjectProperty",
        0x9100,
        0,
        8,
        json!({"property_class": THING}),
    );
    let pawn = class(
        0x1100,
        PACKAGE,
        Some(THING),
        0x40,
        json!([
            property(
                "Targets",
                "ArrayProperty",
                0x9000,
                0x28,
                16,
                json!({"inner": inner})
            ),
            property(
                "bDead",
                "BoolProperty",
                0x9200,
                0x38,
                1,
                json!({
                "field_size": 1, "byte_offset": 0, "byte_mask": 2, "field_mask": 2})
            ),
            property(
                "Mode",
                "ByteProperty",
                0x9300,
                0x39,
                1,
                json!({"enum": "/Script/Game.EMode"})
            ),
        ]),
    );
    let pawn = join(
        pawn,
        json!({
            "instance_vtable": hex(BASE + 0x4000), "children": [FIRE, SCRIPTED],
            "interfaces": [{"class": THING, "pointer_offset": 0, "implemented_by_k2": false}],
            "property_values": {"Health": 1.5, "Bad": null},
        }),
    );
    let parameter = property("Power", "FloatProperty", 0x9400, 0, 4, json!({}));
    json!({
        "metadata": {
            "tool": "UE4SS JMapGenerator (https://github.com/UE4SS-RE/RE-UE4SS)",
            "timestamp": "2026-01-01T00:00:00Z", "source": "Game.exe",
            "engine_version": {"major": 5, "minor": 1}, "build_change_list": "123",
        },
        "image_base_address": hex(BASE),
        "engine_offsets": {"gnatives": hex(BASE + 0x6000), "process_event": hex(BASE + 0x2000)},
        "objects": {
            PACKAGE: object("Package", 0x1000, None, "/Script/CoreUObject.Package", json!({})),
            THING: class(0x1080, PACKAGE, None, 0x28, json!([])),
            PAWN: pawn,
            FIRE: function(0x1200, PAWN, "FUNC_Final | FUNC_Native", BASE + 0x1000, json!([parameter])),
            SCRIPTED: function(0x1280, PAWN, "FUNC_BlueprintEvent", BASE + 0x3000, json!([])),
            "/Script/Game.EMode": object(
                "Enum", 0x1300, Some(PACKAGE), "/Script/CoreUObject.Enum",
                json!({"cpp_type": "EMode", "enum_flags": "", "cpp_form": "EnumClass",
                       "names": [["EMode::A", 0], ["EMode::B", -1]]}),
            ),
            "/Script/Game.Hit": object(
                "ScriptStruct", 0x1380, Some(PACKAGE), "/Script/CoreUObject.ScriptStruct",
                join(structure(None, 16, json!([])), json!({"struct_flags": "STRUCT_Native"})),
            ),
        },
        "vtables": {hex(BASE + 0x4000): [hex(BASE + 0x1100), hex(BASE + 0x1200)]},
    })
}

fn bytes(file: &Value) -> Vec<u8> {
    serde_json::to_vec_pretty(file).unwrap()
}

#[track_caller]
fn graph(file: &Value) -> Projection {
    parse(&bytes(file)).unwrap().graph
}

#[track_caller]
fn node<'a>(graph: &'a Projection, key: &str) -> &'a Node {
    let found = graph.nodes.iter().find(|one| one.key == key);
    found.unwrap_or_else(|| panic!("no {key} in {:#?}", graph.nodes))
}

#[track_caller]
fn has_edge(graph: &Projection, from: &str, kind: &str, to: &str) {
    let is_it = |one: &Edge| one.from == from && one.kind == kind && one.to == to;
    assert!(
        graph.edges.iter().any(is_it),
        "no {from} {kind} {to} in {:#?}",
        graph.edges
    );
}

fn codes(graph: &Projection) -> Vec<&str> {
    graph.diagnostics.iter().map(|d| d.code.as_str()).collect()
}

#[track_caller]
fn refused(bytes: &[u8], code: &str) {
    let failure = parse(bytes).unwrap_err();
    assert_eq!(failure.code, code, "{failure:?}");
}

/// Refuses the file after a change to it.
#[track_caller]
fn refused_with(at: &str, value: Value, code: &str) {
    let mut file = file();
    *file
        .pointer_mut(at)
        .unwrap_or_else(|| panic!("nothing at {at}")) = value;
    refused(&bytes(&file), code);
}

fn pointer(path: &str, field: &str) -> String {
    format!("/objects/{}/{field}", path.replace('/', "~1"))
}

#[test]
fn objects_and_what_they_refer_to_are_in_the_graph() {
    let found = parse(&bytes(&file())).unwrap();
    assert_eq!(found.module.as_deref(), Some("Game.exe"));
    let graph = found.graph;
    let key = |path: &str| of_path(&graph, path).key.clone();
    let (pawn, thing, package) = (&key(PAWN), &key(THING), &key(PACKAGE));
    let fire = &key(FIRE);
    assert_eq!(node(&graph, pawn).class, "class");
    assert_eq!(node(&graph, pawn).name, "Pawn");
    assert_eq!(node(&graph, pawn).properties["size"], 0x40);
    assert_eq!(node(&graph, fire).name, "Fire");
    assert_eq!(node(&graph, &key("/Script/Game.Hit")).class, "struct");
    has_edge(&graph, "jmap", "contains", package);
    has_edge(&graph, package, "contains", pawn);
    has_edge(&graph, pawn, "contains", fire);
    has_edge(&graph, pawn, "inherits", thing);
    has_edge(&graph, pawn, "implements", thing);
    has_edge(&graph, pawn, "has_vtable", "vtable:rva:0x4000");

    let targets = &format!("{pawn}/property:Targets");
    assert_eq!(
        node(&graph, targets).properties["type"],
        format!("ArrayProperty<ObjectProperty<{THING}>>")
    );
    assert_eq!(node(&graph, targets).properties["offset"], 0x28);
    has_edge(&graph, targets, "references", thing);
    let dead = node(&graph, &format!("{pawn}/property:bDead"));
    assert_eq!(dead.properties["byte_mask"], 2);
    let mode = &key("/Script/Game.EMode");
    has_edge(&graph, &format!("{pawn}/property:Mode"), "references", mode);
    let values: Vec<_> = graph
        .nodes
        .iter()
        .filter(|one| one.class == "enum_value")
        .map(|one| (one.name.as_str(), one.properties["value"].clone()))
        .collect();
    assert_eq!(values, [("EMode::A", json!(0)), ("EMode::B", json!(-1))]);
    node(&graph, &format!("{fire}/property:Power"));
    assert!(codes(&graph).contains(&"values_omitted"));
}

#[track_caller]
fn of_path<'a>(graph: &'a Projection, path: &str) -> &'a Node {
    let has_path = |one: &&Node| one.properties.get("path") == Some(&json!(path));
    graph.nodes.iter().find(has_path).unwrap()
}

#[test]
fn a_known_base_gives_rvas_and_roles() {
    let graph = graph(&file());
    for (path, role, rva) in [
        (FIRE, "exec_thunk", 0x1000),
        (SCRIPTED, "script_vm", 0x3000),
    ] {
        let found = &of_path(&graph, path).properties;
        assert_eq!(found["role"], role);
        assert_eq!(found["rva"], rva);
        assert_eq!(found["address_status"], "image_relative");
        assert!(!found.contains_key("address"));
    }
    let event = &node(&graph, "engine:process_event").properties;
    assert_eq!(event["role"], "native_function");
    assert_eq!(event["rva"], 0x2000);
    assert_eq!(node(&graph, "engine:gnatives").properties["role"], "data");
    let vtable = &node(&graph, "vtable:rva:0x4000").properties;
    assert_eq!(vtable["slot_count"], 2);
}

#[test]
fn an_unknown_base_keeps_the_address_and_guesses_no_rva() {
    for base in [None, Some(Value::Null), Some(json!("0x0"))] {
        let mut file = file();
        match base {
            Some(base) => file["image_base_address"] = base,
            None => drop(file.as_object_mut().unwrap().remove("image_base_address")),
        }
        let graph = graph(&file);
        let fire = &of_path(&graph, FIRE).properties;
        assert_eq!(fire["address"], hex(BASE + 0x1000));
        assert_eq!(fire["address_status"], "base_unknown");
        assert!(
            graph
                .nodes
                .iter()
                .all(|n| !n.properties.contains_key("rva"))
        );
        assert_eq!(
            node(&graph, "jmap").properties["image_base_status"],
            "base_unknown"
        );
        assert!(codes(&graph).contains(&"base_unknown"));
    }
}

#[test]
fn addresses_that_are_not_in_the_image_have_no_rva() {
    for (func, status) in [
        (BASE - 1, "outside_image"),
        (BASE, "outside_image"),
        (BASE + 0x8000_0000, "outside_image"),
        (0, "missing"),
    ] {
        let mut file = file();
        file["objects"][FIRE]["func"] = json!(hex(func));
        let graph = graph(&file);
        let fire = &of_path(&graph, FIRE).properties;
        assert_eq!(fire["address_status"], status, "{func:x}");
        assert!(!fire.contains_key("rva"));
        assert_eq!(fire.contains_key("address"), func != 0);
    }
}

#[test]
fn addresses_can_be_decimal() {
    let mut other = file();
    other["image_base_address"] = json!(BASE);
    other["objects"][FIRE]["func"] = json!((BASE + 0x1000).to_string());
    assert_eq!(graph(&other).edges, graph(&file()).edges);
    assert_eq!(of_path(&graph(&other), FIRE).properties["rva"], 0x1000);
}

#[test]
fn what_the_file_does_not_have_is_said_and_has_no_edge() {
    let mut file = file();
    file["objects"][PAWN]["super_struct"] = json!("/Script/Engine.Actor");
    file["objects"].as_object_mut().unwrap().remove(PACKAGE);
    let graph = graph(&file);
    let pawn = of_path(&graph, PAWN);
    assert_eq!(pawn.properties["parent"], "/Script/Engine.Actor");
    assert_eq!(pawn.properties["parent_resolution"], "unresolved");
    assert!(graph.edges.iter().all(|one| one.kind != "inherits"));
    has_edge(&graph, "jmap", "contains", &pawn.key);
    for code in ["unresolved_parent", "unresolved_outer", "unresolved_class"] {
        assert!(codes(&graph).contains(&code), "{code}");
    }
}

#[test]
fn a_cycle_of_bases_has_no_edges() {
    let mut file = file();
    file["objects"][THING]["super_struct"] = json!(PAWN);
    let graph = graph(&file);
    assert!(graph.edges.iter().all(|one| one.kind != "inherits"));
    assert!(codes(&graph).contains(&"cyclic_parent"));
}

#[test]
fn the_same_bytes_give_the_same_graph() {
    let bytes = bytes(&file());
    assert_eq!(parse(&bytes).unwrap(), parse(&bytes).unwrap());
}

#[test]
fn a_file_is_known_by_how_it_begins() {
    // In the order of UE4SS, which is not that of the other files here.
    let file = file();
    let start = format!(
        "{{\n  \"metadata\": {:#},\n  \"image_base_address\": \"0x140000000\",\n  \"engine_offsets\": {{",
        file["metadata"]
    );
    assert!(is_jmap(start.as_bytes()));
    assert!(is_jmap(b" {\"image_base_address\": 1"));
    for other in [
        &b""[..],
        b"{}",
        b"{\"metadata\": {}}",
        b"[]",
        b"{\"classes\": \"image_base_address\"}",
    ] {
        assert!(!is_jmap(other), "{}", String::from_utf8_lossy(other));
    }
}

#[test]
fn damaged_files_are_refused() {
    let good = bytes(&file());
    for end in (0..good.len()).step_by(97) {
        refused(&good[..end], "JmapInvalid");
    }
    refused(b"[]", "JmapInvalid");
    refused(b"\xff{}", "JmapInvalid");
    refused(&[&good[..], b"{}"].concat(), "JmapInvalid");
    for (at, value) in [
        ("/image_base_address".to_string(), json!("0x140000001")),
        ("/image_base_address".into(), json!("140z")),
        ("/image_base_address".into(), json!(-1)),
        ("/objects".into(), json!([])),
        ("/vtables".into(), json!({"0x0": []})),
        ("/vtables".into(), json!({"0x10": ["x"]})),
        ("/engine_offsets/gnatives".into(), json!("0x+1")),
        ("/metadata/source".into(), json!(1)),
        (pointer(FIRE, "func"), json!("0x")),
        (pointer(FIRE, "func"), json!("0x10000000000000000")),
        (pointer(FIRE, "function_flags"), json!("A | | B")),
        (pointer(FIRE, "script"), json!("!")),
        (pointer(PAWN, "properties_size"), json!(-1)),
        (pointer(PAWN, "properties/0/offset"), json!(1.5)),
        (pointer(PAWN, "properties/0/name"), json!("a\u{1}")),
        (pointer(PAWN, "properties/1/byte_mask"), json!(256)),
        (pointer(PAWN, "property_values"), json!([])),
        (pointer("/Script/Game.EMode", "names/0"), json!(["A"])),
    ] {
        refused_with(&at, value, "JmapInvalid");
    }
    refused_with(&pointer(PAWN, "type"), json!("Other"), "JmapUnsupported");
    let at = pointer(PAWN, "properties/0/type");
    refused_with(&at, json!("OtherProperty"), "JmapUnsupported");
}

#[test]
fn contradictions_are_refused() {
    for (at, value) in [
        (pointer(PAWN, "address"), json!("0x1080")),
        (pointer(PAWN, "outer"), json!("/Script/Other")),
        (pointer(PAWN, "super_struct"), json!("/Script/Game.Hit")),
        (pointer(THING, "children"), json!([FIRE])),
        (pointer(PAWN, "properties/1/name"), json!("Targets")),
        (pointer(PAWN, "properties/1/address"), json!("0x9000")),
        (
            pointer("/Script/Game.EMode", "names/1/0"),
            json!("EMode::A"),
        ),
        ("/vtables".into(), json!({"0x10": [], "16": []})),
    ] {
        refused_with(&at, value, "JmapContradictory");
    }
}

#[test]
fn a_name_that_is_there_twice_is_refused_anywhere() {
    let text = String::from_utf8(bytes(&file())).unwrap();
    for (from, to) in [
        ("\"vtables\":", "\"vtables\": {}, \"vtables\":"),
        // The same name, written in another way.
        ("\"vtables\":", "\"vtable\\u0073\": {}, \"vtables\":"),
        ("\"func\":", "\"func\": \"0x1\", \"func\":"),
        // In what the graph does not have.
        ("\"Health\":", "\"Health\": 1, \"Health\":"),
    ] {
        let twice = text.replacen(from, to, 1);
        assert_ne!(twice, text);
        refused(twice.as_bytes(), "JmapContradictory");
    }
}

#[test]
fn files_over_a_limit_are_refused() {
    refused(&vec![b' '; MAX_FILE_BYTES + 1], "JmapTooLarge");
    let deep = format!("{}1{}", "[".repeat(70), "]".repeat(70));
    let deep: Value = serde_json::from_str(&deep).unwrap();
    let at = pointer(PAWN, "property_values/Health");
    refused_with(&at, deep, "JmapTooLarge");
    let long = json!("a".repeat(4 * 1024 * 1024 + 1));
    refused_with(&at, long, "JmapTooLarge");
    let at = pointer(PAWN, "properties/0/name");
    refused_with(&at, json!("a".repeat(1025)), "JmapTooLarge");
    let many = format!("{{\"objects\": [{}0]}}", "0,".repeat(4_000_000));
    refused(many.as_bytes(), "JmapTooLarge");
    // Deeper than the JSON reader itself goes.
    let text = format!("{{\"a\": {}", "[".repeat(100_000));
    refused(text.as_bytes(), "JmapTooLarge");
}
