//! The graph of a client_dll.json of cs2-dumper. Every file is made here, and none is of a game.

use makingrest_bindb::registry::Node;
use makingrest_dump::cs2_dumper::{
    MAX_FILE_BYTES, MAX_MEMBERS, MAX_MODULES, MAX_NAME_BYTES, MAX_TYPES, is_cs2_dumper_schema,
    parse,
};
use makingrest_dump::registry::Projection;
use makingrest_dump::{source2, source2_roots};
use serde_json::{Value, json};

const JSON: &str = r#"{
  "client.dll": {
    "classes": {
      "CBase": {
        "fields": {},
        "metadata": [],
        "parent": null
      },
      "CPawn": {
        "fields": {
          "m_flags": 16,
          "m_team": 8
        },
        "metadata": [
          {"name": "MGetKV3ClassDefaults", "type": "Unknown"},
          {"name": "OnTeamChanged", "type": "NetworkChangeCallback"},
          {"name": "m_team", "type": "NetworkVarNames", "type_name": "uint8"}
        ],
        "parent": "CBase"
      },
      "CPawn__Part_t": {
        "fields": {"m_part": 0},
        "metadata": [],
        "parent": "CElsewhere"
      },
      "CSmallPart": {
        "fields": {"m_small": 2147483647},
        "metadata": [],
        "parent": "CPawn::Part_t"
      }
    },
    "enums": {
      "Team_t": {
        "alignment": 4,
        "members": {"Blue": 1, "High": 9223372036854775807, "Low": -9223372036854775808},
        "type": "uint32"
      }
    }
  }
}"#;

const CLIENT: &str = "module:client.dll";

#[track_caller]
fn graph(text: &str) -> Projection {
    parse(text.as_bytes(), "client.dll").unwrap()
}

#[track_caller]
fn code(text: &str) -> String {
    let error = parse(text.as_bytes(), "client.dll").unwrap_err();
    error.code.to_string()
}

#[track_caller]
fn node<'a>(graph: &'a Projection, key: &str) -> &'a Node {
    let found = graph.nodes.iter().find(|node| node.key == key);
    found.unwrap_or_else(|| panic!("no {key}"))
}

fn targets<'a>(graph: &'a Projection, kind: &str, from: &str) -> Vec<&'a str> {
    let edges = graph.edges.iter();
    edges
        .filter(|edge| edge.kind == kind && edge.from == from)
        .map(|edge| &*edge.to)
        .collect()
}

fn codes(graph: &Projection) -> Vec<&str> {
    graph.diagnostics.iter().map(|one| &*one.code).collect()
}

/// The JSON with one text in place of another, which must be there.
#[track_caller]
fn changed(from: &str, to: &str) -> String {
    assert!(JSON.contains(from), "{from}");
    JSON.replacen(from, to, 1)
}

/// A file of one module with these classes and enums.
fn file(classes: Value, enums: Value) -> String {
    json!({"client.dll": {"classes": classes, "enums": enums}}).to_string()
}

#[test]
fn fields_have_offsets_but_no_types_or_sizes() {
    let graph = graph(JSON);
    let class = format!("{CLIENT}/class:CPawn");
    let fields = [
        format!("{class}/field:m_flags"),
        format!("{class}/field:m_team"),
    ];
    assert_eq!(targets(&graph, "contains", &class), fields);
    let team = node(&graph, &fields[1]);
    assert_eq!((&*team.class, &*team.name), ("field", "m_team"));
    assert_eq!(json!(team.properties), json!({"offset": 8}));
    for one in &graph.nodes {
        for name in ["size", "type", "type_size"] {
            assert!(!one.properties.contains_key(name), "{}", one.key);
        }
    }
    let schema = node(&graph, "schema");
    assert_eq!(schema.class, "cs2_dumper_schema");
    assert_eq!(
        json!(schema.properties),
        json!({"file_bytes": JSON.len(), "module_count": 1, "other_modules": [],
               "class_count": 4, "field_count": 4, "enum_count": 1, "enum_value_count": 3})
    );
    assert_eq!(targets(&graph, "contains", "schema"), [CLIENT]);
    assert_eq!(targets(&graph, "contains", CLIENT).len(), 5);
    assert_eq!(graph.nodes.len(), 14);
}

#[test]
fn enums_have_values_of_64_bits() {
    let graph = graph(JSON);
    let key = format!("{CLIENT}/enum:Team_t");
    assert_eq!(
        json!(node(&graph, &key).properties),
        json!({"module": "client.dll", "storage": "uint32", "alignment": 4})
    );
    for (name, value) in [("Blue", 1), ("High", i64::MAX), ("Low", i64::MIN)] {
        let member = node(&graph, &format!("{key}/value:{name}"));
        assert_eq!(json!(member.properties), json!({ "value": value }));
    }
}

