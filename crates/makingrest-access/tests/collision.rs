//! Reductions of the synthetic recordings of `fixtures/collision`, and small changes to them.

use makingrest_access::collision::{MAX_ATTACHMENT_LINKS, MAX_COLLISION_BYTES};
use makingrest_access::scene::Vector3;
use makingrest_access::{
    BodyAttachment, BoneAcceptance, CollisionPurpose, CollisionRecording,
    CollisionRejectionReason as Why, CollisionShape, CollisionSpace, CollisionTransform,
    FrameSpace, FrameThread, MaskRule, PairState, PlacedShape, PoseSource, ReduceOptions,
    ReducedFrame, RejectedPart as Part, parse_collision_recording, reduce_collision,
};
use serde_json::{Value, json};

const CAPSULES: &str = include_str!("../../../fixtures/collision/bone-capsules.json");
const ROTATING: &str = include_str!("../../../fixtures/collision/rotating-attachments.json");
const PAIRS: &str = include_str!("../../../fixtures/collision/disabled-pairs.json");
const CROSS_THREAD: &str = include_str!("../../../fixtures/collision/cross-thread.json");
const STALE_BONES: &str = include_str!("../../../fixtures/collision/stale-bones.json");
const MODEL_REPLACED: &str = include_str!("../../../fixtures/collision/model-replaced.json");

fn load(json: &str) -> CollisionRecording {
    parse_collision_recording(json.as_bytes()).unwrap()
}

/// The frames 1 ms after the capture.
fn reduce(recording: &CollisionRecording) -> Vec<ReducedFrame> {
    reduce_collision(recording, &ReduceOptions::at(1_001_000)).unwrap()
}

fn placed(frame: &ReducedFrame) -> Vec<u64> {
    frame.bodies.iter().map(|body| body.id).collect()
}

fn rejected(frame: &ReducedFrame) -> Vec<(u64, Part, Why)> {
    let of = |body: &makingrest_access::RejectedBody| {
        (body.id, body.rejection.part, body.rejection.reason)
    };
    frame.rejected.iter().map(of).collect()
}

#[track_caller]
fn near(found: Vector3, wanted: [f64; 3]) {
    let parts = [found.x, found.y, found.z];
    let close = parts.iter().zip(wanted).all(|(a, b)| (a - b).abs() < 1e-9);
    assert!(close, "{found:?} is not {wanted:?}");
}

#[track_caller]
fn capsule(frame: &ReducedFrame, at: usize, from: [f64; 3], to: [f64; 3], size: f64) {
    let PlacedShape::Capsule { start, end, radius } = frame.bodies[at].shape else {
        panic!("{:?}", frame.bodies[at]);
    };
    near(start, from);
    near(end, to);
    assert_eq!(radius, size);
}

#[test]
fn several_capsules_follow_one_bone_each_at_its_own_offset() {
    let frame = reduce(&load(CAPSULES)).remove(0);
    assert_eq!(placed(&frame), [1, 2, 3]);
    assert!(frame.rejected.is_empty());
    // The bone is at x 10 and turned by 90 degrees about z, so its x is the y of the world.
    capsule(&frame, 0, [10.0, 0.5, 0.0], [10.0, 1.5, 0.0], 0.25);
    capsule(&frame, 1, [11.0, 3.0, 0.0], [9.0, 3.0, 0.0], 0.5);
    // The scale of 2 applies to the offset and to the shape.
    capsule(&frame, 2, [0.0, 7.0, -1.0], [0.0, 7.0, 1.0], 0.5);
}

#[test]
fn a_placed_body_says_what_it_is_from() {
    let recording = load(CAPSULES);
    let frame = reduce(&recording).remove(0);
    let source = &recording.frames[0];
    assert_eq!(frame.content_id, source.content_id().unwrap());
    let provenance = &frame.bodies[0].provenance;
    assert_eq!(provenance.purpose, CollisionPurpose::Query);
    assert_eq!(provenance.read, source.bodies[0].read);
    assert_eq!(provenance.space, CollisionSpace::World);
    assert_eq!(
        provenance.pose,
        PoseSource::Bone {
            bone: 3,
            read: source.skeletons[0].read.clone(),
            skeleton: source.skeletons[0].owner.clone(),
        }
    );
}

