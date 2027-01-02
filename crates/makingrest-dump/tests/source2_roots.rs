//! The graph of an offsets.json or offsets.hpp of cs2-dumper. Every file is made here, and none
//! is of a game.

use makingrest_bindb::registry::Node;
use makingrest_dump::registry::Projection;
use makingrest_dump::source2_roots::{
    MAX_FILE_BYTES, MAX_MODULES, MAX_OFFSETS, is_source2_roots, is_source2_roots_name, parse,
};
use serde_json::json;

const JSON: &str = r#"{
  "client.dll": {
    "dwEntityList": 4096,
    "dwGameEntitySystem": 4096,
    "dwGameEntitySystem_highestEntityIndex": 32,
    "dwLocalPlayerPawn": 8192,
    "dwViewMatrix": 12288
  },
  "engine2.dll": {
    "dwBuildNumber": 256
  }
}"#;

const HEADER: &str = "// Generated using https://github.com/a2x/cs2-dumper
// 2026-01-02 03:04:05.678 UTC

#pragma once

#include <cstddef>
#include <cstdint>

namespace cs2_dumper {
    namespace offsets {
        // Module: client.dll
        namespace client_dll {
            constexpr std::ptrdiff_t dwEntityList = 0x1000;
            constexpr std::ptrdiff_t dwGameEntitySystem = 0x1000;
            constexpr std::ptrdiff_t dwGameEntitySystem_highestEntityIndex = 0x20;
            constexpr std::ptrdiff_t dwLocalPlayerPawn = 0x2000;
            constexpr std::ptrdiff_t dwViewMatrix = 0x3000;
        }
        // Module: engine2.dll
        namespace engine2_dll {
            constexpr std::ptrdiff_t dwBuildNumber = 0x100;
        }
    }
}
";

#[track_caller]
fn graph(text: &str, module: &str) -> Projection {
    parse(text.as_bytes(), module).unwrap().graph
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

fn has_edge(graph: &Projection, from: &str, to: &str) -> bool {
    let mut edges = graph.edges.iter();
    edges.any(|edge| edge.from == from && edge.to == to && edge.kind == "contains")
}

fn codes(graph: &Projection) -> Vec<&str> {
    graph.diagnostics.iter().map(|one| &*one.code).collect()
}

/// The JSON with one text in place of another, which must be there.
#[track_caller]
fn changed(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "{from}");
    text.replacen(from, to, 1)
}

#[test]
fn both_files_give_the_globals_of_one_module() {
    for (text, format) in [(JSON, "json"), (HEADER, "hpp")] {
        let found = parse(text.as_bytes(), "client.dll").unwrap();
        assert_eq!(found.is_cs2_dumper, format == "hpp");
        let graph = found.graph;
        assert_eq!(graph.nodes.len(), 7, "{format}");
        assert_eq!(graph.edges.len(), 6, "{format}");
        for (name, rva) in [
            ("dwEntityList", 0x1000),
            ("dwGameEntitySystem", 0x1000),
            ("dwLocalPlayerPawn", 0x2000),
            ("dwViewMatrix", 0x3000),
        ] {
            let key = format!("module:client.dll/global:{name}");
            let global = node(&graph, &key);
            assert_eq!((&*global.class, &*global.name), ("global", name));
            assert_eq!(
                json!(global.properties),
                json!({"module": "client.dll", "rva": rva, "symbol": name})
            );
            assert!(has_edge(&graph, "module:client.dll", &key));
        }
        let roots = node(&graph, "roots");
        assert_eq!(roots.class, "source2_roots");
        assert_eq!(roots.properties["format"], format);
        assert_eq!(roots.properties["other_modules"], json!(["engine2.dll"]));
        assert_eq!(roots.properties["global_count"], 4);
        assert_eq!(roots.properties["member_count"], 1);
        assert!(has_edge(&graph, "roots", "module:client.dll"));
        assert_eq!(codes(&graph), ["no_binary_identity", "modules_omitted"]);
    }
    let header = graph(HEADER, "client.dll");
    assert_eq!(
        node(&header, "roots").properties["generated_at"],
        "2026-01-02 03:04:05.678 UTC"
    );
    assert_eq!(graph(HEADER, "client.dll"), header);
}

