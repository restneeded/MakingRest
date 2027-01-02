//! Properties classified from tapes whose every value is written out here.

use makingrest_access::compare::TAPE_SCHEMA;
use makingrest_access::{
    ActionExpectation, ComparePlan, Direction, PropertyCandidate, PropertyGroup, PropertyOutcome,
    PropertyRejection, PropertyReport, PropertyRequest, PropertySemantic, PropertyType, RootInfo,
    Tape, TapeLabels, TargetIdentity, TimedSample, classify_properties,
};
use makingrest_wbcore::{AddressRef, TypedFailure};
use serde_json::json;

use Direction::{Decrease, Increase};
use PropertyRejection as Why;
use PropertySemantic::{CameraOwned, LocalPlayer, State, Team, Unlabelled};
use PropertyType::{F32, F64, I32, U32};

const IDLE: &str = "idle";
const MOVE: &str = "movement";
const TURN: &str = "camera_rotation";
/// Two movements, two turns, and idle intervals between them, at uneven times.
const ACTIONS: [&str; 7] = [IDLE, MOVE, IDLE, MOVE, IDLE, TURN, TURN];
const WALKS: [f32; 7] = [1., 2., 2., 3., 3., 3., 3.];
const TURNS: [f32; 7] = [1., 1., 1., 1., 1., 2., 3.];

fn bits(values: &[f32]) -> Vec<u32> {
    values.iter().map(|value| value.to_bits()).collect()
}

/// A tape of `bases`, each with its fields of 4 bytes, and each field with its value by sample.
fn tape(labels: &[&str], bases: &[Vec<Vec<u32>>]) -> Tape {
    let addresses: Vec<u64> = (1..=bases.len() as u64).map(|b| b * 0x10_0000).collect();
    let len = bases[0].len() as u64 * 4;
    Tape {
        schema: TAPE_SCHEMA,
        target_identity: TargetIdentity {
            pid: 7,
            process_start_time: None,
            provider: None,
            binary_id: None,
        },
        root: RootInfo {
            kind: "fake".into(),
            pid: Some(7),
            writable: false,
            detail: None,
        },
        requests: addresses.iter().map(|a| AddressRef::absolute(*a)).collect(),
        resolved: addresses.into_iter().map(Ok).collect(),
        labels: TapeLabels {
            bases: Vec::new(),
            samples: labels
                .iter()
                .map(|label| (!label.is_empty()).then(|| label.to_string()))
                .collect(),
        },
        plan: ComparePlan::new(bases.len(), len, 4, labels.len(), 0).unwrap(),
        max_read: u64::MAX,
        samples: (0..labels.len())
            .map(|sample| TimedSample {
                at: 1,
                took_us: 10,
                split: false,
                reads: bases
                    .iter()
                    .map(|fields| {
                        let bytes = fields.iter().flat_map(|field| field[sample].to_le_bytes());
                        Ok(bytes.collect())
                    })
                    .collect(),
            })
            .collect(),
        finished_at: 2,
    }
}

/// A tape of one base with fields of f32.
fn floats(labels: &[&str], fields: &[&[f32]]) -> Tape {
    tape(labels, &[fields.iter().map(|field| bits(field)).collect()])
}

/// The field `index` of the first base.
fn field(index: usize, value_type: PropertyType, semantic: PropertySemantic) -> PropertyCandidate {
    PropertyCandidate {
        base_index: 0,
        offset: index * 4,
        value_type,
        semantic,
    }
}

fn request(candidates: &[PropertyCandidate]) -> PropertyRequest {
    PropertyRequest {
        candidates: candidates.to_vec(),
        groups: Vec::new(),
        actions: Vec::new(),
        state_action: None,
        identity_offset: None,
    }
}

fn reasons(report: &PropertyReport) -> Vec<Option<PropertyRejection>> {
    report.findings.iter().map(|f| f.rejection).collect()
}

/// What the only candidate lost by, or `None` if it won.
#[track_caller]
fn verdict(tape: &Tape, request: &PropertyRequest) -> Option<PropertyRejection> {
    let report = classify_properties(tape, request).unwrap();
    let won = PropertyOutcome::Winner { candidate_index: 0 };
    let rejection = report.findings[0].rejection;
    assert_eq!(report.classes.len(), 1);
    assert_eq!(report.classes[0].outcome == won, rejection.is_none());
    rejection
}

