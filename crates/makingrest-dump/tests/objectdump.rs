//! The graph of an object dump of UE4SS. Every file is made here, and none is of a game.

use makingrest_bindb::registry::Node;
use makingrest_dump::objectdump::{
    AddressMode, MAX_FILE_BYTES, is_objectdump, is_objectdump_name, parse,
};
use makingrest_dump::registry::Projection;
use serde_json::{Value, json};
use std::fmt::Write;

/// Writes lines as `ObjectToString.cpp` does.
#[derive(Default, Clone)]
struct Dump {
    text: String,
    below_425: bool,
}

const CLASS_CLASS: u64 = 0x1010;
const PACKAGE: u64 = 0x1000;
const THING: u64 = 0x1100;
const PAWN: u64 = 0x1200;
const MODE: u64 = 0x1300;
const VECTOR: u64 = 0x1400;
const FIRE: u64 = 0x1500;
const FIRE_CODE: u64 = 0x7FF6_1234_1000;

impl Dump {
    fn object(&mut self, address: u64, names: &str, class: u64, outer: u64, more: &str) {
        writeln!(
            self.text,
            "[{address:016X}] {names} [n: 1A] [c: {class:016X}] [or: {outer:016X}]{more}"
        )
        .unwrap();
    }

    fn inner(&mut self, address: u64, names: &str, offset: i32, owner: u64, more: &str) {
        write!(
            self.text,
            "[{address:016X}] {names} [o: {offset:X}] [n: 2B] [c: 0000000000000077]"
        )
        .unwrap();
        if !self.below_425 {
            write!(self.text, " [owr: {owner:016X}]").unwrap();
        }
        self.text += more;
    }

    fn property(&mut self, address: u64, names: &str, offset: i32, owner: u64, more: &str) {
        self.inner(address, names, offset, owner, more);
        self.text += "\n";
    }

    fn parse(&self, mode: AddressMode) -> Projection {
        parse(self.text.as_bytes(), mode).unwrap().graph
    }
}

fn tag(name: &str, address: u64) -> String {
    format!(" [{name}: {address:016X}]")
}

fn file(below_425: bool) -> Dump {
    let mut out = Dump {
        below_425,
        ..Dump::default()
    };
    let none = tag("sps", 0);
    out.object(PACKAGE, "Package /Script/Game", 0, 0, "");
    out.object(
        CLASS_CLASS,
        "Class /Script/Game.Class",
        CLASS_CLASS,
        PACKAGE,
        &none,
    );
    out.object(
        THING,
        "Class /Script/Game.Thing",
        CLASS_CLASS,
        PACKAGE,
        &none,
    );
    out.object(
        PAWN,
        "Class /Script/Game.Pawn",
        CLASS_CLASS,
        PACKAGE,
        &tag("sps", THING),
    );
    let pawn = "/Script/Game.Pawn";
    out.property(
        0x9000,
        &format!("ArrayProperty {pawn}:Targets"),
        0x28,
        PAWN,
        &tag("ai", 0x9010),
    );
    out.property(
        0x9010,
        &format!("ObjectProperty {pawn}:Targets.Targets"),
        0,
        0x9000,
        &tag("pc", THING),
    );
    out.property(
        0x9020,
        &format!("MapProperty {pawn}:Names"),
        0x38,
        PAWN,
        &[tag("kp", 0x9030), tag("vp", 0x9040)].concat(),
    );
    out.property(
        0x9030,
        &format!("NameProperty {pawn}:Names.Key"),
        0,
        0x9020,
        "",
    );
    // UE4SS has no writer for this type.
    writeln!(out.text, "DoubleProperty {pawn}:Names.Value").unwrap();
    out.property(
        0x9050,
        &format!("BoolProperty {pawn}:bDead"),
        0x88,
        PAWN,
        " [fm: 2] [bm: 2]",
    );
    out.property(
        0x9060,
        &format!("EnumProperty {pawn}:Mode"),
        0x89,
        PAWN,
        &tag("em", MODE),
    );
    out.property(
        0x9070,
        &format!("StructProperty {pawn}:Where"),
        0x90,
        PAWN,
        &tag("ss", VECTOR),
    );
    out.object(
        FIRE,
        &format!("Function {pawn}:Fire"),
        0,
        PAWN,
        &tag("f", FIRE_CODE),
    );
    out.property(
        0x9080,
        &format!("FloatProperty {pawn}:Fire.Power"),
        0,
        FIRE,
        "",
    );
    out.object(MODE, "Enum /Script/Game.EMode", 0, PACKAGE, "");
    out.text += "[0000000000000000] EMode::Idle [n: 5] [v: 0]\n";
    out.text += "[0000000000000000] EMode::None [n: 6] [v: -1]\n";
    out.object(
        VECTOR,
        "ScriptStruct /Script/Game.Vector",
        0,
        PACKAGE,
        &none,
    );
    out
}

