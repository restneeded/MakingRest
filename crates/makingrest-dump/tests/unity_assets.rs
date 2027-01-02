//! The graph of synthetic Unity files. `scripts/unitypy/test_unity_assets.py` makes the files and
//! what the decoder says about each, and checks that both are still the committed ones.

use makingrest_bindb::registry::{Node, Severity, Space};
use makingrest_dump::registry::Projection;
use makingrest_dump::unity_assets::{self, UnityAssets};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/unity")
        .join(name)
}

fn output(name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(path(&format!("{name}.json"))).unwrap()).unwrap()
}

fn graph_of(output: &Value) -> UnityAssets {
    unity_assets::parse(output.to_string().as_bytes()).unwrap()
}

fn read(name: &str) -> UnityAssets {
    graph_of(&output(name))
}

/// The object with the path ID in the file at `file`.
#[track_caller]
fn object<'a>(graph: &'a Projection, output: &Value, file: usize, id: i64) -> &'a Node {
    let sha256 = output["result"]["files"][file]["sha256"].as_str().unwrap();
    let key = format!("file:{sha256}/object:{id}");
    graph.nodes.iter().find(|node| node.key == key).unwrap()
}

/// Where the edges of a kind from the node go, as path IDs in their order.
fn to(graph: &Projection, from: &str, kind: &str) -> Vec<i64> {
    let edges = graph.edges.iter();
    let mut edges: Vec<_> = edges
        .filter(|edge| edge.from == from && edge.kind == kind)
        .collect();
    edges.sort_by_key(|edge| edge.ordinal);
    let id = |key: &str| key.rsplit(':').next().unwrap().parse().unwrap();
    edges.iter().map(|edge| id(&edge.to)).collect()
}

fn codes(graph: &Projection) -> Vec<&str> {
    let mut codes: Vec<_> = graph.diagnostics.iter().map(|one| &*one.code).collect();
    codes.dedup();
    codes
}

#[test]
fn a_bundle_keeps_its_ancestry_and_the_order_of_siblings() {
    let out = output("rig.bundle");
    let found = graph_of(&out);
    let graph = &found.graph;
    assert!(found.is_bundle);
    assert_eq!(found.version.as_deref(), Some("2022.3.10f1"));
    assert!(graph.diagnostics.is_empty(), "{:?}", graph.diagnostics);

    let hero = object(graph, &out, 0, 11);
    assert_eq!((&*hero.class, &*hero.name), ("Transform", "Hero"));
    assert_eq!(hero.properties["root"], true);
    assert_eq!(to(graph, &hero.key, "child"), [13, 14, 12]);
    assert_eq!(to(graph, &hero.key, "game_object"), [1]);

    // Two siblings have one name, and their keys tell them apart.
    let (one, other) = (object(graph, &out, 0, 12), object(graph, &out, 0, 13));
    assert_eq!((&*one.name, &*other.name), ("Bone", "Bone"));
    assert_eq!(one.transforms[0].space, Space::Parent);
    assert_eq!(
        one.transforms[0].matrix,
        [1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 2.0, 0.0, 0.0, 1.0, 3.0]
    );
    // A quarter turn around Y takes Z to X, at twice the size.
    let expected = [0.0, 0.0, 2.0, 0.0, 0.0, 2.0, 0.0, 0.0, -2.0, 0.0, 0.0, 0.0];
    for (own, right) in other.transforms[0].matrix.iter().zip(expected) {
        assert!((own - right).abs() < 1e-6, "{:?}", other.transforms[0]);
    }
}

#[test]
fn an_inactive_template_is_a_root_of_its_own() {
    let out = output("rig.bundle");
    let graph = graph_of(&out).graph;
    let template = object(&graph, &out, 0, 15);
    assert_eq!(template.name, "Template");
    assert_eq!(template.properties["active"], false);
    assert_eq!(template.properties["root"], true);
    assert_eq!(to(&graph, &template.key, "child"), [16]);
    // Its child is active itself, which is all that the file says.
    assert_eq!(object(&graph, &out, 0, 16).properties["active"], true);
    let file = template.key.split('/').next().unwrap();
    assert_eq!(to(&graph, file, "root"), [11, 15]);
}

