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

/// The variant of the renderer, if it has one.
fn variant<'a>(graph: &'a Projection, renderer: &Node) -> Option<&'a Node> {
    let mut edges = graph
        .edges
        .iter()
        .filter(|edge| edge.from == renderer.key && edge.kind == "variant");
    let edge = edges.next()?;
    assert!(edges.next().is_none());
    graph.nodes.iter().find(|node| node.key == edge.to)
}

#[test]
fn a_renderer_is_linked_to_its_object_mesh_and_ordered_bones() {
    let out = output("skinned.assets");
    let graph = graph_of(&out).graph;
    let body = object(&graph, &out, 0, 21);
    assert_eq!(
        (&*body.class, &*body.name),
        ("SkinnedMeshRenderer", "Body0")
    );
    assert_eq!(to(&graph, &body.key, "game_object"), [4]);
    assert_eq!(to(&graph, &body.key, "transform"), [14]);
    assert_eq!(to(&graph, &body.key, "mesh"), [31]);
    assert_eq!(to(&graph, &body.key, "root_bone"), [11]);
    assert_eq!(to(&graph, &body.key, "bone"), [11, 12, 13]);
    assert_eq!(body.properties["bones"], 3);
    for none in ["mesh", "root_bone", "unresolved_bones", "invalid"] {
        assert!(!body.properties.contains_key(none), "{body:?}");
    }
    // Two bones have one name, and are still two.
    let names = [12, 13].map(|id| &*object(&graph, &out, 0, id).name);
    assert_eq!(names, ["Arm", "Arm"]);

    let mesh = object(&graph, &out, 0, 31);
    assert_eq!((&*mesh.class, &*mesh.name), ("Mesh", ""));
    assert_eq!(mesh.properties["bind_poses"], 3);
    assert_eq!(mesh.properties["bone_name_hashes"], 3);
    // One for each place, and another one for each other pose.
    let hashes = mesh.properties["bind_pose_hashes"].as_array().unwrap();
    assert_eq!(hashes.len(), 3);
    assert!(hashes.iter().all(|hash| hash.as_str().unwrap().len() == 16));
    assert_ne!(hashes[0], hashes[2]);
    let decoded = &out["result"]["files"][0]["meshes"][0];
    assert_eq!(
        decoded["bind_poses"][2],
        json!([
            1.0, 0.0, 0.0, -2.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0
        ])
    );
    assert_eq!(decoded["bone_name_hashes"][2], 0xF000_0002_u32);
}

#[test]
fn renderers_with_one_mesh_are_variants_of_their_own() {
    let out = output("skinned.assets");
    let graph = graph_of(&out).graph;
    let [one, same, reordered] = [21, 22, 23].map(|id| object(&graph, &out, 0, id));
    for renderer in [one, same, reordered] {
        assert_eq!(to(&graph, &renderer.key, "mesh"), [31]);
    }
    assert_eq!(to(&graph, &same.key, "bone"), [11, 12, 13]);
    assert_eq!(to(&graph, &reordered.key, "bone"), [11, 13, 12]);
    let variants = [one, same, reordered].map(|one| variant(&graph, one).unwrap());
    let skin = &object(&graph, &out, 0, 31).properties["skin_sha256"];
    for found in variants {
        assert_eq!(found.class, "renderer_variant");
        assert_eq!(found.properties["skin_sha256"], *skin);
    }
    let hash = |node: &Node| node.key.rsplit(':').next().unwrap().to_string();
    assert_ne!(hash(variants[0]), hash(variants[1]));
    assert_ne!(hash(variants[0]), hash(variants[2]));

    // The order alone makes another one of the same renderer.
    let mut changed = out.clone();
    changed["result"]["files"][0]["renderers"][0]["bones"] = json!([[0, 11], [0, 13], [0, 12]]);
    let after = graph_of(&changed).graph;
    let after = variant(&after, object(&after, &changed, 0, 21)).unwrap();
    assert_ne!(hash(after), hash(variants[0]));
    assert_eq!(after.properties, variants[0].properties);

    // So does what the mesh has.
    let mut changed = out.clone();
    changed["result"]["files"][0]["meshes"][0]["bind_poses"][0][3] = json!(5.0);
    let after = graph_of(&changed).graph;
    let after = variant(&after, object(&after, &changed, 0, 21)).unwrap();
    assert_ne!(hash(after), hash(variants[0]));
}

