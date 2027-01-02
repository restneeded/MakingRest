//! The graph of IDA mappings. Every file is made here, and none is of a game.

use makingrest_bindb::registry::{Edge, Node};
use makingrest_dump::idamap::{is_idamap, parse};
use makingrest_dump::registry::Projection;
use serde_json::{Value, json};

const NONE: u32 = u32::MAX;

/// The type, name, offset, size, array size, whether it is a pointer, and the bit.
type Member<'a> = (&'a str, &'a str, i32, i32, i32, u8, u8);

fn u32s(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_le_bytes()).collect()
}

fn i32s(values: &[i32]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_le_bytes()).collect()
}

#[derive(Clone, Default)]
struct Writer {
    strings: Vec<u8>,
    enums: Vec<Vec<u8>>,
    structs: Vec<Vec<u8>>,
    globals: Vec<Vec<u8>>,
    vtables: Vec<Vec<u8>>,
    functions: Vec<Vec<u8>>,
}

impl Writer {
    fn text(&mut self, text: impl AsRef<[u8]>) -> u32 {
        let at = self.strings.len() as u32;
        let text = text.as_ref();
        self.strings.extend((text.len() as u16).to_le_bytes());
        self.strings.extend(text);
        at
    }

    fn add_enum(&mut self, name: &str, size: u8, values: &[(&str, i64)]) {
        let mut out = u32s(&[self.text(name)]);
        out.push(size);
        out.extend(i32s(&[values.len() as i32]));
        for (name, value) in values {
            out.extend(u32s(&[self.text(name)]));
            out.extend(value.to_le_bytes());
        }
        self.enums.push(out);
    }

    fn add_struct(&mut self, name: &str, parent: Option<&str>, size: i32, members: &[Member]) {
        let name = self.text(name);
        let parent = parent.map_or(NONE, |parent| self.text(parent));
        let mut out = u32s(&[name, parent]);
        out.extend(i32s(&[size, 8, members.len() as i32]));
        for (ty, name, offset, size, dim, pointer, bit) in members {
            out.extend(u32s(&[self.text(ty), self.text(name)]));
            out.extend(i32s(&[*offset, *size, *dim]));
            out.extend([*pointer, *bit]);
        }
        self.structs.push(out);
    }

    fn global(&mut self, name: &str, ty: &str, rva: u32) {
        let record = [rva, self.text(ty), self.text(name)];
        self.globals.push(u32s(&record));
    }

    fn vtable(&mut self, name: &str, rva: u32) {
        let record = [rva, NONE, self.text(name)];
        self.vtables.push(u32s(&record));
    }

    fn function(&mut self, symbol: &str, name: &str, rva: u32, cpp: &str, fallback: &str) {
        let (symbol, name) = (self.text(symbol), self.text(name));
        let record = [symbol, name, rva, self.text(cpp), self.text(fallback)];
        self.functions.push(u32s(&record));
    }

    fn file(&self) -> Vec<u8> {
        let mut header = vec![0xd7, 2, 0];
        let mut data = self.strings.clone();
        header.extend(u32s(&[data.len() as u32, 51]));
        for section in [
            &self.enums,
            &self.structs,
            &self.globals,
            &self.vtables,
            &self.functions,
        ] {
            header.extend(u32s(&[section.len() as u32, 51 + data.len() as u32]));
            data.extend(section.concat());
        }
        [header, data].concat()
    }

    #[track_caller]
    fn graph(&self) -> Projection {
        parse(&self.file()).unwrap().graph
    }

    #[track_caller]
    fn refused(&self, code: &str) {
        refused(&self.file(), code);
    }
}

fn sample() -> Writer {
    let mut out = Writer::default();
    out.add_enum("EState", 1, &[("Idle", 0), ("Busy", -1)]);
    out.add_struct("UObject", None, 0x28, &[]);
    out.add_struct(
        "AActor",
        Some("UObject"),
        0x40,
        &[
            ("class UObject", "Owner", 0x28, 8, 1, 1, 0xff),
            ("int32", "Ammo", 0x30, 4, 2, 0, 0xff),
            ("uint8", "bHidden", 0x38, 1, 1, 0, 3),
        ],
    );
    out.global("GObjects", "TUObjectArray", 0x5000);
    out.global("GNames", "FNamePool", 0);
    out.vtable("AActor_VFT", 0x4000);
    out.function(
        "_ZN6AActor8execFireEv",
        "AActor::Fire",
        0x1000,
        "bool Fire(AActor* This, int32 Count)",
        "bool\x1f0\x1f0\x1eint32\x1fCount\x1f0\x1f1",
    );
    out
}

