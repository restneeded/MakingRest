//! Rigs of synthetic Unity files, matched with Transforms that a game could have. The graphs are
//! made by the real importer from what the decoder would write.

use makingrest_dump::registry::Projection;
use makingrest_dump::unity_assets;
use makingrest_dump::unity_rig::{
    Annotations, Candidate, Head, JointRole, LiveTransform, NoHead, Partition, Reason, Side, Slot,
    annotate,
};
use serde_json::{Value, json};

/// The GameObject of the Transform N has the path ID N + 1000.
const OWNER: i64 = 1000;
const MESH: i64 = 5000;
const AVATAR: i64 = 6000;

/// One serialized file, as the decoder would write it.
struct Asset(Value);

impl Asset {
    /// From the path ID, name, and parent of each Transform, where 0 is no parent.
    fn new(transforms: &[(i64, &str, i64)]) -> Self {
        let mut out = Self(json!({
            "name": "", "sha256": "a".repeat(64), "bytes": 1, "format": 22, "big_endian": false,
            "unity_version": "2022.3.10f1", "effective_version": "2022.3.10f1",
            "version_source": "file", "platform": 19, "platform_name": "StandaloneWindows64",
            "has_typetrees": false, "objects": 1, "classes": {},
            "externals": [{"path": "other.assets", "guid": null, "type": 0}],
            "game_objects": [], "transforms": [], "renderers": [], "meshes": [], "avatars": [],
            "animators": [], "clips": [], "failed": [], "targets": [],
        }));
        for (id, name, parent) in transforms {
            out.push(
                "game_objects",
                json!({
                    "path_id": id + OWNER, "class_id": 1, "stripped": false, "typetree": "tpk",
                    "name": name, "name_note": null, "active": true, "layer": 0, "tag": 0,
                    "components": 1,
                }),
            );
            let children = transforms.iter().filter(|one| one.2 == *id);
            let children: Vec<_> = children.map(|one| json!([0, one.0])).collect();
            out.push(
                "transforms",
                json!({
                    "path_id": id, "class_id": 4, "stripped": false, "typetree": "tpk",
                    "game_object": [0, id + OWNER], "father": [0, parent], "children": children,
                    "position": [0.0, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0, 1.0],
                    "scale": [1.0, 1.0, 1.0],
                }),
            );
        }
        out
    }

    fn push(&mut self, list: &str, one: Value) {
        self.0[list].as_array_mut().unwrap().push(one);
    }

    /// Adds a renderer to the GameObject of a Transform. The mesh is not in the file.
    fn skin(mut self, id: i64, on: i64, root_bone: i64, bones: Value) -> Self {
        self.push(
            "renderers",
            json!({
                "path_id": id, "class_id": 137, "stripped": false, "typetree": "tpk",
                "game_object": [0, on + OWNER], "mesh": [0, MESH], "root_bone": [0, root_bone],
                "bones": bones,
            }),
        );
        self
    }

    /// Adds an Animator with an Avatar, from the human and own name of each human bone.
    fn avatar(mut self, on: i64, human: &[(&str, &str)], root_motion: &str) -> Self {
        let human = human.iter();
        let human: Vec<_> = human
            .map(|(human, bone)| json!({"human_name": human, "bone_name": bone}))
            .collect();
        self.push(
            "avatars",
            json!({
                "path_id": AVATAR, "class_id": 90, "stripped": false, "typetree": "tpk",
                "name": "", "tos": [], "human": human, "skeleton": [],
                "root_motion_bone_name": root_motion,
            }),
        );
        self.push(
            "animators",
            json!({
                "path_id": AVATAR + 1, "class_id": 95, "stripped": false, "typetree": "tpk",
                "game_object": [0, on + OWNER], "avatar": [0, AVATAR],
            }),
        );
        self
    }

    fn graph(&self) -> Projection {
        let output = json!({
            "schema": 1, "decoder": "test", "error": null,
            "result": {"bundle": null, "files": [self.0], "failed_files": [], "skipped_files": []},
        });
        let found = unity_assets::parse(output.to_string().as_bytes());
        found.unwrap().graph
    }
}

