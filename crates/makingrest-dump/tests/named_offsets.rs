//! The graphs of plain lists of named numbers. Every file is made here, and none is of a game.

use makingrest_dump::named_offsets::{
    MAX_ENTRIES, MAX_FILE_BYTES, MAX_NAME_BYTES, OffsetMode, parse,
};
use makingrest_dump::registry::Projection;
use serde_json::{Value, json};

const BOTH: [OffsetMode; 2] = [OffsetMode::Rva, OffsetMode::Offset];

const TEXT: &str = "\u{feff}; made by hand\r
build_number = 4096\r
\r
[Globals] # the roots\r
EntityList=0xA2B30\r
LocalPlayer: 0X2000 // a comment\r
view-matrix.main\t12288\r
\r
// the same name in another section\r
[Local Player]\r
EntityList = 0x10 ; a comment\r
C_Player::m_iHealth: 0x20\r
";

#[track_caller]
fn graph(text: &str, mode: OffsetMode) -> Projection {
    parse(text.as_bytes(), "Game.exe", mode).unwrap()
}

#[track_caller]
fn code(text: impl AsRef<[u8]>, mode: OffsetMode) -> String {
    let error = parse(text.as_ref(), "Game.exe", mode).unwrap_err();
    error.code.to_string()
}

#[track_caller]
fn node(graph: &Projection, key: &str) -> (String, String, Value) {
    let found = graph.nodes.iter().find(|node| node.key == key);
    let found = found.unwrap_or_else(|| panic!("no {key}"));
    (
        found.class.clone(),
        found.name.clone(),
        json!(found.properties),
    )
}

fn codes(graph: &Projection) -> Vec<&str> {
    graph.diagnostics.iter().map(|one| &*one.code).collect()
}

#[test]
fn every_value_is_an_rva_or_every_one_is_an_offset() {
    for (mode, class, kind, number) in [
        (OffsetMode::Rva, "global", "global", "rva"),
        (OffsetMode::Offset, "global_member", "member", "offset"),
    ] {
        let graph = graph(TEXT, mode);
        assert_eq!(
            node(&graph, "offsets").2,
            json!({"file_bytes": TEXT.len(), "offset_mode": number, "section_count": 2,
                   "entry_count": 6})
        );
        for (section, name, value) in [
            (None, "build_number", 4096),
            (Some("Globals"), "EntityList", 0xa2b30),
            (Some("Globals"), "LocalPlayer", 0x2000),
            (Some("Globals"), "view-matrix.main", 12288),
            (Some("Local Player"), "EntityList", 0x10),
            (Some("Local Player"), "C_Player::m_iHealth", 0x20),
        ] {
            let mut properties = json!({"module": "Game.exe", "symbol": name});
            properties[number] = json!(value);
            let mut owner = "module:Game.exe".to_string();
            if let Some(section) = section {
                properties["section"] = json!(section);
                owner = format!("{owner}/section:{section}");
            }
            let key = format!("{owner}/{kind}:{name}");
            assert_eq!(node(&graph, &key), (class.into(), name.into(), properties));
            assert!(
                graph
                    .edges
                    .iter()
                    .any(|one| one.from == owner && one.to == key && one.kind == "contains")
            );
        }
        assert_eq!((graph.nodes.len(), graph.edges.len()), (10, 9));
        assert_eq!(codes(&graph), ["no_binary_identity", "offset_mode_given"]);
    }
}

#[test]
fn the_same_arguments_give_the_same_graph() {
    for mode in BOTH {
        assert_eq!(graph(TEXT, mode), graph(TEXT, mode));
    }
}

#[test]
fn a_line_that_is_not_understood_refuses_the_file() {
    for line in [
        "Health",
        "= 0x10",
        ": 0x10",
        "a =",
        "a :",
        "a = = 0x10",
        "a == 0x10",
        "a := 0x10",
        "a -> 0x10",
        "a = 0x10 0x20",
        "a = 0x10;",
        "a = 0x10;0x20",
        "a = 0x10, b = 0x20",
        "a = 0x",
        "a = 0xg",
        "a = 1A2B",
        "a = 10h",
        "a = 00401000",
        "a = +16",
        "a = 1_000",
        "a = 16.0",
        "a = \"16\"",
        "a = b",
        "a = 0x10 + 0x20",
        "a = -16",
        "a = -0x10",
        "a -16",
        "1a = 16",
        "a- = 16",
        "a:: = 16",
        "a:b = 16",
        "a b = 16",
        "é = 16",
        "a = 1６",
        "#define a 0x10\nb",
        "constexpr auto a = 0x10",
        "the player has 100 health",
        "{\"a\": 16}",
        "<a>16</a>",
        "[]",
        "[ ]",
        "[a",
        "[a]]",
        "[a  b]",
        "[a] b = 16",
        "[a/b]",
    ] {
        for mode in BOTH {
            let text = format!("first = 0x1000\n{line}\n");
            assert_eq!(code(&text, mode), "NamedOffsetsInvalid", "{line}");
        }
    }
}