#[track_caller]
fn node<'a>(graph: &'a Projection, key: &str) -> &'a Node {
    let found = graph.nodes.iter().find(|node| node.key == key);
    found.unwrap_or_else(|| panic!("no {key}"))
}

#[track_caller]
fn properties(graph: &Projection, key: &str) -> Value {
    json!(node(graph, key).properties)
}

fn targets<'a>(graph: &'a Projection, from: &str, kind: &str) -> Vec<&'a str> {
    let mut found: Vec<&Edge> = graph
        .edges
        .iter()
        .filter(|edge| edge.from == from && edge.kind == kind)
        .collect();
    found.sort_by_key(|edge| edge.ordinal);
    found.iter().map(|edge| edge.to.as_str()).collect()
}

/// The diagnostics but the one that every file has.
fn problems(graph: &Projection) -> Vec<(&str, &str)> {
    graph
        .diagnostics
        .iter()
        .filter(|one| one.code != "no_binary_identity")
        .map(|one| (one.code.as_str(), one.subject.as_deref().unwrap_or("")))
        .collect()
}

#[track_caller]
fn refused(bytes: &[u8], code: &str) {
    match parse(bytes) {
        Ok(_) => panic!("it was read"),
        Err(e) => assert_eq!(e.code, code, "{e:?}"),
    }
}

#[test]
fn names_are_tied_to_addresses_and_types() {
    let bytes = sample().file();
    assert!(is_idamap(&bytes));
    let found = parse(&bytes).unwrap();
    assert_eq!(found, parse(&bytes).unwrap());
    assert_eq!(found.version, "2");
    let graph = found.graph;
    assert_eq!(
        targets(&graph, "idamap", "contains"),
        [
            "enum:EState",
            "type:UObject",
            "type:AActor",
            "global:GObjects",
            "global:GNames",
            "vtable:AActor_VFT",
            "function:AActor::Fire",
        ]
    );
    assert_eq!(
        properties(&graph, "function:AActor::Fire"),
        json!({"rva": 0x1000, "symbol": "_ZN6AActor8execFireEv", "role": "exec_thunk",
               "owner": "AActor", "owner_resolution": "exact",
               "cpp_signature": "bool Fire(AActor* This, int32 Count)",
               "signature": {
                   "returns": {"type": "bool", "pointer": false}, "static": false,
                   "parameters": [
                       {"type": "int32", "name": "Count", "pointer": false, "array_dim": 1}]}})
    );
    assert_eq!(
        properties(&graph, "vtable:AActor_VFT"),
        json!({"rva": 0x4000, "symbol": "AActor_VFT", "owner": "AActor",
               "owner_resolution": "exact"})
    );
    assert_eq!(
        properties(&graph, "global:GObjects"),
        json!({"rva": 0x5000, "symbol": "GObjects", "type": "TUObjectArray"})
    );
    for (kind, to) in [
        ("inherits", "type:UObject"),
        ("has_vtable", "vtable:AActor_VFT"),
        ("has_function", "function:AActor::Fire"),
    ] {
        assert_eq!(targets(&graph, "type:AActor", kind), [to]);
    }
    assert_eq!(
        properties(&graph, "type:AActor"),
        json!({"size": 0x40, "alignment": 8, "parent": "UObject", "parent_resolution": "exact"})
    );
    assert_eq!(
        properties(&graph, "type:AActor/field:bHidden"),
        json!({"type": "uint8", "offset": 0x38, "size": 1, "array_dim": 1, "pointer": false,
               "bit": 3})
    );
    assert_eq!(properties(&graph, "enum:EState/value:Busy")["value"], -1);
    // An address that was not found is not one of 0.
    assert!(!node(&graph, "global:GNames").properties.contains_key("rva"));
    assert_eq!(problems(&graph), [("missing_address", "global:GNames")]);
    assert_eq!(graph.diagnostics[0].code, "no_binary_identity");
}

