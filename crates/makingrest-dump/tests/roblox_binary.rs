//! The graph of binary Roblox files. Those in `fixtures/roblox` are one made-up place that
//! `rbx_binary` and `rbx_xml` wrote, with the same referents in each. All others are made here.

use makingrest_bindb::registry::{Edge, Node, Space};
use makingrest_dump::registry::Projection;
use makingrest_dump::roblox::{RobloxFile, parse_binary, parse_xml};
use serde_json::json;
use std::path::Path;

const TOTAL: usize = 64 * 1024 * 1024;

fn fixture(name: &str) -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/roblox");
    std::fs::read(root.join(name)).unwrap()
}

// Writing files.

fn u32s(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_le_bytes()).collect()
}

fn size(count: usize) -> Vec<u8> {
    u32s(&[u32::try_from(count).unwrap()])
}

fn text(text: impl AsRef<[u8]>) -> Vec<u8> {
    let text = text.as_ref();
    [&size(text.len()), text].concat()
}

/// The sign as the lowest bit, and the first bytes of all numbers before the second ones.
fn ints(values: &[i32]) -> Vec<u8> {
    let bytes: Vec<[u8; 4]> = values
        .iter()
        .map(|n| ((n << 1) ^ (n >> 31)).to_be_bytes())
        .collect();
    (0..4)
        .flat_map(|plane| bytes.iter().map(move |one| one[plane]))
        .collect()
}

fn referents(values: &[i32]) -> Vec<u8> {
    let mut last = 0;
    let steps: Vec<i32> = values
        .iter()
        .map(|n| n.wrapping_sub(std::mem::replace(&mut last, *n)))
        .collect();
    ints(&steps)
}

fn framed(name: &[u8; 4], compressed: usize, size: usize, data: &[u8]) -> Vec<u8> {
    let sizes = [compressed as u32, size as u32, 0];
    [&name[..], &u32s(&sizes), data].concat()
}

fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    framed(name, 0, data.len(), data)
}

fn lz4(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let compressed = lz4_flex::block::compress(data);
    framed(name, compressed.len(), data.len(), &compressed)
}

fn zstd(data: &[u8]) -> Vec<u8> {
    use ruzstd::encoding::{CompressionLevel, compress_to_vec};
    compress_to_vec(data, CompressionLevel::Fastest)
}

fn class(id: u32, name: &str, all: &[i32]) -> Vec<u8> {
    let data = [
        u32s(&[id]),
        text(name),
        vec![0],
        size(all.len()),
        referents(all),
    ];
    chunk(b"INST", &data.concat())
}

fn property(id: u32, name: &str, ty: u8, values: &[u8]) -> Vec<u8> {
    chunk(
        b"PROP",
        &[&u32s(&[id]), &text(name)[..], &[ty], values].concat(),
    )
}

/// Each instance with what it is in.
fn tree(all: &[(i32, i32)]) -> Vec<u8> {
    let (children, parents): (Vec<i32>, Vec<i32>) = all.iter().copied().unzip();
    let data = [
        vec![0],
        size(all.len()),
        referents(&children),
        referents(&parents),
    ];
    chunk(b"PRNT", &data.concat())
}

fn header(classes: usize, instances: usize) -> Vec<u8> {
    let start = b"<roblox!\x89\xff\r\n\x1a\n\0\0";
    [&start[..], &size(classes), &size(instances), &[0; 8]].concat()
}

fn file(classes: usize, instances: usize, chunks: &[Vec<u8>]) -> Vec<u8> {
    let end = chunk(b"END\0", b"</roblox>");
    [header(classes, instances), chunks.concat(), end].concat()
}

// Reading graphs.

#[track_caller]
fn graph(bytes: &[u8]) -> Projection {
    parse_binary(bytes).unwrap().graph
}

#[track_caller]
fn refused(bytes: &[u8], code: &str, why: &str) {
    let error = parse_binary(bytes).unwrap_err();
    assert_eq!(error.code, code, "{error}");
    assert!(error.to_string().contains(why), "{error}");
}

#[track_caller]
fn node<'a>(graph: &'a Projection, key: &str) -> &'a Node {
    let found = graph.nodes.iter().find(|node| node.key == key);
    found.unwrap_or_else(|| panic!("no node {key}"))
}

