//! The graph of a schemas.json of DumpSource2. Every file is made here, and none is of a game.

use makingrest_bindb::registry::{self, Node};
use makingrest_dump::registry::Projection;
use makingrest_dump::source2::{MAX_DEPTH, MAX_FILE_BYTES, is_source2, parse};
use serde_json::{Value, json};

const GENERATOR: &str = "https://github.com/ValveResourceFormat/DumpSource2";

const PAWN: &str = "module:server/class:CPawn";

/// Two modules with a class that has each category of type.
fn file() -> Value {
    json!({
        "generator": GENERATOR,
        "revision": 123,
        "version_date": "Jan 01 2026",
        "version_time": "10:00:00",
        "classes": [
            {"name": "CEntity", "module": "client", "size": 8, "alignment": 8,
             "flags": ["abstract"]},
            {"name": "CEntity", "module": "server", "size": 16, "alignment": 8,
             "fields": [
                {"name": "m_id", "offset": 8, "type": {"category": "builtin", "name": "int32"}}]},
            {"name": "IThink", "module": "server", "size": 8},
            {"name": "CPawn", "module": "server", "size": 128, "alignment": 8,
             "flags": ["trivial_destructor", "construct_allowed"],
             "metadata": [
                {"name": "MTag", "value": "one"},
                {"name": "MTag", "value": "two"},
                {"name": "MScale", "value": 1.5},
                {"name": "MGetKV3ClassDefaults", "value": {"m_health": [100, null]}}],
             "parents": [
                {"name": "CEntity", "module": "server"},
                {"name": "IThink", "module": "server", "offset": 16}],
             "network": {"varsAtomic": true},
             "fields": [
                {"name": "m_health", "offset": 24,
                 "type": {"category": "builtin", "name": "int32"},
                 "metadata": [{"name": "MNetworkEnable"}]},
                {"name": "m_target", "offset": 32, "type": {"category": "ptr",
                 "inner": {"category": "declared_class", "name": "CPawn", "module": "server"}}},
                {"name": "m_teams", "offset": 40, "type": {"category": "fixed_array", "count": 3,
                 "inner": {"category": "declared_enum", "name": "Team", "module": "server"}}},
                {"name": "m_grid", "offset": 44, "type": {"category": "fixed_array", "count": 2,
                 "inner": {"category": "fixed_array", "count": 4,
                           "inner": {"category": "builtin", "name": "uint8"}}}},
                {"name": "m_map", "offset": 56, "type": {"category": "atomic", "name": "CUtlMap",
                 "size": 32, "alignment": 8,
                 "inner": {"category": "builtin", "name": "int32"},
                 "inner2": {"category": "ptr", "inner":
                    {"category": "declared_class", "name": "CEntity", "module": "server"}}}},
                {"name": "m_flag", "offset": 88, "type": {"category": "bitfield", "count": 3}}]}
        ],
        "convars": [{"name": "sv_test", "value": {"any": 1}}],
        "enums": [
            {"name": "Team", "module": "server", "alignment": "uint8_t", "flags": ["unsigned"],
             "members": [
                {"name": "None", "value": 0},
                {"name": "Red", "value": -1, "metadata": [{"name": "MName", "value": "Red"}]},
                {"name": "Large", "value": "9007199254740992"}]}
        ]
    })
}

fn bytes(file: &Value) -> Vec<u8> {
    // `json!` sorts the names, and the real file begins with this one.
    let text = file.to_string();
    let first = format!("\"generator\":\"{GENERATOR}\",");
    assert!(text.contains(&first));
    format!("{{{first}{}", &text.replacen(&first, "", 1)[1..]).into_bytes()
}

#[track_caller]
fn graph(file: &Value) -> Projection {
    parse(&bytes(file)).unwrap().graph
}

#[track_caller]
fn code(file: &[u8]) -> String {
    parse(file).unwrap_err().code.to_string()
}

#[track_caller]
fn node<'a>(graph: &'a Projection, key: &str) -> &'a Node {
    let found = graph.nodes.iter().find(|node| node.key == key);
    found.unwrap_or_else(|| panic!("no {key}"))
}