#[test]
fn a_bone_that_is_not_there_keeps_its_place() {
    let out = output("skinned.assets");
    let graph = graph_of(&out).graph;
    let bones = &out["result"]["files"][0]["renderers"][4]["bones"];
    assert_eq!(
        *bones,
        json!([[0, 11], [0, 0], [0, 99], [0, 40], [1, 7], [0, 12]])
    );
    let body = object(&graph, &out, 0, 25);
    let edges = graph.edges.iter();
    let edges: Vec<_> = edges
        .filter(|edge| edge.from == body.key && edge.kind == "bone")
        .map(|edge| (edge.ordinal, edge.to.rsplit(':').next().unwrap()))
        .collect();
    assert_eq!(edges, [(0, "11"), (5, "12")]);
    let entry = |n, file, path, why| json!({"ordinal": n, "file_id": file, "path_id": path, "resolution": why});
    assert_eq!(
        body.properties["unresolved_bones"],
        json!([
            entry(1, 0, 0, "null"),
            entry(2, 0, 99, "missing"),
            entry(3, 0, 40, "wrong_class"),
            entry(4, 1, 7, "external"),
        ])
    );
    assert_eq!(body.properties["unresolved_bone_count"], 4);
    assert_eq!(body.properties["bones"], 6);
    assert_eq!(body.properties["root_bone"]["resolution"], "null");
    assert!(variant(&graph, body).is_some());

    let other = object(&graph, &out, 0, 26);
    assert_eq!(other.properties["mesh"]["resolution"], "missing");
    assert_eq!(other.properties["root_bone"]["resolution"], "wrong_class");
    assert_eq!(to(&graph, &other.key, "bone"), [12]);
    let found = variant(&graph, other).unwrap();
    assert!(!found.properties.contains_key("skin_sha256"));
    assert_eq!(
        codes(&graph),
        [
            "unresolved_reference",
            "unresolved_bone",
            "bind_pose_mismatch",
            "external_file"
        ]
    );
}

#[test]
fn another_number_of_bind_poses_makes_only_that_renderer_invalid() {
    let out = output("skinned.assets");
    let graph = graph_of(&out).graph;
    let invalid: Vec<_> = graph
        .nodes
        .iter()
        .filter(|node| node.properties.contains_key("invalid"))
        .collect();
    let body = object(&graph, &out, 0, 24);
    assert_eq!(invalid, [body]);
    assert_eq!(body.properties["invalid"], "bind_pose_count");
    assert_eq!(body.properties["bones"], 2);
    assert_eq!(body.properties["bind_poses"], 3);
    assert!(to(&graph, &body.key, "bone").is_empty());
    assert!(variant(&graph, body).is_none());
    assert_eq!(to(&graph, &body.key, "mesh"), [31]);
    let about: Vec<_> = graph
        .diagnostics
        .iter()
        .filter(|one| one.code == "bind_pose_mismatch")
        .map(|one| one.subject.as_deref())
        .collect();
    assert_eq!(about, [Some(&*body.key)]);
    for id in [21, 22, 23, 25, 26] {
        assert!(variant(&graph, object(&graph, &out, 0, id)).is_some());
    }
}

#[test]
fn a_mesh_can_be_in_another_file_of_the_bundle() {
    let mut out = output("skinned.assets");
    let files = out["result"]["files"].as_array_mut().unwrap();
    let mut other = files[0].clone();
    for list in ["game_objects", "transforms", "renderers", "externals"] {
        other[list] = json!([]);
    }
    other["name"] = json!("CAB-base");
    other["sha256"] = json!("a".repeat(64));
    files[0]["meshes"] = json!([]);
    files[0]["renderers"][0]["mesh"] = json!([1, 31]);
    files.push(other);
    let before = graph_of(&out).graph;
    let body = object(&before, &out, 0, 21);
    let mesh = object(&before, &out, 1, 31);
    assert!(
        before
            .edges
            .iter()
            .any(|edge| edge.kind == "mesh" && edge.from == body.key && edge.to == mesh.key)
    );
    let before = variant(&before, body).unwrap().key.clone();
    // The vertices are not read, but the hash of the file has them.
    out["result"]["files"][1]["sha256"] = json!("b".repeat(64));
    let after = graph_of(&out).graph;
    let after = variant(&after, object(&after, &out, 0, 21)).unwrap();
    assert_ne!(after.key, before);
}

#[test]
fn avatars_keep_unique_human_mappings_and_generic_rigs() {
    let out = output("avatars.assets");
    let graph = graph_of(&out).graph;
    let human = object(&graph, &out, 0, 31);
    assert_eq!(human.properties["human_bones"], 1);
    assert_eq!(to(&graph, &human.key, "human_bone"), [12]);
    let generic = object(&graph, &out, 0, 32);
    assert_eq!(generic.properties["generic"], true);
    let animator = object(&graph, &out, 0, 21);
    assert_eq!(to(&graph, &animator.key, "avatar"), [31]);
    let renderer = object(&graph, &out, 0, 41);
    assert_eq!(to(&graph, &renderer.key, "avatar"), [31]);
    let variant = variant(&graph, renderer).unwrap();
    assert_eq!(variant.properties["avatar"], human.key);
    assert_eq!(to(&graph, &variant.key, "avatar"), [31]);
    let missing = object(&graph, &out, 0, 22);
    assert_eq!(missing.properties["avatar"]["resolution"], "missing");
    assert_eq!(codes(&graph), ["unresolved_reference"]);
}

/// The entry of a path in `path_list`.
#[track_caller]
fn listed<'a>(clip: &'a Node, path: &str) -> &'a Value {
    let list = clip.properties["path_list"].as_array().unwrap();
    list.iter().find(|one| one["path"] == path).unwrap()
}