#[track_caller]
fn named<'a>(graph: &'a Projection, name: &str) -> &'a Node {
    let found = graph.nodes.iter().find(|node| node.name == name);
    found.unwrap_or_else(|| panic!("no node with the name {name}"))
}

fn edges<'a>(graph: &'a Projection, kind: &str) -> Vec<(&'a str, &'a str, u32)> {
    let of_kind = |edge: &&Edge| edge.kind == kind;
    let found = graph.edges.iter().filter(of_kind);
    found
        .map(|edge| (edge.from.as_str(), edge.to.as_str(), edge.ordinal))
        .collect()
}

fn codes(graph: &Projection) -> Vec<(&str, Option<&str>)> {
    let all = graph.diagnostics.iter();
    all.map(|one| (one.code.as_str(), one.subject.as_deref()))
        .collect()
}

#[track_caller]
fn matrix(node: &Node, name: &str, space: Space) -> [f64; 12] {
    let found = node.transforms.iter().find(|one| one.name == name);
    let found = found.unwrap_or_else(|| panic!("no transform {name}"));
    assert_eq!(found.space, space, "{name}");
    found.matrix
}

#[test]
fn the_same_place_gives_the_same_graph_as_xml() {
    let xml = String::from_utf8(fixture("values.rbxlx")).unwrap();
    let xml = parse_xml(&xml).unwrap();
    assert_eq!(
        codes(&xml.graph),
        [("shared_strings_omitted", Some("document"))]
    );
    for name in ["values-lz4.rbxl", "values-zstd.rbxl", "values-raw.rbxl"] {
        let RobloxFile {
            version,
            has_workspace,
            graph,
        } = parse_binary(&fixture(name)).unwrap();
        assert_eq!(version, "0");
        assert!(has_workspace);
        // One at a time, so that a failure can be read.
        for (binary, xml) in graph.nodes.iter().zip(&xml.graph.nodes) {
            let list = |node: &Node| node.properties.get("properties").cloned();
            let (ours, theirs) = (list(binary), list(xml));
            for (property, value) in theirs.iter().filter_map(|all| all.as_object()).flatten() {
                let ours = ours.as_ref().and_then(|all| all.get(property));
                assert_eq!(ours, Some(value), "{name}: {property}");
            }
            assert_eq!(binary, xml, "{name}");
        }
        assert_eq!(graph, xml.graph, "{name}");
        // Also as text, where -0 is not 0.
        assert_eq!(
            json!(graph.nodes).to_string(),
            json!(xml.graph.nodes).to_string()
        );
    }
}