fn edges<'a>(graph: &'a Projection, from: &str, kind: &str) -> Vec<&'a str> {
    let mut found: Vec<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.from == from && edge.kind == kind)
        .collect();
    found.sort_by_key(|edge| edge.ordinal);
    found.into_iter().map(|edge| &*edge.to).collect()
}

fn has(graph: &Projection, code: &str) -> bool {
    graph.diagnostics.iter().any(|one| one.code == code)
}

#[test]
fn types_are_nodes_with_their_bases_and_members() {
    let found = parse(&bytes(&file())).unwrap();
    assert!(found.has_layout && found.is_dumpsource2);
    let graph = found.graph;

    let schema = node(&graph, "schema");
    assert_eq!(schema.properties["revision"], 123);
    assert_eq!(schema.properties["class_count"], 4);
    assert_eq!(schema.properties["enum_count"], 1);
    assert_eq!(
        edges(&graph, "schema", "contains"),
        ["module:client", "module:server"]
    );
    assert_eq!(
        edges(&graph, "module:client", "contains"),
        ["module:client/class:CEntity"]
    );

    let pawn = node(&graph, PAWN);
    assert_eq!((&*pawn.class, &*pawn.name), ("class", "CPawn"));
    assert_eq!(pawn.properties["size"], 128);
    assert_eq!(
        pawn.properties["flags"],
        json!(["trivial_destructor", "construct_allowed"])
    );
    assert_eq!(
        pawn.properties["metadata"],
        json!([
            {"name": "MTag", "value": "one"},
            {"name": "MTag", "value": "two"},
            {"name": "MScale", "value": 1.5},
            {"name": "MGetKV3ClassDefaults", "value_omitted": true}
        ])
    );
    assert_eq!(pawn.properties["parents"][1]["offset"], 16);
    // The base of the same name in another module is not taken.
    assert_eq!(
        edges(&graph, PAWN, "inherits"),
        ["module:server/class:CEntity", "module:server/class:IThink"]
    );
    assert_eq!(edges(&graph, PAWN, "contains").len(), 6);

    let team = node(&graph, "module:server/enum:Team");
    assert_eq!(team.properties["storage"], "uint8_t");
    let value = |name: &str| {
        let key = format!("module:server/enum:Team/value:{name}");
        node(&graph, &key).properties["value"].clone()
    };
    assert_eq!(value("Red"), -1);
    assert_eq!(value("Large"), 9_007_199_254_740_992_i64);

    for code in [
        "no_binary_identity",
        "metadata_omitted",
        "network_omitted",
        "sections_omitted",
    ] {
        assert!(has(&graph, code), "{code}");
    }
    assert_eq!(graph.diagnostics.len(), 4, "{:?}", graph.diagnostics);
    assert_eq!(parse(&bytes(&file())).unwrap().graph, graph);
}

#[test]
fn fields_have_their_offsets_types_and_sizes() {
    let graph = graph(&file());
    for (name, offset, ty, size, to) in [
        ("m_health", 24, "int32", json!(4), &[][..]),
        ("m_target", 32, "CPawn*", json!(8), &[PAWN]),
        (
            "m_teams",
            40,
            "Team[3]",
            json!(3),
            &["module:server/enum:Team"],
        ),
        ("m_grid", 44, "uint8[2][4]", json!(8), &[]),
        (
            "m_map",
            56,
            "CUtlMap<int32, CEntity*>",
            json!(32),
            &["module:server/class:CEntity"],
        ),
        ("m_flag", 88, "bitfield:3", Value::Null, &[]),
    ] {
        let key = format!("{PAWN}/field:{name}");
        let found = &node(&graph, &key).properties;
        assert_eq!(found["offset"], offset, "{name}");
        assert_eq!(found["type"], ty, "{name}");
        let found_size = found.get("type_size").unwrap_or(&Value::Null);
        assert_eq!(*found_size, size, "{name}");
        assert_eq!(edges(&graph, &key, "references"), to, "{name}");
    }
    let flag = node(&graph, &format!("{PAWN}/field:m_flag"));
    assert_eq!(flag.properties["bit_count"], 3);
}