fn own(ids: &[i64]) -> Value {
    ids.iter().map(|id| json!([0, id])).collect()
}

/// A hero with a body and a hat of its own, where only some Transforms are bones.
const HERO: [(i64, &str, i64); 9] = [
    (1, "Hero", 0),
    (2, "Armature", 1),
    (3, "Hips", 2),
    (4, "Spine", 3),
    (5, "Head", 4),
    (6, "Leg", 3),
    (7, "Body", 1),
    (8, "Hat", 1),
    (9, "Camera", 1),
];

fn hero() -> Asset {
    Asset::new(&HERO).skin(21, 7, 3, own(&[5, 3, 6])).avatar(
        1,
        &[("Hips", "Hips"), ("Head", "Head")],
        "Hips",
    )
}

fn live(id: u64, path: &str) -> LiveTransform {
    LiveTransform {
        id,
        path: path.split('/').map(str::to_string).collect(),
    }
}

/// A renderer of an instance below `World/Player`. The identity of a joint is `base` and its place.
fn candidate(base: u64, root: &str, renderer: &str, joints: &[&str]) -> Candidate {
    let root = format!("World/Player/{root}");
    let joints = joints.iter().zip(base + 10..);
    Candidate {
        instance: format!("player-{base}"),
        entity: live(base + 1, "World/Player"),
        model_root: live(base + 2, &root),
        renderer: live(base + 3, &format!("{root}/{renderer}")),
        mesh: 77,
        skeleton: base + 4,
        variant: None,
        joints: joints
            .map(|(path, id)| live(id, &format!("{root}/{path}")))
            .collect(),
    }
}

const JOINTS: [&str; 5] = [
    "Armature/Hips",
    "Armature/Hips/Spine",
    "Armature/Hips/Spine/Head",
    "Armature/Hips/Leg",
    "Camera",
];

fn body(base: u64) -> Candidate {
    candidate(base, "Hero(Clone)", "Body", &JOINTS)
}

#[track_caller]
fn accepted(found: &Annotations) -> &Partition {
    assert_eq!(found.rejected, []);
    assert_eq!(found.partitions.len(), 1);
    &found.partitions[0]
}

#[track_caller]
fn partition(graph: &Projection, one: Candidate) -> Partition {
    accepted(&annotate(graph, &[one])).clone()
}

#[track_caller]
fn rejected(graph: &Projection, one: Candidate) -> Reason {
    let found = annotate(graph, &[one]);
    assert_eq!(found.partitions, []);
    assert_eq!(found.rejected.len(), 1);
    found.rejected[0].reason.clone()
}

fn transforms(one: &Partition) -> Vec<u64> {
    one.joints.iter().map(|joint| joint.transform).collect()
}

fn names(path: &str) -> Vec<String> {
    path.split('/').map(str::to_string).collect()
}

fn no_head(one: &Partition) -> Option<NoHead> {
    match one.head {
        Head::Proposed { .. } => None,
        Head::None { why } => Some(why),
    }
}

#[test]
fn a_direct_match_has_the_bones_in_order_and_what_connects_them() {
    let found = partition(&hero().graph(), body(100));
    // Head, Hips, and Leg as in the renderer, and then the Spine between them. Neither the
    // Armature above all of them nor the Camera is a joint.
    assert_eq!(transforms(&found), [112, 110, 113, 111]);
    let roles: Vec<_> = found.joints.iter().map(|joint| joint.role).collect();
    let (bone, ancestor) = (JointRole::Bone, JointRole::Ancestor);
    assert_eq!(roles, [bone, bone, bone, ancestor]);
    assert_eq!(found.bone_links, [(3, 0), (1, 2), (1, 3)]);
    let slots = [0, 1, 2].map(|joint| Slot::Joint { joint });
    assert_eq!(found.slots, slots);
    assert_eq!(found.joints[3].path, names("Hero/Armature/Hips/Spine"));
    assert!(found.joints[3].imported.ends_with("/object:4"));

    let Head::Proposed { joint: 0, avatar } = &found.head else {
        panic!("{:?}", found.head);
    };
    assert_eq!(found.provenance.avatar.as_ref(), Some(avatar));
    assert!(found.provenance.renderer.ends_with("/object:21"));
    assert!(found.key.mesh_variant.contains("/object:21/variant:"));
    assert_eq!(found.provenance.file_sha256, Some("a".repeat(64)));
    assert_eq!(found.provenance.mesh_instance, 77);
    assert_eq!(found.key.shared_skeleton, 104);
    assert_eq!(found.key.used_bone_subset.len(), 3);
    assert_eq!((found.entity, found.renderer), (101, 103));
}