#[test]
fn an_enum_of_unknown_storage_says_so() {
    let text = changed("\"alignment\": 4", "\"alignment\": 3").replace("uint32", "unknown");
    let graph = graph(&text);
    let found = node(&graph, &format!("{CLIENT}/enum:Team_t"));
    assert!(!found.properties.contains_key("storage"));
    assert!(codes(&graph).contains(&"unknown_storage"));
}

#[test]
fn a_parent_is_matching_inferred_or_unresolved() {
    let graph = graph(JSON);
    for (name, parent, resolution, target) in [
        ("CBase", None, None, None),
        ("CPawn", Some("CBase"), Some("matching"), Some("CBase")),
        (
            "CSmallPart",
            Some("CPawn::Part_t"),
            Some("inferred"),
            Some("CPawn__Part_t"),
        ),
        (
            "CPawn__Part_t",
            Some("CElsewhere"),
            Some("unresolved"),
            None,
        ),
    ] {
        let key = format!("{CLIENT}/class:{name}");
        let class = node(&graph, &key);
        let text = |field: &str| class.properties.get(field).map(|one| one.as_str().unwrap());
        assert_eq!(text("parent"), parent, "{name}");
        assert_eq!(text("parent_resolution"), resolution, "{name}");
        let target = target.map(|one| format!("{CLIENT}/class:{one}"));
        let found = targets(&graph, "inherits", &key);
        assert_eq!(found, target.iter().collect::<Vec<_>>(), "{name}");
    }
    for (code, subject) in [
        ("inferred_parent", "CSmallPart"),
        ("unresolved_parent", "CPawn__Part_t"),
    ] {
        let found: Vec<_> = graph
            .diagnostics
            .iter()
            .filter(|one| one.code == code)
            .collect();
        assert_eq!(found.len(), 1, "{code}");
        assert_eq!(found[0].subject, Some(format!("{CLIENT}/class:{subject}")));
    }
}

#[test]
fn a_class_does_not_derive_from_itself() {
    let class = |parent: &str| json!({"fields": {}, "metadata": [], "parent": parent});
    for classes in [
        json!({"A": class("A")}),
        json!({"A": class("B"), "B": class("C"), "C": class("B")}),
    ] {
        let text = file(classes, json!({}));
        assert_eq!(code(&text), "Cs2DumperSchemaContradictory", "{text}");
    }
    // Two classes that became one name are not a cycle.
    let graph = graph(&file(json!({"A__B": class("A::B")}), json!({})));
    let found = node(&graph, &format!("{CLIENT}/class:A__B"));
    assert_eq!(found.properties["parent_resolution"], "unresolved");
}

#[test]
fn metadata_is_kept_as_far_as_the_file_has_it() {
    let found = graph(JSON);
    let class = node(&found, &format!("{CLIENT}/class:CPawn"));
    assert_eq!(
        class.properties["metadata"],
        json!([
            {"type": "Unknown", "name": "MGetKV3ClassDefaults"},
            {"type": "NetworkChangeCallback", "name": "OnTeamChanged"},
            {"type": "NetworkVarNames", "name": "m_team", "type_name": "uint8"},
        ])
    );
    let base = node(&found, &format!("{CLIENT}/class:CBase"));
    assert_eq!(json!(base.properties), json!({"module": "client.dll"}));
    let omitted = found
        .diagnostics
        .iter()
        .find(|one| one.code == "metadata_values_omitted")
        .unwrap();
    assert!(omitted.message.starts_with("1 "), "{}", omitted.message);
    assert!(!codes(&found).contains(&"metadata_omitted"));

    let many: Vec<_> = (0..1000)
        .map(|at| json!({"type": "Unknown", "name": format!("M{at}")}))
        .collect();
    let classes = json!({"A": {"fields": {"m_a": 0}, "metadata": many, "parent": null}});
    let found = graph(&file(classes, json!({})));
    let class = node(&found, &format!("{CLIENT}/class:A"));
    let kept = class.properties["metadata"].as_array().unwrap().len();
    assert!(kept > 0);
    assert_eq!(class.properties["metadata_omitted"], json!(1000 - kept));
    assert!(codes(&found).contains(&"metadata_omitted"));
}

#[test]
fn what_the_file_does_not_have_is_said() {
    let found = graph(JSON);
    for code in ["no_binary_identity", "types_omitted", "names_replaced"] {
        assert!(codes(&found).contains(&code), "{code}");
    }
    assert!(!codes(&found).contains(&"modules_omitted"));
    let values = json!({"E": {"alignment": 1, "type": "uint8", "members": {}}});
    let found = graph(&file(json!({}), values));
    assert!(codes(&found).contains(&"no_layout"));
    assert!(!codes(&found).contains(&"types_omitted"));
}