#[test]
fn a_file_without_offsets_is_no_layout() {
    let mut file = file();
    for class in file["classes"].as_array_mut().unwrap() {
        let class = class.as_object_mut().unwrap();
        class.remove("size");
        class.remove("alignment");
        for list in ["fields", "parents"] {
            for one in class
                .get_mut(list)
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                one.as_object_mut().unwrap().remove("offset");
            }
        }
    }
    let found = parse(&bytes(&file)).unwrap();
    assert!(!found.has_layout);
    assert!(has(&found.graph, "no_layout") && !has(&found.graph, "missing_offset"));
    let health = node(&found.graph, &format!("{PAWN}/field:m_health"));
    assert!(!health.properties.contains_key("offset"));

    // One offset is enough to need a binary.
    file["classes"][1]["fields"][0]["offset"] = json!(0);
    let found = parse(&bytes(&file)).unwrap();
    assert!(found.has_layout && has(&found.graph, "missing_offset"));
}

#[test]
fn what_is_unresolved_is_kept_and_said() {
    let mut file = file();
    file["classes"][3]["parents"][1]["name"] = json!("IGone");
    file["classes"][3]["fields"][1]["type"]["inner"] =
        json!({"category": "declared_class", "name": "CPawn"});
    file["classes"][3]["fields"][2]["type"] = Value::Null;
    file["classes"][3]["fields"][5]["offset"] = json!(500);
    file["classes"][3]["new"] = json!(1);
    let graph = graph(&file);
    for code in [
        "unresolved_parent",
        "unresolved_reference",
        "unknown_type",
        "irregular_layout",
        "unknown_fields",
    ] {
        assert!(has(&graph, code), "{code}");
    }
    let parents = &node(&graph, PAWN).properties["parents"];
    assert_eq!(parents[1]["name"], "IGone");
    assert_eq!(parents[1]["resolution"], "unresolved");
    assert_eq!(edges(&graph, PAWN, "inherits").len(), 1);
    // A type without a module is not looked for in others.
    let target = format!("{PAWN}/field:m_target");
    assert!(edges(&graph, &target, "references").is_empty());
}

#[test]
fn duplicates_are_kept_apart_from_conflicts() {
    let again = |list: &str, at: usize, change: &dyn Fn(&mut Value)| {
        let mut file = file();
        let mut one = file[list][at].clone();
        change(&mut one);
        file[list].as_array_mut().unwrap().push(one);
        graph(&file)
    };
    let same = again("classes", 1, &|_| {});
    assert!(has(&same, "duplicate_type") && !has(&same, "conflicting_type"));
    let second = node(&same, "module:server/class:CEntity#2");
    assert_eq!(second.properties["occurrence"], 2);
    // Neither of the two is chosen.
    assert!(has(&same, "ambiguous_parent") && has(&same, "ambiguous_reference"));
    assert_eq!(
        edges(&same, PAWN, "inherits"),
        ["module:server/class:IThink"]
    );
    let other = again("classes", 1, &|one| one["size"] = json!(24));
    assert!(has(&other, "conflicting_type") && !has(&other, "duplicate_type"));
    let other = again("enums", 0, &|one| one["members"][0]["value"] = json!(7));
    assert!(has(&other, "conflicting_type"));

    for (offset, code) in [(24, "duplicate_field"), (28, "conflicting_field")] {
        let mut file = file();
        let mut field = file["classes"][3]["fields"][0].clone();
        field["offset"] = json!(offset);
        let fields = file["classes"][3]["fields"].as_array_mut().unwrap();
        fields.push(field);
        let graph = graph(&file);
        assert!(has(&graph, code), "{code}");
        node(&graph, &format!("{PAWN}/field:m_health#2"));
    }
    for (value, code) in [(0, "duplicate_enum_value"), (5, "conflicting_enum_value")] {
        let mut file = file();
        let members = file["enums"][0]["members"].as_array_mut().unwrap();
        members.push(json!({"name": "None", "value": value}));
        assert!(has(&graph(&file), code), "{code}");
    }
}