#[test]
fn the_order_of_what_is_passed_does_not_matter() {
    let mut graph = hero().graph();
    let all = [body(100), body(200)];
    let before = annotate(&graph, &all);
    assert_eq!(before.partitions.len(), 2);
    graph.nodes.reverse();
    graph.edges.reverse();
    let mut shuffled = all;
    shuffled[0].joints.reverse();
    shuffled[1].joints.rotate_left(2);
    assert_eq!(annotate(&graph, &shuffled), before);
}

#[test]
fn a_sibling_bone_needs_its_parent_and_a_single_one_nothing() {
    let graph = Asset::new(&HERO).skin(21, 7, 3, own(&[4, 6])).graph();
    let found = partition(&graph, body(100));
    assert_eq!(transforms(&found), [111, 113, 110]);
    assert_eq!(found.bone_links, [(2, 0), (2, 1)]);

    let graph = Asset::new(&HERO).skin(21, 7, 3, own(&[5])).graph();
    let found = partition(&graph, body(100));
    assert_eq!(transforms(&found), [112]);
    assert!(found.bone_links.is_empty());
}

#[test]
fn another_bone_order_is_another_variant_with_its_own_indexes() {
    let other = Asset::new(&HERO).skin(21, 7, 3, own(&[3, 6, 5])).graph();
    let one = partition(&hero().graph(), body(100));
    let other = partition(&other, body(100));
    assert_eq!(transforms(&other), [110, 113, 112, 111]);
    assert_eq!(other.bone_links, [(0, 1), (3, 2), (0, 3)]);
    assert_eq!(one.key.used_bone_subset, other.key.used_bone_subset);
    assert_ne!(one.key, other.key);
}

#[test]
fn null_external_and_repeated_slots_keep_their_places() {
    let bones = json!([[0, 0], [0, 3], [1, 9], [0, 4], [0, 3]]);
    let graph = Asset::new(&HERO).skin(21, 7, 3, bones).graph();
    let found = partition(&graph, body(100));
    assert_eq!(
        found.slots,
        [
            Slot::Null,
            Slot::Joint { joint: 0 },
            Slot::External {
                file_id: 1,
                path_id: 9
            },
            Slot::Joint { joint: 1 },
            Slot::Joint { joint: 0 },
        ]
    );
    assert_eq!(transforms(&found), [110, 111]);
    assert_eq!(found.bone_links, [(0, 1)]);
}

#[test]
fn a_bone_that_the_asset_lost_is_not_skipped() {
    for (id, why) in [(99, "missing"), (1003, "wrong_class")] {
        let graph = Asset::new(&HERO).skin(21, 7, 3, own(&[3, id])).graph();
        let reason = Reason::UnresolvedBone {
            slot: 1,
            resolution: why.into(),
        };
        assert_eq!(rejected(&graph, body(100)), reason);
    }
    // The graph has the reason of the first 64 only.
    let bones: Vec<_> = (0..66).map(|n| [0, if n == 0 { 3 } else { 0 }]).collect();
    let graph = Asset::new(&HERO).skin(21, 7, 3, json!(bones)).graph();
    let reason = Reason::UnresolvedBone {
        slot: 65,
        resolution: "not_listed".into(),
    };
    assert_eq!(rejected(&graph, body(100)), reason);

    for bones in [json!([]), json!([[0, 0], [1, 7]])] {
        let graph = Asset::new(&HERO).skin(21, 7, 3, bones).graph();
        assert_eq!(rejected(&graph, body(100)), Reason::NoBones);
    }
}