#[test]
fn only_the_module_given_is_in_the_graph() {
    let mut both: Value = serde_json::from_str(JSON).unwrap();
    both["host.dll"] = json!({
        "classes": {"CHost": {"fields": {"m_host": 8}, "metadata": [], "parent": "CPawn"}},
        "enums": {},
    });
    let text = both.to_string();
    let host = parse(text.as_bytes(), "HOST.dll").unwrap();
    assert_eq!(host.nodes.len(), 4);
    let schema = node(&host, "schema");
    assert_eq!(schema.properties["other_modules"], json!(["client.dll"]));
    // The parent is in the file, but of another module.
    let class = node(&host, "module:host.dll/class:CHost");
    assert_eq!(class.properties["parent_resolution"], "unresolved");
    assert!(codes(&host).contains(&"modules_omitted"));

    let error = parse(text.as_bytes(), "server.dll").unwrap_err();
    assert_eq!(error.code.to_string(), "ArtifactModuleConflict");
    // What is wrong in a module is refused for the others too.
    both["host.dll"]["classes"]["CHost"]["fields"]["m_host"] = json!(-1);
    assert_eq!(code(&both.to_string()), "Cs2DumperSchemaInvalid");
}

#[test]
fn the_same_file_gives_the_same_graph() {
    assert_eq!(graph(JSON), graph(JSON));
    let error = |text: &str| parse(text.as_bytes(), "client.dll").unwrap_err();
    // An error does not repeat the file.
    let text = changed("\"m_team\": 8", "\"m_secret\": -8");
    assert!(!format!("{:?}", error(&text)).contains("m_secret"));
}

#[test]
fn a_file_that_is_cut_is_refused() {
    for end in (0..JSON.len()).filter(|&end| JSON.is_char_boundary(end)) {
        assert_eq!(code(&JSON[..end]), "Cs2DumperSchemaInvalid", "{end}");
    }
    assert_eq!(code(&format!("{JSON} {{}}")), "Cs2DumperSchemaInvalid");
    let error = parse(b"{\"client.dll\xff\": {}}", "client.dll").unwrap_err();
    assert_eq!(error.code.to_string(), "Cs2DumperSchemaInvalid");
}

#[test]
fn a_name_that_is_there_twice_is_refused() {
    for (from, to) in [
        ("\"m_flags\": 16", "\"m_team\": 16"),
        ("\"m_flags\": 16", "\"m_team\": 8"),
        ("\"CPawn\": {", "\"CBase\": {"),
        ("\"Blue\": 1", "\"Blue\": 1, \"Blue\": 1"),
        ("\"parent\": null", "\"parent\": null, \"parent\": null"),
        ("\"alignment\": 4", "\"alignment\": 4, \"alignment\": 4"),
        ("\"enums\": {", "\"enums\": {}, \"enums\": {"),
        (
            "\"type\": \"Unknown\"",
            "\"type\": \"Unknown\", \"type\": \"Unknown\"",
        ),
        (
            "\"client.dll\": {",
            "\"CLIENT.dll\": {\"classes\": {}, \"enums\": {\"E\": {\"alignment\": 1, \"type\": \"uint8\", \"members\": {}}}}, \"client.dll\": {",
        ),
    ] {
        let text = changed(from, to);
        assert_eq!(code(&text), "Cs2DumperSchemaContradictory", "{to}");
    }
}

#[test]
fn what_is_missing_or_wrong_is_refused() {
    for (from, to) in [
        // Offsets.
        ("\"m_team\": 8", "\"m_team\": -8"),
        ("\"m_team\": 8", "\"m_team\": 8.0"),
        ("\"m_team\": 8", "\"m_team\": \"8\""),
        ("\"m_team\": 8", "\"m_team\": null"),
        ("2147483647", "2147483648"),
        // Values.
        ("9223372036854775807", "9223372036854775808"),
        ("-9223372036854775808", "-9223372036854775809"),
        ("\"Blue\": 1", "\"Blue\": true"),
        // Parts that are not there, or are something else.
        ("\"parent\": null", "\"parent\": 1"),
        ("\"parent\": null", "\"parent\": \"\""),
        ("\"metadata\": [],", ""),
        ("\"metadata\": []", "\"metadata\": null"),
        ("\"metadata\": []", "\"metadata\": [1]"),
        (",\n        \"parent\": null", ""),
        ("\"fields\": {},", ""),
        ("\"fields\": {}", "\"fields\": []"),
        ("\"alignment\": 4,", ""),
        ("\"alignment\": 4", "\"alignment\": 256"),
        (", \"type_name\": \"uint8\"", ""),
        // Names.
        ("\"m_team\": 8", "\"\": 8"),
        ("\"m_team\": 8", "\"m\\u0000\": 8"),
        ("\"CPawn__Part_t\"", "\"CPawn::Part_t\""),
        ("\"client.dll\"", "\"!GlobalTypes\""),
    ] {
        assert_eq!(code(&changed(from, to)), "Cs2DumperSchemaInvalid", "{to}");
    }
    for text in [
        "[]",
        "{}",
        r#"{"client.dll": []}"#,
        r#"{"client.dll": {}}"#,
        r#"{"client.dll": {"classes": {}}}"#,
        r#"{"client.dll": {"classes": {}, "enums": {}}}"#,
        // The roots, buttons, and interfaces of cs2-dumper.
        r#"{"client.dll": {"dwEntityList": 4096}}"#,
        r#"{"client.dll": {"attack": 4096}}"#,
        r#"{"client.dll": {"Source2Client002": 4096}}"#,
    ] {
        assert_eq!(code(text), "Cs2DumperSchemaInvalid", "{text}");
    }
    let text = changed("\"uint32\"", "\"uint64\"");
    assert_eq!(code(&text), "Cs2DumperSchemaContradictory");
}