#[test]
fn movement_and_camera_rotation_are_told_apart() {
    // A timer that ticks at uneven samples, one that always runs, and a value that never changes.
    let tape = floats(
        &ACTIONS,
        &[
            &WALKS,
            &TURNS,
            &[1., 2., 3., 3., 3., 4., 4.],
            &[1., 2., 3., 4., 5., 6., 7.],
            &[1.; 7],
        ],
    );
    let all = [
        field(0, F32, LocalPlayer),
        field(1, F32, LocalPlayer),
        field(0, F32, CameraOwned),
        field(1, F32, CameraOwned),
        field(2, F32, LocalPlayer),
        field(3, F32, CameraOwned),
        field(4, F32, LocalPlayer),
    ];
    let report = classify_properties(&tape, &request(&all)).unwrap();
    assert_eq!(
        reasons(&report),
        [
            None,
            Some(Why::ChangedByOtherAction),
            Some(Why::ChangedByOtherAction),
            None,
            Some(Why::ChangedWhileIdle),
            Some(Why::ChangedWhileIdle),
            Some(Why::Static),
        ]
    );
    assert_eq!(
        json!(report.classes),
        json!([
            {"semantic": "local_player", "status": "winner", "candidate_index": 0},
            {"semantic": "camera_owned", "status": "winner", "candidate_index": 3},
        ])
    );
    assert_eq!(report.tape_id, tape.id().unwrap());
    assert_eq!(
        json!(report.findings[1]),
        json!({
            "candidate_index": 1,
            "candidate": {"base_index": 0, "offset": 4, "value_type": "f32", "semantic": "local_player"},
            "base": tape.requests[0],
            "address": "0x100004",
            "changes": [
                {"sample": 5, "action": "camera_rotation", "direction": "increase"},
                {"sample": 6, "action": "camera_rotation", "direction": "increase"},
            ],
            "fits": [],
            "rejection": "changed_by_other_action",
        })
    );
}

#[test]
fn each_action_has_to_change_the_value_the_expected_way() {
    let there_and_back = [1., 2., 2., 1., 1., 1., 1.];
    let both = floats(&ACTIONS, &[&there_and_back, &[1., 2., 2., 2., 2., 2., 2.]]);
    let walk = floats(&ACTIONS, &[&WALKS]);
    let expect = |directions: &[(usize, Direction)]| PropertyRequest {
        actions: directions
            .iter()
            .map(|(sample, direction)| ActionExpectation {
                sample: *sample,
                direction: *direction,
            })
            .collect(),
        ..request(&[field(0, F32, LocalPlayer)])
    };
    assert_eq!(verdict(&both, &expect(&[])), Some(Why::WrongDirection));
    assert_eq!(
        verdict(&both, &expect(&[(1, Increase), (3, Decrease)])),
        None
    );
    assert_eq!(verdict(&walk, &expect(&[])), None);
    assert_eq!(verdict(&walk, &expect(&[(1, Increase)])), None);
    let wrong = expect(&[(3, Decrease)]);
    assert_eq!(verdict(&walk, &wrong), Some(Why::WrongDirection));
    // One of two movements changed it.
    let once = request(&[field(1, F32, LocalPlayer)]);
    assert_eq!(verdict(&both, &once), Some(Why::Missed));
}

#[test]
fn one_interval_or_no_controls_decide_nothing() {
    let player = request(&[field(0, F32, LocalPlayer)]);
    let judged = |labels: &[&str], values: &[f32]| verdict(&floats(labels, &[values]), &player);
    let once = judged(&[IDLE, MOVE, IDLE, TURN, TURN], &[1., 2., 2., 2., 2.]);
    assert_eq!(once, Some(Why::Insufficient));
    assert_eq!(judged(&[IDLE, IDLE], &[1., 1.]), Some(Why::Untested));
    // The first sample has none before it, so its label is no interval.
    assert_eq!(
        judged(&[MOVE, MOVE], &[1., 2.]),
        Some(Why::Insufficient),
        "one interval"
    );
    let no_turn = judged(&[IDLE, MOVE, MOVE, IDLE, IDLE], &[1., 2., 3., 3., 3.]);
    assert_eq!(no_turn, Some(Why::Uncontrolled));
    let no_idle = judged(&[IDLE, MOVE, MOVE, TURN, TURN], &[1., 2., 3., 3., 3.]);
    assert_eq!(no_idle, Some(Why::Uncontrolled));
}