fn key(space: &str, path: &str) -> String {
    format!("{space}:{}", path.replace('/', "%2F"))
}

#[track_caller]
fn node<'g>(graph: &'g Projection, key: &str) -> &'g Node {
    let found = graph.nodes.iter().find(|one| one.key == key);
    found.unwrap_or_else(|| panic!("no {key}"))
}

fn edges(graph: &Projection, kind: &str) -> Vec<(String, String)> {
    let of_kind = graph.edges.iter().filter(|one| one.kind == kind);
    of_kind
        .map(|one| (one.from.clone(), one.to.clone()))
        .collect()
}

fn has_code(graph: &Projection, code: &str) -> bool {
    graph.diagnostics.iter().any(|one| one.code == code)
}

#[track_caller]
fn refused(text: impl AsRef<[u8]>, code: &str) {
    let failure = parse(text.as_ref(), AddressMode::Auto).unwrap_err();
    assert_eq!(failure.code, code, "{failure:?}");
}

const PAWN_PATH: &str = "/Script/Game.Pawn";

#[test]
fn objects_and_properties_are_linked_by_what_the_addresses_are_of() {
    let graph = file(false).parse(AddressMode::Auto);
    let object = |path: &str| key("object", path);
    let property = |name: &str| key("property", &format!("{PAWN_PATH}:{name}"));
    let pawn = object(PAWN_PATH);
    let has = |kind: &str, from: &str, to: &str| {
        let found = edges(&graph, kind);
        assert!(
            found.contains(&(from.into(), to.into())),
            "{kind}: {found:?}"
        );
    };
    has("contains", "objectdump", &object("/Script/Game"));
    has("contains", &object("/Script/Game"), &pawn);
    has("contains", &pawn, &property("Targets"));
    has("contains", &pawn, &object("/Script/Game.Pawn:Fire"));
    has(
        "contains",
        &object("/Script/Game.Pawn:Fire"),
        &property("Fire.Power"),
    );
    has("inherits", &pawn, &object("/Script/Game.Thing"));
    has("instance_of", &pawn, &object("/Script/Game.Class"));
    has("inner", &property("Targets"), &property("Targets.Targets"));
    has("key", &property("Names"), &property("Names.Key"));
    has("value", &property("Names"), &property("Names.Value"));
    has(
        "references",
        &property("Targets.Targets"),
        &object("/Script/Game.Thing"),
    );
    has(
        "references",
        &property("Mode"),
        &object("/Script/Game.EMode"),
    );
    has(
        "references",
        &property("Where"),
        &object("/Script/Game.Vector"),
    );

    let dead = node(&graph, &property("bDead"));
    assert_eq!(dead.class, "property");
    assert_eq!(dead.name, "bDead");
    let dead = json!(dead.properties);
    assert_eq!(dead["offset"], 0x88);
    assert_eq!(dead["offset_status"], "candidate");
    assert_eq!(dead["field_mask"], 2);
    let value = json!(node(&graph, &property("Names.Value")).properties);
    assert_eq!(value["name_only"], true);
    assert_eq!(value["offset"], Value::Null);
    let none = format!("{}/value:EMode::None", object("/Script/Game.EMode"));
    assert_eq!(json!(node(&graph, &none).properties)["value"], -1);
}