#[test]
fn diagnostics_are_bounded() {
    let mut file = file();
    let field = |at: usize| {
        json!({"name": format!("m_{at}"), "offset": 0, "type":
               {"category": "declared_class", "name": "CGone", "module": "server"}})
    };
    file["classes"][0]["fields"] = (0..1000).map(field).collect();
    let graph = graph(&file);
    let count = graph.diagnostics.len();
    assert!(count <= 20, "{count}");
    assert!(has(&graph, "unresolved_reference"));
}

#[test]
fn keys_do_not_depend_on_the_order_or_on_signs_in_names() {
    let mut file = file();
    let before = graph(&file);
    file["classes"].as_array_mut().unwrap().reverse();
    let after = graph(&file);
    let keys = |graph: &Projection| {
        let mut keys: Vec<_> = graph.nodes.iter().map(|node| node.key.clone()).collect();
        keys.sort();
        keys
    };
    assert_eq!(keys(&before), keys(&after));

    file["classes"][0]["fields"][0]["name"] = json!("a/b:c#2");
    let graph = graph(&file);
    let found = graph.nodes.iter().find(|node| node.name == "a/b:c#2");
    let rest = found.unwrap().key.strip_prefix(PAWN).unwrap();
    let rest = rest.strip_prefix("/field:").unwrap();
    assert_eq!(rest, "a%2Fb:c%232");
}

#[test]
fn every_cut_file_is_refused() {
    let whole = bytes(&file());
    for end in 0..whole.len() {
        assert_eq!(code(&whole[..end]), "Source2SchemaInvalid", "{end}");
    }
    assert_eq!(code(&[&whole[..], b"{}"].concat()), "Source2SchemaInvalid");
    assert_eq!(code(b"[]"), "Source2SchemaInvalid");
    assert_eq!(code(b"\xff"), "Source2SchemaInvalid");
}

#[test]
fn what_is_wrong_is_refused_as_a_whole() {
    type Change = fn(&mut Value);
    let cases: [(&str, Change); 19] = [
        ("Invalid", |f| {
            f.as_object_mut().unwrap().remove("enums");
        }),
        ("Invalid", |f| {
            f.as_object_mut().unwrap().remove("classes");
        }),
        ("Invalid", |f| {
            f["classes"] = json!([]);
            f["enums"] = json!([]);
        }),
        ("Invalid", |f| f["classes"] = json!({})),
        ("Invalid", |f| f["classes"][0] = json!(1)),
        ("Invalid", |f| f["classes"][0]["name"] = json!("")),
        ("Invalid", |f| f["classes"][0]["name"] = json!("a\nb")),
        ("Invalid", |f| f["classes"][0]["module"] = Value::Null),
        ("Invalid", |f| f["classes"][0]["size"] = json!(-1)),
        ("Invalid", |f| f["classes"][0]["alignment"] = json!(256)),
        ("Invalid", |f| {
            f["classes"][1]["fields"][0]["offset"] = json!(1.5);
        }),
        ("Invalid", |f| {
            f["classes"][1]["fields"][0]["offset"] = json!(1_u64 << 31);
        }),
        ("Invalid", |f| {
            f["classes"][1]["fields"][0]
                .as_object_mut()
                .unwrap()
                .remove("type");
        }),
        ("Invalid", |f| {
            f["enums"][0]["members"][0]["value"] = json!("x");
        }),
        ("Invalid", |f| f["enums"][0]["alignment"] = json!("float")),
        ("Unsupported", |f| {
            f["classes"][1]["fields"][0]["type"]["category"] = json!("new");
        }),
        ("Contradictory", |f| {
            f["classes"][1]["parents"] = json!([{"name": "CPawn", "module": "server"}]);
        }),
        ("Contradictory", |f| {
            f["classes"][2]["parents"] = json!([{"name": "IThink", "module": "server"}]);
        }),
        ("TooLarge", |f| {
            f["classes"][0]["name"] = json!("n".repeat(registry::MAX_TEXT_BYTES + 1));
        }),
    ];
    for (at, (why, change)) in cases.into_iter().enumerate() {
        let mut file = file();
        change(&mut file);
        assert_eq!(code(&bytes(&file)), format!("Source2Schema{why}"), "{at}");
    }
    let text = String::from_utf8(bytes(&file())).unwrap();
    let twice = text.replacen("\"size\":8", "\"size\":8,\"size\":8", 1);
    assert_ne!(twice, text);
    assert_eq!(code(twice.as_bytes()), "Source2SchemaContradictory");
}

