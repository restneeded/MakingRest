//! Joins over the synthetic recordings of `fixtures/ui`, and small changes to them.

use makingrest_access::scene::{ProjectionStatus, ScreenPoint};
use makingrest_access::ui_tree::{MAX_UI_BYTES, MAX_UI_FRAMES};
use makingrest_access::{
    HitRejection, HitShape, JoinOptions, LabelOwner, NoOwnerReason as Why, NodeVisibility,
    ScreenPick, ScreenRect, UiFocus, UiRecording, join_owners, parse_ui_recording, pick_screen,
    reduce_ui,
};
use serde_json::{Value, json};

const OWNER_JOIN: &str = include_str!("../../../fixtures/ui/owner-join.json");
const SAME_NAME: &str = include_str!("../../../fixtures/ui/same-name-moving.json");
const CROSSING: &str = include_str!("../../../fixtures/ui/crossing-tracks.json");
const DUPLICATE: &str = include_str!("../../../fixtures/ui/duplicate-text.json");
const CLIPPING: &str = include_str!("../../../fixtures/ui/clipping.json");
const STALE_TEXT: &str = include_str!("../../../fixtures/ui/stale-text.json");
const STALE_ENTITIES: &str = include_str!("../../../fixtures/ui/stale-entities.json");

fn load(json: &str) -> UiRecording {
    parse_ui_recording(json.as_bytes()).unwrap()
}

/// Options for a join 1 ms after the last frame.
fn soon(recording: &UiRecording) -> JoinOptions {
    JoinOptions::at(recording.frames.last().unwrap().ui.captured_at_us + 1_000)
}

/// Each label of the last frame, with its owner or why it has none.
fn owners(recording: &UiRecording) -> Vec<(u64, Result<u64, Why>)> {
    join_owners(recording, &soon(recording))
        .unwrap()
        .labels
        .into_iter()
        .map(|label| {
            let owner = match label.owner {
                LabelOwner::Owned { entity, .. } => Ok(entity),
                LabelOwner::NoOwner { reason, .. } => Err(reason),
            };
            (label.address, owner)
        })
        .collect()
}

fn pick(recording: &UiRecording, x: f32, y: f32) -> ScreenPick {
    pick_screen(recording, &soon(recording), ScreenPoint { x, y }).unwrap()
}

fn node(recording: &mut UiRecording, frame: usize, at: u64) -> &mut makingrest_access::UiTreeNode {
    let nodes = &mut recording.frames[frame].ui.nodes;
    nodes.iter_mut().find(|node| node.address == at).unwrap()
}

#[test]
fn labels_join_the_entity_they_name_and_others_say_why_not() {
    let recording = load(OWNER_JOIN);
    assert_eq!(
        owners(&recording),
        [
            (0x2001, Ok(0xA)),
            (0x3001, Ok(0xB)),
            (0x4000, Err(Why::NoNameMatch))
        ]
    );
    let join = join_owners(&recording, &soon(&recording)).unwrap();
    assert_eq!(join.capture_id, "ui-3");
    assert_eq!(
        join.labels[0].owner,
        LabelOwner::Owned {
            entity: 0xA,
            distance_px: 40.0,
            samples: 4
        }
    );
}

#[test]
fn moving_labels_of_one_name_keep_their_own_entities() {
    let recording = load(SAME_NAME);
    assert_eq!(owners(&recording), [(0x2001, Ok(0xA)), (0x3001, Ok(0xB))]);
    // The first label is now where the second one started.
    assert!(matches!(
        pick(&recording, 290.0, 160.0),
        ScreenPick::Owned {
            node: 0x2000,
            entity: 0xA,
            ..
        }
    ));
}

#[test]
fn a_label_that_another_of_the_name_was_nearer_to_has_no_owner() {
    let recording = load(CROSSING);
    assert_eq!(owners(&recording), [(0x2001, Err(Why::CrossingTracks))]);
}

