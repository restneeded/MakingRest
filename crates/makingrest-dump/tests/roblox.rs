//! The graph of Roblox XML files. All of them are made up here.

use makingrest_bindb::registry::{self, Edge, Node, Space};
use makingrest_dump::registry::Projection;
use makingrest_dump::roblox::{is_binary, is_xml, parse_xml};
use serde_json::json;

fn file(body: &str) -> String {
    format!("<roblox version=\"4\">{body}</roblox>")
}

#[track_caller]
fn graph(body: &str) -> Projection {
    parse_xml(&file(body)).unwrap().graph
}

#[track_caller]
fn refused(text: &str) -> String {
    let error = parse_xml(text).unwrap_err();
    assert_eq!(error.code, "RobloxXmlInvalid", "{error}");
    error.to_string()
}

fn item(class: &str, referent: &str, properties: &str, inside: &str) -> String {
    format!(
        "<Item class=\"{class}\" referent=\"{referent}\"><Properties>{properties}</Properties>{inside}</Item>"
    )
}

/// The rotation by rows, and the translation.
fn frame(name: &str, r: [f64; 9], at: [f64; 3]) -> String {
    let mut out = format!("<CoordinateFrame name=\"{name}\">");
    for (tag, value) in ["X", "Y", "Z"].iter().zip(at) {
        out += &format!("<{tag}>{value}</{tag}>");
    }
    for (i, value) in r.iter().enumerate() {
        out += &format!("<R{}{}>{value}</R{}{}>", i / 3, i % 3, i / 3, i % 3);
    }
    out + "</CoordinateFrame>"
}

const NO_TURN: [f64; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
/// A quarter turn around Y: `CFrame.Angles(0, math.pi / 2, 0)`, which takes +X to -Z.
const TURN_Y: [f64; 9] = [0.0, 0.0, 1.0, 0.0, 1.0, 0.0, -1.0, 0.0, 0.0];

#[track_caller]
fn node<'a>(graph: &'a Projection, key: &str) -> &'a Node {
    let found = graph.nodes.iter().find(|node| node.key == key);
    found.unwrap_or_else(|| panic!("no node {key}"))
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
fn items_are_contained_in_what_they_are_in() {
    let gun = item(
        "Tool",
        "C",
        "<string name=\"Name\">Gun &amp; <![CDATA[<b>]]></string>",
        "",
    );
    let body = format!(
        "<Meta name=\"ExplicitAutoJoints\">true</Meta><External>null</External>{}{}",
        item("Workspace", "A", "", &(item("Model", "B", "", "") + &gun)),
        item("Lighting", "D", "", "")
    );
    let parsed = parse_xml(&file(&body)).unwrap();
    assert!(parsed.has_workspace);
    let graph = parsed.graph;
    assert_eq!(
        edges(&graph, "contains"),
        [
            ("document", "item:A", 0),
            ("item:A", "item:B", 0),
            ("item:A", "item:C", 1),
            ("document", "item:D", 1),
        ]
    );
    let gun = node(&graph, "item:C");
    assert_eq!(
        (gun.class.as_str(), gun.name.as_str()),
        ("Tool", "Gun & <b>")
    );
    assert_eq!(gun.properties["referent"], "C");
    // Without a name, the class is the name.
    assert_eq!(node(&graph, "item:B").name, "Model");
    assert_eq!(
        node(&graph, "document").properties["properties"]["ExplicitAutoJoints"]["value"],
        "true"
    );
    assert_eq!(codes(&graph), []);
}