#[test]
fn a_missing_bone_or_connecting_ancestor_rejects_the_rig() {
    let graph = hero().graph();
    for (at, path) in JOINTS.iter().enumerate().take(4) {
        let mut one = body(100);
        one.joints.remove(at);
        let path = names(&format!("Hero/{path}"));
        assert_eq!(rejected(&graph, one), Reason::MissingBone { path });
    }
    // What is not in the rig need not be there.
    let mut one = body(100);
    one.joints.pop();
    partition(&graph, one);
}

#[test]
fn a_bone_with_only_the_same_name_or_end_of_a_path_is_no_match() {
    let graph = hero().graph();
    for wrong in ["Head", "Hips/Spine/Head", "Other/Hips/Spine/Head"] {
        let mut one = body(100);
        one.joints[2] = live(112, &format!("World/Player/Hero(Clone)/{wrong}"));
        let path = names("Hero/Armature/Hips/Spine/Head");
        assert_eq!(rejected(&graph, one), Reason::MissingBone { path });
    }
    // The same path below another model is not in this one.
    let mut one = body(100);
    one.joints[2] = live(112, "World/Player/Hero/Armature/Hips/Spine/Head");
    assert!(matches!(rejected(&graph, one), Reason::MissingBone { .. }));
}

#[test]
fn a_slash_in_a_name_is_not_a_level() {
    let transforms = [(1, "Hero", 0), (2, "A/B", 1), (3, "Body", 1)];
    let graph = Asset::new(&transforms).skin(21, 3, 2, own(&[2])).graph();
    let split = candidate(100, "Hero", "Body", &["A/B"]);
    assert!(matches!(
        rejected(&graph, split.clone()),
        Reason::MissingBone { .. }
    ));
    let mut whole = split;
    whole.joints[0].path = ["World", "Player", "Hero", "A/B"].map(Into::into).to_vec();
    assert_eq!(transforms_of(&graph, whole), [110]);
}

#[track_caller]
fn transforms_of(graph: &Projection, one: Candidate) -> Vec<u64> {
    transforms(&partition(graph, one))
}

#[test]
fn duplicate_paths_of_the_game_are_rejected_if_the_rig_needs_them() {
    let graph = hero().graph();
    // A bone, a connecting ancestor, and one above all joints.
    for path in ["Armature/Hips/Leg", "Armature/Hips/Spine", "Armature"] {
        let mut one = body(100);
        for id in [190, 191] {
            one.joints
                .push(live(id, &format!("World/Player/Hero(Clone)/{path}")));
        }
        let reason = Reason::DuplicatePath {
            side: Side::Candidate,
            path: names(&format!("Hero/{path}")),
        };
        assert_eq!(rejected(&graph, one), reason);
    }
    let mut one = body(100);
    one.joints
        .push(live(190, "World/Player/Hero(Clone)/Camera"));
    partition(&graph, one);
}

#[test]
fn duplicate_paths_of_the_asset_are_rejected_if_the_rig_needs_them() {
    // The parent, name, and the path that is then there twice.
    for (parent, name, path) in [
        (3, "Leg", "Hero/Armature/Hips/Leg"),
        (3, "Spine", "Hero/Armature/Hips/Spine"),
        (1, "Armature", "Hero/Armature"),
    ] {
        let mut transforms = HERO.to_vec();
        transforms.push((10, name, parent));
        let graph = Asset::new(&transforms).skin(21, 7, 3, own(&[5, 3, 6]));
        let reason = Reason::DuplicatePath {
            side: Side::Imported,
            path: names(path),
        };
        assert_eq!(rejected(&graph.graph(), body(100)), reason);
    }
    // One name at two places is two paths.
    let mut transforms = HERO.to_vec();
    transforms.extend([(10, "Head", 6), (11, "Camera", 1)]);
    let graph = Asset::new(&transforms)
        .skin(21, 7, 3, own(&[5, 10]))
        .graph();
    let mut one = body(100);
    one.joints
        .push(live(190, "World/Player/Hero(Clone)/Armature/Hips/Leg/Head"));
    assert_eq!(transforms_of(&graph, one), [112, 190, 110, 111, 113]);
}