#[test]
fn clips_are_linked_only_by_a_whole_path_that_one_transform_has() {
    let out = output("clips.assets");
    let graph = graph_of(&out).graph;
    let wave = object(&graph, &out, 0, 51);
    assert_eq!((&*wave.class, &*wave.name), ("AnimationClip", "Wave"));
    // Both are named Hand.
    assert_eq!(to(&graph, &wave.key, "animation_path"), [14, 15]);
    assert_eq!(wave.properties["paths"], 6);
    assert_eq!(wave.properties["linked_paths"], 2);
    assert_eq!(
        wave.properties["unlinked_paths"],
        json!({"ambiguous": 1, "empty": 1, "unmatched": 2})
    );
    let hand = listed(wave, "LeftArm/Hand");
    assert_eq!(hand["classes"], json!([4, 137]));
    assert!(hand.get("resolution").is_none());
    assert_eq!(
        listed(wave, "LeftArm/Hand/Finger")["resolution"],
        "ambiguous"
    );
    // No text is known of the name alone, or of what is not below an Animator.
    let list = wave.properties["path_list"].as_array().unwrap();
    let unknown = list.iter().filter(|one| one.get("path").is_none());
    let unknown: Vec<_> = unknown.map(|one| &one["resolution"]).collect();
    assert_eq!(unknown, ["empty", "unmatched", "unmatched"]);

    let legacy = object(&graph, &out, 0, 52);
    assert_eq!(to(&graph, &legacy.key, "animation_path"), [12, 13, 15]);
    assert_eq!(listed(legacy, "Gone")["resolution"], "unmatched");

    let broken = object(&graph, &out, 0, 53);
    assert_eq!(broken.class, "AnimationClip");
    assert_eq!(broken.properties["undecoded"], "malformed");
    assert_eq!(
        codes(&graph),
        ["object_undecoded", "animation_path_unlinked"]
    );

    // A path is only evidence for its Transform.
    let others = graph.edges.iter().filter(|edge| {
        [&wave.key, &legacy.key].contains(&&edge.from) && edge.kind != "animation_path"
    });
    assert_eq!(others.count(), 0);
}

#[test]
fn a_clip_without_a_hierarchy_of_its_own_is_not_linked() {
    let out = output("clip_only.assets");
    let graph = graph_of(&out).graph;
    let clip = object(&graph, &out, 0, 51);
    assert_eq!(
        clip.properties["unlinked_paths"],
        json!({"no_hierarchy": 2})
    );
    // The Avatar has the text of one.
    assert_eq!(listed(clip, "Hips/Spine")["resolution"], "no_hierarchy");
    assert_eq!(codes(&graph), ["animation_path_unlinked"]);

    // The hierarchy is in another file of the bundle.
    let mut out = output("clips.assets");
    let files = out["result"]["files"].as_array_mut().unwrap();
    let mut other = files[0].clone();
    for (name, list) in other.as_object_mut().unwrap() {
        if list.is_array() && name != "clips" {
            *list = json!([]);
        }
    }
    other["name"] = json!("CAB-clips");
    other["sha256"] = json!("a".repeat(64));
    files[0]["clips"] = json!([]);
    files.push(other);
    let graph = graph_of(&out).graph;
    let wave = object(&graph, &out, 1, 51);
    assert_eq!(wave.properties["linked_paths"], 0);
    assert_eq!(wave.properties["unlinked_paths"]["other_file"], 2);
    assert!(graph.edges.iter().all(|edge| edge.kind != "animation_path"));
}

#[test]
fn another_animator_with_the_same_path_makes_it_ambiguous() {
    let mut out = output("clips.assets");
    let file = &mut out["result"]["files"][0];
    // 18 is renamed and moved below an Animator of its own, on 13.
    file["game_objects"][7]["name"] = json!("LeftArm");
    file["transforms"][7]["father"] = json!([0, 13]);
    let mut animator = file["animators"][0].clone();
    animator["path_id"] = json!(22);
    animator["game_object"] = json!([0, 3]);
    file["animators"].as_array_mut().unwrap().push(animator);
    let graph = graph_of(&out).graph;
    let legacy = object(&graph, &out, 0, 52);
    assert_eq!(to(&graph, &legacy.key, "animation_path"), [13, 15]);
    assert_eq!(listed(legacy, "LeftArm")["resolution"], "ambiguous");
}

#[test]
fn the_paths_of_a_large_clip_are_listed_only_in_part() {
    let mut out = output("clip_only.assets");
    let text = "\u{1}".repeat(300);
    let few: Vec<_> = (1..=500).map(|hash| json!([hash, [4], text])).collect();
    let many: Vec<_> = (1..=500).map(|hash| json!([hash, [4], null])).collect();
    for (paths, listed) in [(few, 4), (many, 64)] {
        out["result"]["files"][0]["clips"][0]["paths"] = json!(paths);
        let graph = graph_of(&out).graph;
        let clip = object(&graph, &out, 0, 51);
        assert_eq!(clip.properties["paths"], 500);
        let list = clip.properties["path_list"].as_array().unwrap();
        assert_eq!(list.len(), listed);
    }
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
    for name in ["stripped.assets", "conflict.assets", "skinned.assets"] {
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