#[test]
fn rotating_attachments_compose_from_the_bone_outwards() {
    let frame = reduce(&load(ROTATING)).remove(0);
    assert_eq!(placed(&frame), [1, 2]);
    // Worked out by hand. The links are the same two, but in the other order.
    let PlacedShape::Box {
        center,
        half_extents,
        ..
    } = frame.bodies[0].shape
    else {
        panic!("{:?}", frame.bodies[0]);
    };
    near(center, [1.0, 4.0, 5.0]);
    near(half_extents, [1.0, 2.0, 3.0]);
    // The axes of the box: each local axis turned by z, then x, then z.
    let at = &frame.bodies[0].to_world;
    let origin = at.translation;
    let axis = |x, y, z| {
        let end = at.apply(Vector3 { x, y, z });
        Vector3 {
            x: end.x - origin.x,
            y: end.y - origin.y,
            z: end.z - origin.z,
        }
    };
    near(axis(1.0, 0.0, 0.0), [0.0, 0.0, 1.0]);
    near(axis(0.0, 1.0, 0.0), [0.0, -1.0, 0.0]);
    near(axis(0.0, 0.0, 1.0), [1.0, 0.0, 0.0]);

    let PlacedShape::Convex { vertices } = &frame.bodies[1].shape else {
        panic!("{:?}", frame.bodies[1]);
    };
    near(vertices[0], [-3.0, 2.0, 3.0]);
    near(vertices[1], [-4.0, 2.0, 3.0]);
    near(vertices[2], [-3.0, 2.0, 4.0]);
    near(vertices[3], [-3.0, 3.0, 3.0]);
}

#[test]
fn a_rotation_stored_with_rounding_does_not_scale_the_body() {
    let mut recording = load(CAPSULES);
    let rotation = &mut recording.frames[0].skeletons[0].bones[0].transform.rotation;
    rotation.z *= 1.0005;
    rotation.w *= 1.0005;
    let frame = reduce(&recording).remove(0);
    capsule(&frame, 0, [10.0, 0.5, 0.0], [10.0, 1.5, 0.0], 0.25);
}

#[test]
fn disabled_pairs_and_filters_are_kept() {
    let mut recording = load(PAIRS);
    let frame = reduce(&recording).remove(0);
    assert_eq!(placed(&frame), [1, 2, 3, 4]);
    assert_eq!(rejected(&frame), [(5, Part::Body, Why::Torn)]);
    assert_eq!(frame.disabled_pairs, [[2, 1], [1, 5]]);
    for (body, source) in frame.bodies.iter().zip(&recording.frames[0].bodies) {
        assert_eq!((body.filter, body.enabled), (source.filter, source.enabled));
    }
    // Their filters alone would let 1 and 2 collide.
    assert_eq!(frame.pair(1, 2), Some(PairState::PairDisabled));
    assert_eq!(frame.pair(2, 1), Some(PairState::PairDisabled));
    assert_eq!(frame.pair(1, 3), Some(PairState::Filtered));
    assert_eq!(frame.pair(2, 3), Some(PairState::Allowed));
    assert_eq!(frame.pair(2, 4), Some(PairState::BodyDisabled));
    assert_eq!(frame.pair(1, 5), None);
    assert_eq!(frame.pair(1, 1), None);

    recording.frames[0].mask_rule = MaskRule::Either;
    let frame = reduce(&recording).remove(0);
    assert_eq!(frame.pair(1, 3), Some(PairState::Allowed));
    assert_eq!(frame.pair(1, 2), Some(PairState::PairDisabled));
}