#[test]
fn a_path_that_is_not_known_to_its_root_is_rejected() {
    let broken = |change: fn(&mut Value)| {
        let mut asset = Asset::new(&HERO).skin(21, 7, 3, own(&[5, 3]));
        change(&mut asset.0);
        rejected(&asset.graph(), body(100))
    };
    // The Spine is below another file, its name was cut, or it has no GameObject.
    let changes: [fn(&mut Value); 3] = [
        |file| file["transforms"][3]["father"] = json!([1, 9]),
        |file| file["game_objects"][3]["name_note"] = json!("cut"),
        |file| file["transforms"][3]["game_object"] = json!([0, 0]),
    ];
    for change in changes {
        let reason = broken(change);
        let Reason::IncompletePath { imported } = &reason else {
            panic!("{reason:?}");
        };
        assert!(imported.ends_with("/object:5"));
    }
    // So is a renderer with a path like that.
    let reason = broken(|file| file["transforms"][6]["father"] = json!([1, 9]));
    assert_eq!(reason, Reason::NoVariant);
}

#[test]
fn bones_of_another_hierarchy_are_not_connected() {
    let mut transforms = HERO.to_vec();
    transforms.push((10, "Other", 0));
    for bones in [&[3, 10][..], &[10]] {
        let graph = Asset::new(&transforms).skin(21, 7, 3, own(bones)).graph();
        assert_eq!(rejected(&graph, body(100)), Reason::Disconnected);
    }
}

#[test]
fn more_than_one_variant_needs_the_caller_to_say_which() {
    // Two renderers with one path, even if only one of them could fit.
    let mut transforms = HERO.to_vec();
    transforms.extend([(10, "Body", 1), (11, "Tail", 3)]);
    let graph = Asset::new(&transforms)
        .skin(21, 7, 3, own(&[3, 4]))
        .skin(22, 10, 3, own(&[3, 11]))
        .graph();
    let Reason::AmbiguousVariant { variants } = rejected(&graph, body(100)) else {
        panic!("not ambiguous");
    };
    assert_eq!(variants.len(), 2);
    assert!(variants.is_sorted());
    let mut one = body(100);
    one.variant = Some(variants[0].clone());
    assert_eq!(partition(&graph, one).key.mesh_variant, variants[0]);
    let mut other = body(100);
    other.variant = Some(variants[1].clone());
    let path = names("Hero/Armature/Hips/Tail");
    assert_eq!(rejected(&graph, other), Reason::MissingBone { path });

    // Two renderers of one GameObject, and two prefabs with one name.
    let twice = hero().skin(22, 7, 3, own(&[5, 3, 6])).graph();
    let prefabs = [(12, "Hero", 0), (13, "Body", 12)];
    let prefabs = Asset::new(&[&HERO[..], &prefabs].concat())
        .skin(21, 7, 3, own(&[3]))
        .skin(22, 13, 12, own(&[12]))
        .graph();
    for graph in [twice, prefabs] {
        assert!(matches!(
            rejected(&graph, body(100)),
            Reason::AmbiguousVariant { .. }
        ));
    }
}

#[test]
fn a_variant_that_was_asked_for_must_still_have_the_path() {
    let graph = hero().skin(22, 8, 5, own(&[5])).graph();
    let hat = candidate(100, "Hero", "Hat", &JOINTS);
    let hat = partition(&graph, hat).key.mesh_variant;
    for key in [&*hat, "gone"] {
        let mut one = body(100);
        one.variant = Some(key.into());
        assert_eq!(rejected(&graph, one), Reason::NoVariant);
    }
}