#[test]
fn entities_of_one_name_that_are_as_near_are_ambiguous() {
    let mut recording = load(SAME_NAME);
    let entities = &mut recording.frames[3].entities.entities;
    entities[0].position = entities[1].position;
    let found = owners(&recording);
    assert_eq!(found[0].1, Err(Why::Ambiguous));
    let join = join_owners(&recording, &soon(&recording)).unwrap();
    let LabelOwner::NoOwner { candidates, .. } = &join.labels[0].owner else {
        panic!("{join:?}");
    };
    assert_eq!(candidates, &[0xA, 0xB]);
}

#[test]
fn labels_with_the_same_text_at_one_entity_are_rejected() {
    assert_eq!(
        owners(&load(DUPLICATE)),
        [
            (0x2001, Err(Why::DuplicateText)),
            (0x3001, Err(Why::DuplicateText)),
            (0x4001, Err(Why::OutOfRange)),
        ]
    );
}

#[test]
fn clipped_hidden_and_covered_labels_are_rejected() {
    let recording = load(CLIPPING);
    assert_eq!(
        owners(&recording),
        [
            (0x2001, Ok(1)),
            (0x2002, Err(Why::Clipped)),
            (0x2003, Err(Why::Clipped)),
            (0x3001, Err(Why::Hidden)),
            (0x4001, Err(Why::FocusOccluded)),
        ]
    );
    let tree = reduce_ui(&recording.frames[3].ui).unwrap();
    let of = |at| tree.nodes.iter().find(|node| node.address == at).unwrap();
    assert_eq!(of(0x2001).ancestry, [0x2000, 0x1000]);
    assert_eq!(of(0x2002).visibility, NodeVisibility::Visible);
    assert_eq!(of(0x2002).visible_bounds.right, 130.0);
    assert_eq!(of(0x2003).visibility, NodeVisibility::Clipped);
    assert_eq!(of(0x3001).visibility, NodeVisibility::Hidden);

    for (x, reason) in [
        (150.0, HitRejection::Clipped),
        (250.0, HitRejection::Clipped),
        (350.0, HitRejection::Hidden),
    ] {
        let ScreenPick::NoHit { rejected } = pick(&recording, x, 160.0) else {
            panic!("{x} was picked");
        };
        assert_eq!(rejected[0].reason, reason, "{x}");
    }
    // The menu takes the pointer, and not the label below it.
    assert_eq!(
        pick(&recording, 500.0, 160.0),
        ScreenPick::NoOwner {
            node: 0x5000,
            labels: vec![]
        }
    );
}

#[test]
fn a_modal_node_blocks_all_others() {
    let mut recording = load(CLIPPING);
    node(&mut recording, 3, 0x5000).focus = UiFocus::Modal;
    assert_eq!(owners(&recording)[0].1, Err(Why::FocusOccluded));
    let ScreenPick::NoHit { rejected } = pick(&recording, 60.0, 160.0) else {
        panic!("the covered label was picked");
    };
    assert_eq!(rejected[0].reason, HitRejection::FocusOccluded);
}

#[test]
fn old_text_is_never_used_with_new_bounds() {
    let mut recording = load(STALE_TEXT);
    assert_eq!(owners(&recording), [(0x2001, Err(Why::TornText))]);

    // With the text of its own capture, the widget is a new label without a past.
    let text = node(&mut recording, 3, 0x2001).text.as_mut().unwrap();
    text.capture_id = "ui-3".into();
    text.value = "Brin".into();
    assert_eq!(
        owners(&recording),
        [(0x2001, Err(Why::InsufficientHistory))]
    );
}

#[test]
fn old_bounds_are_neither_joined_nor_picked() {
    let mut recording = load(OWNER_JOIN);
    node(&mut recording, 3, 0x2000).geometry.capture_id = "ui-2".into();
    assert_eq!(owners(&recording)[0].1, Err(Why::TornGeometry));
    let ScreenPick::NoHit { rejected } = pick(&recording, 215.0, 160.0) else {
        panic!("a torn node was picked");
    };
    assert_eq!(rejected.last().unwrap().reason, HitRejection::Torn);
}

