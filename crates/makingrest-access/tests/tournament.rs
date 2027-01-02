//! Tournaments over tapes whose every sample is written out here.

use makingrest_access::compare::TAPE_SCHEMA;
use makingrest_access::tournament::MAX_SAMPLE_US;
use makingrest_access::{
    Candidate, CandidateKind, ComparePlan, RejectionReason, RootInfo, Tape, TapeLabels,
    TargetIdentity, TimedSample, TournamentOutcome, TournamentRequest, run_tournament,
};
use makingrest_bindb::registry::Space;
use makingrest_wbcore::{AddressRef, TypedFailure};
use serde_json::json;

use CandidateKind::{Matrix, Scalar, VectorArray};
use RejectionReason as Why;

/// 16 floats, which is a matrix, or five points.
const FLOATS: usize = 16;
const START: [f32; FLOATS] = [
    1., 2., 3., 4., 5., 6., 7., 8., 9., 10., 11., 12., 13., 14., 15., 16.,
];

/// `START` with `by` added at each of `at`.
fn moved(at: &[usize], by: f32) -> [f32; FLOATS] {
    let mut floats = START;
    for index in at {
        floats[*index] += by;
    }
    floats
}

fn bytes(floats: &[f32]) -> Vec<u8> {
    floats.iter().flat_map(|f| f.to_le_bytes()).collect()
}

/// A tape of one range for each base in each sample.
fn tape_of(width: usize, samples: Vec<(&str, Vec<Vec<u8>>)>) -> Tape {
    let (bases, len) = (samples[0].1.len(), samples[0].1[0].len());
    let addresses: Vec<u64> = (1..=bases as u64).map(|base| base * 0x10_0000).collect();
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
        requests: addresses
            .iter()
            .map(|at| AddressRef::absolute(*at))
            .collect(),
        resolved: addresses.into_iter().map(Ok).collect(),
        labels: TapeLabels {
            bases: Vec::new(),
            samples: samples
                .iter()
                .map(|(label, _)| (!label.is_empty()).then(|| label.to_string()))
                .collect(),
        },
        plan: ComparePlan::new(bases, len as u64, width, samples.len(), 0).unwrap(),
        max_read: u64::MAX,
        samples: samples
            .into_iter()
            .map(|(_, reads)| TimedSample {
                at: 1,
                took_us: 10,
                split: false,
                reads: reads.into_iter().map(Ok).collect(),
            })
            .collect(),
        finished_at: 2,
    }
}

fn tape(samples: &[(&str, &[[f32; FLOATS]])]) -> Tape {
    let samples = samples
        .iter()
        .map(|(label, bases)| (*label, bases.iter().map(|base| bytes(base)).collect()))
        .collect();
    tape_of(4, samples)
}

fn candidate(base_index: usize, kind: CandidateKind, stride: usize) -> Candidate {
    Candidate {
        base_index,
        kind,
        stride,
        space: Space::World,
    }
}

fn points(base_index: usize) -> Candidate {
    candidate(base_index, VectorArray, 12)
}

fn run(tape: &Tape, candidates: &[Candidate]) -> TournamentOutcome {
    let candidates = candidates.to_vec();
    run_tournament(tape, &TournamentRequest { candidates }).unwrap()
}

/// No candidate wins, and these are the reasons in order.
#[track_caller]
fn loses(tape: &Tape, candidates: &[Candidate], reasons: &[RejectionReason]) {
    let TournamentOutcome::NoWinner { rejections } = run(tape, candidates) else {
        panic!("{:?}", run(tape, candidates));
    };
    let found: Vec<_> = rejections.iter().map(|r| r.reason).collect();
    assert_eq!(found, reasons);
    assert!((0..).zip(&rejections).all(|(i, r)| r.candidate_index == i));
}

#[track_caller]
fn wins(tape: &Tape, candidates: &[Candidate], index: usize) {
    let TournamentOutcome::Winner { winner, rejections } = run(tape, candidates) else {
        panic!("{:?}", run(tape, candidates));
    };
    assert_eq!(winner.candidate_index, index);
    assert_eq!(winner.rule, candidates[index].kind);
    assert_eq!(winner.tape_id, tape.id().unwrap());
    assert_eq!(rejections.len(), candidates.len() - 1);
}

/// Points 0 and 1 move.
fn two_moved(by: f32) -> [f32; FLOATS] {
    moved(&[0, 4], by)
}

#[test]
fn static_points_and_an_unmoved_matrix_lose() {
    let points_tape = tape(&[("idle", &[START]), ("movement", &[START]), ("", &[START])]);
    loses(&points_tape, &[points(0)], &[Why::Static]);
    let matrix_tape = tape(&[
        ("idle", &[START]),
        ("camera_rotation", &[START]),
        ("", &[START]),
    ]);
    loses(&matrix_tape, &[candidate(0, Matrix, 64)], &[Why::Lagging]);
}