#[test]
fn types_of_one_name_are_kept_as_ambiguous() {
    let mut writer = Writer::default();
    writer.add_struct("AFoo", None, 8, &[]);
    writer.add_struct("AFoo", None, 16, &[]);
    writer.add_struct("ABar", Some("AFoo"), 16, &[]);
    writer.vtable("AFoo_VFT", 0x10);
    writer.vtable("AFoo_VFT", 0x20);
    writer.function(
        "_ZN4AFoo5execAEv",
        "One_AFoo::A",
        0x30,
        "",
        "void\x1f0\x1f1",
    );
    writer.function(
        "_ZN4ABar5execAEv",
        "Two_ABar::A",
        0x40,
        "",
        "void\x1f0\x1f1",
    );
    writer.function("_ZN4AOff5execAEv", "AOff::A", 0x50, "", "void\x1f0\x1f1");
    let graph = writer.graph();
    assert_eq!(properties(&graph, "type:AFoo#2")["size"], 16);
    assert_eq!(properties(&graph, "vtable:AFoo_VFT#2")["rva"], 0x20);
    assert_eq!(properties(&graph, "type:ABar")["parent_candidates"], 2);
    for (key, resolution) in [
        ("vtable:AFoo_VFT", "ambiguous"),
        ("function:One_AFoo::A", "ambiguous"),
        ("function:Two_ABar::A", "inferred"),
        ("function:AOff::A", "unresolved"),
    ] {
        let found = properties(&graph, key);
        assert_eq!(found["owner_resolution"], resolution, "{key}");
    }
    let edges: Vec<&Edge> = graph
        .edges
        .iter()
        .filter(|e| e.kind != "contains")
        .collect();
    assert_eq!(edges.len(), 1, "{edges:?}");
    assert_eq!(edges[0].from, "type:ABar");
    assert_eq!(
        problems(&graph),
        [
            ("duplicate_type", "type:AFoo"),
            ("duplicate_vtable", "vtable:AFoo_VFT"),
            ("ambiguous_parent", "type:ABar"),
            ("ambiguous_owner", "vtable:AFoo_VFT"),
            ("ambiguous_owner", "vtable:AFoo_VFT#2"),
            ("ambiguous_owner", "function:One_AFoo::A"),
            ("inferred_owner", "function:Two_ABar::A"),
            ("unresolved_owner", "function:AOff::A"),
        ]
    );
    // There is no third type for it.
    writer.vtable("AFoo_VFT", 0x60);
    writer.refused("IdamapContradictory");
}

#[test]
fn contradictions_are_refused() {
    let with = |change: fn(&mut Writer)| {
        let mut writer = sample();
        change(&mut writer);
        writer.refused("IdamapContradictory");
    };
    with(|w| w.global("GObjects", "TUObjectArray", 0x6000));
    with(|w| w.global("GWorld", "UWorld*", 0x5000));
    with(|w| w.vtable("AActor_VFT", 0x6000));
    with(|w| w.vtable("AOther_VFT", 0x1000));
    with(|w| w.function("_ZN1A5execBEv", "A::B", 0x1000, "", ""));
    with(|w| w.function("_ZN1A5execBEv", "AActor::Fire", 0x2000, "", ""));
    with(|w| w.add_enum("E", 1, &[("A", 0), ("A", 1)]));
    with(|w| {
        let (one, two) = (
            ("int32", "A", 0, 4, 1, 0, 0xff),
            ("int32", "A", 4, 4, 1, 0, 0xff),
        );
        w.add_struct("S", None, 8, &[one, two]);
    });
    // Linkers can make one vtable of two.
    let mut writer = sample();
    writer.vtable("AOther_VFT", 0x4000);
    let graph = writer.graph();
    assert!(problems(&graph).contains(&("shared_vtable", "vtable:AOther_VFT")));
}

#[test]
fn doubtful_types_are_kept_and_noted() {
    let mut writer = Writer::default();
    writer.add_struct("A", Some("B"), 8, &[]);
    writer.add_struct("B", Some("A"), 8, &[]);
    writer.add_struct("C", Some("Lost"), 4, &[("int32", "X/y", 4, 4, 1, 0, 0xff)]);
    let graph = writer.graph();
    assert_eq!(node(&graph, "type:C/field:X%2Fy").name, "X/y");
    assert!(graph.edges.iter().all(|edge| edge.kind == "contains"));
    assert_eq!(
        problems(&graph),
        [
            ("unresolved_parent", "type:C"),
            ("cyclic_parent", "type:A"),
            ("cyclic_parent", "type:B"),
            ("irregular_layout", "type:C"),
        ]
    );
}

#[test]
fn a_long_signature_is_left_out() {
    let mut writer = Writer::default();
    let long = "x".repeat(5000);
    writer.function("_ZN1A5execBEv", "A::B", 1, &long, "void\x1f0\x1f0");
    let graph = writer.graph();
    let found = properties(&graph, "function:A::B");
    assert!(found.get("cpp_signature").is_none());
    assert_eq!(found["signature"]["parameters"], json!([]));
    assert!(problems(&graph).contains(&("signature_omitted", "function:A::B")));
}