#[test]
fn solver_bodies_go_to_the_world_through_the_origin_of_their_frame() {
    let mut recording = load(PAIRS);
    let frame = reduce(&recording).remove(0);
    let PlacedShape::Sphere { center, radius } = frame.bodies[0].shape else {
        panic!("{:?}", frame.bodies[0]);
    };
    near(center, [1100.0, 0.0, 0.0]);
    assert_eq!(radius, 50.0);
    let provenance = &frame.bodies[0].provenance;
    assert_eq!(provenance.pose, PoseSource::Solver);
    assert_eq!(provenance.space, CollisionSpace::Solver);

    let FrameSpace::Solver { read, .. } = &mut recording.frames[0].space else {
        panic!("the fixture has a solver space");
    };
    read.frame_before = 49;
    read.frame_after = 49;
    let frame = reduce(&recording).remove(0);
    assert!(frame.bodies.is_empty());
    assert_eq!(frame.rejected.len(), 5);
    assert!(
        rejected(&frame)
            .iter()
            .all(|(_, part, why)| (*part, *why) == (Part::Origin, Why::Stale))
    );
}

#[test]
fn query_and_physics_frames_stay_apart_and_threads_do_not_mix() {
    let mut recording = load(CROSS_THREAD);
    let frames = reduce(&recording);
    let [query, physics] = &frames[..] else {
        panic!("{frames:?}");
    };
    assert_eq!(query.purpose, CollisionPurpose::Query);
    assert_eq!(query.read.thread, FrameThread::Game);
    assert_eq!(query.read.frame_before, 100);
    assert_eq!(placed(query), [1]);
    assert_eq!(physics.purpose, CollisionPurpose::Physics);
    assert_eq!(physics.read.thread, FrameThread::Physics);
    assert_eq!(physics.read.frame_before, 50);
    assert_eq!(placed(physics), [2]);
    let wanted = [
        (1, Part::Bones, Why::CrossThread),
        (3, Part::Body, Why::CrossThread),
        (4, Part::Body, Why::Torn),
    ];
    assert_eq!(rejected(physics), wanted);

    // The same frame number on the other thread is still another frame.
    let bones = &mut recording.frames[1].skeletons[0].read;
    (bones.frame_before, bones.frame_after) = (50, 50);
    assert_eq!(rejected(&reduce(&recording)[1]), wanted);

    // The bones of the query frame do not stand in for those that this one lacks.
    recording.frames[1].skeletons.clear();
    assert_eq!(
        rejected(&reduce(&recording)[1])[0],
        (1, Part::Bones, Why::Missing)
    );
}

#[test]
fn stale_bones_reject_only_the_bodies_on_them() {
    let frame = reduce(&load(STALE_BONES)).remove(0);
    assert_eq!(placed(&frame), [2]);
    assert_eq!(rejected(&frame), [(1, Part::Bones, Why::Stale)]);
}

#[test]
fn bodies_of_a_replaced_model_or_instance_do_not_use_the_new_bones() {
    let frame = reduce(&load(MODEL_REPLACED)).remove(0);
    assert_eq!(placed(&frame), [2]);
    assert_eq!(
        rejected(&frame),
        [
            (1, Part::Bones, Why::ModelReplaced),
            (3, Part::Bones, Why::InstanceReplaced),
        ]
    );
}

#[test]
fn bones_that_do_not_fit_say_why() {
    type Change = fn(&mut makingrest_access::BoneSnapshot);
    let cases: [(Change, Why); 10] = [
        (|b| b.owner.entity = 11, Why::Missing),
        (
            |b| b.acceptance = BoneAcceptance::Unchecked,
            Why::NotAccepted,
        ),
        (
            |b| b.acceptance = BoneAcceptance::Rejected,
            Why::NotAccepted,
        ),
        (|b| b.read.capture_id = "cap-0".into(), Why::WrongCapture),
        (|b| b.read.frame_after += 1, Why::Torn),
        (
            |b| (b.read.frame_before, b.read.frame_after) = (101, 101),
            Why::Ahead,
        ),
        (|b| b.read.captured_at_us -= 8_001, Why::Skewed),
        (|b| b.space = CollisionSpace::Model, Why::WrongSpace),
        (|b| b.space = CollisionSpace::Solver, Why::WrongSpace),
        (|b| b.bones.clear(), Why::BoneMissing),
    ];
    for (change, why) in cases {
        let mut recording = load(CAPSULES);
        change(&mut recording.frames[0].skeletons[0]);
        let frame = reduce(&recording).remove(0);
        assert!(frame.bodies.is_empty(), "{why:?}");
        let wanted = [1, 2, 3].map(|id| (id, Part::Bones, why));
        assert_eq!(rejected(&frame), wanted);
    }
}