#[test]
fn points_outside_world_space_lose_before_their_values_are_tested() {
    let changed = tape(&[("idle", &[START]), ("movement", &[two_moved(1.)])]);
    let mut candidate = points(0);
    candidate.space = Space::Parent;
    loses(&changed, &[candidate], &[Why::WrongSpace]);
}

#[test]
fn points_that_keep_the_value_of_the_sample_before_are_lagging() {
    let (new, newer) = (two_moved(1.), two_moved(2.));
    let held = tape(&[("idle", &[START]), ("", &[new]), ("movement", &[new])]);
    loses(&held, &[points(0)], &[Why::Lagging]);
    // The first movement only shows up in the second.
    let late = tape(&[
        ("idle", &[START]),
        ("movement", &[START]),
        ("movement", &[new]),
    ]);
    loses(&late, &[points(0)], &[Why::Lagging]);
    let prompt = tape(&[
        ("idle", &[START]),
        ("movement", &[new]),
        ("movement", &[newer]),
    ]);
    wins(&prompt, &[points(0)], 0);
}

#[test]
fn a_matrix_has_to_change_with_the_camera_and_stay() {
    let new = moved(&[3], 1.);
    let matrix = [candidate(0, Matrix, 64)];
    let run = |label: &str, after: &[[f32; FLOATS]]| {
        let mut samples = vec![("idle", &[START][..]), (label, std::slice::from_ref(&new))];
        samples.extend(after.iter().map(|m| ("", std::slice::from_ref(m))));
        tape(&samples)
    };
    wins(&run("camera_rotation", &[new]), &matrix, 0);
    loses(
        &run("camera_rotation", &[START]),
        &matrix,
        &[Why::NotRetained],
    );
    loses(&run("camera_rotation", &[]), &matrix, &[Why::NotRetained]);
    loses(&run("movement", &[new]), &matrix, &[Why::Untested]);
    let late = tape(&[
        ("idle", &[START]),
        ("camera_rotation", &[START]),
        ("", &[new]),
    ]);
    loses(&late, &matrix, &[Why::Lagging]);
}

#[test]
fn a_sample_that_was_split_or_slow_is_torn() {
    let whole = tape(&[("idle", &[START]), ("movement", &[two_moved(1.)])]);
    for sample in 0..2 {
        let mut torn = whole.clone();
        torn.samples[sample].split = true;
        loses(&torn, &[points(0)], &[Why::Torn]);
        let mut slow = whole.clone();
        slow.samples[sample].took_us = MAX_SAMPLE_US;
        wins(&slow, &[points(0)], 0);
        slow.samples[sample].took_us += 1;
        loses(&slow, &[points(0)], &[Why::Torn]);
    }
    // A torn sample that no rule looks at does no harm.
    let mut before = tape(&[
        ("", &[START]),
        ("idle", &[START]),
        ("movement", &[two_moved(1.)]),
    ]);
    before.samples[0].split = true;
    wins(&before, &[points(0)], 0);
}

#[test]
fn partly_changed_or_partly_read_points_lose() {
    // All of point 1 and nothing else.
    let one = tape(&[("idle", &[START]), ("movement", &[moved(&[3, 4, 5], 1.)])]);
    loses(&one, &[points(0)], &[Why::Insufficient]);
    let mut unread = tape(&[("idle", &[START]), ("movement", &[two_moved(1.)])]);
    unread.samples[1].reads[0] = Err(TypedFailure::read_failed(0x10_0000, 64, "unmapped"));
    loses(&unread, &[points(0)], &[Why::Unreadable]);
}

#[test]
fn values_have_to_be_finite() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut new = two_moved(1.);
        new[8] = bad;
        let tape = tape(&[
            ("idle", &[START]),
            ("movement", &[new]),
            ("camera_rotation", &[new]),
            ("", &[new]),
        ]);
        let both = [points(0), candidate(0, Matrix, 64)];
        loses(&tape, &both, &[Why::Invalid; 2]);
        // The last float is in no point.
        let mut new = two_moved(1.);
        new[15] = bad;
        let tape = self::tape(&[("idle", &[START]), ("movement", &[new])]);
        wins(&tape, &[points(0)], 0);
    }
}

#[test]
fn finite_values_at_the_wrong_stride_lose() {
    let tape = tape(&[("idle", &[START]), ("movement", &[two_moved(1.)])]);
    wins(&tape, &[points(0)], 0);
    let strides = [
        // Of points 0 and 2 only one moved.
        (candidate(0, VectorArray, 24), Why::Insufficient),
        // The range only holds one point, or less than a matrix after it.
        (candidate(0, VectorArray, 64), Why::Insufficient),
        (candidate(0, VectorArray, usize::MAX - 3), Why::Insufficient),
        // Points would overlap, or start within a float.
        (candidate(0, VectorArray, 0), Why::Invalid),
        (candidate(0, VectorArray, 8), Why::Invalid),
        (candidate(0, VectorArray, 14), Why::Invalid),
        (candidate(0, Matrix, 16), Why::Invalid),
    ];
    let (candidates, reasons): (Vec<_>, Vec<_>) = strides.into_iter().unzip();
    loses(&tape, &candidates, &reasons);
}