#[test]
fn a_timer_in_step_with_the_actions_does_not_pass() {
    let labels = [IDLE, IDLE, MOVE, TURN, IDLE, MOVE, TURN];
    let player = request(&[field(0, F32, LocalPlayer)]);
    let in_step = floats(&labels, &[&[1., 1., 2., 2., 2., 3., 3.]]);
    assert_eq!(verdict(&in_step, &player), Some(Why::Periodic));
    // A timer does not turn around.
    let back = PropertyRequest {
        actions: [(2, Increase), (5, Decrease)]
            .map(|(sample, direction)| ActionExpectation { sample, direction })
            .to_vec(),
        ..player
    };
    let turned = floats(&labels, &[&[1., 1., 2., 2., 2., 1., 1.]]);
    assert_eq!(verdict(&turned, &back), None);
}

#[test]
fn two_that_fit_are_ambiguous() {
    let tape = floats(&ACTIONS, &[&WALKS, &WALKS, &TURNS, &[1.; 7]]);
    let outcome = |candidates: &[PropertyCandidate]| {
        let report = classify_properties(&tape, &request(candidates)).unwrap();
        (json!(report.classes), reasons(&report))
    };
    let ambiguous = json!([
        {"semantic": "local_player", "status": "ambiguous", "candidate_indexes": [0, 1]},
    ]);
    let (player, same) = (field(0, F32, LocalPlayer), field(1, F32, LocalPlayer));
    assert_eq!(
        outcome(&[player.clone(), same]),
        (ambiguous.clone(), vec![Some(Why::Ambiguous); 2])
    );
    // One that claims nothing still shows that the other is not the only one.
    assert_eq!(
        outcome(&[player.clone(), field(1, F32, Unlabelled)]),
        (ambiguous, vec![Some(Why::Ambiguous), Some(Why::Unlabelled)])
    );
    assert_eq!(
        outcome(&[player, field(2, F32, Unlabelled), field(3, F32, Unlabelled)]),
        (
            json!([{"semantic": "local_player", "status": "winner", "candidate_index": 0}]),
            vec![None, Some(Why::Unlabelled), Some(Why::Unlabelled)]
        )
    );
    let alone = classify_properties(&tape, &request(&[field(2, F32, Unlabelled)])).unwrap();
    assert!(alone.classes.is_empty());
    assert_eq!(alone.findings[0].fits, [CameraOwned]);
}

/// Two friends and two enemies, each with these fields.
fn teams(labels: &[&str], values: [&[u32]; 4]) -> (Tape, PropertyRequest) {
    let bases = values.map(|fields| fields.iter().map(|v| vec![*v; labels.len()]).collect());
    let group = |name: &str, bases: [usize; 2]| PropertyGroup {
        name: name.into(),
        bases: bases.to_vec(),
    };
    let request = PropertyRequest {
        groups: vec![group("friend", [0, 1]), group("enemy", [2, 3])],
        ..request(&[field(0, U32, Team)])
    };
    (tape(labels, &bases), request)
}

#[test]
fn a_team_is_what_the_groups_differ_by() {
    // The team, the same value everywhere, and an ID.
    let (tape, mut request) = teams(
        &[IDLE, IDLE],
        [&[1, 5, 10], &[1, 5, 11], &[2, 5, 12], &[2, 5, 13]],
    );
    request.candidates = (0..3).map(|index| field(index, U32, Team)).collect();
    let report = classify_properties(&tape, &request).unwrap();
    assert_eq!(
        reasons(&report),
        [None, Some(Why::GroupsEqual), Some(Why::GroupMixed)]
    );
    assert_eq!(
        json!(report.classes),
        json!([{"semantic": "team", "status": "winner", "candidate_index": 0}])
    );
    // A small integer is no float.
    request.candidates = vec![field(0, F32, Team)];
    assert_eq!(verdict(&tape, &request), Some(Why::Invalid));
}

#[test]
fn values_that_stay_equal_leave_a_team_unresolved() {
    let (tape, mut request) = teams(&[IDLE; 8], [&[5, 0], &[5, 0], &[5, 0], &[5, 0]]);
    request.candidates = vec![field(0, U32, Team), field(1, U32, Team)];
    let report = classify_properties(&tape, &request).unwrap();
    assert_eq!(reasons(&report), [Some(Why::GroupsEqual); 2]);
    assert_eq!(
        json!(report.classes),
        json!([{"semantic": "team", "status": "no_winner"}])
    );
}