#[test]
fn an_offset_in_an_object_is_never_an_rva() {
    let found = graph(JSON, "client.dll");
    let key = "module:client.dll/member:dwGameEntitySystem_highestEntityIndex";
    let member = node(&found, key);
    assert_eq!(member.class, "global_member");
    assert_eq!(member.properties["offset"], 32);
    assert_eq!(member.properties["global"], "dwGameEntitySystem");
    assert!(!member.properties.contains_key("rva"));
    let global = "module:client.dll/global:dwGameEntitySystem";
    assert!(has_edge(&found, global, key));

    // The dumper leaves out what it does not find.
    let text = changed(JSON, "\"dwGameEntitySystem\": 4096,", "");
    let found = graph(&text, "client.dll");
    assert!(has_edge(&found, "module:client.dll", key));
    assert!(codes(&found).contains(&"missing_global"));

    let text = changed(JSON, "Index\": 32", "Index\": 2888767");
    assert!(codes(&graph(&text, "client.dll")).contains(&"unlikely_offset"));
    // It can be the first thing in the object.
    let text = changed(JSON, "Index\": 32", "Index\": 0");
    assert_eq!(
        node(&graph(&text, "client.dll"), key).properties["offset"],
        0
    );
}

#[test]
fn the_module_must_be_in_the_file() {
    let found = graph(JSON, "ENGINE2.DLL");
    let build = node(&found, "module:engine2.dll/global:dwBuildNumber");
    assert_eq!(build.properties["rva"], 256);
    assert_eq!(found.nodes.len(), 3);
    for module in ["server.dll", "client", "client_dll", ""] {
        let error = parse(JSON.as_bytes(), module).unwrap_err();
        assert_eq!(error.code.to_string(), "ArtifactModuleConflict", "{module}");
    }
    // A module that the dumper found nothing of is only a fault if it is the one asked for.
    let text = changed(JSON, "\"dwBuildNumber\": 256", "");
    graph(&text, "client.dll");
    let error = parse(text.as_bytes(), "engine2.dll").unwrap_err();
    assert_eq!(error.code.to_string(), "Source2RootsInvalid");
}

#[test]
fn what_is_there_twice_is_refused() {
    for (text, from, to) in [
        // Also if both are the same.
        (
            JSON,
            "\"dwEntityList\": 4096",
            "\"dwEntityList\": 4096, \"dwEntityList\": 4096",
        ),
        (
            JSON,
            "\"dwEntityList\": 4096",
            "\"dwEntityList\": 4096, \"dwEntityList\": 1",
        ),
        (JSON, "engine2.dll", "client.dll"),
        (JSON, "engine2.dll", "Client.dll"),
        (HEADER, "dwLocalPlayerPawn", "dwEntityList"),
        (HEADER, "namespace client_dll", "namespace server_dll"),
    ] {
        assert_eq!(
            code(&changed(text, from, to)),
            "Source2RootsContradictory",
            "{to}"
        );
    }
    let text = changed(HEADER, "Module: engine2.dll", "Module: client.dll");
    let text = changed(&text, "engine2_dll", "client_dll");
    assert_eq!(code(&text), "Source2RootsContradictory");
}

#[test]
fn addresses_without_their_base_are_refused() {
    for value in [
        "2147483648",
        "5368713216",
        "140694538682368",
        "18446744073709551615",
    ] {
        let text = changed(JSON, "8192", value);
        assert_eq!(code(&text), "Source2RootsAbsolute", "{value}");
        // Also when it is of a module that was not asked for.
        let text = changed(JSON, "256", value);
        assert_eq!(code(&text), "Source2RootsAbsolute", "{value}");
    }
    for value in ["0x80000000", "0x7FF612340000", "0x10000000000000000"] {
        let text = changed(HEADER, "0x2000", value);
        assert_eq!(code(&text), "Source2RootsAbsolute", "{value}");
    }
    graph(&changed(JSON, "8192", "2147483647"), "client.dll");
}

#[test]
fn every_cut_of_a_file_is_refused() {
    for text in [JSON, HEADER] {
        let whole = text.trim_end();
        for end in 0..whole.len() {
            let error = parse(&whole.as_bytes()[..end], "client.dll").unwrap_err();
            assert_eq!(error.code.to_string(), "Source2RootsInvalid", "{end}");
        }
        graph(whole, "client.dll");
    }
}