#[test]
fn free_bodies_in_another_space_are_rejected() {
    let mut recording = load(PAIRS);
    let BodyAttachment::Free { space, .. } = &mut recording.frames[0].bodies[0].attachment else {
        panic!("the fixture has a free body");
    };
    *space = CollisionSpace::World;
    assert_eq!(
        rejected(&reduce(&recording)[0])[0],
        (1, Part::Body, Why::WrongSpace)
    );
}

#[test]
fn a_torn_or_old_frame_places_nothing() {
    let recording = load(CAPSULES);
    let mut torn = recording.clone();
    torn.frames[0].read.frame_after += 1;
    let old = reduce_collision(&recording, &ReduceOptions::at(1_100_001)).unwrap();
    for (frame, why) in [(&reduce(&torn)[0], Why::Torn), (&old[0], Why::Stale)] {
        assert!(frame.bodies.is_empty());
        assert_eq!(rejected(frame), [1, 2, 3].map(|id| (id, Part::Frame, why)));
    }
    let error = reduce_collision(&recording, &ReduceOptions::at(999_999)).unwrap_err();
    assert_eq!(error.code, "InvalidArgument");
}

#[test]
fn recordings_that_do_not_fit_the_schema_are_errors() {
    let changes: [(&str, Value); 12] = [
        ("/schema", json!(2)),
        ("/frames", json!([])),
        ("/frames/0/purpose", json!("render")),
        ("/frames/0/space", json!({"world": {"extra": 1}})),
        ("/frames/0/bodies/1/id", json!(1)),
        ("/frames/0/bodies/0/owner", Value::Null),
        ("/frames/0/bodies/0/shape", json!({"sphere": {"radius": 0}})),
        (
            "/frames/0/bodies/0/shape",
            json!({"sphere": {"radius": 1, "extra": 1}}),
        ),
        ("/frames/0/skeletons/0/bones/1/index", json!(3)),
        (
            "/frames/0/skeletons/0/bones/0/transform/rotation/w",
            json!(0),
        ),
        (
            "/frames/0/skeletons/0/bones/0/transform/scale",
            json!([1, 2, 1]),
        ),
        ("/frames/0/disabled_pairs", json!([[1, 2], [2, 1]])),
    ];
    for (at, value) in changes {
        let mut changed: Value = serde_json::from_str(CAPSULES).unwrap();
        *changed.pointer_mut(at).unwrap() = value;
        let error = parse_collision_recording(changed.to_string().as_bytes()).unwrap_err();
        assert_eq!(error.code, "InvalidArgument", "{at}");
    }
    assert!(parse_collision_recording(&vec![b' '; MAX_COLLISION_BYTES + 1]).is_err());
}

#[test]
fn values_made_in_code_are_checked_too() {
    let broken = |change: fn(&mut CollisionRecording)| {
        let mut recording = load(CAPSULES);
        change(&mut recording);
        reduce_collision(&recording, &ReduceOptions::at(1_001_000)).is_err()
    };
    assert!(!broken(|_| ()));
    assert!(broken(|r| r.frames.push(r.frames[0].clone())));
    assert!(broken(|r| r.frames[0].disabled_pairs.push([1, 9])));
    assert!(broken(
        |r| r.frames[0].bodies[0].shape_offset.scale = f64::NAN
    ));
    assert!(broken(|r| {
        r.frames[0].bodies[0].attachment = BodyAttachment::Bone {
            bone: 3,
            links: vec![CollisionTransform::IDENTITY; MAX_ATTACHMENT_LINKS + 1],
        }
    }));
    // All in the plane z 0.
    assert!(broken(|r| {
        let corner = |x, y| Vector3 { x, y, z: 0.0 };
        r.frames[0].bodies[0].shape = CollisionShape::Convex {
            vertices: vec![
                corner(0.0, 0.0),
                corner(1.0, 0.0),
                corner(0.0, 1.0),
                corner(1.0, 1.0),
            ],
        }
    }));
}