#[test]
fn a_team_needs_repeated_members_and_samples() {
    let values: [&[u32]; 4] = [&[1], &[1], &[2], &[2]];
    let (tape, request) = teams(&[IDLE, IDLE], values);
    assert_eq!(verdict(&tape, &request), None);

    let mut ungrouped = request.clone();
    ungrouped.groups.clear();
    assert_eq!(verdict(&tape, &ungrouped), Some(Why::NoExpectation));
    let mut single = request.clone();
    single.groups[1].bases.pop();
    assert_eq!(verdict(&tape, &single), Some(Why::Insufficient));
    let mut changed = tape.clone();
    changed.samples[1].reads[3] = Ok(vec![3, 0, 0, 0]);
    assert_eq!(verdict(&changed, &request), Some(Why::Unstable));
    let mut shared = tape.clone();
    shared.resolved[3] = shared.resolved[2].clone();
    assert_eq!(verdict(&shared, &request), Some(Why::SharedAddress));

    let (one_sample, request) = teams(&["respawn"], values);
    assert_eq!(verdict(&one_sample, &request), Some(Why::Insufficient));
    let (respawned, request) = teams(&[IDLE, IDLE, "respawn"], values);
    assert_eq!(verdict(&respawned, &request), Some(Why::Invalidated));
}

#[test]
fn a_state_is_on_with_every_action_and_off_otherwise() {
    let labels = [IDLE, "crouch", IDLE, "crouch", "crouch", IDLE, MOVE];
    let request = PropertyRequest {
        state_action: Some("crouch".into()),
        ..request(&[field(0, U32, State)])
    };
    let judged = |labels: &[&str], values: &[u32]| {
        verdict(&tape(labels, &[vec![values.to_vec()]]), &request)
    };
    for (values, why) in [
        ([0, 1, 0, 1, 1, 0, 0], None),
        ([0, 1, 0, 1, 1, 0, 1], Some(Why::ChangedByOtherAction)),
        ([0, 1, 0, 2, 2, 0, 0], Some(Why::Inconsistent)),
        ([0, 1, 1, 1, 1, 1, 1], Some(Why::Inconsistent)),
        ([4; 7], Some(Why::Static)),
    ] {
        assert_eq!(judged(&labels, &values), why, "{values:?}");
    }
    // It was only turned on once, or comes and goes with every other sample.
    let once = [IDLE, IDLE, "crouch", "crouch", IDLE];
    assert_eq!(judged(&once, &[0, 0, 1, 1, 0]), Some(Why::Insufficient));
    let even = [IDLE, "crouch", IDLE, "crouch", IDLE];
    assert_eq!(judged(&even, &[0, 1, 0, 1, 0]), Some(Why::Periodic));

    let tape = tape(&labels, &[vec![vec![0, 1, 0, 1, 1, 0, 0]]]);
    let unasked = self::request(&[field(0, U32, State)]);
    assert_eq!(verdict(&tape, &unasked), Some(Why::NoExpectation));
}

#[test]
fn a_new_life_or_scene_makes_the_old_evidence_worthless() {
    let player = request(&[field(0, F32, LocalPlayer)]);
    for event in ["death", "respawn", "scene_transition"] {
        let labels = [&ACTIONS[..], &[event]].concat();
        let values = [&WALKS[..], &[3.]].concat();
        let tape = floats(&labels, &[&values]);
        assert_eq!(verdict(&tape, &player), Some(Why::Invalidated));
        let report = classify_properties(&tape, &player).unwrap();
        assert_eq!(report.from_sample, 7);
        assert_eq!(report.invalidated_by.as_deref(), Some(event));

        // What is seen after it counts as ever, and its own change is no evidence.
        let labels = [&[event][..], &[MOVE, IDLE, MOVE, IDLE, TURN, TURN]].concat();
        assert_eq!(verdict(&floats(&labels, &[&WALKS]), &player), None);
    }
}

#[test]
fn an_object_back_in_its_pool_is_stale() {
    let labels = [IDLE, MOVE, "respawn", MOVE, MOVE];
    let tape = floats(&labels, &[&[1., 2., 2., 2., 2.], &[2.; 5]]);
    let both = request(&[field(0, F32, LocalPlayer), field(1, F32, LocalPlayer)]);
    let report = classify_properties(&tape, &both).unwrap();
    assert_eq!(
        reasons(&report),
        [Some(Why::PooledStale), Some(Why::Static)]
    );
}

