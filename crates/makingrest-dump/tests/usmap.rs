//! The graph of Unreal mappings. Every file is made here, and none is of a game.

use makingrest_bindb::registry::{Edge, Node};
use makingrest_dump::registry::Projection;
use makingrest_dump::usmap::{UsmapFile, is_usmap, parse};
use serde_json::{Value, json};

const NONE: u8 = 0;
const ZSTD: u8 = 3;
const LIMIT: u32 = 64 * 1024 * 1024;

const INT: Ty = Ty::Of(2, &[]);
const FLOAT: Ty = Ty::Of(3, &[]);
const BYTE: Ty = Ty::Of(0, &[]);

// Writing files.

#[derive(Clone, Copy)]
enum Ty {
    Of(u8, &'static [Ty]),
    Struct(&'static str),
    Enum(&'static str),
}

/// The place, the array size, the name, and the type.
type Property = (u16, u8, &'static str, Ty);

struct Writer {
    version: u8,
    names: Vec<String>,
    enums: Vec<Vec<u8>>,
    schemas: Vec<Vec<u8>>,
    extensions: Vec<u8>,
}

fn u32s(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_le_bytes()).collect()
}

fn size(bytes: usize) -> Vec<u8> {
    u32s(&[bytes as u32])
}

impl Writer {
    fn new(version: u8) -> Self {
        Self {
            version,
            names: Vec::new(),
            enums: Vec::new(),
            schemas: Vec::new(),
            extensions: Vec::new(),
        }
    }

    fn name(&mut self, name: &str) -> Vec<u8> {
        let at = self.names.iter().position(|one| one == name);
        size(at.unwrap_or_else(|| {
            self.names.push(name.into());
            self.names.len() - 1
        }))
    }

    fn short(&self, count: usize, since: u8) -> Vec<u8> {
        if self.version >= since {
            (count as u16).to_le_bytes().to_vec()
        } else {
            vec![count as u8]
        }
    }

    fn add_enum(&mut self, name: &str, values: &[(&str, i64)]) {
        let mut out = self.name(name);
        out.extend(self.short(values.len(), 3));
        for (name, value) in values {
            if self.version >= 4 {
                out.extend(value.to_le_bytes());
            }
            out.extend(self.name(name));
        }
        self.enums.push(out);
    }

    fn ty(&mut self, ty: Ty) -> Vec<u8> {
        match ty {
            Ty::Of(tag, parts) => {
                let mut out = vec![tag];
                for part in parts {
                    out.extend(self.ty(*part));
                }
                out
            }
            Ty::Struct(name) => [vec![9], self.name(name)].concat(),
            Ty::Enum(name) => [vec![26, 0], self.name(name)].concat(),
        }
    }

    fn schema(&mut self, name: &str, parent: Option<&str>, properties: &[Property]) {
        let mut out = self.name(name);
        out.extend(match parent {
            Some(parent) => self.name(parent),
            None => u32s(&[u32::MAX]),
        });
        let slots: u16 = properties.iter().map(|one| u16::from(one.1)).sum();
        out.extend(slots.to_le_bytes());
        out.extend((properties.len() as u16).to_le_bytes());
        for (index, dim, name, ty) in properties {
            out.extend(index.to_le_bytes());
            out.push(*dim);
            out.extend(self.name(name));
            out.extend(self.ty(*ty));
        }
        self.schemas.push(out);
    }

    fn data(&self) -> Vec<u8> {
        let mut out = size(self.names.len());
        for name in &self.names {
            out.extend(self.short(name.len(), 2));
            out.extend(name.as_bytes());
        }
        out.extend(size(self.enums.len()));
        out.extend(self.enums.concat());
        out.extend(size(self.schemas.len()));
        out.extend(self.schemas.concat());
        out.extend(&self.extensions);
        out
    }

    fn file(&self, method: u8) -> Vec<u8> {
        let data = self.data();
        let stored = if method == ZSTD {
            zstd(&data)
        } else {
            data.clone()
        };
        packed(self.version, method, data.len() as u32, &stored)
    }

    #[track_caller]
    fn graph(&self) -> Projection {
        parse(&self.file(NONE)).unwrap().graph
    }
}

fn zstd(data: &[u8]) -> Vec<u8> {
    use ruzstd::encoding::{CompressionLevel, compress_to_vec};
    compress_to_vec(data, CompressionLevel::Fastest)
}

/// A file without the versions of packages.
fn packed(version: u8, method: u8, size: u32, stored: &[u8]) -> Vec<u8> {
    let has_versions: &[u8] = if version >= 1 { &[0; 4] } else { &[] };
    versioned(version, has_versions, method, size, stored)
}

fn versioned(version: u8, versions: &[u8], method: u8, size: u32, stored: &[u8]) -> Vec<u8> {
    let sizes = u32s(&[stored.len() as u32, size]);
    [&[0xc4, 0x30, version], versions, &[method], &sizes, stored].concat()
}

fn raw(data: &[u8]) -> Vec<u8> {
    packed(4, NONE, data.len() as u32, data)
}

fn extension(id: &[u8; 4], data: &[u8]) -> Vec<u8> {
    [&id[..], &size(data.len()), data].concat()
}

fn extensions(all: &[Vec<u8>]) -> Vec<u8> {
    [&b"CEXT\0"[..], &size(all.len()), &all.concat()].concat()
}

fn sample(version: u8) -> Writer {
    let mut out = Writer::new(version);
    out.add_enum("EState", &[("Idle", 0), ("Busy", 1)]);
    out.schema("Object", None, &[]);
    out.schema("Vector", None, &[(0, 1, "X", FLOAT)]);
    out.schema(
        "Actor",
        Some("Object"),
        &[
            (0, 1, "Location", Ty::Struct("Vector")),
            (1, 3, "Ammo", INT),
            (4, 1, "State", Ty::Enum("EState")),
            (
                5,
                1,
                "Marks",
                Ty::Of(
                    24,
                    &[Ty::Struct("Vector"), Ty::Of(8, &[Ty::Struct("Vector")])],
                ),
            ),
        ],
    );
    out
}

// Reading graphs.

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

/// The diagnostics but the one that nearly every file has.
fn problems(graph: &Projection) -> Vec<(&str, &str)> {
    graph
        .diagnostics
        .iter()
        .filter(|one| one.code != "no_engine_version")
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
fn types_properties_and_enums_become_a_graph() {
    let graph = sample(4).graph();
    assert_eq!(graph.nodes.len(), 12);
    assert_eq!(
        targets(&graph, "mappings", "contains"),
        ["enum:EState", "type:Object", "type:Vector", "type:Actor"]
    );
    assert_eq!(targets(&graph, "type:Actor", "inherits"), ["type:Object"]);
    assert_eq!(
        properties(&graph, "type:Actor"),
        json!({"slots": 6, "parent": "Object", "parent_resolution": "exact"})
    );
    // The format does not say whether it is a class or a struct.
    assert_eq!(node(&graph, "type:Actor").class, "schema");
    assert_eq!(
        targets(&graph, "type:Actor", "contains"),
        [
            "type:Actor/field:Location",
            "type:Actor/field:Ammo",
            "type:Actor/field:State",
            "type:Actor/field:Marks"
        ]
    );
    assert_eq!(
        properties(&graph, "type:Actor/field:Ammo"),
        json!({"type": "IntProperty", "type_info": {"kind": "IntProperty"},
               "schema_index": 1, "array_dim": 3})
    );
    assert_eq!(
        properties(&graph, "type:Actor/field:State"),
        json!({"type": "EnumProperty<EState, ByteProperty>",
               "type_info": {"kind": "EnumProperty", "name": "EState", "resolution": "exact",
                             "inner": {"kind": "ByteProperty"}},
               "schema_index": 4, "array_dim": 1})
    );
    let vector = json!({"kind": "StructProperty", "name": "Vector", "resolution": "exact"});
    assert_eq!(
        properties(&graph, "type:Actor/field:Marks")["type_info"],
        json!({"kind": "MapProperty", "key": vector,
               "value": {"kind": "ArrayProperty", "inner": vector}})
    );
    // Both parts of the map are of the same struct.
    let marks = targets(&graph, "type:Actor/field:Marks", "references");
    assert_eq!(marks, ["type:Vector", "type:Vector"]);
    assert_eq!(
        targets(&graph, "type:Actor/field:State", "references"),
        ["enum:EState"]
    );
    assert_eq!(
        properties(&graph, "enum:EState/value:Busy"),
        json!({"value": 1, "value_source": "explicit"})
    );
    assert_eq!(problems(&graph), []);
    // Nothing in it looks like a layout.
    for node in &graph.nodes {
        for name in ["offset", "size", "rva", "address"] {
            assert!(!node.properties.contains_key(name), "{node:?}");
        }
    }
}

#[test]
fn every_version_and_compression_gives_the_same_types() {
    let expected = sample(4).graph();
    for version in 0..=5 {
        for (method, name) in [(NONE, "none"), (ZSTD, "zstd")] {
            let writer = sample(version);
            let bytes = writer.file(method);
            assert!(is_usmap(&bytes));
            let found = parse(&bytes).unwrap();
            assert_eq!(found, parse(&bytes).unwrap());
            assert_eq!(found.version, version.to_string());
            let document = properties(&found.graph, "mappings");
            assert_eq!(document["format_version"], version);
            assert_eq!(document["compression"], name);
            assert_eq!(document["file_bytes"], bytes.len());
            assert_eq!(document["decompressed_bytes"], writer.data().len());
            assert_eq!(found.graph.edges, expected.edges);
            if version >= 4 {
                assert_eq!(found.graph.nodes[1..], expected.nodes[1..]);
            } else {
                let busy = properties(&found.graph, "enum:EState/value:Busy");
                assert_eq!(busy, json!({"value": 1, "value_source": "position"}));
                let problems = problems(&found.graph);
                assert_eq!(problems, [("positional_enum", "enum:EState")]);
            }
        }
    }
}

#[test]
fn enum_values_can_be_any_64_bit_number() {
    let mut writer = Writer::new(4);
    writer.add_enum("E", &[("Min", i64::MIN), ("Max", i64::MAX), ("Same", 0)]);
    writer.add_enum("E2", &[("Min", 1), ("Min", 2)]);
    let graph = writer.graph();
    assert_eq!(
        properties(&graph, "enum:E/value:Min")["value"],
        json!(i64::MIN)
    );
    assert_eq!(
        properties(&graph, "enum:E/value:Max")["value"],
        json!(i64::MAX)
    );
    let second = properties(&graph, "enum:E2/value:Min#2");
    assert_eq!(
        (&second["value"], &second["occurrence"]),
        (&json!(2), &json!(2))
    );
    assert_eq!(
        problems(&graph),
        [("duplicate_enum_value", "enum:E2/value:Min")]
    );
}

#[test]
fn names_that_are_missing_or_ambiguous_have_no_edge() {
    let mut writer = Writer::new(4);
    writer.schema("Twin", None, &[]);
    writer.schema("Twin", None, &[]);
    writer.schema("One", None, &[]);
    writer.schema("OfTwin", Some("Twin"), &[(0, 1, "T", Ty::Struct("Twin"))]);
    writer.schema("OfLost", Some("Lost"), &[(0, 1, "L", Ty::Enum("ELost"))]);
    writer.schema("OfCase", Some("ONE"), &[(0, 1, "C", Ty::Struct("one"))]);
    // An enum is not a struct, even with the same name.
    writer.add_enum("Mixed", &[]);
    writer.schema("OfEnum", None, &[(0, 1, "M", Ty::Struct("Mixed"))]);
    let graph = writer.graph();
    assert_eq!(properties(&graph, "type:Twin#2")["occurrence"], 2);
    for (key, resolution) in [
        ("type:OfTwin", "ambiguous"),
        ("type:OfLost", "unresolved"),
        ("type:OfCase", "inferred"),
    ] {
        assert_eq!(
            properties(&graph, key)["parent_resolution"],
            resolution,
            "{key}"
        );
        let edges = usize::from(resolution == "inferred");
        assert_eq!(targets(&graph, key, "inherits").len(), edges, "{key}");
    }
    assert_eq!(properties(&graph, "type:OfTwin")["parent_candidates"], 2);
    for (key, resolution) in [
        ("type:OfTwin/field:T", "ambiguous"),
        ("type:OfLost/field:L", "unresolved"),
        ("type:OfCase/field:C", "inferred"),
        ("type:OfEnum/field:M", "unresolved"),
    ] {
        let found = properties(&graph, key);
        assert_eq!(found["type_info"]["resolution"], resolution, "{key}");
        let edges = usize::from(resolution == "inferred");
        assert_eq!(targets(&graph, key, "references").len(), edges, "{key}");
    }
    let mut found = problems(&graph);
    found.sort_unstable();
    assert_eq!(
        found,
        [
            ("ambiguous_parent", "type:OfTwin"),
            ("ambiguous_reference", "type:OfTwin/field:T"),
            ("duplicate_type", "type:Twin"),
            ("inferred_parent", "type:OfCase"),
            ("inferred_reference", "type:OfCase/field:C"),
            ("unresolved_parent", "type:OfLost"),
            ("unresolved_reference", "type:OfEnum/field:M"),
            ("unresolved_reference", "type:OfLost/field:L"),
        ]
    );
}

#[test]
fn a_type_that_derives_from_itself_has_no_base() {
    let mut writer = Writer::new(4);
    writer.schema("Below", Some("A"), &[]);
    writer.schema("A", Some("B"), &[]);
    writer.schema("B", Some("A"), &[]);
    writer.schema("Self", Some("Self"), &[]);
    let graph = writer.graph();
    assert_eq!(targets(&graph, "type:Below", "inherits"), ["type:A"]);
    for key in ["type:A", "type:B", "type:Self"] {
        assert_eq!(properties(&graph, key)["parent_resolution"], "cyclic");
        assert!(targets(&graph, key, "inherits").is_empty());
    }
}

#[test]
fn doubtful_properties_are_kept_and_noted() {
    let mut writer = Writer::new(4);
    writer.schema("Overlap", None, &[(0, 2, "A", INT), (1, 1, "B", INT)]);
    writer.schema("Zero", None, &[(0, 0, "A", INT)]);
    writer.schema("Twice", None, &[(0, 1, "A", INT), (1, 1, "A", BYTE)]);
    writer.schema("Odd", None, &[(0, 1, "A/b", Ty::Of(0xff, &[]))]);
    let graph = writer.graph();
    assert_eq!(
        properties(&graph, "type:Twice/field:A#2")["type"],
        "ByteProperty"
    );
    let mut found = problems(&graph);
    found.sort_unstable();
    let codes: Vec<&str> = found.iter().map(|one| one.0).collect();
    assert_eq!(
        codes,
        [
            "duplicate_field",
            "irregular_slots",
            "irregular_slots",
            "unknown_property_type"
        ]
    );
    let odd = targets(&graph, "type:Odd", "contains");
    assert_eq!(node(&graph, odd[0]).name, "A/b");
    assert_ne!(odd[0], "type:Odd/field:A/b");
}

fn extended() -> Writer {
    let mut writer = sample(4);
    let (engine, game) = (writer.name("/Script/Engine"), writer.name("/Script/Game"));
    let paths = [
        vec![0],
        size(1),
        game.clone(),
        size(3),
        engine.clone(),
        engine,
        game,
    ];
    let attributes = [
        vec![0],
        u32s(&[1, 7, 3]),
        [&[2][..], &u32s(&[1, 0])].concat(),
        [&[1][..], &u32s(&[2, 1, 5, 0])].concat(),
        [&[2][..], &u32s(&[3, 4, 1, 0, 2, 0, 3, 0, 0, 1])].concat(),
    ];
    writer.extensions = extensions(&[
        extension(b"PPTH", &paths.concat()),
        extension(b"EATR", &attributes.concat()),
        extension(b"ABCD", &[1, 2, 3]),
    ]);
    writer
}

#[test]
fn extensions_tell_classes_from_structs() {
    let graph = extended().graph();
    assert_eq!(node(&graph, "type:Actor").class, "class");
    assert_eq!(node(&graph, "type:Vector").class, "struct");
    let actor = properties(&graph, "type:Actor");
    assert_eq!(
        (&actor["path"], &actor["flags"]),
        (&json!("/Script/Game"), &json!(3))
    );
    assert_eq!(properties(&graph, "enum:EState")["flags"], 7);
    assert_eq!(
        properties(&graph, "type:Actor/field:Marks")["flags"],
        json!(1u64 << 32)
    );
    let found = properties(&graph, "mappings");
    assert_eq!(found["extensions"][0]["id"], "PPTH");
    assert_eq!(
        found["extensions"][2],
        json!({"id": "ABCD", "bytes": 3, "used": false})
    );
    assert_eq!(problems(&graph), [("extension_omitted", "mappings")]);
}

#[test]
fn damaged_extensions_are_refused() {
    let writer = extended();
    let all = writer.data();
    let plain = all.len() - writer.extensions.len();
    for end in plain + 1..all.len() {
        refused(&raw(&all[..end]), "UsmapInvalid");
    }
    refused(&raw(&[&all[..], &[0]].concat()), "UsmapInvalid");

    let with = |extensions: Vec<u8>| {
        let mut writer = sample(4);
        writer.extensions = extensions;
        writer.file(NONE)
    };
    let twice = extension(b"ABCD", &[]);
    refused(&with(extensions(&[twice.clone(), twice])), "UsmapInvalid");
    // It is of no enum, but the file has one.
    let other = extension(b"PPTH", &[vec![0], u32s(&[0, 0])].concat());
    refused(&with(extensions(&[other])), "UsmapInvalid");
    refused(&with(b"CEXT\x01\0\0\0\0".to_vec()), "UsmapUnsupported");
    refused(&with(b"ZZZZ\0\0\0\0\0".to_vec()), "UsmapInvalid");
    // A newer version of a known extension is not read, which is no damage.
    let newer = with(extensions(&[extension(b"EATR", &[1, 9])]));
    let graph = parse(&newer).unwrap().graph;
    assert_eq!(problems(&graph), [("extension_omitted", "mappings")]);
}

fn engine(changelist: u32, branch: &[u8]) -> Vec<u8> {
    let version: Vec<u8> = [5u16, 3, 2].iter().flat_map(|n| n.to_le_bytes()).collect();
    [
        u32s(&[1]),
        version,
        u32s(&[changelist]),
        branch.to_vec(),
        u32s(&[522, 1009, 1, 1, 2, 3, 0xabcd, 42, 77]),
    ]
    .concat()
}

fn read(version: u8, versions: &[u8]) -> Result<UsmapFile, String> {
    let data = sample(version).data();
    parse(&versioned(
        version,
        versions,
        NONE,
        data.len() as u32,
        &data,
    ))
    .map_err(|e| e.code.to_string())
}

#[test]
fn the_versions_in_a_file_are_kept() {
    let narrow = [&size(4)[..], b"Rel\0"].concat();
    let wide = [&(-4i32).to_le_bytes()[..], b"R\0e\0l\0\0\0"].concat();
    for branch in [narrow, wide] {
        let found = read(5, &engine(0x8000_0007, &branch)).unwrap();
        assert_eq!(found.engine_version.as_deref(), Some("5.3.2-7+Rel"));
        let document = properties(&found.graph, "mappings");
        assert_eq!(document["engine_version"], "5.3.2-7+Rel");
        assert_eq!(document["licensee"], true);
        assert_eq!(document["ue4_version"], 522);
        assert_eq!(document["ue5_version"], 1009);
        assert_eq!(document["net_cl"], 77);
        let key = "custom_version:0000000100000002000000030000ABCD";
        assert_eq!(properties(&found.graph, key), json!({"version": 42}));
        assert_eq!(targets(&found.graph, "mappings", "has_version"), [key]);
        assert!(found.graph.diagnostics.is_empty());
    }
    // Before version 5 there is no engine.
    let found = read(4, &u32s(&[1, 522, 0, 0, 0])).unwrap();
    assert_eq!(found.engine_version, None);
    assert_eq!(properties(&found.graph, "mappings")["ue4_version"], 522);

    let bad = |version, bytes: &[u8]| assert_eq!(read(version, bytes), Err("UsmapInvalid".into()));
    bad(4, &u32s(&[2]));
    bad(4, &u32s(&[1, 522, 0, u32::MAX, 0]));
    bad(4, &u32s(&[1, 1, 1, 2, 1, 1, 1, 1, 0, 1, 1, 1, 1, 0, 0]));
    bad(5, &engine(0, &[&size(3)[..], b"Rel"].concat()));
    bad(5, &engine(0, &size(0x7fff_ffff)));
    bad(5, &engine(0, &u32s(&[0x8000_0000])));
}

#[test]
fn what_is_not_supported_says_so() {
    for method in [1, 2, 4, 0xff] {
        refused(&packed(4, method, 9, b"something"), "UsmapUnsupported");
    }
    for version in [6, 0xff] {
        refused(&sample(version).file(NONE), "UsmapUnsupported");
    }
    let mut writer = Writer::new(4);
    writer.schema("A", None, &[(0, 1, "B", Ty::Of(37, &[]))]);
    refused(&writer.file(NONE), "UsmapUnsupported");
}

#[test]
fn a_part_of_a_file_is_refused() {
    for version in [0, 4] {
        for method in [NONE, ZSTD] {
            let file = sample(version).file(method);
            for end in 0..file.len() {
                refused(&file[..end], "UsmapInvalid");
            }
            refused(&[&file[..], &[0]].concat(), "UsmapInvalid");
        }
    }
    // The same when the sizes are right.
    let data = sample(4).data();
    for end in 0..data.len() {
        refused(&raw(&data[..end]), "UsmapInvalid");
    }
}

#[test]
fn damaged_compression_is_refused() {
    let data = sample(4).data();
    let (size, stored) = (data.len() as u32, zstd(&data));
    for other in [0, size - 1, size + 1, LIMIT] {
        refused(&packed(4, ZSTD, other, &stored), "UsmapInvalid");
    }
    refused(&packed(4, NONE, size + 1, &data), "UsmapInvalid");
    refused(&packed(4, ZSTD, size, &data), "UsmapInvalid");
    let two = [&stored[..], &stored].concat();
    refused(&packed(4, ZSTD, size, &two), "UsmapInvalid");
    // It is far larger than it says.
    let bomb = zstd(&vec![0; 8 * 1024 * 1024]);
    refused(&packed(4, ZSTD, 16, &bomb), "UsmapInvalid");
    refused(&packed(4, ZSTD, LIMIT + 1, &stored), "UsmapTooLarge");
}

#[test]
fn bad_names_are_refused() {
    let tables = u32s(&[0, 1, 0, u32::MAX, 0]);
    let named = |name: &[u8]| {
        let length = (name.len() as u16).to_le_bytes();
        raw(&[&size(1)[..], &length, name, &tables].concat())
    };
    assert!(parse(&named(b"A")).is_ok());
    for name in [&b""[..], b" ", b"\xff"] {
        refused(&named(name), "UsmapInvalid");
    }
    refused(&named(&[b'a'; 1025]), "UsmapTooLarge");
    // The index of the name, and that of the base.
    for (index, parent) in [
        (1, u32::MAX),
        (u32::MAX, u32::MAX),
        (0, 1),
        (0, 0xffff_fffe),
    ] {
        let tables = u32s(&[0, 1, index, parent, 0]);
        let data = [&size(1)[..], &[1, 0, b'A'], &tables].concat();
        refused(&raw(&data), "UsmapInvalid");
    }
}

#[test]
fn limits_are_kept() {
    // Arrays in each other, with an integer in the last.
    let nested = |depth: usize| {
        let mut writer = Writer::new(4);
        writer.schema("A", None, &[(0, 1, "B", INT)]);
        let schema = &mut writer.schemas[0];
        schema.pop();
        schema.extend(vec![8; depth - 1]);
        schema.push(2);
        writer.file(NONE)
    };
    assert!(parse(&nested(8)).is_ok());
    refused(&nested(9), "UsmapTooLarge");
    refused(&nested(1_000_000), "UsmapTooLarge");

    // A count that the data has no place for reserves nothing.
    refused(&raw(&u32s(&[u32::MAX])), "UsmapInvalid");
    refused(&raw(&u32s(&[0, u32::MAX])), "UsmapInvalid");
    refused(&raw(&u32s(&[0, 0, u32::MAX])), "UsmapInvalid");
    let many = [u32s(&[2_000_001]), vec![0; 4_000_010]].concat();
    refused(
        &packed(4, ZSTD, many.len() as u32, &zstd(&many)),
        "UsmapTooLarge",
    );

    // Few bytes that use one long name very often.
    let name = [&size(1)[..], &1000u16.to_le_bytes(), &[b'a'; 1000]].concat();
    let members = [u32s(&[0]), vec![0xff, 0xff], vec![0; 65535 * 12]].concat();
    let long = [name, size(4), members.repeat(4), size(0)].concat();
    refused(&raw(&long), "UsmapTooLarge");

    // More members than an artifact can have nodes.
    let name = [&size(1)[..], &[1, 0, b'a']].concat();
    let long = [name, size(4), members.repeat(4), size(0)].concat();
    refused(&raw(&long), "UsmapTooLarge");
}

#[test]
fn any_changed_byte_is_read_or_refused() {
    let file = extended().file(NONE);
    for at in 0..file.len() {
        for change in [0x01, 0x80, 0xff] {
            let mut bytes = file.clone();
            bytes[at] ^= change;
            let _ = parse(&bytes);
        }
    }
}
