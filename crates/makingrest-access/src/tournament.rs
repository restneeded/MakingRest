//! Picks the one base of a [`Tape`] whose values moved as the sample labels say they should have.
//! It only looks at what the tape holds: nothing is read from a target or written anywhere.
//!
//! The labels it knows are [`IDLE`], [`MOVEMENT`], [`CAMERA_ROTATION`] and those of
//! [`INVALIDATING`]. Samples with another label, or none, only count as neighbors of these. The
//! width of the plan says what the values are: `f32` if it is 4, and `f64` if it is 8.

use crate::compare::{Tape, value};
use makingrest_bindb::registry::Space;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};

/// The label of a sample taken while nothing moved.
pub const IDLE: &str = "idle";
/// The label of a sample taken after the points of a [`CandidateKind::VectorArray`] moved.
pub const MOVEMENT: &str = "movement";
/// The label of a sample taken after the camera of a [`CandidateKind::Matrix`] turned.
pub const CAMERA_ROTATION: &str = "camera_rotation";
/// The labels at which a changed [`CandidateKind::Scalar`] makes the samples before it worthless.
pub const INVALIDATING: [&str; 3] = ["death", "respawn", "scene_transition"];

/// The longest that the reads of a sample can take before it counts as torn: a frame at 60 Hz.
pub const MAX_SAMPLE_US: u64 = 16_667;
/// The most candidates of one tournament.
pub const MAX_CANDIDATES: usize = 64;

const MIN_POINTS: usize = 2;
const MATRIX_FLOATS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateKind {
    /// XYZ points, `stride` bytes apart, as many as the range of the base holds.
    VectorArray,
    /// 16 floats in a row at the base.
    Matrix,
    /// One value at the base that changes with the life or scene. It cannot win. It only tells
    /// which samples the others are judged by.
    Scalar,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    /// Which base of the tape.
    pub base_index: usize,
    pub kind: CandidateKind,
    /// Bytes from one element to the next. It is a multiple of the width of the plan, and no
    /// less than an element: 3 values of a point, 16 of a matrix, or 1 of a scalar.
    pub stride: usize,
    /// What the caller takes the values to be relative to. No rule depends on it.
    pub space: Space,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TournamentRequest {
    pub candidates: Vec<Candidate>,
}

/// Why a candidate did not win. The first that applies is given, in about this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectionReason {
    /// It is a scalar, which only tells when the others start over.
    Control,
    /// Its stride does not fit its kind, or a value is not finite.
    Invalid,
    /// A point array is not in world space and no composition evidence was supplied.
    WrongSpace,
    /// Its range holds fewer than two points or 16 floats, or fewer than two points changed.
    Insufficient,
    /// A scalar changed after the samples that tested it, and none tested it since.
    Invalidated,
    /// No sample has the label that tests its kind and an idle one before it.
    Untested,
    /// Some of it could not be read in a sample that it is judged by.
    Unreadable,
    /// Such a sample was not read in one batch, or took over [`MAX_SAMPLE_US`].
    Torn,
    /// No point changed in any of these samples.
    Static,
    /// It still had the value of the sample before, or a matrix that of the idle one.
    Lagging,
    /// The sample after the camera turned does not have the new matrix, or there is none.
    NotRetained,
    /// It passed, but so did another.
    Ambiguous,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Winner {
    pub candidate_index: usize,
    /// The kind whose rule it passed.
    pub rule: CandidateKind,
    pub tape_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejection {
    pub candidate_index: usize,
    pub reason: RejectionReason,
}

/// Without a winner, `rejections` has every candidate, and otherwise every other one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TournamentOutcome {
    Winner {
        winner: Winner,
        rejections: Vec<Rejection>,
    },
    NoWinner {
        rejections: Vec<Rejection>,
    },
    Ambiguous {
        rejections: Vec<Rejection>,
    },
}

/// Judges every candidate of `request` by `tape`. Only a tape that is not whole, or a request
/// that does not fit it, is an error.
pub fn run_tournament(tape: &Tape, request: &TournamentRequest) -> WbResult<TournamentOutcome> {
    let memory = tape.memory()?;
    check_request(tape, request)?;
    let judge = Judge { tape, memory };
    let start = judge.start(&request.candidates);
    let results: Vec<Result<(), RejectionReason>> = request
        .candidates
        .iter()
        .map(|candidate| judge.judge(candidate, start))
        .collect();

    let mut passed = (0..results.len()).filter(|index| results[*index].is_ok());
    let (first, second) = (passed.next(), passed.next());
    let rejections = results
        .iter()
        .enumerate()
        .filter_map(|(candidate_index, result)| {
            let reason = match result {
                Err(reason) => *reason,
                Ok(()) if second.is_some() => RejectionReason::Ambiguous,
                Ok(()) => return None,
            };
            Some(Rejection {
                candidate_index,
                reason,
            })
        })
        .collect();
    Ok(match (first, second) {
        (Some(candidate_index), None) => TournamentOutcome::Winner {
            winner: Winner {
                candidate_index,
                rule: request.candidates[candidate_index].kind,
                tape_id: tape.id()?,
            },
            rejections,
        },
        (None, _) => TournamentOutcome::NoWinner { rejections },
        (Some(_), Some(_)) => TournamentOutcome::Ambiguous { rejections },
    })
}

fn check_request(tape: &Tape, request: &TournamentRequest) -> WbResult<()> {
    let count = request.candidates.len();
    if !(1..=MAX_CANDIDATES).contains(&count) {
        return Err(TypedFailure::invalid_argument(
            format!("{count} candidates are not between 1 and {MAX_CANDIDATES}"),
            format!("give 1 to {MAX_CANDIDATES} candidates"),
        ));
    }
    let bases = tape.requests.len();
    for (index, candidate) in request.candidates.iter().enumerate() {
        if candidate.base_index >= bases {
            return Err(TypedFailure::invalid_argument(
                format!(
                    "candidate {index} has the base index {}, and the tape has {bases} bases",
                    candidate.base_index
                ),
                format!("give a `base_index` of 0 to {}", bases - 1),
            ));
        }
    }
    let width = tape.plan.width();
    if ![4, 8].contains(&width) {
        return Err(TypedFailure::invalid_argument(
            format!("the tape has values of {width} bytes, which are no f32 or f64"),
            "record it again with a width of 4 for f32, or 8 for f64",
        ));
    }
    Ok(())
}

struct Judge<'a> {
    tape: &'a Tape,
    /// By sample, then by base, then by byte. What could not be read is `None`.
    memory: Vec<Vec<Vec<Option<u8>>>>,
}