#[test]
fn an_address_given_to_another_object_is_noticed() {
    let ids = |id: [u32; 7]| tape(&ACTIONS, &[vec![id.to_vec(), vec![0; 7], bits(&WALKS)]]);
    let mut player = request(&[field(2, F32, LocalPlayer)]);
    let reused = ids([9, 9, 9, 8, 8, 8, 8]);
    assert_eq!(verdict(&reused, &player), None);
    player.identity_offset = Some(0);
    assert_eq!(verdict(&reused, &player), Some(Why::AddressReused));
    assert_eq!(verdict(&ids([9; 7]), &player), None);
}

#[test]
fn samples_that_are_torn_or_missing_or_no_number_do_not_count() {
    let player = request(&[field(0, F32, LocalPlayer)]);
    let whole = floats(&ACTIONS, &[&WALKS]);
    let mut torn = whole.clone();
    torn.samples[3].split = true;
    assert_eq!(verdict(&torn, &player), Some(Why::Torn));
    let mut unread = whole.clone();
    unread.samples[5].reads[0] = Err(TypedFailure::read_failed(0x10_0000, 4, "unmapped"));
    assert_eq!(verdict(&unread, &player), Some(Why::Unreadable));
    for bad in [f32::NAN, f32::INFINITY, 1e-40] {
        let mut values = WALKS;
        values[6] = bad;
        let tape = floats(&ACTIONS, &[&values]);
        assert_eq!(verdict(&tape, &player), Some(Why::Invalid));
    }
}

#[test]
fn each_type_is_read_as_what_it_is() {
    let falls: Vec<u32> = [1, -1, -1, -2, -2, -2, -2_i32]
        .iter()
        .map(|v| *v as u32)
        .collect();
    let wide = WALKS.map(|value| f64::from(value).to_bits());
    let halves = [0, 32].map(|shift| wide.iter().map(|bits| (bits >> shift) as u32).collect());
    let [low, high] = halves;
    let tape = tape(&ACTIONS, &[vec![falls, low, high]]);
    let player = |index, value_type| request(&[field(index, value_type, LocalPlayer)]);
    assert_eq!(verdict(&tape, &player(0, I32)), None);
    // Unsigned, the first step goes up and the second down.
    let unsigned = verdict(&tape, &player(0, U32));
    assert_eq!(unsigned, Some(Why::WrongDirection));
    assert_eq!(verdict(&tape, &player(1, F64)), None);
}

#[test]
fn a_request_that_does_not_fit_the_tape_is_refused() {
    let tape = floats(&ACTIONS, &[&WALKS, &TURNS]);
    let good = request(&[field(0, F32, LocalPlayer)]);
    let refused = |change: &dyn Fn(&mut PropertyRequest), why: &str| {
        let mut request = good.clone();
        change(&mut request);
        let error = classify_properties(&tape, &request).unwrap_err();
        assert_eq!(error.code, "InvalidArgument");
        assert!(error.message.contains(why), "{}", error.message);
    };
    let act = |sample| ActionExpectation {
        sample,
        direction: Increase,
    };
    let group = |name: &str, bases: &[usize]| PropertyGroup {
        name: name.into(),
        bases: bases.to_vec(),
    };
    refused(&|r| r.candidates.clear(), "0 candidates");
    refused(
        &|r| r.candidates = vec![r.candidates[0].clone(); 65],
        "65 candidates",
    );
    refused(
        &|r| r.candidates.push(r.candidates[0].clone()),
        "same as one before",
    );
    refused(&|r| r.candidates[0].base_index = 1, "base index 1");
    refused(&|r| r.candidates[0].offset = 5, "offset 5");
    refused(
        &|r| r.candidates[0].offset = usize::MAX,
        "ends after the 8 bytes",
    );
    refused(&|r| r.actions = vec![act(2)], "sample 2");
    refused(&|r| r.actions = vec![act(7)], "sample 7");
    refused(&|r| r.actions = vec![act(1), act(1)], "twice");
    refused(&|r| r.groups = vec![group("a", &[1])], "base 1");
    refused(&|r| r.groups = vec![group("a", &[0, 0])], "base 0");
    refused(
        &|r| r.groups = vec![group("a", &[0]), group("a", &[])],
        "named `a`",
    );
    refused(&|r| r.state_action = Some(IDLE.into()), "`idle`");
    refused(&|r| r.identity_offset = Some(4), "identity");
    let mut cut = tape.clone();
    cut.samples.pop();
    let error = classify_properties(&cut, &good).unwrap_err();
    assert_eq!(error.code, "TapeInvalid");
}
