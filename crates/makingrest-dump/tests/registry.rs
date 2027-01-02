//! The graph of an engine model, as the artifact registry takes it.

use makingrest_bindb::BinaryDb;
use makingrest_bindb::registry::*;
use makingrest_dump::registry::{MAX_LISTED, Projection, adapter, project};
use makingrest_dump::{EngineModel, import_file, import_json};
use serde_json::{Value, json};
use std::path::Path;

const FIXTURES: [&str; 3] = ["zircon-mini.json", "il2cpp-dump.cs", "Engine_classes.hpp"];

fn fixture(name: &str) -> EngineModel {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/dumps");
    import_file(&root.join(name)).unwrap()
}

fn graph_of(value: Value) -> Projection {
    project(&import_json(&value.to_string()).unwrap()).unwrap()
}

fn node<'a>(graph: &'a Projection, key: &str) -> &'a Node {
    let found = graph.nodes.iter().find(|node| node.key == key);
    found.unwrap_or_else(|| {
        let keys: Vec<_> = graph.nodes.iter().map(|node| &node.key).collect();
        panic!("no node {key} in {keys:#?}")
    })
}

fn properties(graph: &Projection, key: &str) -> Value {
    json!(node(graph, key).properties)
}

/// From, to, and ordinal.
fn edges<'a>(graph: &'a Projection, kind: &str) -> Vec<(&'a str, &'a str, u32)> {
    let edges = graph.edges.iter().filter(|edge| edge.kind == kind);
    edges
        .map(|e| (e.from.as_str(), e.to.as_str(), e.ordinal))
        .collect()
}

fn subjects<'a>(graph: &'a Projection, code: &str) -> Vec<Option<&'a str>> {
    let found = graph.diagnostics.iter().filter(|d| d.code == code);
    found.map(|d| d.subject.as_deref()).collect()
}

fn import(graph: Projection) -> ArtifactImport {
    ArtifactImport {
        identity: ArtifactIdentity {
            kind: "engine_dump".into(),
            game: "example-game".into(),
            build: Some("1".into()),
            ..ArtifactIdentity::default()
        },
        source: ArtifactSource {
            tool: "dumper".into(),
            version: "1".into(),
            sha256: "a".repeat(64),
            name: "dump".into(),
            ..ArtifactSource::default()
        },
        adapter: adapter(),
        context: ImportContext::default(),
        dependencies: vec![],
        nodes: graph.nodes,
        edges: graph.edges,
        diagnostics: graph.diagnostics,
        validations: vec![Validation {
            check: Check::GeneratedLayout,
            outcome: Outcome::Passed,
            tool: "dumper".into(),
            tool_version: "1".into(),
            binary_sha256: None,
            evidence_sha256: None,
            detail: None,
            run_id: None,
            session_id: None,
            at: 0,
        }],
    }
}

#[test]
fn every_fixture_gives_the_same_graph_each_time_and_the_registry_takes_it() {
    for name in FIXTURES {
        let first = project(&fixture(name)).unwrap();
        let second = project(&fixture(name)).unwrap();
        // The order as well, not only what the registry sorts.
        assert_eq!(first, second, "{name}");

        // Each node but the model is in exactly one other.
        let contains = edges(&first, "contains");
        assert_eq!(contains.len(), first.nodes.len() - 1, "{name}");

        let mut db = BinaryDb::open_in_memory().unwrap();
        let stored = db.registry_import(&import(first)).unwrap();
        assert!(stored.created, "{name}");
        let again = db.registry_import(&import(second)).unwrap();
        assert!(!again.created, "{name}");
        assert_eq!(again.graph_id, stored.graph_id, "{name}");
    }
}