#[test]
fn the_name_of_the_model_root_is_part_of_the_path() {
    let graph = hero().graph();
    for root in ["Hero", "Hero(Clone)"] {
        partition(&graph, candidate(100, root, "Body", &JOINTS));
    }
    for root in ["Villain", "Hero (1)", "Hero(Clone)(Clone)", "hero"] {
        let one = candidate(100, root, "Body", &JOINTS);
        assert_eq!(rejected(&graph, one), Reason::NoVariant, "{root}");
    }
    // The renderer is outside of the model.
    let mut one = body(100);
    one.renderer.path = names("World/Player/Body");
    assert_eq!(rejected(&graph, one), Reason::NoVariant);
}

#[test]
fn accessories_on_one_skeleton_stay_apart() {
    let graph = hero().skin(22, 8, 5, own(&[5])).graph();
    let mut hat = candidate(100, "Hero(Clone)", "Hat", &JOINTS);
    hat.renderer.id = 109;
    let found = annotate(&graph, &[body(100), hat]);
    assert_eq!(found.rejected, []);
    let [one, other] = &found.partitions[..] else {
        panic!("{found:?}");
    };
    assert_eq!(one.key.shared_skeleton, other.key.shared_skeleton);
    assert_eq!(one.key.instance, other.key.instance);
    assert_ne!(one.key.mesh_variant, other.key.mesh_variant);
    assert_ne!(one.key.used_bone_subset, other.key.used_bone_subset);
    let hat = found.partitions.iter().find(|one| one.candidate == 1);
    assert_eq!(transforms(hat.unwrap()), [112]);
}

#[test]
fn a_modular_follower_with_bones_of_the_same_names_keeps_its_own() {
    let coat = [
        (31, "Coat", 0),
        (32, "Armature", 31),
        (33, "Hips", 32),
        (34, "Spine", 33),
        (35, "Body", 31),
    ];
    let graph = Asset::new(&[&HERO[..], &coat].concat())
        .skin(21, 7, 3, own(&[3, 4]))
        .skin(22, 35, 33, own(&[33, 34]))
        .graph();
    // The coat was put below a bone of the hero, and both know all Transforms.
    let on = "Hero(Clone)/Armature/Hips/Coat(Clone)";
    let mut coat = candidate(200, on, "Body", &["Armature/Hips", "Armature/Hips/Spine"]);
    coat.instance = "player-100".into();
    coat.entity = live(101, "World/Player");
    let mut hero = body(100);
    let (own, others) = (hero.joints.clone(), coat.joints.clone());
    hero.joints.extend(others);
    coat.joints.extend(own);
    let found = annotate(&graph, &[hero, coat.clone()]);
    assert_eq!(found.rejected, []);
    assert_eq!(transforms(&found.partitions[0]), [110, 111]);
    assert_eq!(transforms(&found.partitions[1]), [210, 211]);

    // Without its own bones, it does not take those of the hero.
    coat.joints.retain(|one| one.id < 200);
    assert!(matches!(rejected(&graph, coat), Reason::MissingBone { .. }));
}

#[test]
fn one_mesh_on_two_instances_is_two_partitions() {
    let found = annotate(&hero().graph(), &[body(100), body(200)]);
    assert_eq!(found.rejected, []);
    let [one, other] = &found.partitions[..] else {
        panic!("{found:?}");
    };
    assert_eq!(one.key.mesh_variant, other.key.mesh_variant);
    assert_eq!(one.provenance.mesh_instance, other.provenance.mesh_instance);
    assert_eq!(transforms(one), [112, 110, 113, 111]);
    assert_eq!(transforms(other), [212, 210, 213, 211]);
    assert_eq!((one.entity, other.entity), (101, 201));
}

