//! The graphs of a buttons.json and an interfaces.json of cs2-dumper. Every file is made here, and
//! none is of a game.

use makingrest_dump::cs2_dumper::{
    Feed, MAX_ENTRIES, MAX_FILE_BYTES, MAX_MODULES, is_cs2_dumper_flat, is_cs2_dumper_schema,
    parse_flat,
};
use makingrest_dump::registry::Projection;
use makingrest_dump::source2_roots;
use serde_json::{Value, json};

const BUTTONS: &str = r#"{
  "client.dll": {
    "attack": 35842432,
    "attack2": 35842576,
    "zoom": 39273456
  }
}"#;

const INTERFACES: &str = r#"{
  "client.dll": {
    "GameClientExports001": 35827208,
    "Source2Client002": 39159296
  },
  "host.dll": {
    "GameSystem2HostHook": 214928
  }
}"#;

const BOTH: [(Feed, &str, &str); 2] = [
    (Feed::Buttons, BUTTONS, "Cs2DumperButtons"),
    (Feed::Interfaces, INTERFACES, "Cs2DumperInterfaces"),
];

#[track_caller]
fn graph(text: &str, feed: Feed) -> Projection {
    parse_flat(text.as_bytes(), "client.dll", feed).unwrap()
}

#[track_caller]
fn code(text: &str, feed: Feed) -> String {
    let error = parse_flat(text.as_bytes(), "client.dll", feed).unwrap_err();
    error.code.to_string()
}

#[track_caller]
fn properties(graph: &Projection, key: &str) -> Value {
    let found = graph.nodes.iter().find(|node| node.key == key);
    json!(found.unwrap_or_else(|| panic!("no {key}")).properties)
}

fn codes(graph: &Projection) -> Vec<&str> {
    graph.diagnostics.iter().map(|one| &*one.code).collect()
}

/// A file of one module with one entry more than another at 0x200000.
fn with(feed: Feed, rva: Value) -> String {
    match feed {
        Feed::Buttons => json!({"client.dll": {"attack": 0x200000, "jump": rva}}),
        Feed::Interfaces => json!({"client.dll": {"A001": 0x200000, "B001": rva}}),
    }
    .to_string()
}

#[test]
fn a_button_is_the_state_of_it() {
    let graph = graph(BUTTONS, Feed::Buttons);
    assert_eq!(
        properties(&graph, "buttons"),
        json!({"file_bytes": BUTTONS.len(), "module_count": 1, "other_modules": [],
               "entry_count": 3})
    );
    assert_eq!(graph.nodes[0].class, "cs2_dumper_buttons");
    assert_eq!(
        properties(&graph, "module:client.dll/button:attack2"),
        json!({"module": "client.dll", "rva": 35842576, "symbol": "attack2",
               "target": "KeyButton.state", "type": "u32"})
    );
    assert_eq!((graph.nodes.len(), graph.edges.len()), (5, 4));
    assert_eq!(codes(&graph), ["no_binary_identity"]);
}

#[test]
fn an_interface_is_an_instance_and_no_function_or_vtable() {
    let graph = graph(INTERFACES, Feed::Interfaces);
    assert_eq!(graph.nodes[0].class, "cs2_dumper_interfaces");
    assert_eq!(
        properties(&graph, "module:client.dll/interface:Source2Client002"),
        json!({"module": "client.dll", "rva": 39159296, "symbol": "Source2Client002",
               "target": "resolved_instance"})
    );
    let found = codes(&graph);
    assert!(found.contains(&"instances_inferred"));
    assert!(found.contains(&"modules_omitted"));
    assert!(!found.contains(&"outliers_omitted"));
}