#[test]
fn limits_hold_in_parts_that_are_not_used() {
    let with = |convars: &str| {
        format!("{{\"generator\":\"{GENERATOR}\",\"classes\":[],\"convars\":{convars},\"enums\":[{{\"name\":\"E\",\"module\":\"m\"}}]}}")
            .into_bytes()
    };
    let nested = |depth: usize| with(&format!("{}{}", "[".repeat(depth), "]".repeat(depth)));
    // The root is one of them.
    parse(&nested(MAX_DEPTH - 1)).unwrap();
    assert_eq!(code(&nested(MAX_DEPTH)), "Source2SchemaTooLarge");
    // Far deeper than the stack would hold.
    assert_eq!(code(&nested(1_000_000)), "Source2SchemaTooLarge");
    let values = format!("[{}0]", "0,".repeat(4_000_000));
    assert_eq!(code(&with(&values)), "Source2SchemaTooLarge");
    let text = format!("\"{}\"", "a".repeat(1024 * 1024 + 1));
    assert_eq!(code(&with(&text)), "Source2SchemaTooLarge");
    assert_eq!(
        code(&vec![b' '; MAX_FILE_BYTES + 1]),
        "Source2SchemaTooLarge"
    );
}

#[test]
fn more_nodes_than_the_registry_takes_are_refused() {
    let members: Vec<String> = (0..registry::MAX_NODES)
        .map(|at| format!("{{\"name\":\"v{at}\",\"value\":{at}}}"))
        .collect();
    let text = format!(
        "{{\"classes\":[],\"enums\":[{{\"name\":\"E\",\"module\":\"m\",\"members\":[{}]}}]}}",
        members.join(",")
    );
    assert_eq!(code(text.as_bytes()), "Source2SchemaTooLarge");
}

#[test]
fn long_metadata_is_left_out_and_counted() {
    let mut file = file();
    let long = "v".repeat(1000);
    let all: Vec<Value> = (0..40)
        .map(|at| json!({"name": format!("M{at}"), "value": long}))
        .collect();
    file["classes"][0]["metadata"] = json!(all);
    let graph = graph(&file);
    let found = &node(&graph, "module:client/class:CEntity").properties;
    let kept = found["metadata"].as_array().unwrap().len() as u64;
    assert!(kept > 0);
    assert_eq!(found["metadata_omitted"], 40 - kept);
}

#[test]
fn failures_do_not_repeat_the_file() {
    let mut file = file();
    file["classes"][0]["name"] = json!("SECRET\n");
    let failure = parse(&bytes(&file)).unwrap_err();
    assert!(!format!("{failure:?}").contains("SECRET"));
    assert!(failure.message.contains("class 1"), "{}", failure.message);
}

#[test]
fn files_are_known_by_their_generator() {
    let whole = bytes(&file());
    assert!(is_source2(&whole));
    let spaced = format!("\n{{ \"generator\" : \"{GENERATOR}\" }}");
    assert!(is_source2(spaced.as_bytes()));
    for text in [
        "",
        "{",
        "{\"generator\":\"",
        "{\"generator\":\"https://github.com/ValveResourceFormat/DumpSource2",
        "{\"generator\":\"other\"}",
        "{\"classes\":[],\"enums\":[]}",
    ] {
        assert!(!is_source2(text.as_bytes()), "{text}");
    }
}