#[test]
fn a_respawn_at_the_same_addresses_is_another_instance() {
    let mut after = body(100);
    after.instance = "player-100-again".into();
    let found = annotate(&hero().graph(), &[body(100), after]);
    assert_eq!(found.rejected, []);
    assert_eq!(found.partitions.len(), 2);
    assert_ne!(found.partitions[0].key, found.partitions[1].key);

    // Without another instance, nothing tells which one is current.
    let found = annotate(&hero().graph(), &[body(100), body(200), body(100)]);
    assert_eq!(found.partitions.len(), 1);
    assert_eq!(found.partitions[0].candidate, 1);
    let candidates = vec![0, 2];
    let at: Vec<_> = found.rejected.iter().map(|one| one.candidate).collect();
    assert_eq!(at, candidates);
    let reason = Reason::DuplicatePartition { candidates };
    assert!(found.rejected.iter().all(|one| one.reason == reason));
}

#[test]
fn a_replaced_model_gets_the_variant_of_the_new_one() {
    let robot = [
        (31, "Robot", 0),
        (32, "Armature", 31),
        (33, "Hips", 32),
        (34, "Body", 31),
    ];
    let graph = Asset::new(&[&HERO[..], &robot].concat())
        .skin(21, 7, 3, own(&[3, 4]))
        .skin(22, 34, 33, own(&[33]))
        .graph();
    let before = partition(&graph, body(100));
    let mut after = candidate(200, "Robot(Clone)", "Body", &["Armature/Hips"]);
    after.instance = "player-100".into();
    after.entity = live(101, "World/Player");
    let after = partition(&graph, after);
    assert_eq!(before.entity, after.entity);
    assert_ne!(before.key.mesh_variant, after.key.mesh_variant);
    assert_eq!(transforms(&after), [210]);
    // The joints of the old model are not taken for the new one.
    let mut stale = candidate(200, "Robot(Clone)", "Body", &[]);
    stale.joints = body(100).joints;
    assert!(matches!(
        rejected(&graph, stale),
        Reason::MissingBone { .. }
    ));
}

#[test]
fn only_a_human_description_gives_a_head() {
    let with = |human: &[(&str, &str)]| {
        let asset = Asset::new(&HERO).skin(21, 7, 3, own(&[5, 3, 6]));
        partition(&asset.avatar(1, human, "Head").graph(), body(100))
    };
    // A bone named Head is none, and neither is the root motion bone.
    let without = Asset::new(&HERO).skin(21, 7, 3, own(&[5, 3, 6])).graph();
    let without = partition(&without, body(100));
    assert_eq!(no_head(&without), Some(NoHead::NoAvatar));
    assert_eq!(no_head(&with(&[])), Some(NoHead::Generic));
    assert_eq!(
        no_head(&with(&[("Hips", "Hips"), ("Neck", "Head")])),
        Some(NoHead::NotMapped)
    );
    let twice = with(&[("Head", "Head"), ("Head", "Hips")]);
    assert_eq!(no_head(&twice), Some(NoHead::NotMapped));
    assert_eq!(
        no_head(&with(&[("Head", "Gone")])),
        Some(NoHead::Unresolved)
    );
    assert_eq!(
        no_head(&with(&[("Head", "Camera")])),
        Some(NoHead::NotInRig)
    );
    // The name of the bone does not matter.
    let found = with(&[("Head", "Leg")]);
    assert!(matches!(found.head, Head::Proposed { joint: 2, .. }));
}

#[test]
fn a_head_with_an_ambiguous_name_is_not_chosen() {
    let mut transforms = HERO.to_vec();
    transforms.push((10, "Head", 6));
    let graph = Asset::new(&transforms)
        .skin(21, 7, 3, own(&[5, 3, 6]))
        .avatar(1, &[("Head", "Head")], "")
        .graph();
    let found = partition(&graph, body(100));
    assert_eq!(no_head(&found), Some(NoHead::Unresolved));
}