#[test]
fn a_zircon_dump_keeps_layouts_bases_and_enums() {
    let graph = project(&fixture("zircon-mini.json")).unwrap();
    assert_eq!(
        properties(&graph, "model"),
        json!({ "engine": "unreal", "source": "zircon@0.10.0" })
    );
    assert_eq!(node(&graph, "type:Player").class, "class");
    assert_eq!(node(&graph, "type:Player").name, "Player");
    assert_eq!(
        properties(&graph, "type:Player"),
        json!({ "size": 96, "parent": "Entity", "parent_resolution": "exact" })
    );
    assert_eq!(
        edges(&graph, "inherits"),
        [("type:Player", "type:Entity", 0)]
    );
    assert_eq!(node(&graph, "type:Player/field:health").class, "field");
    assert_eq!(
        properties(&graph, "type:Player/field:health"),
        json!({ "type": "f32", "offset": 16, "size": 4, "confidence": "medium" })
    );
    // The dump gives no size for text.
    assert_eq!(
        properties(&graph, "type:Player/field:name"),
        json!({ "type": "wstr", "offset": 48, "confidence": "medium" })
    );
    assert_eq!(node(&graph, "enum:ETeam").class, "enum");
    assert_eq!(
        properties(&graph, "enum:ETeam/value:Red"),
        json!({ "value": 1 })
    );
    assert!(edges(&graph, "contains").contains(&("enum:ETeam", "enum:ETeam/value:Red", 1)));
    assert!(graph.diagnostics.is_empty(), "{:?}", graph.diagnostics);
}

#[test]
fn an_il2cpp_dump_keeps_methods_metadata_and_what_was_left_out() {
    let graph = project(&fixture("il2cpp-dump.cs")).unwrap();
    let damage = "type:Player/method:public void TakeDamage(float amount)";
    assert_eq!(node(&graph, damage).class, "method");
    assert_eq!(node(&graph, damage).name, "TakeDamage");
    assert_eq!(
        properties(&graph, damage),
        json!({ "rva": 0x1A2B30, "signature": "public void TakeDamage(float amount)" })
    );
    assert_eq!(
        properties(
            &graph,
            "type:Pool<TKey, TValue>/method:public TValue Rent(TKey key)"
        ),
        json!({ "signature": "public TValue Rent(TKey key)", "instance_rvas": [0x3C1200] })
    );

    // A generic class has no offsets, so the 0 in the dump is not one.
    let items = properties(&graph, "type:Pool<TKey, TValue>/field:items");
    assert_eq!(items["confidence"], "low");
    assert_ne!(items.get("offset"), Some(&json!(0)));
    let instance = properties(&graph, "type:Player/field:instance");
    assert_eq!(instance["static"], true);
    assert_eq!(instance["offset"], 0);

    // The adapter tells these apart.
    assert_eq!(node(&graph, "type:UI.Slot").class, "struct");
    assert_eq!(node(&graph, "type:Audio.Slot").class, "class");
    assert_eq!(
        properties(&graph, "type:Audio.Slot"),
        json!({
            "display": "Slot",
            "namespace": "Audio",
            "assembly": "Assembly-CSharp.dll",
            "index": 1030,
        })
    );
    assert!(subjects(&graph, "duplicate_type").is_empty());
    assert_eq!(properties(&graph, "enum:Player.State")["underlying"], "int");

    assert_eq!(properties(&graph, "type:Player")["parent"], "MonoBehaviour");
    assert_eq!(
        properties(&graph, "type:Player")["parent_resolution"],
        "unresolved"
    );
    assert!(edges(&graph, "inherits").is_empty());
    assert_eq!(
        subjects(&graph, "unresolved_parent"),
        [Some("type:Player"), Some("type:Pool<TKey, TValue>")]
    );
    assert_eq!(
        subjects(&graph, "discarded"),
        [Some("thread_static_fields")]
    );
    assert_eq!(
        properties(&graph, "model")["discarded"],
        json!({ "thread_static_fields": 1 })
    );
}

#[test]
fn a_cpp_sdk_keeps_bits_methods_and_a_base_it_does_not_have() {
    let graph = project(&fixture("Engine_classes.hpp")).unwrap();
    assert_eq!(
        edges(&graph, "inherits"),
        [("type:APawn", "type:AActor", 0)]
    );
    assert_eq!(subjects(&graph, "unresolved_parent"), [Some("type:AActor")]);
    let hidden = properties(&graph, "type:AActor/field:bHidden");
    assert_eq!(hidden["offset"], 0x58);
    assert_eq!(hidden["bit"], 6);
    let methods = graph.nodes.iter().filter(|node| node.class == "method");
    assert!(
        methods
            .map(|m| m.name.as_str())
            .any(|name| name == "K2_DestroyActor"),
        "{:?}",
        graph.nodes
    );
}