#[test]
fn only_the_module_given_is_in_the_graph() {
    let host = parse_flat(INTERFACES.as_bytes(), "HOST.dll", Feed::Interfaces).unwrap();
    assert_eq!(host.nodes.len(), 3);
    assert_eq!(
        properties(&host, "interfaces")["other_modules"],
        json!(["client.dll"])
    );
    for (feed, text, _) in BOTH {
        let error = parse_flat(text.as_bytes(), "server.dll", feed).unwrap_err();
        assert_eq!(error.code.to_string(), "ArtifactModuleConflict");
    }
}

#[test]
fn an_outlier_is_refused_in_its_own_module_only() {
    // cs2-dumper wrote such a number for soundsystem.dll, next to good ones.
    let text = INTERFACES.replacen("214928", "93592511", 1);
    assert!(codes(&graph(&text, Feed::Interfaces)).contains(&"outliers_omitted"));
    let error = parse_flat(text.as_bytes(), "host.dll", Feed::Interfaces).unwrap_err();
    assert_eq!(error.code.to_string(), "Cs2DumperInterfacesOutlier");
    // What no file can have is refused for the others too.
    let text = INTERFACES.replacen("214928", "140694538682368", 1);
    assert_eq!(code(&text, Feed::Interfaces), "Cs2DumperInterfacesAbsolute");
}

#[test]
fn an_rva_that_cannot_be_right_is_refused() {
    for (feed, _, prefix) in BOTH {
        graph(&with(feed, json!(0x1000)), feed);
        for (rva, why) in [
            (json!(0x200000), "Contradictory"),
            (json!(0), "Outlier"),
            (json!(0xff8), "Outlier"),
            (json!(0x300002), "Outlier"),
            (json!(0x200000 + 64 * 1024 * 1024 + 8), "Outlier"),
            (json!(512 * 1024 * 1024), "Outlier"),
            (json!(1u64 << 31), "Absolute"),
            (json!((1u64 << 32) + 0x1000), "Absolute"),
            (json!(u64::MAX), "Absolute"),
            (json!(-8), "Invalid"),
            (json!(8192.0), "Invalid"),
            (json!("8192"), "Invalid"),
            (json!(null), "Invalid"),
            (json!({"rva": 8192}), "Invalid"),
        ] {
            let text = with(feed, rva);
            assert_eq!(code(&text, feed), format!("{prefix}{why}"), "{text}");
        }
        let text = with(feed, json!(12345)).replacen("12345", "99999999999999999999999", 1);
        assert_eq!(code(&text, feed), format!("{prefix}Invalid"));
    }
    // A u32 can be where an object cannot.
    graph(&with(Feed::Buttons, json!(0x300004)), Feed::Buttons);
    let text = with(Feed::Interfaces, json!(0x300004));
    assert_eq!(code(&text, Feed::Interfaces), "Cs2DumperInterfacesOutlier");
}

#[test]
fn a_file_that_is_cut_or_empty_is_refused() {
    for (feed, text, prefix) in BOTH {
        let invalid = format!("{prefix}Invalid");
        for end in 0..text.len() {
            assert_eq!(code(&text[..end], feed), invalid, "{end}");
        }
        for text in [
            "[]",
            "{}",
            r#"{"client.dll": {}}"#,
            r#"{"client.dll": []}"#,
            r#"{"client": {"attack": 4096}}"#,
            r#"{"client.dll": {"": 4096}}"#,
            r#"{"client.dll": {"A/b": 4096}}"#,
            r#"{"client.dll": {"1A": 4096}}"#,
        ] {
            assert_eq!(code(text, feed), invalid, "{text}");
        }
        assert_eq!(code(&format!("{text} {{}}"), feed), invalid);
    }
}

#[test]
fn what_is_there_twice_is_refused() {
    for (feed, text, prefix) in BOTH {
        let names = match feed {
            Feed::Buttons => ("attack2", "attack"),
            Feed::Interfaces => ("Source2Client002", "GameClientExports001"),
        };
        let twice = text.replacen(names.0, names.1, 1);
        assert_eq!(code(&twice, feed), format!("{prefix}Contradictory"));
        let inner = with(feed, json!(0x300000));
        let inner = inner.trim_start_matches('{').trim_end_matches("}}");
        let twice = format!("{{{inner}}}, {}}}}}", inner.replacen("client", "CLIENT", 1));
        assert_eq!(code(&twice, feed), format!("{prefix}Contradictory"));
    }
}