#[test]
fn a_rig_that_is_not_human_has_links_and_no_head() {
    let spider = [
        (1, "Spider", 0),
        (2, "Root", 1),
        (3, "Head", 2),
        (4, "Leg1", 2),
        (5, "Leg2", 2),
        (6, "Mesh", 1),
    ];
    let graph = Asset::new(&spider)
        .skin(21, 6, 2, own(&[2, 3, 4, 5]))
        .avatar(1, &[], "Root")
        .graph();
    let joints = ["Root", "Root/Head", "Root/Leg1", "Root/Leg2"];
    let found = partition(&graph, candidate(100, "Spider(Clone)", "Mesh", &joints));
    assert_eq!(found.bone_links, [(0, 1), (0, 2), (0, 3)]);
    assert_eq!(no_head(&found), Some(NoHead::Generic));
}

#[test]
fn a_root_bone_is_never_the_entity() {
    let graph = hero().graph();
    let found = partition(&graph, body(100));
    assert_eq!(found.entity, 101);
    let root_bone = found.provenance.root_bone.unwrap();
    assert!(root_bone.ends_with("/object:3"));

    // The model root can be the entity, but no Transform below it.
    let mut one = body(100);
    one.entity = one.model_root.clone();
    assert_eq!(partition(&graph, one).entity, 102);
    for path in ["World/Player/Hero(Clone)/Armature/Hips", "World/Other"] {
        let mut one = body(100);
        one.entity = live(190, path);
        assert_eq!(rejected(&graph, one), Reason::EntityNotAboveModel);
    }
    let mut one = body(100);
    one.model_root = one.joints[0].clone();
    assert_eq!(rejected(&graph, one), Reason::NoVariant);
}

#[test]
fn identities_must_be_there_and_agree() {
    let graph = hero().graph();
    let changes: [fn(&mut Candidate); 7] = [
        |one| one.instance.clear(),
        |one| one.mesh = 0,
        |one| one.skeleton = 0,
        |one| one.entity.id = 0,
        |one| one.model_root.path.clear(),
        |one| one.renderer.id = 0,
        |one| one.joints[4].id = 0,
    ];
    for change in changes {
        let mut one = body(100);
        change(&mut one);
        assert_eq!(rejected(&graph, one), Reason::InvalidIdentity);
    }
    for id in [101, 102, 103, 110] {
        let mut one = body(100);
        one.joints[4].id = id;
        let reason = Reason::IdentityConflict { transform: id };
        assert_eq!(rejected(&graph, one), reason);
    }
    // The same Transform can be listed more than once.
    let mut one = body(100);
    let again = [&one.entity, &one.model_root, &one.joints[1]].map(Clone::clone);
    one.joints.extend(again);
    partition(&graph, one);
}

#[test]
fn a_renderer_can_be_on_the_root_and_have_it_as_a_bone() {
    let crate_ = [(1, "Crate", 0), (2, "Lid", 1)];
    let graph = Asset::new(&crate_).skin(21, 1, 1, own(&[1, 2])).graph();
    let mut one = candidate(100, "Crate(Clone)", "", &["Lid"]);
    one.renderer = one.model_root.clone();
    let found = partition(&graph, one);
    assert_eq!(transforms(&found), [102, 110]);
    assert_eq!(found.bone_links, [(0, 1)]);
}

#[test]
fn a_proposal_and_a_rejection_can_be_written_as_json() {
    let mut missing = body(200);
    missing.joints.clear();
    let found = annotate(&hero().graph(), &[body(100), missing]);
    let found = serde_json::to_value(found).unwrap();
    let one = &found["partitions"][0];
    assert_eq!(one["bone_links"], json!([[3, 0], [1, 2], [1, 3]]));
    assert_eq!(one["head"]["status"], "proposed");
    assert_eq!(one["slots"][0], json!({"slot": "joint", "joint": 0}));
    assert_eq!(one["joints"][3]["role"], "ancestor");
    assert_eq!(found["rejected"][0]["candidate"], 1);
    assert_eq!(found["rejected"][0]["reason"]["code"], "missing_bone");
}