#[test]
fn repeated_names_are_all_kept_and_reported() {
    let graph = graph_of(json!({
        "classes": [
            { "name": "Slot", "size": 8, "fields": [
                { "name": "pad", "offset": 0, "ty": "u32" },
                { "name": "pad", "offset": 4, "ty": "u32" },
                { "name": "pad#2", "offset": 6, "ty": "u8" },
            ] },
            { "name": "Slot", "size": 16 },
            // Looks like a key that was made for another.
            { "name": "Slot#2", "size": 24 },
            { "name": "Slot/field:pad", "size": 32 },
        ],
        "enums": [
            { "name": "Slot", "values": [["A", 0], ["A", 1]] },
        ],
    }));
    for (key, size) in [
        ("type:Slot", 8),
        ("type:Slot#2", 16),
        ("type:Slot%232", 24),
        ("type:Slot%2Ffield:pad", 32),
    ] {
        assert_eq!(properties(&graph, key)["size"], size, "{key}");
    }
    assert_eq!(properties(&graph, "type:Slot#2")["occurrence"], 2);
    assert_eq!(properties(&graph, "type:Slot/field:pad")["offset"], 0);
    assert_eq!(properties(&graph, "type:Slot/field:pad#2")["offset"], 4);
    assert_eq!(properties(&graph, "type:Slot/field:pad%232")["offset"], 6);
    assert_eq!(properties(&graph, "enum:Slot/value:A#2")["value"], 1);
    assert_eq!(subjects(&graph, "duplicate_type"), [Some("type:Slot")]);
    assert_eq!(
        subjects(&graph, "duplicate_field"),
        [Some("type:Slot/field:pad")]
    );
    assert_eq!(
        subjects(&graph, "duplicate_enum_value"),
        [Some("enum:Slot/value:A")]
    );
}

#[test]
fn overloads_go_by_signature_whatever_their_order() {
    let method =
        |signature: &str, rva: u64| json!({ "name": "Hit", "signature": signature, "rva": rva });
    let (one, two) = (method("void Hit()", 1), method("void Hit(int)", 2));
    for methods in [json!([one, two]), json!([two, one])] {
        let graph = graph_of(json!({ "classes": [{ "name": "A", "methods": methods }] }));
        assert_eq!(properties(&graph, "type:A/method:void Hit()")["rva"], 1);
        assert_eq!(properties(&graph, "type:A/method:void Hit(int)")["rva"], 2);
        assert_eq!(subjects(&graph, "overloaded_method"), [Some("type:A")]);
        assert!(subjects(&graph, "duplicate_method").is_empty());
    }
    let graph = graph_of(json!({ "classes": [{ "name": "A", "methods": [one, one] }] }));
    node(&graph, "type:A/method:void Hit()#2");
    assert!(subjects(&graph, "overloaded_method").is_empty());
    assert_eq!(
        subjects(&graph, "duplicate_method"),
        [Some("type:A/method:void Hit()")]
    );
}

#[test]
fn an_ambiguous_base_is_reported_and_not_guessed() {
    let graph = graph_of(json!({ "classes": [
        { "name": "Base" },
        { "name": "Base" },
        { "name": "UI.Item" },
        { "name": "Audio.Item" },
        { "name": "Game.Only" },
        { "name": "ByName", "parent": "Base" },
        { "name": "ByEnd", "parent": "Item" },
        { "name": "UI.Button", "parent": "Item" },
        { "name": "Likely", "parent": "Only" },
        { "name": "Lost", "parent": "Nowhere" },
        { "name": "Self", "parent": "Self" },
    ] }));
    assert_eq!(
        edges(&graph, "inherits"),
        [
            ("type:UI.Button", "type:UI.Item", 0),
            ("type:Likely", "type:Game.Only", 0),
        ]
    );
    assert_eq!(
        properties(&graph, "type:ByName"),
        json!({ "parent": "Base", "parent_resolution": "ambiguous", "parent_candidates": 2 })
    );
    assert_eq!(
        subjects(&graph, "ambiguous_parent"),
        [Some("type:ByName"), Some("type:ByEnd")]
    );
    assert_eq!(subjects(&graph, "inferred_parent"), [Some("type:Likely")]);
    assert_eq!(
        subjects(&graph, "unresolved_parent"),
        [Some("type:Lost"), Some("type:Self")]
    );
}