#[test]
fn malformed_files_are_refused() {
    for value in [
        "0",
        "-1",
        "1.5",
        "1e3",
        "\"0x2000\"",
        "null",
        "{}",
        "[1]",
        "99999999999999999999999",
    ] {
        let text = changed(JSON, "8192", value);
        assert_eq!(code(&text), "Source2RootsInvalid", "{value}");
    }
    for text in [
        "",
        "{}",
        "[]",
        "null",
        "{\"client.dll\": 1}",
        "{\"client\": {\"dwA\": 1}}",
    ] {
        assert_eq!(code(text), "Source2RootsInvalid", "{text}");
    }
    assert_eq!(code(&format!("{JSON}{{}}")), "Source2RootsInvalid");
    assert_eq!(
        code(&changed(JSON, "dwViewMatrix", "dwView Matrix")),
        "Source2RootsInvalid"
    );
    for (from, to) in [
        ("0x2000", "0x"),
        ("0x2000", "-0x2000"),
        ("0x2000", "0x0"),
        ("0x2000;", "0x2000"),
        ("0x2000", "base + 0x2000"),
        ("        // Module: client.dll\n", ""),
        ("Module: client.dll", "Module: ../client.dll"),
        ("#pragma once", "int x;"),
    ] {
        assert_eq!(
            code(&changed(HEADER, from, to)),
            "Source2RootsInvalid",
            "{to}"
        );
    }
    assert_eq!(code(&format!("{HEADER}}}")), "Source2RootsInvalid");
    assert_eq!(code(&format!("{HEADER}{HEADER}")), "Source2RootsInvalid");
    let error = parse(b"{\"\xff", "client.dll").unwrap_err();
    assert_eq!(error.code.to_string(), "Source2RootsInvalid");
}

#[test]
fn the_other_files_of_the_dumper_are_refused() {
    for text in [
        r#"{"client.dll": {"attack": 4096, "jump": 8192}}"#,
        r#"{"client.dll": {"Source2Client002": 4096}}"#,
        r#"{"client.dll": {"classes": {"CPawn": {"fields": {"m_team": 8}}}, "enums": {}}}"#,
        &changed(HEADER, "namespace offsets", "namespace buttons"),
    ] {
        assert!(!is_source2_roots(text.as_bytes()), "{text}");
        assert_eq!(code(text), "Source2RootsUnsupported", "{text}");
    }
}

#[test]
fn files_over_a_limit_are_refused() {
    let spaces = " ".repeat(MAX_FILE_BYTES);
    assert_eq!(code(&format!("{JSON}{spaces}")), "Source2RootsTooLarge");
    let offsets: Vec<_> = (0..=MAX_OFFSETS).map(|n| format!("\"dwA{n}\":1")).collect();
    let text = format!("{{\"client.dll\":{{{}}}}}", offsets.join(","));
    assert_eq!(code(&text), "Source2RootsTooLarge");
    let modules: Vec<_> = (0..=MAX_MODULES)
        .map(|n| format!("\"m{n}.dll\":{{}}"))
        .collect();
    assert_eq!(
        code(&format!("{{{}}}", modules.join(","))),
        "Source2RootsTooLarge"
    );
    let long = changed(JSON, "dwViewMatrix", &format!("dw{}", "A".repeat(200)));
    assert_eq!(code(&long), "Source2RootsTooLarge");
}

#[test]
fn a_file_is_known_by_its_beginning_or_name() {
    let unsigned = HEADER.split_once("\n\n").unwrap().1;
    for text in [JSON, HEADER, unsigned, &JSON.replace([' ', '\n'], "")] {
        assert!(is_source2_roots(text.as_bytes()), "{text}");
        graph(text, "client.dll");
    }
    assert!(is_source2_roots(HEADER.replace('\n', "\r\n").as_bytes()));
    for text in [
        "",
        "{",
        "{\"client.dll\"",
        "{\"engine\": {\"dwA\": 1}}",
        "{\"client.dll\": {}}",
        "// Generated using https://github.com/a2x/cs2-dumper\n",
        "namespace offsets {",
    ] {
        assert!(!is_source2_roots(text.as_bytes()), "{text}");
    }
    assert!(is_source2_roots_name("Offsets.JSON") && is_source2_roots_name("offsets.hpp"));
    assert!(!is_source2_roots_name("my-offsets.json") && !is_source2_roots_name("offsets.rs"));
}