#[test]
fn addresses_are_neither_keys_nor_stored() {
    let first = file(false);
    let mut other = first.clone();
    for (from, to) in [
        ("0000000000001", "0000000ABCDE1"),
        ("0000000000009", "0000000ABCDE9"),
    ] {
        other.text = other.text.replace(from, to);
    }
    assert_ne!(first.text, other.text);
    let (first, other) = (
        first.parse(AddressMode::Auto),
        other.parse(AddressMode::Auto),
    );
    assert_eq!(first.edges, other.edges);
    let mut nodes = other.nodes;
    // Only the function has an address, which did not change. The document has the same size.
    nodes.sort_by(|a, b| a.key.cmp(&b.key));
    let mut expected = first.nodes;
    expected.sort_by(|a, b| a.key.cmp(&b.key));
    assert_eq!(expected, nodes);
}

#[test]
fn the_address_mode_is_never_guessed() {
    let absolute = file(false);
    let mut relative = absolute.clone();
    relative.text = relative
        .text
        .replace(&tag("f", FIRE_CODE), &tag("f", 0x1000));
    let fire = |dump: &Dump, mode| {
        let graph = dump.parse(mode);
        let fire = node(&graph, &key("object", "/Script/Game.Pawn:Fire"));
        (json!(fire.properties), graph)
    };
    for dump in [&absolute, &relative] {
        for (mode, code) in [
            (AddressMode::Auto, "address_mode_unknown"),
            (AddressMode::Absolute, "base_unknown"),
        ] {
            let (fire, graph) = fire(dump, mode);
            assert_eq!(fire["address_status"], "base_unknown");
            assert_eq!(fire["role"], "unknown");
            assert_eq!(fire["rva"], Value::Null);
            assert!(has_code(&graph, code), "{code}");
        }
    }
    let (found, _) = fire(&relative, AddressMode::Rva);
    assert_eq!(found["rva"], 0x1000);
    assert_eq!(found["address_status"], "image_relative");
    let failure = parse(absolute.text.as_bytes(), AddressMode::Rva).unwrap_err();
    assert_eq!(failure.code, "ObjectDumpContradictory");

    // An address of 0 from which the base was subtracted.
    relative.object(
        0x1600,
        "Function /Script/Game.Pawn:Null",
        0,
        PAWN,
        &tag("f", 0u64.wrapping_sub(0x1_4000_0000)),
    );
    let graph = relative.parse(AddressMode::Rva);
    let null = json!(node(&graph, &key("object", "/Script/Game.Pawn:Null")).properties);
    assert_eq!(null["address_status"], "outside_image");
    assert_eq!(null["rva"], Value::Null);
}

#[test]
fn repeated_lines_are_counted_and_other_fields_are_refused() {
    let mut dump = file(false);
    let power = "FloatProperty /Script/Game.Pawn:Fire.Power";
    dump.property(0x9080, power, 0, FIRE, "");
    dump.property(
        0x9000,
        "ArrayProperty /Script/Game.Pawn:Targets",
        0x28,
        PAWN,
        &tag("ai", 0x9010),
    );
    dump.property(
        0x9010,
        "ObjectProperty /Script/Game.Pawn:Targets.Targets",
        0,
        0x9000,
        &tag("pc", THING),
    );
    let graph = dump.parse(AddressMode::Auto);
    assert_eq!(
        graph.nodes.len(),
        file(false).parse(AddressMode::Auto).nodes.len()
    );
    for name in ["Fire.Power", "Targets", "Targets.Targets"] {
        let found = node(&graph, &key("property", &format!("{PAWN_PATH}:{name}")));
        assert_eq!(json!(found.properties)["line_occurrences"], 2, "{name}");
    }
    assert!(has_code(&graph, "repeated_line"));
    assert_eq!(graph, dump.parse(AddressMode::Auto));

    dump.property(0x9080, power, 4, FIRE, "");
    refused(&dump.text, "ObjectDumpContradictory");
}