#[test]
fn stale_snapshots_and_entities_are_rejected() {
    assert_eq!(
        owners(&load(STALE_ENTITIES)),
        [(0x2001, Err(Why::Uncoordinated))]
    );

    let recording = load(OWNER_JOIN);
    let last = recording.frames[3].ui.captured_at_us;
    let late = JoinOptions::at(last + 100_001);
    for label in join_owners(&recording, &late).unwrap().labels {
        assert!(matches!(
            label.owner,
            LabelOwner::NoOwner {
                reason: Why::StaleSnapshot,
                ..
            }
        ));
    }
    let point = ScreenPoint { x: 215.0, y: 160.0 };
    assert_eq!(
        pick_screen(&recording, &late, point).unwrap(),
        ScreenPick::Stale
    );
    assert!(join_owners(&recording, &JoinOptions::at(last - 1)).is_err());

    // The ID alone is not enough: the times must agree too.
    let mut skewed = recording;
    skewed.frames[3].entities.captured_at_us += 8_000;
    assert_eq!(owners(&skewed)[0].1, Err(Why::Uncoordinated));
}

#[test]
fn a_label_needs_frames_in_a_row_that_move_with_the_entity() {
    let mut gap = load(OWNER_JOIN);
    for frame in &mut gap.frames[..2] {
        frame.ui.captured_at_us -= 500_000;
        frame.entities.captured_at_us -= 500_000;
    }
    assert_eq!(owners(&gap)[0].1, Err(Why::InsufficientHistory));

    let mut apart = load(OWNER_JOIN);
    for (index, frame) in apart.frames.iter_mut().enumerate() {
        let position = frame.entities.entities[0].position.as_mut().unwrap();
        position.x += 10.0 * index as f32;
    }
    assert_eq!(owners(&apart)[0].1, Err(Why::TrackMismatch));
}

#[test]
fn an_entity_without_a_position_cannot_be_ruled_out() {
    let mut recording = load(SAME_NAME);
    let other = &mut recording.frames[3].entities.entities[0];
    other.status = ProjectionStatus::ReadFailed;
    other.position = None;
    assert_eq!(owners(&recording)[0].1, Err(Why::PositionUnavailable));

    let other = &mut recording.frames[3].entities.entities[0];
    other.status = ProjectionStatus::BehindCamera;
    let found = owners(&recording);
    // Both labels are in range of the one that is left, but only the first was always its own.
    assert_eq!(found[1].1, Err(Why::CrossingTracks));
    assert_eq!(found[0].1, Err(Why::DuplicateText));
}

#[test]
fn a_pick_takes_the_topmost_node_by_its_hit_shape() {
    let recording = load(OWNER_JOIN);
    assert!(matches!(
        pick(&recording, 215.0, 160.0),
        ScreenPick::Owned {
            node: 0x2000,
            entity: 0xA,
            ..
        }
    ));
    let ScreenPick::NoHit { rejected } = pick(&recording, 400.0, 10.0) else {
        panic!("a node without a hit shape was picked");
    };
    assert_eq!(rejected[0].address, 0x4000);
    assert_eq!(rejected[0].reason, HitRejection::NotHitTestable);

    let mut shaped = recording.clone();
    let corner = |x, y| ScreenPoint { x, y };
    node(&mut shaped, 3, 0x2000).geometry.hit = HitShape::Polygon(vec![
        corner(175.0, 150.0),
        corner(255.0, 150.0),
        corner(175.0, 170.0),
    ]);
    assert!(matches!(
        pick(&shaped, 180.0, 155.0),
        ScreenPick::Owned { .. }
    ));
    assert!(matches!(
        pick(&shaped, 250.0, 168.0),
        ScreenPick::NoHit { .. }
    ));

    let mut tied = recording;
    let over = node(&mut tied, 3, 0x3000);
    over.paint_order = 10;
    over.geometry.hit = HitShape::Rect(ScreenRect {
        left: 200.0,
        top: 150.0,
        right: 230.0,
        bottom: 170.0,
    });
    assert_eq!(
        pick(&tied, 215.0, 160.0),
        ScreenPick::AmbiguousNodes {
            nodes: vec![0x2000, 0x3000]
        }
    );
}