#[test]
fn a_file_without_values_is_refused() {
    for text in [
        "",
        "\u{feff}",
        " \r\n\t\n",
        "; a = 16\n# b\n// c",
        "[a]\n[b]",
    ] {
        for mode in BOTH {
            assert_eq!(code(text, mode), "NamedOffsetsInvalid", "{text:?}");
        }
    }
    assert_eq!(
        code(b"a = 16\n\xff", OffsetMode::Rva),
        "NamedOffsetsInvalid"
    );
    let utf16: Vec<u8> = "a = 16".encode_utf16().flat_map(u16::to_le_bytes).collect();
    assert_eq!(code(utf16, OffsetMode::Rva), "NamedOffsetsInvalid");
}

#[test]
fn what_is_there_twice_is_refused() {
    for text in [
        "a = 16\na = 32",
        "a = 16\na: 0x10",
        "[s]\na = 16\nb = 16\na 16",
        "[s]\na = 16\n[t]\na = 16\n[s]\nb = 16",
    ] {
        for mode in BOTH {
            assert_eq!(code(text, mode), "NamedOffsetsContradictory", "{text}");
        }
    }
    // Two names can be of one place, and names can differ in case.
    for mode in BOTH {
        graph("a = 16\nb = 16\nA = 16\n[s]\na = 16", mode);
    }
}

#[test]
fn a_value_that_is_relative_to_nothing_is_refused() {
    for value in [
        "0x80000000",
        "2147483648",
        "0x140001000",
        "0x7FF612340000",
        "0xFFFFFFFFFFFFFFFF",
        "0x10000000000000000",
        "99999999999999999999999",
    ] {
        let text = format!("a = {value}");
        assert_eq!(code(&text, OffsetMode::Rva), "NamedOffsetsAbsolute");
        assert_eq!(code(&text, OffsetMode::Offset), "NamedOffsetsOverflow");
    }
    for mode in BOTH {
        graph("a = 0x7FFFFFFF", mode);
    }
    // The first field of an object is at 0, but no global is.
    assert_eq!(code("a = 0", OffsetMode::Rva), "NamedOffsetsInvalid");
    let first = graph("a = 0", OffsetMode::Offset);
    assert_eq!(node(&first, "module:Game.exe/member:a").2["offset"], 0);
}

#[test]
fn what_is_unlikely_is_noted() {
    let text = "[a]\n[b]\nc = 0x100001";
    assert!(codes(&graph(text, OffsetMode::Rva)).contains(&"empty_section"));
    assert!(!codes(&graph(text, OffsetMode::Rva)).contains(&"unlikely_offset"));
    assert!(codes(&graph(text, OffsetMode::Offset)).contains(&"unlikely_offset"));
}

#[test]
fn a_file_that_is_too_large_is_refused() {
    let many = |count: usize| -> String { (0..count).map(|at| format!("a{at} 16\n")).collect() };
    let name = |length: usize| format!("{} = 16", "a".repeat(length));
    for text in [
        " ".repeat(MAX_FILE_BYTES + 1),
        many(MAX_ENTRIES + 1),
        name(MAX_NAME_BYTES + 1),
        format!("[{}]\na = 16", "a".repeat(MAX_NAME_BYTES + 1)),
    ] {
        assert_eq!(code(&text, OffsetMode::Rva), "NamedOffsetsTooLarge");
    }
    graph(&many(MAX_ENTRIES), OffsetMode::Rva);
    graph(&name(MAX_NAME_BYTES), OffsetMode::Rva);
}

#[test]
fn the_module_is_a_file_name() {
    for module in ["", " ", "C:\\Game\\Game.exe", "bin/Game.exe"] {
        let error = parse(b"a = 16", module, OffsetMode::Rva).unwrap_err();
        assert_eq!(error.code.to_string(), "InvalidArgument");
    }
    let found = parse(b"a = 16", "My Game.exe", OffsetMode::Rva).unwrap();
    assert_eq!(node(&found, "module:My Game.exe/global:a").2["rva"], 16);
}

#[test]
fn an_error_has_the_line_but_does_not_repeat_it() {
    let error = parse(b"a = 16\n\nsecret = x", "Game.exe", OffsetMode::Rva).unwrap_err();
    let shown = format!("{error:?}");
    assert!(shown.contains("line 3"), "{shown}");
    assert!(!shown.contains("secret"), "{shown}");
}