#[test]
fn a_cframe_keeps_its_rows_and_becomes_relative_to_the_part_above() {
    let graph = graph(&fixture("values-lz4.rbxl"));
    // No turn, a quarter turn around X, and one that is not by quarters.
    for (name, rows) in [
        ("Turn 0x02", [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
        ("Turn 0x03", [1.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 1.0, 0.0]),
        (
            "Turn 0x00",
            [0.8_f32, 0.0, 0.6, 0.0, 1.0, 0.0, -0.6, 0.0, 0.8],
        ),
    ] {
        let world = matrix(named(&graph, name), "CFrame.world", Space::World);
        for (at, value) in rows.into_iter().enumerate() {
            assert_eq!(world[at / 3 * 4 + at % 3], f64::from(value), "{name} {at}");
        }
        assert_eq!([world[7], world[11]], [f64::from(0.1_f32), -2.0], "{name}");
    }
    // It is in the part before it, 1 to the left.
    let inside = matrix(named(&graph, "Turn 0x03"), "CFrame", Space::Parent);
    assert_eq!(
        inside,
        [1.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
    );
}

#[test]
fn instances_are_in_the_order_of_the_tree_and_refs_are_edges() {
    // The one that the tree has first is not the first of the file, and has a negative referent.
    let bytes = file(
        3,
        5,
        &[
            class(7, "Part", &[10, -5, 3]),
            class(0, "Workspace", &[1]),
            class(2, "Weld", &[i32::MAX]),
            property(7, "Name", 1, &[text("A"), text("B"), text("C")].concat()),
            property(2, "Part0", 0x13, &referents(&[10])),
            property(2, "Part1", 0x13, &referents(&[-5])),
            property(2, "None", 0x13, &referents(&[-1])),
            property(2, "Lost", 0x13, &referents(&[99])),
            tree(&[(3, 1), (10, 1), (i32::MAX, 10), (-5, 1), (1, -1)]),
        ],
    );
    let parsed = parse_binary(&bytes).unwrap();
    assert!(parsed.has_workspace);
    let graph = parsed.graph;
    assert_eq!(
        edges(&graph, "contains"),
        [
            ("document", "item:1", 0),
            ("item:1", "item:3", 0),
            ("item:1", "item:10", 1),
            ("item:10", "item:2147483647", 0),
            ("item:1", "item:-5", 2),
        ]
    );
    assert_eq!(node(&graph, "item:-5").name, "B");
    assert_eq!(
        edges(&graph, "references"),
        [
            ("item:2147483647", "item:10", 0),
            ("item:2147483647", "item:-5", 1),
        ]
    );
    let listed = &node(&graph, "item:2147483647").properties["properties"];
    assert_eq!(listed["None"], json!({"type": "Ref", "null": true}));
    assert_eq!(
        listed["Lost"],
        json!({"type": "Ref", "value": "99", "resolution": "unresolved"})
    );
    assert_eq!(
        codes(&graph),
        [("unresolved_reference", Some("item:2147483647.Lost"))]
    );
}

#[test]
fn what_is_not_read_is_listed_and_the_rest_is_kept() {
    let good = property(0, "Good", 3, &ints(&[-4]));
    let untyped = chunk(b"PROP", &[u32s(&[0]), text("Untyped")].concat());
    let bytes = file(
        1,
        1,
        &[
            chunk(b"META", &[size(1), text("Auto"), text("true")].concat()),
            chunk(b"SIGN", &[1, 2, 3]),
            class(0, "Folder", &[0]),
            property(0, "Name", 1, &text([0xff, 0xfe])),
            property(0, "New", 0x7e, &[1, 2, 3]),
            property(0, "Map", 0x23, &[]),
            property(0, "Twice", 2, &[0]),
            property(0, "Twice", 2, &[1]),
            property(0, "Empty", 0x15, &size(0)),
            property(0, "Far", 0x10, &[&[2][..], &[0xff; 12]].concat()),
            untyped,
            good,
            tree(&[(0, -1)]),
        ],
    );
    let graph = graph(&bytes);
    let document = &node(&graph, "document").properties["properties"];
    assert_eq!(document["Auto"]["value"], "true");
    let folder = node(&graph, "item:0");
    assert_eq!(folder.name, "Folder");
    assert_eq!(
        folder.properties["properties"],
        json!({
            "Name": {"type": "BinaryString", "value": "//4="},
            "New": {"type": "binary:0x7e", "omitted": "unsupported_type"},
            "Map": {"type": "AssetContentMap", "omitted": "unsupported_type"},
            "Twice": {"type": "bool", "value": true},
            "Empty": {"type": "NumberSequence", "omitted": "malformed_property"},
            "Far": {"type": "CoordinateFrame", "omitted": "transform_not_finite"},
            "Good": {"type": "int", "value": -4},
        })
    );
    let mut found = codes(&graph);
    found.sort_unstable();
    assert_eq!(
        found,
        [
            ("duplicate_property", Some("item:0.Twice")),
            ("malformed_property", Some("item:0.Empty")),
            ("transform_not_finite", Some("item:0.Far")),
            ("unexpected_content", Some("document")),
            ("unexpected_content", Some("document")),
            ("unsupported_type", Some("item:0.Map")),
            ("unsupported_type", Some("item:0.New")),
        ]
    );
}

#[test]
fn a_file_cut_anywhere_is_refused() {
    for name in ["values-lz4.rbxl", "values-zstd.rbxl"] {
        let bytes = fixture(name);
        for end in 0..bytes.len() {
            let error = parse_binary(&bytes[..end]).unwrap_err();
            assert_eq!(error.code, "RobloxBinaryInvalid", "{name} {end}");
        }
        let more = [&bytes[..], &[0]].concat();
        refused(&more, "RobloxBinaryInvalid", "more data");
    }
}

#[test]
fn a_damaged_file_never_panics() {
    for name in ["values-lz4.rbxl", "values-zstd.rbxl", "values-raw.rbxl"] {
        let mut bytes = fixture(name);
        for at in 0..bytes.len() {
            let good = bytes[at];
            for bad in [0xff, good ^ (1 << (at % 8))] {
                bytes[at] = bad;
                if let Err(error) = parse_binary(&bytes) {
                    assert!(
                        error.code.starts_with("RobloxBinary")
                            || error.code.starts_with("Registry"),
                        "{error}"
                    );
                }
            }
            bytes[at] = good;
        }
    }
}

#[test]
fn a_file_that_contradicts_itself_is_refused() {
    let one = || class(0, "Part", &[0]);
    let top = || tree(&[(0, -1)]);
    let huge = |name: &[u8; 4], data: &[u8]| chunk(name, &[data, &[0xff; 4]].concat());
    for (why, classes, instances, chunks) in [
        ("same referent", 1, 2, vec![class(0, "Part", &[4, 4])]),
        ("stands for none", 1, 1, vec![class(0, "Part", &[-1])]),
        ("same number", 2, 2, vec![one(), class(0, "Seat", &[1])]),
        ("as many classes", 2, 1, vec![one(), top()]),
        ("as many classes", 1, 2, vec![one(), top()]),
        ("does not say what", 1, 1, vec![one()]),
        ("says twice", 1, 1, vec![one(), top(), top()]),
        ("every instance once", 1, 1, vec![one(), tree(&[])]),
        (
            "every instance once",
            1,
            2,
            vec![class(0, "Part", &[0, 1]), tree(&[(0, -1), (0, -1)])],
        ),
        ("does not have", 1, 1, vec![one(), tree(&[(0, 5)])]),
        ("does not have", 1, 1, vec![one(), tree(&[(5, -1)])]),
        ("inside themselves", 1, 1, vec![one(), tree(&[(0, 0)])]),
        (
            "inside themselves",
            1,
            3,
            vec![
                class(0, "Part", &[0, 1, 2]),
                tree(&[(0, 1), (1, 0), (2, -1)]),
            ],
        ),
        ("of a class", 1, 1, vec![property(0, "A", 2, &[1]), one()]),
        ("more data", 1, 1, vec![one(), property(0, "A", 2, &[1, 1])]),
        (
            "ends too early",
            1,
            1,
            vec![one(), property(0, "A", 3, &[1])],
        ),
        (
            "shared string",
            1,
            1,
            vec![one(), property(0, "A", 0x1c, &ints(&[0]))],
        ),
        ("rotation", 1, 1, vec![one(), property(0, "A", 0x10, &[1])]),
        // Nothing is made for a count that the file cannot have.
        ("ends too early", 0, 0, vec![huge(b"META", &[])]),
        ("ends too early", 0, 0, vec![huge(b"SSTR", &[0; 4])]),
        (
            "ends too early",
            1,
            1,
            vec![
                one(),
                huge(b"PROP", &[&u32s(&[0]), &text("A")[..], &[0x15]].concat()),
            ],
        ),
        (
            "ends too early",
            1,
            1,
            vec![
                one(),
                huge(b"PROP", &[&u32s(&[0]), &text("A")[..], &[1]].concat()),
            ],
        ),
    ] {
        let bytes = file(classes, instances, &chunks);
        refused(&bytes, "RobloxBinaryInvalid", why);
    }
    let mut version = file(0, 0, &[]);
    assert_eq!(graph(&version).nodes.len(), 1);
    version[14] = 1;
    refused(&version, "RobloxBinaryInvalid", "version 0");
}

#[test]
fn what_a_file_becomes_is_limited_before_it_is_made() {
    let large = "RobloxBinaryTooLarge";
    // A chunk that says it is too large, and several that are only together.
    let bytes = file(0, 0, &[framed(b"META", 1, TOTAL + 1, &[0])]);
    refused(&bytes, large, "decompressed bytes");
    let part = [&size(1), &text("A")[..], &text(vec![b'a'; TOTAL / 4])].concat();
    let parts = vec![lz4(b"META", &part); 4];
    let bytes = file(0, 0, &parts);
    assert!(bytes.len() < TOTAL / 100);
    refused(&bytes, large, "decompressed bytes");
    assert_eq!(graph(&file(0, 0, &parts[..1])).nodes.len(), 1);

    // Chunks that are larger or smaller than they say.
    let data = vec![0; 1 << 20];
    for compressed in [lz4_flex::block::compress(&data), zstd(&data)] {
        for size in [0, 100, data.len() - 1, data.len() + 1, TOTAL] {
            let bytes = file(
                0,
                0,
                &[framed(b"META", compressed.len(), size, &compressed)],
            );
            refused(&bytes, "RobloxBinaryInvalid", "damaged");
        }
    }

    refused(&file(0, 250_000, &[]), "RegistryArtifactInvalid", "nodes");
    let many = [u32s(&[0]), text("Part"), vec![0], size(250_000)].concat();
    let bytes = file(1, 1, &[chunk(b"INST", &many)]);
    refused(&bytes, "RegistryArtifactInvalid", "nodes");

    let empty = chunk(b"META", &size(0));
    refused(&file(0, 0, &vec![empty; 65_536]), large, "chunks");

    let all: Vec<i32> = (0..200_000).collect();
    let mut chunks = vec![class(0, "Part", &all)];
    // None of these has data for its instances.
    chunks.extend((0..11).map(|at| property(0, &format!("P{at}"), 0x7e, &[])));
    refused(&file(1, all.len(), &chunks), large, "properties");
}

#[test]
fn deep_ancestry_is_limited_and_does_not_overflow_the_stack() {
    let chain = |depth: i32| {
        let all: Vec<i32> = (0..depth).collect();
        // The deepest one first, as Roblox writes them.
        let inside: Vec<(i32, i32)> = all.iter().rev().map(|at| (*at, at - 1)).collect();
        file(1, all.len(), &[class(0, "Folder", &all), tree(&inside)])
    };
    let graph = graph(&chain(4096));
    assert_eq!(graph.nodes.len(), 4097);
    assert_eq!(graph.nodes.last().unwrap().key, "item:4095");
    refused(&chain(4097), "RobloxBinaryTooLarge", "levels");
}

#[test]
fn a_large_file_is_read_whole() {
    let all: Vec<i32> = (0..100_000).collect();
    let data = [u32s(&[0]), text("Value"), vec![3], ints(&all)].concat();
    let inside: Vec<(i32, i32)> = all.iter().map(|at| (*at, -1)).collect();
    let chunks = [
        class(0, "IntValue", &all),
        lz4(b"PROP", &data),
        tree(&inside),
    ];
    let bytes = file(1, all.len(), &chunks);
    let found = graph(&bytes);
    assert_eq!(found.nodes.len(), all.len() + 1);
    let last = &node(&found, "item:99999").properties["properties"];
    assert_eq!(last["Value"]["value"], 99_999);
    assert_eq!(found, graph(&bytes));
}

#[test]
fn a_shared_string_is_known_by_its_data_and_not_by_what_the_file_calls_it() {
    // No hash, as some programs write them, and one string that nothing uses.
    let strings = [
        &u32s(&[0, 3])[..],
        &[0; 16],
        &text("abc"),
        &[0; 16],
        &text("unused"),
        &[9; 16],
        &text("abc"),
    ];
    let bytes = file(
        1,
        2,
        &[
            chunk(b"SSTR", &strings.concat()),
            class(0, "Folder", &[0, 1]),
            // 0 and 2, by planes.
            property(0, "Data", 0x1c, &[0, 0, 0, 0, 0, 0, 0, 2]),
            tree(&[(0, -1), (1, -1)]),
        ],
    );
    let binary = graph(&bytes);
    let item = |at, id| {
        format!(
            "<Item class=\"Folder\" referent=\"{at}\"><Properties>\
             <SharedString name=\"Data\">{id}</SharedString></Properties></Item>"
        )
    };
    let xml = |strings: &str| {
        let items = item(0, "x") + &item(1, "x");
        let text = format!(
            "<roblox version=\"4\">{items}<SharedStrings>{strings}</SharedStrings></roblox>"
        );
        parse_xml(&text).unwrap().graph
    };
    let good = xml("<SharedString md5=\"x\"> YW\nJj </SharedString>");
    assert_eq!(binary, good);
    assert_eq!(node(&good, "document").properties["shared_strings"], 1);
    assert_eq!(
        node(&good, "item:1").properties["properties"]["Data"]["value"],
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let bad = xml("<SharedString md5=\"x\">!</SharedString>");
    assert_eq!(
        codes(&bad),
        [
            ("unexpected_content", Some("document")),
            ("unresolved_shared_string", Some("item:0.Data")),
            ("unresolved_shared_string", Some("item:1.Data")),
        ]
    );
}