#[test]
fn a_file_keeps_both_versions_its_platform_and_where_typetrees_are_from() {
    let bundle = read("rig.bundle").graph;
    let file = &bundle.nodes[1];
    assert_eq!(
        (&*file.class, &*file.name),
        ("unity_serialized_file", "CAB-rig")
    );
    assert_eq!(file.properties["cab"], "CAB-rig");
    assert_eq!(file.properties["unity_version"], "0.0.0");
    assert_eq!(file.properties["effective_version"], "2022.3.10f1");
    assert_eq!(file.properties["version_source"], "bundle");
    assert_eq!(file.properties["platform"], 19);
    assert_eq!(file.properties["platform_name"], "StandaloneWindows64");
    assert_eq!(bundle.nodes[2].properties["typetree"], "embedded");
    assert_eq!(bundle.nodes[0].properties["skipped_files"], 1);

    let out = output("stripped.assets");
    let plain = graph_of(&out);
    assert!(!plain.is_bundle);
    let file = &plain.graph.nodes[1];
    assert_eq!(file.properties["version_source"], "file");
    assert_eq!(
        object(&plain.graph, &out, 0, 1).properties["typetree"],
        "tpk"
    );
}

#[test]
fn a_parent_that_is_not_there_is_named_and_not_guessed() {
    let out = output("stripped.assets");
    let graph = graph_of(&out).graph;
    let parent = |id| object(&graph, &out, 0, id).properties["parent"].clone();
    let reference = |file, path, why| json!({"file_id": file, "path_id": path, "resolution": why});
    assert_eq!(parent(11), reference(0, 99, "missing"));
    assert_eq!(parent(12), reference(1, 7, "external"));
    assert_eq!(parent(13), reference(0, 20, "stripped"));
    assert_eq!(parent(14), reference(0, 30, "wrong_class"));
    for id in [11, 12, 13, 14] {
        let node = object(&graph, &out, 0, id);
        assert!(!node.properties.contains_key("root"), "{node:?}");
    }
    let owner = &object(&graph, &out, 0, 15).properties["game_object"];
    assert_eq!(*owner, reference(0, 97, "missing"));

    // The stripped one is a node, and its child still is below it.
    let stripped = object(&graph, &out, 0, 20);
    assert_eq!(stripped.properties["stripped"], true);
    assert_eq!(stripped.properties["undecoded"], "malformed");
    assert!(stripped.transforms.is_empty());
    assert_eq!(to(&graph, &stripped.key, "child"), [13]);

    let missing = &object(&graph, &out, 0, 14).properties["unresolved_children"];
    assert_eq!(
        *missing,
        json!([{"file_id": 0, "path_id": 98, "resolution": "missing", "ordinal": 0}])
    );
    let external = graph.nodes.iter().find(|one| one.class == "unity_external");
    let external = &external.unwrap().properties;
    assert_eq!(external["path"], "archive:/CAB-base/CAB-base");
    assert_eq!(external["resolution"], "external");
    assert_eq!(graph.nodes[0].properties["partial"], true);
    assert_eq!(
        codes(&graph),
        [
            "object_stripped",
            "unresolved_reference",
            "child_mismatch",
            "external_file"
        ]
    );
}

#[test]
fn a_broken_file_of_a_bundle_does_not_hide_the_others() {
    let out = output("partial.bundle");
    let graph = graph_of(&out).graph;
    let arm = object(&graph, &out, 0, 7);
    let base = object(&graph, &out, 1, 7);
    assert_ne!(arm.key, base.key);
    // The parent is in the other file, which does not list it.
    assert!(!arm.properties.contains_key("parent"));
    let edge = graph
        .edges
        .iter()
        .find(|edge| edge.kind == "child")
        .unwrap();
    assert_eq!((&edge.from, &edge.to), (&base.key, &arm.key));

    assert_eq!(graph.nodes[0].properties["partial"], true);
    assert_eq!(graph.nodes[0].properties["failed_files"], 1);
    let failed = &graph.diagnostics[0];
    assert_eq!(
        (failed.severity, &*failed.code, failed.subject.as_deref()),
        (Severity::Error, "file_undecoded", Some("CAB-cut"))
    );
}