#[test]
fn the_same_path_or_address_twice_is_kept_apart() {
    let mut dump = file(false);
    dump.object(
        0x1700,
        "Class /Script/Game.Thing",
        CLASS_CLASS,
        PACKAGE,
        &tag("sps", 0),
    );
    dump.object(THING, "Object /Script/Game.Reused", 0, PACKAGE, "");
    let graph = dump.parse(AddressMode::Auto);
    let second = format!("{}#2", key("object", "/Script/Game.Thing"));
    assert_eq!(json!(node(&graph, &second).properties)["occurrence"], 2);
    assert!(has_code(&graph, "duplicate_path"));
    assert!(has_code(&graph, "reused_address"));
    assert!(edges(&graph, "inherits").is_empty());
    let pawn = json!(node(&graph, &key("object", PAWN_PATH)).properties);
    assert_eq!(pawn["parent_resolution"], "unresolved");
}

#[test]
fn pointers_that_lead_nowhere_or_in_a_circle_have_no_edge() {
    let mut dump = Dump::default();
    dump.object(0x10, "Class /A.X", 0x999, 0x998, &tag("sps", 0x20));
    dump.object(0x20, "Class /A.Y", 0, 0, &tag("sps", 0x10));
    dump.object(0x30, "Class /A.Z", 0, 0, &tag("sps", 0x997));
    dump.property(0x40, "ObjectProperty /A.Z:P", 8, 0x30, &tag("pc", 0x996));
    dump.property(0x50, "ObjectProperty /A.Z:Q", 8, 0x30, &tag("pc", 0x40));
    let graph = dump.parse(AddressMode::Auto);
    for kind in ["inherits", "references", "instance_of"] {
        assert!(edges(&graph, kind).is_empty(), "{kind}");
    }
    for code in [
        "cyclic_parent",
        "unresolved_parent",
        "unresolved_outer",
        "unresolved_class",
        "unresolved_reference",
        "mismatched_pointer",
    ] {
        assert!(has_code(&graph, code), "{code}");
    }
}

#[test]
fn a_dump_before_unreal_4_25_has_its_owners_from_the_paths() {
    let graph = file(true).parse(AddressMode::Auto);
    assert!(has_code(&graph, "inferred_outer"));
    assert_eq!(
        edges(&graph, "contains"),
        edges(&file(false).parse(AddressMode::Auto), "contains")
    );
    let mut mixed = file(true);
    mixed.below_425 = false;
    mixed.property(0x9090, "IntProperty /Script/Game.Pawn:More", 0, PAWN, "");
    refused(&mixed.text, "ObjectDumpContradictory");
}

#[test]
fn a_map_in_an_array_is_read_from_one_line() {
    let mut dump = file(false);
    let maps = "/Script/Game.Pawn:Maps";
    dump.property(
        0xA000,
        &format!("ArrayProperty {maps}"),
        0xA0,
        PAWN,
        &tag("ai", 0xA010),
    );
    dump.property(
        0xA010,
        &format!("MapProperty {maps}.Maps"),
        0,
        0xA000,
        &[tag("kp", 0xA020), tag("vp", 0xA030)].concat(),
    );
    dump.inner(
        0xA020,
        &format!("NameProperty {maps}.Maps.Key"),
        0,
        0xA010,
        "",
    );
    dump.property(
        0xA030,
        &format!("IntProperty {maps}.Maps.Value"),
        8,
        0xA010,
        "",
    );
    let graph = dump.parse(AddressMode::Auto);
    let map = key("property", &format!("{maps}.Maps"));
    for (kind, name) in [("key", "Key"), ("value", "Value")] {
        let to = key("property", &format!("{maps}.Maps.{name}"));
        assert!(edges(&graph, kind).contains(&(map.clone(), to)), "{kind}");
    }
}