#[test]
fn an_il2cpp_base_the_adapter_could_not_settle_stays_ambiguous() {
    // The one without a namespace keeps the short name, which the dump uses for both.
    let text = "
// Namespace:
public class Base // TypeDefIndex: 1
{
	public int a; // 0x10
}

// Namespace: UI
public class Base // TypeDefIndex: 2
{
	public int b; // 0x10
}

// Namespace: UI
public class Button : Base // TypeDefIndex: 3
{
	public int c; // 0x14
}

// Namespace: Other
public class Thing : UI.Base // TypeDefIndex: 4
{
	public int d; // 0x14
}

// Namespace:
public class Root : Base // TypeDefIndex: 5
{
	public int e; // 0x14
}
";
    let graph = project(&makingrest_dump::adapters::il2cpp::parse(text).unwrap()).unwrap();
    assert!(edges(&graph, "inherits").contains(&("type:Button", "type:UI.Base", 0)));
    assert_eq!(subjects(&graph, "inferred_parent"), [Some("type:Button")]);
    assert_eq!(subjects(&graph, "ambiguous_parent"), [Some("type:Root")]);
}

#[test]
fn interfaces_are_linked_where_one_type_can_be_meant() {
    let graph = graph_of(json!({
        "classes": [
            { "name": "IHit" },
            { "name": "IPool<T>" },
            { "name": "Player" },
            { "name": "Twin" },
            { "name": "Twin" },
        ],
        "interfaces": {
            "Player": ["IDisposable", "IHit", "IPool<int>"],
            "Twin": ["IHit"],
            "Gone": ["IHit"],
        },
    }));
    assert_eq!(
        edges(&graph, "implements"),
        [
            ("type:Player", "type:IHit", 1),
            ("type:Player", "type:IPool<T>", 2),
        ]
    );
    assert_eq!(
        properties(&graph, "type:Player")["interfaces"],
        json!([
            { "name": "IDisposable", "resolution": "unresolved" },
            { "name": "IHit", "resolution": "exact" },
            { "name": "IPool<int>", "resolution": "exact" },
        ])
    );
    assert_eq!(
        subjects(&graph, "unresolved_interface"),
        [Some("type:Player")]
    );
    assert_eq!(
        subjects(&graph, "ambiguous_interface_owner"),
        [Some("type:Twin")]
    );
    assert_eq!(
        subjects(&graph, "unknown_interface_owner"),
        [Some("type:Gone")]
    );
}

#[test]
fn many_diagnostics_are_counted_and_every_type_still_says_it() {
    let classes: Vec<_> = (0..1000)
        .map(|n| json!({ "name": format!("C{n}"), "parent": "Nowhere" }))
        .collect();
    let graph = graph_of(json!({ "classes": classes }));
    assert_eq!(graph.diagnostics.len(), MAX_LISTED + 1);
    let last = graph.diagnostics.last().unwrap();
    assert_eq!(last.subject, None);
    assert!(last.message.starts_with("1000 in all"), "{}", last.message);
    let unresolved = graph
        .nodes
        .iter()
        .filter(|node| node.properties.get("parent_resolution") == Some(&json!("unresolved")));
    assert_eq!(unresolved.count(), 1000);
}

#[test]
fn what_does_not_fit_into_the_registry_fails() {
    let refused = |value: Value| {
        let model = import_json(&value.to_string()).unwrap();
        let failure = project(&model).unwrap_err();
        assert_eq!(failure.code, "RegistryArtifactInvalid");
        failure.message
    };
    let long = "x".repeat(MAX_TEXT_BYTES + 1);
    refused(json!({ "classes": [{ "name": long }] }));
    refused(json!({ "classes": [{ "name": "A", "fields": [
        { "name": "f", "offset": 0, "ty": long },
    ] }] }));
    let names: Vec<_> = (0..MAX_PROPERTY_BYTES / 16)
        .map(|n| format!("IInterface{n}"))
        .collect();
    refused(json!({ "classes": [{ "name": "A" }], "interfaces": { "A": names } }));

    let mut model = fixture("zircon-mini.json");
    model.enums[0].values = vec![("V".into(), 0); MAX_NODES];
    let failure = project(&model).unwrap_err();
    assert_eq!(failure.code, "RegistryArtifactInvalid");
    assert!(failure.message.contains("250000"), "{}", failure.message);

    // A large enum is no problem, as its values are nodes.
    model.enums[0].values = (0..5000).map(|n| (format!("Value{n}"), n)).collect();
    project(&model).unwrap();
}