#[test]
fn parents_and_children_that_disagree_make_no_loop() {
    let out = output("conflict.assets");
    let graph = graph_of(&out).graph;
    for id in [11, 12] {
        let node = object(&graph, &out, 0, id);
        assert_eq!(node.properties["parent"]["resolution"], "loop");
        assert!(to(&graph, &node.key, "child").is_empty());
    }
    // The child names 15, not 13 that lists it twice.
    assert!(to(&graph, &object(&graph, &out, 0, 13).key, "child").is_empty());
    assert_eq!(to(&graph, &object(&graph, &out, 0, 15).key, "child"), [14]);
    assert_eq!(
        codes(&graph),
        ["ancestry_loop", "child_mismatch", "child_not_listed"]
    );
}

#[test]
fn keys_depend_on_the_content_and_not_on_the_name_of_a_file() {
    let mut out = output("rig.bundle");
    let before = graph_of(&out).graph;
    out["result"]["files"][0]["name"] = json!("CAB-renamed");
    let after = graph_of(&out).graph;
    let keys = |graph: &Projection| -> Vec<String> {
        graph.nodes.iter().map(|node| node.key.clone()).collect()
    };
    assert_eq!(keys(&before), keys(&after));
    assert_eq!(before.edges, after.edges);

    // The same content twice in one bundle.
    let twice = out["result"]["files"][0].clone();
    out["result"]["files"].as_array_mut().unwrap().push(twice);
    let twice = graph_of(&out).graph;
    assert_eq!(codes(&twice), ["duplicate_file"]);
    assert!(twice.nodes.iter().any(|node| node.key.ends_with("#2")));
}

#[test]
fn a_rotation_without_a_length_gives_no_matrix() {
    let mut out = output("rig.bundle");
    out["result"]["files"][0]["transforms"][1]["rotation"] = json!([0.0, 0.0, 0.0, 0.0]);
    out["result"]["files"][0]["transforms"][2]["scale"] = Value::Null;
    let graph = graph_of(&out).graph;
    for id in [12, 13] {
        assert!(object(&graph, &out, 0, id).transforms.is_empty());
    }
    assert_eq!(codes(&graph), ["transform_invalid"]);
}

#[test]
fn a_refused_file_says_why() {
    for (code, expected) in [
        ("not_unity", "UnityAssetsInvalid"),
        ("unsupported", "UnityAssetsUnsupported"),
        ("version_missing", "UnityVersionMissing"),
        ("limit", "UnityAssetsTooLarge"),
        ("malformed", "UnityAssetsMalformed"),
    ] {
        let out = json!({"schema": 1, "decoder": "x", "error": {"code": code, "message": "why"}});
        let failure = unity_assets::parse(out.to_string().as_bytes()).unwrap_err();
        assert_eq!((&*failure.code, &*failure.message), (expected, "why"));
    }
    let newer = json!({"schema": 2, "decoder": "x"}).to_string();
    for broken in ["", "{}", &*newer, r#"{"schema": 1, "decoder": "x"}"#] {
        let failure = unity_assets::parse(broken.as_bytes()).unwrap_err();
        assert_eq!(failure.code, "UnityDecoderFailed");
    }
}

#[test]
fn bundles_and_serialized_files_are_told_by_their_header() {
    for name in ["rig.bundle", "partial.bundle"] {
        let bytes = std::fs::read(path(name)).unwrap();
        assert!(unity_assets::is_bundle(&bytes));
        assert!(!unity_assets::is_serialized_file(&bytes));
    }
    for name in ["stripped.assets", "conflict.assets"] {
        let mut bytes = std::fs::read(path(name)).unwrap();
        assert!(!unity_assets::is_bundle(&bytes));
        assert!(unity_assets::is_serialized_file(&bytes));
        // The header has the size, so one that is cut off is not taken for one.
        bytes.pop();
        assert!(!unity_assets::is_serialized_file(&bytes));
    }
    for other in [&b""[..], b"UnityFS", b"{}", &[0; 64]] {
        assert!(!unity_assets::is_bundle(other) && !unity_assets::is_serialized_file(other));
    }
}