#[test]
fn a_damaged_file_is_refused_as_a_whole() {
    let text = file(false).text;
    refused("", "ObjectDumpInvalid");
    refused("\n", "ObjectDumpInvalid");
    refused(b"\xff\xfe[\x000\x00", "ObjectDumpUnsupported");
    refused(b"[0000000000001000] Package /\xff\n", "ObjectDumpInvalid");
    // Every cut inside of a line.
    for end in (1..text.len()).filter(|&end| text.as_bytes()[end - 1] != b'\n') {
        refused(&text[..end], "ObjectDumpInvalid");
    }
    for (from, to) in [
        ("[o: 28]", "[o: XX]"),
        ("[o: 28]", "[o: 1FFFFFFFF]"),
        (" [o: 28]", ""),
        ("[n: 2B]", "[zz: 2B]"),
        ("[fm: 2] [bm: 2]", "[bm: 2] [fm: 2]"),
        ("[0000000000009010]", "[0000000000009011]"),
        ("[0000000000001200]", "[0000000000000000]"),
        ("[0000000000001200]", "[1200]"),
        ("Class /Script/Game.Pawn ", "Class "),
        ("[v: -1]", "[v: x]"),
        ("Game.Pawn ", "Game.\u{7}Pawn "),
    ] {
        assert!(text.contains(from), "{from}");
        refused(text.replacen(from, to, 1), "ObjectDumpInvalid");
    }
    // The inner property of an array is missing at the end, and a value without an enum.
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    refused(lines[..5].concat(), "ObjectDumpInvalid");
    refused(
        [lines[0], "[0000000000000000] A [n: 1] [v: 1]\n"].concat(),
        "ObjectDumpInvalid",
    );
}

#[test]
fn what_is_too_large_is_refused() {
    refused(vec![b'a'; MAX_FILE_BYTES + 1], "ObjectDumpTooLarge");
    let mut long = Dump::default();
    long.object(1, &format!("Package /{}", "a".repeat(2000)), 0, 0, "");
    refused(&long.text, "ObjectDumpTooLarge");
    let mut line = Dump::default();
    line.object(1, &format!("Package /{}", "a".repeat(9000)), 0, 0, "");
    refused(&line.text, "ObjectDumpTooLarge");
    let mut many = Dump::default();
    for address in 1..=250_001 {
        many.object(address, &format!("Object /{address}"), 0, 0, "");
    }
    refused(&many.text, "ObjectDumpTooLarge");
    let same =
        "[0000000000000001] Package /A [n: 1] [c: 0000000000000000] [or: 0000000000000000]\n";
    let short = "[0000000000000000] A [n: 1] [v: 1]\n";
    let lines = [
        "[0000000000000001] Enum /A [n: 1] [c: 0000000000000000] [or: 0000000000000000]\n",
        &short.repeat(1_000_000),
    ];
    refused(lines.concat(), "ObjectDumpTooLarge");
    // A line that is there often is one node.
    let graph = parse(same.repeat(1000).as_bytes(), AddressMode::Auto).unwrap();
    assert_eq!(graph.graph.nodes.len(), 2);
    assert!(!graph.has_layout);
}

#[test]
fn a_dump_is_known_by_its_first_line_or_name() {
    let text = file(false).text;
    assert!(is_objectdump(text.as_bytes()));
    assert!(is_objectdump(format!("\u{feff}{text}").as_bytes()));
    let windows = text.replace('\n', "\r\n");
    assert!(is_objectdump(windows.as_bytes()));
    assert!(parse(windows.as_bytes(), AddressMode::Auto).is_ok());
    for other in [
        "",
        "{}",
        "[0000000000001000] hello\n",
        "class A { int b; };",
    ] {
        assert!(!is_objectdump(other.as_bytes()), "{other}");
    }
    assert!(is_objectdump_name("ue4ss_objectdump.txt"));
    assert!(!is_objectdump_name("dump.txt"));
}