impl Judge<'_> {
    fn label(&self, sample: usize) -> Option<&str> {
        self.tape.labels.samples.get(sample)?.as_deref()
    }

    /// The first sample that still counts: the last at which a scalar changed with the life or
    /// scene. One that cannot be read there may have changed.
    fn start(&self, candidates: &[Candidate]) -> usize {
        let width = self.tape.plan.width();
        let changed = |sample: usize, base: usize| {
            let [before, after] =
                [sample - 1, sample].map(|sample| value(&self.memory[sample][base][..width]));
            before.is_none() || before != after
        };
        (1..self.memory.len())
            .rev()
            .filter(|sample| {
                self.label(*sample)
                    .is_some_and(|label| INVALIDATING.contains(&label))
            })
            .find(|sample| {
                candidates
                    .iter()
                    .filter(|candidate| candidate.kind == CandidateKind::Scalar)
                    .any(|candidate| changed(*sample, candidate.base_index))
            })
            .unwrap_or(0)
    }

    /// The samples from `start` on that have `label`, each with the last idle one before it.
    fn tests(&self, label: &str, start: usize) -> Vec<(usize, usize)> {
        let mut idle = None;
        let mut tests = Vec::new();
        for sample in start..self.memory.len() {
            match self.label(sample) {
                Some(IDLE) => idle = Some(sample),
                Some(found) if found == label => tests.extend(idle.map(|idle| (idle, sample))),
                _ => {}
            }
        }
        tests
    }

    fn judge(&self, candidate: &Candidate, start: usize) -> Result<(), RejectionReason> {
        let (values, label) = match candidate.kind {
            CandidateKind::VectorArray => (3, MOVEMENT),
            CandidateKind::Matrix => (MATRIX_FLOATS, CAMERA_ROTATION),
            CandidateKind::Scalar => return Err(RejectionReason::Control),
        };
        if candidate.kind == CandidateKind::VectorArray && candidate.space != Space::World {
            return Err(RejectionReason::WrongSpace);
        }
        let (width, len) = (self.tape.plan.width(), self.tape.plan.len());
        let (size, stride) = (values * width, candidate.stride);
        if stride < size || !stride.is_multiple_of(width) {
            return Err(RejectionReason::Invalid);
        }
        let held = len.checked_sub(size).map_or(0, |rest| rest / stride + 1);
        let (needed, elements) = match candidate.kind {
            CandidateKind::VectorArray => (MIN_POINTS, held),
            _ => (1, held.min(1)),
        };
        if elements < needed {
            return Err(RejectionReason::Insufficient);
        }
        let tests = self.tests(label, start);
        if tests.is_empty() {
            return Err(if self.tests(label, 0).is_empty() {
                RejectionReason::Untested
            } else {
                RejectionReason::Invalidated
            });
        }
        let read = |sample| self.floats(sample, candidate.base_index, elements, values, stride);
        if candidate.kind == CandidateKind::Matrix {
            tests
                .into_iter()
                .try_for_each(|test| self.judge_matrix(test, read))
        } else {
            judge_points(&tests, read)
        }
    }

    fn judge_matrix(
        &self,
        (idle, turned): (usize, usize),
        read: impl Fn(usize) -> Result<Vec<Vec<f64>>, RejectionReason>,
    ) -> Result<(), RejectionReason> {
        let new = read(turned)?;
        if read(idle)? == new {
            return Err(RejectionReason::Lagging);
        }
        if turned + 1 == self.memory.len() || read(turned + 1)? != new {
            return Err(RejectionReason::NotRetained);
        }
        Ok(())
    }

    /// The `elements` of a base in one sample, each of `values` floats.
    fn floats(
        &self,
        sample: usize,
        base: usize,
        elements: usize,
        values: usize,
        stride: usize,
    ) -> Result<Vec<Vec<f64>>, RejectionReason> {
        let width = self.tape.plan.width();
        let bytes = &self.memory[sample][base];
        let raw: Option<Vec<Vec<f64>>> = (0..elements)
            .map(|element| {
                (0..values)
                    .map(|index| {
                        let at = element * stride + index * width;
                        let bits = value(&bytes[at..at + width])?;
                        Some(if width == 4 {
                            f64::from(f32::from_bits(bits as u32))
                        } else {
                            f64::from_bits(bits)
                        })
                    })
                    .collect()
            })
            .collect();
        let floats = raw.ok_or(RejectionReason::Unreadable)?;
        let taken = &self.tape.samples[sample];
        if taken.split || taken.took_us > MAX_SAMPLE_US {
            return Err(RejectionReason::Torn);
        }
        if !floats.iter().flatten().all(|float| float.is_finite()) {
            return Err(RejectionReason::Invalid);
        }
        Ok(floats)
    }
}

/// Each of `tests` is an idle sample and one after the points moved.
fn judge_points(
    tests: &[(usize, usize)],
    read: impl Fn(usize) -> Result<Vec<Vec<f64>>, RejectionReason>,
) -> Result<(), RejectionReason> {
    let mut seen = Vec::with_capacity(tests.len());
    for &(idle, moved) in tests {
        seen.push([read(idle)?, read(moved - 1)?, read(moved)?]);
    }
    let first = &seen[0][0];
    if seen.iter().flatten().all(|points| points == first) {
        return Err(RejectionReason::Static);
    }
    for [idle, before, moved] in &seen {
        if before == moved {
            return Err(RejectionReason::Lagging);
        }
        let changed = idle.iter().zip(moved).filter(|(a, b)| a != b).count();
        if changed < MIN_POINTS {
            return Err(RejectionReason::Insufficient);
        }
    }
    Ok(())
}