#[test]
fn a_cframe_keeps_its_rows_and_becomes_relative_to_the_part_above() {
    let attachment = item(
        "Attachment",
        "T",
        &frame("CFrame", NO_TURN, [0.0, 0.0, -2.0]),
        &item(
            "Part",
            "Q",
            &frame("CFrame", NO_TURN, [8.0, 20.0, 30.0]),
            "",
        ),
    );
    let inner = item(
        "Part",
        "P",
        &(frame("CFrame", TURN_Y, [10.0, 20.0, 25.0])
            + "<Vector3 name=\"size\"><X>4</X><Y>1.5</Y><Z>2</Z></Vector3>"),
        "",
    );
    // The model between the parts has no place of its own.
    let inside = item("Model", "M", "", &inner) + &attachment;
    let outer = item(
        "Part",
        "O",
        &frame("CFrame", TURN_Y, [10.0, 20.0, 30.0]),
        &inside,
    );
    let graph = graph(&outer);

    let world = [
        0.0, 0.0, 1.0, 10.0, 0.0, 1.0, 0.0, 20.0, -1.0, 0.0, 0.0, 30.0,
    ];
    let outer = node(&graph, "item:O");
    assert_eq!(matrix(outer, "CFrame.world", Space::World), world);
    assert_eq!(matrix(outer, "CFrame", Space::Parent), world);

    // 5 along the world's -Z is 5 along the +X of the outer part.
    let inner = node(&graph, "item:P");
    let relative = [1.0, 0.0, 0.0, 5.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    assert_eq!(matrix(inner, "CFrame", Space::Parent), relative);
    assert_eq!(
        inner.properties["properties"]["size"],
        json!({"type": "Vector3", "value": {"X": 4.0, "Y": 1.5, "Z": 2.0}})
    );
    assert!(inner.properties["properties"].get("CFrame").is_none());

    // The attachment is at (8, 20, 30) in the world, where the part inside it is too.
    let attachment = node(&graph, "item:T");
    assert_eq!(
        matrix(attachment, "CFrame", Space::Parent),
        [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, -2.0]
    );
    let inside = matrix(node(&graph, "item:Q"), "CFrame", Space::Parent);
    assert_eq!([inside[3], inside[7], inside[11]], [0.0; 3]);
    assert_eq!(codes(&graph), []);
}

#[test]
fn a_cframe_that_cannot_be_used_is_reported() {
    let optional = |name: &str, inner: &str| {
        format!("<OptionalCoordinateFrame name=\"{name}\">{inner}</OptionalCoordinateFrame>")
    };
    let pivot = frame("", NO_TURN, [1.0, 2.0, 3.0])
        .replace("CoordinateFrame name=\"\"", "CFrame")
        .replace("CoordinateFrame", "CFrame");
    let flat = item(
        "Part",
        "Flat",
        &frame("CFrame", [0.0; 9], [0.0; 3]),
        &item("Part", "In", &frame("CFrame", NO_TURN, [1.0; 3]), ""),
    );
    let body = [
        item("Model", "M", &optional("WorldPivotData", &pivot), ""),
        item("Model", "N", &optional("WorldPivotData", ""), ""),
        item(
            "Part",
            "Inf",
            &frame("CFrame", NO_TURN, [f64::INFINITY, 0.0, 0.0]),
            "",
        ),
        flat,
        item("Weld", "W", &frame("C0", NO_TURN, [1.0; 3]), ""),
    ]
    .concat();
    let graph = graph(&body);
    let pivot = matrix(node(&graph, "item:M"), "WorldPivotData", Space::World);
    assert_eq!([pivot[3], pivot[7], pivot[11]], [1.0, 2.0, 3.0]);
    assert_eq!(
        node(&graph, "item:N").properties["properties"]["WorldPivotData"]["null"],
        true
    );
    assert!(node(&graph, "item:Inf").transforms.is_empty());
    let inside = node(&graph, "item:In");
    assert_eq!(inside.transforms.len(), 1);
    matrix(inside, "CFrame.world", Space::World);
    matrix(node(&graph, "item:W"), "C0", Space::Unknown);
    assert_eq!(
        codes(&graph),
        [
            ("transform_not_finite", Some("item:Inf.CFrame")),
            ("transform_not_relative", Some("item:In.CFrame")),
        ]
    );
}

#[test]
fn refs_become_edges_forward_and_back() {
    let r = |name: &str, to: &str| format!("<Ref name=\"{name}\">{to}</Ref>");
    let weld = [
        r("Part0", "A"),
        r("Part1", "Z"),
        r("None", "null"),
        r("Lost", "gone"),
    ]
    .concat();
    let body =
        item("Part", "A", "", "") + &item("Weld", "W", &weld, "") + &item("Part", "Z", "", "");
    let graph = graph(&body);
    assert_eq!(
        edges(&graph, "references"),
        [("item:W", "item:A", 0), ("item:W", "item:Z", 1)]
    );
    let listed = &node(&graph, "item:W").properties["properties"];
    assert_eq!(
        listed["Part1"],
        json!({"type": "Ref", "value": "Z", "target": "item:Z", "ordinal": 1})
    );
    assert_eq!(listed["None"], json!({"type": "Ref", "null": true}));
    assert_eq!(listed["Lost"]["resolution"], "unresolved");
    assert_eq!(
        codes(&graph),
        [("unresolved_reference", Some("item:W.Lost"))]
    );
}

#[test]
fn nothing_with_a_repeated_or_missing_referent_is_lost() {
    let twice = "<int name=\"V\">1</int><int name=\"V\">2</int>";
    let body = [
        item("Part", "A", twice, ""),
        item("Part", "A", "<Ref name=\"R\">A</Ref>", ""),
        "<Item class=\"Folder\"/>".into(),
    ]
    .concat();
    let graph = graph(&body);
    assert_eq!(
        edges(&graph, "contains")
            .iter()
            .map(|e| e.1)
            .collect::<Vec<_>>(),
        ["item:A", "item:A#2", "index:3"]
    );
    assert_eq!(
        node(&graph, "item:A").properties["properties"]["V"]["value"],
        2
    );
    let second = node(&graph, "item:A#2");
    assert_eq!(second.properties["occurrence"], 2);
    assert_eq!(
        second.properties["properties"]["R"]["resolution"],
        "ambiguous"
    );
    assert!(edges(&graph, "references").is_empty());
    assert_eq!(
        codes(&graph),
        [
            ("duplicate_referent", Some("item:A")),
            ("missing_referent", Some("index:3")),
            ("duplicate_property", Some("item:A.V")),
            ("ambiguous_reference", Some("item:A#2.R")),
        ]
    );
}

#[test]
fn values_have_their_types() {
    let properties = "
        <bool name=\"Anchored\">true</bool>
        <float name=\"Big\">INF</float>
        <token name=\"Shape\">1</token>
        <string name=\"Blank\">  </string>
        <BinaryString name=\"Tags\"><![CDATA[YWJj\n ZA==]]></BinaryString>
        <Color3uint8 name=\"Color\">4288914085</Color3uint8>
        <UDim2 name=\"Size\"><XS>0.5</XS><XO>-3</XO><YS>1</YS><YO>4</YO></UDim2>
        <Content name=\"Mesh\"><url>rbxassetid://1</url></Content>
        <Content name=\"NoMesh\"><null></null></Content>
        <NumberRange name=\"Range\">1 2 </NumberRange>
        <PhysicalProperties name=\"Physics\"><CustomPhysics>false</CustomPhysics></PhysicalProperties>";
    let graph = graph(&item("Part", "A", properties, ""));
    let listed = &node(&graph, "item:A").properties["properties"];
    for (name, value) in [
        ("Anchored", json!(true)),
        ("Big", json!("INF")),
        ("Shape", json!(1)),
        ("Blank", json!("  ")),
        ("Tags", json!("YWJjZA==")),
        ("Color", json!({"R": 163, "G": 162, "B": 165})),
        ("Size", json!({"XS": 0.5, "XO": -3, "YS": 1.0, "YO": 4})),
        ("Mesh", json!("rbxassetid://1")),
        ("Range", json!([1.0, 2.0])),
        ("Physics", json!({"CustomPhysics": false})),
    ] {
        assert_eq!(listed[name]["value"], value, "{name}");
    }
    assert_eq!(listed["NoMesh"]["null"], true);
    assert_eq!(codes(&graph), []);
}

#[test]
fn what_is_not_read_is_listed_and_the_rest_is_kept() {
    let long = "x".repeat(registry::MAX_TEXT_BYTES + 1);
    let properties = format!(
        "<Hologram name=\"New\"><a><b/></a></Hologram><Hologram name=\"Empty\"/>\
         <int name=\"Odd\">many</int>\
         <Vector3 name=\"Short\"><X>1</X><Y>2</Y></Vector3>\
         <ProtectedString name=\"Source\">{long}</ProtectedString>\
         <bool name=\"Last\">true</bool>"
    );
    let graph = graph(&item(
        "Script",
        "A",
        &properties,
        &item("Folder", "B", "", ""),
    ));
    let listed = &node(&graph, "item:A").properties["properties"];
    assert_eq!(
        listed["New"],
        json!({"type": "Hologram", "omitted": "unsupported_type"})
    );
    assert_eq!(listed["Source"]["bytes"], long.len());
    assert_eq!(
        listed["Source"]["sha256"],
        makingrest_wbcore::menu::sha256_hex(long.as_bytes())
    );
    assert_eq!(listed["Last"]["value"], true);
    node(&graph, "item:B");
    assert_eq!(
        codes(&graph),
        [
            ("malformed_property", Some("item:A.Odd")),
            ("malformed_property", Some("item:A.Short")),
            ("unsupported_type", Some("item:A.Empty")),
            ("unsupported_type", Some("item:A.New")),
            ("text_too_long", Some("item:A.Source")),
        ]
    );
}

#[test]
fn diagnostics_and_properties_are_bounded_but_nodes_are_not_dropped() {
    let unknown = "<Hologram name=\"H\"/>";
    let many: String = (0..1000)
        .map(|at| item("Part", &format!("P{at}"), unknown, ""))
        .collect();
    let graph_of_many = graph(&many);
    assert_eq!(graph_of_many.nodes.len(), 1001);
    assert!(graph_of_many.diagnostics.len() <= registry::MAX_DIAGNOSTICS);
    let last = graph_of_many.diagnostics.last().unwrap();
    assert!(last.message.starts_with("1000 in all"), "{last:?}");

    // Each text is short enough, but not all of them together.
    let text = "y".repeat(1000);
    let full: String = (0..40)
        .map(|at| format!("<string name=\"S{at:02}\">{text}</string>"))
        .collect();
    let graph = graph(&item("Folder", "F", &full, ""));
    let listed = node(&graph, "item:F").properties["properties"]
        .as_object()
        .unwrap();
    assert_eq!(listed.len(), 40);
    let omitted = listed.values().filter(|v| v["omitted"] == "node_limit");
    let omitted = omitted.count();
    assert!(omitted > 0 && omitted < 40, "{omitted}");
    assert!(codes(&graph).iter().all(|(code, _)| *code == "node_limit"));
}

#[test]
fn deep_ancestry_does_not_overflow_the_stack() {
    let depth = 50_000;
    let text = file(&("<Item class=\"Folder\">".repeat(depth) + &"</Item>".repeat(depth)));
    let graph = parse_xml(&text).unwrap().graph;
    assert_eq!(graph.nodes.len(), depth + 1);
    assert_eq!(edges(&graph, "contains").len(), depth);

    let value = "<a>".repeat(depth) + &"</a>".repeat(depth);
    let graph = parse_xml(&file(&item(
        "Part",
        "A",
        &format!("<Vector3 name=\"V\">{value}</Vector3>"),
        "",
    )));
    let graph = graph.unwrap().graph;
    assert_eq!(codes(&graph), [("malformed_property", Some("item:A.V"))]);
}

#[test]
fn a_file_with_too_many_items_is_refused_whole() {
    let text = file(&"<Item class=\"Folder\"/>".repeat(registry::MAX_NODES));
    let error = parse_xml(&text).unwrap_err();
    assert_eq!(error.code, "RegistryArtifactInvalid");
}

#[test]
fn a_damaged_file_is_refused_without_its_text() {
    let long = "secret".repeat(100);
    for text in [
        String::new(),
        "<roblox version=\"4\">".into(),
        "<roblox version=\"4\"><Item class=\"Part\">".into(),
        "<roblox version=\"4\"><Item class=\"Part\"></roblox>".into(),
        "<roblox version=\"3\"></roblox>".into(),
        "<roblox></roblox>".into(),
        "<secret version=\"4\"></secret>".into(),
        file("") + &file(""),
        file("") + "secret",
        file("<Item referent=\"secret\"/>"),
        file("<Item class=\"A\" class=\"secret\"/>"),
        file(&item("Part", &long, "", "")),
        file(&item(
            "Part",
            "A",
            "<string name=\"S\">&secret;</string>",
            "",
        )),
        format!("<!DOCTYPE roblox [<!ENTITY a \"secret\">]>{}", file("")),
        file(&item("Part", "A", &item("Part", "secret", "", ""), "")),
    ] {
        let error = refused(&text);
        assert!(!error.contains("secret"), "{error}");
    }
}

#[test]
fn files_are_told_apart_by_their_start() {
    assert!(is_xml(
        b"\xef\xbb\xbf\r\n<roblox xmlns:xmime=\"x\" version=\"4\">"
    ));
    assert!(!is_xml(b"<roblox!\x89\xff\r\n\x1a\n"));
    assert!(!is_xml(b"<robloxed>"));
    assert!(!is_xml(b"{}"));
    assert!(is_binary(b"<roblox!\x89\xff\r\n\x1a\n"));
}

#[test]
fn the_same_text_gives_the_same_graph() {
    let text = file(&item("Part", "A", "<Ref name=\"R\">A</Ref>", ""));
    assert_eq!(parse_xml(&text).unwrap(), parse_xml(&text).unwrap());
}