#[test]
fn a_file_of_another_feed_is_refused() {
    let roots = r#"{"client.dll": {"dwEntityList": 4096}}"#;
    for (text, feed) in [
        (INTERFACES, Feed::Buttons),
        (roots, Feed::Buttons),
        (BUTTONS, Feed::Interfaces),
        (roots, Feed::Interfaces),
    ] {
        assert!(code(text, feed).ends_with("Unsupported"), "{text}");
    }
    // `classes` could be a button, but what it has is no number.
    let schema = r#"{"client.dll": {"classes": {}, "enums": {}}}"#;
    assert_eq!(code(schema, Feed::Buttons), "Cs2DumperButtonsInvalid");
    assert_eq!(
        code(schema, Feed::Interfaces),
        "Cs2DumperInterfacesUnsupported"
    );
    for (_, text, _) in BOTH {
        let error = source2_roots::parse(text.as_bytes(), "client.dll").unwrap_err();
        assert_eq!(error.code.to_string(), "Source2RootsUnsupported");
    }
}

#[test]
fn an_interface_has_a_capital_or_a_version() {
    for name in [
        "customnavsystem001",
        "GameSystem2HostHook",
        "ClientBugBugServic001_Client",
    ] {
        let text = json!({"client.dll": {name: 4096}}).to_string();
        graph(&text, Feed::Interfaces);
        assert_eq!(code(&text, Feed::Buttons), "Cs2DumperButtonsUnsupported");
    }
}

#[test]
fn a_file_that_is_too_large_is_refused() {
    for (feed, _, prefix) in BOTH {
        let name = |at: usize| match feed {
            Feed::Buttons => format!("b{}_{}", at / 100, at % 100),
            Feed::Interfaces => format!("B{at}"),
        };
        let entries = (0..=MAX_ENTRIES).map(|at| (name(at), json!(0x1000 + 8 * at)));
        let entries = Value::Object(entries.collect());
        let modules = (0..=MAX_MODULES).map(|at| (format!("m{at}.dll"), json!({name(0): 4096})));
        let modules = Value::Object(modules.collect());
        let long = format!("{}{}", name(0), "a".repeat(128));
        for text in [
            " ".repeat(MAX_FILE_BYTES + 1),
            json!({ "client.dll": entries }).to_string(),
            modules.to_string(),
            json!({"client.dll": {long: 4096}}).to_string(),
        ] {
            assert_eq!(code(&text, feed), format!("{prefix}TooLarge"));
        }
    }
}

#[test]
fn an_error_does_not_repeat_the_file() {
    let text = r#"{"client.dll": {"secret": -4096}}"#;
    let error = parse_flat(text.as_bytes(), "client.dll", Feed::Buttons).unwrap_err();
    assert!(!format!("{error:?}").contains("secret"));
}

#[test]
fn the_beginning_only_tells_that_it_is_flat() {
    for text in [BUTTONS, INTERFACES, r#"{"a.dll":{"b":-1}}"#] {
        assert!(is_cs2_dumper_flat(text.as_bytes()), "{text}");
        assert!(!is_cs2_dumper_schema(text.as_bytes()));
        assert!(!source2_roots::is_source2_roots(text.as_bytes()));
    }
    for text in [
        "",
        "{}",
        r#"{"client.dll": {"classes": {}}}"#,
        r#"{"client.dll": {"name": "a"}}"#,
        r#"{"client.dll": {"attack"#,
        r#"{"offsets": {"attack": 4096}}"#,
    ] {
        assert!(!is_cs2_dumper_flat(text.as_bytes()), "{text}");
    }
}