#[test]
fn what_cs2_dumper_does_not_write_is_refused() {
    for (from, to) in [
        ("\"parent\": null", "\"parent\": null, \"size\": 8"),
        ("\"alignment\": 4", "\"alignment\": 4, \"size\": 3"),
        ("\"enums\": {", "\"other\": {}, \"enums\": {"),
        ("\"type\": \"Unknown\"", "\"type\": \"Other\""),
        (
            "\"type\": \"Unknown\"",
            "\"type\": \"Unknown\", \"type_name\": \"a\"",
        ),
    ] {
        let text = changed(from, to);
        assert_eq!(code(&text), "Cs2DumperSchemaUnsupported", "{to}");
    }
}

#[test]
fn a_file_that_is_too_large_is_refused() {
    let many = |count: usize, name: &str, value: Value| -> Value {
        let all = (0..count).map(|at| (format!("{name}{at}"), value.clone()));
        Value::Object(all.collect())
    };
    let class = |fields: Value| json!({"fields": fields, "metadata": [], "parent": null});
    let one = json!({"classes": {"A": class(json!({}))}, "enums": {}});
    let modules = (0..=MAX_MODULES).map(|at| (format!("m{at}.dll"), one.clone()));
    let modules = Value::Object(modules.collect());
    let small = json!({"alignment": 1, "type": "uint8", "members": {}});
    let fields = many(MAX_MEMBERS + 1, "m", json!(0));
    let long = "a".repeat(MAX_NAME_BYTES + 1);
    for text in [
        " ".repeat(MAX_FILE_BYTES + 1),
        modules.to_string(),
        file(json!({}), many(MAX_TYPES + 1, "E", small)),
        file(json!({"A": class(fields)}), json!({})),
        file(json!({"A": class(json!({long: 0}))}), json!({})),
    ] {
        assert!(text.trim().is_empty() || text.len() <= MAX_FILE_BYTES);
        assert_eq!(code(&text), "Cs2DumperSchemaTooLarge");
    }
    let deep = "[".repeat(100_000);
    assert_eq!(code(&deep), "Cs2DumperSchemaInvalid");
}

#[test]
fn signs_in_names_are_escaped_in_keys() {
    let graph = graph(&changed("\"m_team\": 8", "\"m/te#am%\": 8"));
    let key = format!("{CLIENT}/class:CPawn/field:m%2Fte%23am%25");
    assert_eq!(node(&graph, &key).name, "m/te#am%");
}

#[test]
fn the_beginning_tells_it_apart() {
    let enums = r#"{"a.dll":{"enums":{},"classes":{}}}"#;
    for text in [JSON, enums, &JSON[..40]] {
        assert!(is_cs2_dumper_schema(text.as_bytes()), "{text}");
        assert!(!source2_roots::is_source2_roots(text.as_bytes()));
        assert!(!source2::is_source2(text.as_bytes()));
    }
    for text in [
        "",
        "{}",
        r#"{"classes": [], "enums": []}"#,
        r#"{"engine": {"classes": {}}}"#,
        r#"{"client.dll": {"dwEntityList": 4096}}"#,
        r#"{"client.dll": {"attack": 4096}}"#,
        r#"{"client.dll": {"classes_other": 4096}}"#,
    ] {
        assert!(!is_cs2_dumper_schema(text.as_bytes()), "{text}");
    }
    // What is of schemas stays refused as roots.
    let error = source2_roots::parse(JSON.as_bytes(), "client.dll").unwrap_err();
    assert_eq!(error.code.to_string(), "Source2RootsUnsupported");
}