#[test]
fn other_versions_and_files_are_refused() {
    for version in [0, 1, 3, 0xff] {
        let mut bytes = sample().file();
        bytes[1] = version;
        assert!(is_idamap(&bytes));
        refused(&bytes, "IdamapUnsupported");
    }
    for (at, to) in [(0, 0xd6), (2, 1), (7, 44)] {
        let mut bytes = sample().file();
        bytes[at] = to;
        assert!(!is_idamap(&bytes));
        refused(&bytes, "IdamapInvalid");
    }
    assert!(!is_idamap(b"\xd7"));
}

#[test]
fn a_part_of_a_file_is_refused() {
    let file = sample().file();
    for end in 0..file.len() {
        refused(&file[..end], "IdamapInvalid");
    }
    refused(&[&file[..], &[0]].concat(), "IdamapInvalid");
    assert!(parse(&Writer::default().file()).is_ok());
}

#[test]
fn bad_records_are_refused() {
    let with = |change: fn(&mut Writer)| {
        let mut writer = sample();
        change(&mut writer);
        writer.refused("IdamapInvalid");
    };
    // Addresses that are missing or not in an image.
    with(|w| w.vtable("A_VFT", 0));
    with(|w| w.function("_ZN1A5execBEv", "A::B", 0, "", ""));
    with(|w| w.function("_ZN1A5execBEv", "A::B", 0x8000_0000, "", ""));
    with(|w| w.global("GWorld", "UWorld*", u32::MAX));
    // Numbers that cannot be.
    with(|w| w.add_struct("S", None, -1, &[]));
    with(|w| w.add_struct("S", None, 8, &[("int32", "A", -4, 4, 1, 0, 0xff)]));
    with(|w| w.add_struct("S", None, 8, &[("int32", "A", 0, 4, 1, 2, 0xff)]));
    with(|w| w.add_struct("S", None, 8, &[("int32", "A", 0, 4, 1, 0, 64)]));
    with(|w| w.add_enum("E", 9, &[]));
    with(|w| w.structs[0][16..20].fill(0xff));
    // Names.
    with(|w| w.add_struct(" ", None, 8, &[]));
    with(|w| w.add_struct("A\nB", None, 8, &[]));
    with(|w| {
        w.text(b"\xff");
    });
    // In the middle of a text, and after all of them.
    with(|w| w.structs[0][0] += 1);
    with(|w| w.structs[0][..4].fill(0xfe));
    // Signatures.
    for text in [
        "void",
        "void\x1f0",
        "void\x1f2\x1f0",
        "void\x1f0\x1f0\x1e",
        "void\x1f0\x1f0\x1eint\x1fA\x1f0\x1f-1",
    ] {
        let mut writer = sample();
        writer.function("_ZN1A5execBEv", "A::B", 1, "", text);
        writer.refused("IdamapInvalid");
    }
}

#[test]
fn limits_are_kept() {
    let mut writer = Writer::default();
    writer.add_struct(&"a".repeat(1025), None, 8, &[]);
    writer.refused("IdamapTooLarge");

    // A count that the data has no place for reserves nothing.
    for at in [3, 11, 19, 27, 35] {
        let mut bytes = sample().file();
        bytes[at..at + 4].fill(0xff);
        refused(&bytes, "IdamapInvalid");
    }

    // More values than an artifact can have nodes.
    let mut writer = Writer::default();
    let name = writer.text("A");
    let count = 250_000;
    let head = [u32s(&[name]), vec![1], u32s(&[count])].concat();
    writer.enums = vec![[head, vec![0; count as usize * 12]].concat()];
    writer.refused("IdamapTooLarge");

    // Few bytes that use one long text very often.
    let mut writer = Writer::default();
    let (name, long) = (writer.text("A"), writer.text("x".repeat(65535)));
    for at in 1..1100 {
        let own = writer.text(format!("A::F{at}"));
        writer.functions.push(u32s(&[name, own, at, long, NONE]));
    }
    writer.refused("IdamapTooLarge");

    let writer = Writer {
        strings: vec![0; 4_000_002],
        ..Default::default()
    };
    writer.refused("IdamapTooLarge");
}

#[test]
fn any_changed_byte_is_read_or_refused() {
    let file = sample().file();
    for at in 0..file.len() {
        for change in [0x01, 0x80, 0xff] {
            let mut bytes = file.clone();
            bytes[at] ^= change;
            let _ = parse(&bytes);
        }
    }
}