#[test]
fn the_one_that_changed_wins_over_the_others() {
    let one = moved(&[0], 1.);
    let tape = tape(&[
        ("idle", &[START, START, START]),
        ("movement", &[START, two_moved(1.), one]),
    ]);
    let outcome = run(&tape, &[points(0), points(1), points(2)]);
    assert_eq!(
        json!(outcome),
        json!({
            "status": "winner",
            "winner": {"candidate_index": 1, "rule": "vector_array", "tape_id": tape.id().unwrap()},
            "rejections": [
                {"candidate_index": 0, "reason": "static"},
                {"candidate_index": 2, "reason": "insufficient"},
            ],
        })
    );
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(tape.save(dir.path()).unwrap(), tape.id().unwrap());
}

#[test]
fn two_that_changed_are_ambiguous() {
    let new = two_moved(1.);
    let tape = tape(&[
        ("idle", &[START, START, START]),
        ("movement", &[new, START, new]),
    ]);
    assert_eq!(
        json!(run(&tape, &[points(0), points(1), points(2)])),
        json!({
            "status": "ambiguous",
            "rejections": [
                {"candidate_index": 0, "reason": "ambiguous"},
                {"candidate_index": 1, "reason": "static"},
                {"candidate_index": 2, "reason": "ambiguous"},
            ],
        })
    );
}

#[test]
fn idle_samples_alone_have_no_winner() {
    let tape = tape(&[("idle", &[START]), ("idle", &[two_moved(1.)])]);
    let all = [points(0), candidate(0, Matrix, 64), candidate(0, Scalar, 4)];
    loses(&tape, &all, &[Why::Untested, Why::Untested, Why::Control]);
}

#[test]
fn a_scalar_that_changes_at_a_respawn_invalidates_what_came_before() {
    let new = two_moved(1.);
    let (life, next_life) = (START, moved(&[0], 1.));
    let all = [points(0), candidate(1, Scalar, 4)];
    for event in ["death", "respawn", "scene_transition"] {
        let changed = tape(&[
            ("idle", &[START, life]),
            ("movement", &[new, life]),
            (event, &[new, next_life]),
        ]);
        loses(&changed, &all, &[Why::Invalidated, Why::Control]);
        wins(&changed, &all[..1], 0);

        // An idle sample of the old life is nothing to compare the new one with.
        let moved_on = tape(&[
            ("idle", &[START, life]),
            (event, &[START, next_life]),
            ("movement", &[new, next_life]),
        ]);
        loses(&moved_on, &all, &[Why::Invalidated, Why::Control]);

        let again = tape(&[
            ("idle", &[START, life]),
            ("movement", &[START, life]),
            (event, &[START, next_life]),
            ("idle", &[START, next_life]),
            ("movement", &[new, next_life]),
        ]);
        wins(&again, &all, 0);
    }
    let same = tape(&[
        ("idle", &[START, life]),
        ("movement", &[new, life]),
        ("respawn", &[new, life]),
        ("", &[new, next_life]),
    ]);
    wins(&same, &all, 0);
    let mut unread = same.clone();
    unread.samples[2].reads[1] = Err(TypedFailure::read_failed(0x20_0000, 64, "unmapped"));
    loses(&unread, &all, &[Why::Invalidated, Why::Control]);
}

#[test]
fn a_width_of_8_reads_f64() {
    let wide = |floats: [f32; FLOATS]| -> Vec<u8> {
        let floats = floats.iter().map(|f| f64::from(*f));
        floats.flat_map(f64::to_le_bytes).collect()
    };
    let samples = vec![
        ("idle", vec![wide(START)]),
        ("movement", vec![wide(two_moved(1.))]),
    ];
    let tape = tape_of(8, samples);
    wins(&tape, &[candidate(0, VectorArray, 24)], 0);
    loses(&tape, &[points(0)], &[Why::Invalid]);
}

#[test]
fn a_request_that_does_not_fit_the_tape_is_refused() {
    let whole = tape(&[("idle", &[START]), ("movement", &[two_moved(1.)])]);
    let refused = |tape: &Tape, candidates: Vec<Candidate>| {
        let error = run_tournament(tape, &TournamentRequest { candidates }).unwrap_err();
        (error.code.to_string(), error.message)
    };
    let invalid = |tape: &Tape, candidates: Vec<Candidate>, why: &str| {
        let (code, message) = refused(tape, candidates);
        assert_eq!(code, "InvalidArgument");
        assert!(message.contains(why), "{message}");
    };
    invalid(&whole, Vec::new(), "0 candidates");
    invalid(&whole, vec![points(0); 65], "65 candidates");
    invalid(&whole, vec![points(1)], "base index 1");
    let samples = vec![("idle", vec![vec![0; 64]]), ("movement", vec![vec![1; 64]])];
    invalid(&tape_of(2, samples), vec![points(0)], "2 bytes");
    let mut cut = whole;
    cut.samples.pop();
    assert_eq!(refused(&cut, vec![points(0)]).0, "TapeInvalid");
}