#[test]
fn a_node_over_labels_of_two_entities_has_no_single_owner() {
    let mut recording = load(SAME_NAME);
    for frame in 0..4 {
        for at in [0x2000, 0x3000] {
            node(&mut recording, frame, at).geometry.hit = HitShape::None;
        }
        node(&mut recording, frame, 0x1000).geometry.hit = HitShape::Bounds;
        node(&mut recording, frame, 0x2001).geometry.bounds.right += 20.0;
        node(&mut recording, frame, 0x3001).geometry.bounds.left -= 20.0;
    }
    assert_eq!(
        pick(&recording, 335.0, 160.0),
        ScreenPick::AmbiguousOwners {
            node: 0x1000,
            entities: vec![0xA, 0xB]
        }
    );
    assert!(matches!(
        pick(&recording, 20.0, 20.0),
        ScreenPick::NoOwner { node: 0x1000, .. }
    ));
}

#[test]
fn the_content_id_does_not_depend_on_the_order_of_nodes() {
    let recording = load(OWNER_JOIN);
    let id = reduce_ui(&recording.frames[0].ui).unwrap().content_id;
    let mut changed = recording.frames[0].ui.clone();
    changed.nodes.reverse();
    assert_eq!(reduce_ui(&changed).unwrap().content_id, id);
    changed.nodes[0].name.push('!');
    assert_ne!(reduce_ui(&changed).unwrap().content_id, id);
}

#[test]
fn recordings_outside_the_schema_or_limits_are_errors() {
    let good: Value = serde_json::from_str(OWNER_JOIN).unwrap();
    let fails = |path: &str, value: Value| {
        let mut bad = good.clone();
        *bad.pointer_mut(path).unwrap() = value;
        let bytes = serde_json::to_vec(&bad).unwrap();
        // The tree itself is only checked once it is used.
        parse_ui_recording(&bytes).is_err()
            || join_owners(
                &parse_ui_recording(&bytes).unwrap(),
                &JoinOptions::at(2_000_000),
            )
            .is_err()
    };
    let node = "/frames/3/ui/nodes/1";
    for (path, value) in [
        ("/schema".into(), json!(2)),
        ("/frames".into(), json!([])),
        (
            "/frames".into(),
            json!(vec![good["frames"][0].clone(); MAX_UI_FRAMES + 1]),
        ),
        ("/frames/3/ui/capture_id".into(), json!("ui-2")),
        ("/frames/3/ui/captured_at_us".into(), json!(1)),
        ("/frames/3/ui/width".into(), json!(0)),
        ("/frames/3/entities/entities/1/entity".into(), json!(0xA)),
        ("/frames/3/entities/entities/0/position".into(), json!(null)),
        (format!("{node}/address"), json!(0x1000)),
        (format!("{node}/address"), json!(0)),
        (format!("{node}/parent"), json!(0x9999)),
        // Its own child.
        (format!("{node}/parent"), json!(0x2001)),
        (format!("{node}/class"), json!("x".repeat(513))),
        (format!("{node}/geometry/bounds/right"), json!(-1.0)),
        (format!("{node}/geometry/bounds/right"), json!(1e300)),
        (format!("{node}/geometry/hit"), json!({"polygon": []})),
        (format!("{node}/geometry/hit"), json!("circle")),
    ] {
        assert!(fails(&path, value.clone()), "{path} = {value}");
    }

    let mut unknown = good.clone();
    unknown["frames"][0]["ui"]["nodes"][0]["colour"] = json!(1);
    assert!(parse_ui_recording(&serde_json::to_vec(&unknown).unwrap()).is_err());
    assert!(parse_ui_recording(&vec![b' '; MAX_UI_BYTES + 1]).is_err());

    let recording = load(OWNER_JOIN);
    let mut options = soon(&recording);
    options.min_samples = 1;
    assert!(join_owners(&recording, &options).is_err());
}
