//! Says which single value of a [`Tape`] acts like a property of the local player, the camera, a
//! team or a state. It only looks at what the tape holds: nothing is read from a target or
//! written anywhere.
//!
//! A sample is labelled with what was done since the one before, so each sample and the one
//! before it are an interval of that action. The labels known here are [`IDLE`], [`MOVEMENT`],
//! [`CAMERA_ROTATION`], the `state_action` of the request, and those of [`INVALIDATING`]. Only
//! what follows the last of these counts. One changed value never decides: everything has to be
//! seen [`MIN_REPEATS`] times.

use crate::compare::{Tape, value};
use crate::tournament::{CAMERA_ROTATION, IDLE, INVALIDATING, MAX_SAMPLE_US, MOVEMENT};
use makingrest_wbcore::{AddressRef, TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::ops::Range;

/// The most candidates of one request.
pub const MAX_PROPERTY_CANDIDATES: usize = 64;
/// How often an action, its controls, and the members of a group have to be seen.
pub const MIN_REPEATS: usize = 2;

const IDENTITY_BYTES: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PropertyType {
    U32,
    I32,
    F32,
    F64,
}

impl PropertyType {
    fn size(self) -> usize {
        match self {
            Self::U32 | Self::I32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    /// The number that `bits` are. Each type fits an `f64` exactly. A float that is not finite,
    /// or so small that it is rather an integer, is none.
    fn number(self, bits: u64) -> Option<f64> {
        let (number, plausible) = match self {
            Self::U32 => (f64::from(bits as u32), true),
            Self::I32 => (f64::from(bits as u32 as i32), true),
            Self::F32 => {
                let float = f32::from_bits(bits as u32);
                (f64::from(float), float == 0.0 || float.is_normal())
            }
            Self::F64 => {
                let float = f64::from_bits(bits);
                (float, float == 0.0 || float.is_normal())
            }
        };
        plausible.then_some(number)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PropertySemantic {
    /// It changes with every [`MOVEMENT`], and neither while idle nor when the camera turns.
    LocalPlayer,
    /// It changes with every [`CAMERA_ROTATION`], and neither while idle nor with movement.
    CameraOwned,
    /// At its offset the bases of a group have one value that never changes, and those of each
    /// other group another.
    Team,
    /// It has one value after every `state_action`, and another after everything else.
    State,
    /// Nothing is claimed. It cannot win, but if it fits a semantic then no other is the only
    /// one that does.
    Unlabelled,
}

use PropertySemantic::{CameraOwned, LocalPlayer, State, Team, Unlabelled};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PropertyCandidate {
    /// Which base of the tape. For a team it is any base of a group.
    pub base_index: usize,
    /// Bytes from the base to the value.
    pub offset: usize,
    pub value_type: PropertyType,
    pub semantic: PropertySemantic,
}

/// Bases that are known to be of one team.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PropertyGroup {
    pub name: String,
    pub bases: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Increase,
    Decrease,
}

/// Which way the value has to go in the interval that ends with a sample.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionExpectation {
    /// A sample labelled [`MOVEMENT`] or [`CAMERA_ROTATION`].
    pub sample: usize,
    pub direction: Direction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PropertyRequest {
    pub candidates: Vec<PropertyCandidate>,
    /// What a team is judged by.
    #[serde(default)]
    pub groups: Vec<PropertyGroup>,
    /// The intervals without one all have to go the same way.
    #[serde(default)]
    pub actions: Vec<ActionExpectation>,
    /// The label of the samples in which a state is on.
    #[serde(default)]
    pub state_action: Option<String>,
    /// Where each base has 8 bytes that stay the same as long as it is the same object, such as
    /// an ID. Without it, an address that was given to another object is not noticed.
    #[serde(default)]
    pub identity_offset: Option<usize>,
}

/// Why a candidate did not win. The first that applies is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PropertyRejection {
    /// It claims nothing. Its `fits` say what it could be.
    Unlabelled,
    /// A state without a `state_action`, or a team whose base is in no group or that has fewer
    /// than two groups.
    NoExpectation,
    /// No sample has the action that tests it.
    Untested,
    /// There was enough to judge it by, but before a death, respawn or scene transition.
    Invalidated,
    /// Fewer than [`MIN_REPEATS`] intervals, samples or bases of a group test it.
    Insufficient,
    /// Two bases of the groups are the same object.
    SharedAddress,
    /// Some of it has no address or could not be read.
    Unreadable,
    /// A sample that it is judged by was not read in one batch, or took too long.
    Torn,
    /// It is no plausible number of its type.
    Invalid,
    /// The identity of a base changed, so its address was given to another object.
    AddressReused,
    /// It never changed.
    Static,
    /// It changed with the action before the last death, respawn or scene transition, and never
    /// since, like an object that went back to its pool.
    PooledStale,
    /// It changed while nothing was done, as a timer does.
    ChangedWhileIdle,
    /// It changed with an action that should leave it alone.
    ChangedByOtherAction,
    /// It did not change with every action.
    Missed,
    /// It went another way than expected, or not always the same.
    WrongDirection,
    /// A state did not come back to the same two values.
    Inconsistent,
    /// Too few idle intervals, or intervals of the other action, show that these leave it alone.
    Uncontrolled,
    /// Something that changes every few samples would look the same. Act at uneven times.
    Periodic,
    /// The team of a base changed.
    Unstable,
    /// The bases of a group differ.
    GroupMixed,
    /// Two groups have the same value.
    GroupsEqual,
    /// It passed, but so did another.
    Ambiguous,
}

use PropertyRejection as Why;

/// What the candidates of one semantic came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PropertyOutcome {
    Winner {
        candidate_index: usize,
    },
    /// These all fit, and some of them may be unlabelled.
    Ambiguous {
        candidate_indexes: Vec<usize>,
    },
    NoWinner,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropertyClass {
    pub semantic: PropertySemantic,
    #[serde(flatten)]
    pub outcome: PropertyOutcome,
}

/// A value that differed from that of the sample before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropertyChange {
    pub sample: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    pub direction: Direction,
}

/// What was found of one candidate, and where it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropertyFinding {
    pub candidate_index: usize,
    pub candidate: PropertyCandidate,
    /// The base as it was asked for.
    pub base: AddressRef,
    /// Where the value was, if the base has an address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Its changes in the whole tape, also those that no longer count.
    pub changes: Vec<PropertyChange>,
    /// The semantics whose rule it passed.
    pub fits: Vec<PropertySemantic>,
    /// Only a winner has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection: Option<PropertyRejection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropertyReport {
    pub tape_id: String,
    /// The first sample that counts.
    pub from_sample: usize,
    /// The label of that sample, if it made those before it worthless.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalidated_by: Option<String>,
    /// One for each semantic that a candidate claims.
    pub classes: Vec<PropertyClass>,
    /// Every candidate in order.
    pub findings: Vec<PropertyFinding>,
}

/// Judges every candidate of `request` by `tape`. Only a tape that is not whole, or a request
/// that does not fit it, is an error.
pub fn classify_properties(tape: &Tape, request: &PropertyRequest) -> WbResult<PropertyReport> {
    let memory = tape.memory()?;
    check_request(tape, request)?;
    let judge = Judge::new(tape, memory, request);
    let results: Vec<Result<(), PropertyRejection>> = request
        .candidates
        .iter()
        .map(|candidate| judge.judge(candidate, candidate.semantic))
        .collect();
    let fits: Vec<Vec<PropertySemantic>> = request
        .candidates
        .iter()
        .zip(&results)
        .map(|(candidate, result)| match candidate.semantic {
            Unlabelled => [LocalPlayer, CameraOwned, Team, State]
                .into_iter()
                .filter(|semantic| judge.judge(candidate, *semantic).is_ok())
                .collect(),
            semantic => result.iter().map(|()| semantic).collect(),
        })
        .collect();

    let claimed: BTreeSet<_> = request.candidates.iter().map(|c| c.semantic).collect();
    let classes: Vec<PropertyClass> = claimed
        .into_iter()
        .filter(|semantic| *semantic != Unlabelled)
        .map(|semantic| {
            let passed: Vec<usize> = (0..fits.len())
                .filter(|index| fits[*index].contains(&semantic))
                .collect();
            let outcome = match passed[..] {
                [index] if request.candidates[index].semantic == semantic => {
                    PropertyOutcome::Winner {
                        candidate_index: index,
                    }
                }
                [] | [_] => PropertyOutcome::NoWinner,
                _ => PropertyOutcome::Ambiguous {
                    candidate_indexes: passed,
                },
            };
            PropertyClass { semantic, outcome }
        })
        .collect();

    let findings = request
        .candidates
        .iter()
        .zip(results)
        .zip(fits)
        .enumerate()
        .map(|(candidate_index, ((candidate, result), fits))| {
            let won = classes
                .iter()
                .any(|class| class.outcome == PropertyOutcome::Winner { candidate_index });
            PropertyFinding {
                candidate_index,
                candidate: candidate.clone(),
                base: tape.requests[candidate.base_index].clone(),
                address: tape.resolved[candidate.base_index]
                    .as_ref()
                    .ok()
                    .and_then(|base| base.checked_add(candidate.offset as u64))
                    .map(|address| format!("0x{address:x}")),
                changes: judge.changes(candidate),
                fits,
                rejection: result.err().or((!won).then_some(Why::Ambiguous)),
            }
        })
        .collect();
    Ok(PropertyReport {
        tape_id: tape.id()?,
        from_sample: judge.start,
        invalidated_by: judge
            .label(judge.start)
            .filter(|label| INVALIDATING.contains(label))
            .map(String::from),
        classes,
        findings,
    })
}

fn check_request(tape: &Tape, request: &PropertyRequest) -> WbResult<()> {
    let invalid =
        |message: String, fix: &str| Err(TypedFailure::invalid_argument(message, fix.to_string()));
    let (bases, len) = (tape.requests.len(), tape.plan.len());
    let fits = |offset: usize, size: usize| offset.checked_add(size).is_some_and(|end| end <= len);

    let count = request.candidates.len();
    if !(1..=MAX_PROPERTY_CANDIDATES).contains(&count) {
        return invalid(
            format!("{count} candidates are not between 1 and {MAX_PROPERTY_CANDIDATES}"),
            "give fewer candidates, but at least one",
        );
    }
    let mut seen = BTreeSet::new();
    for (index, candidate) in request.candidates.iter().enumerate() {
        let PropertyCandidate {
            base_index,
            offset,
            value_type,
            semantic,
        } = *candidate;
        if base_index >= bases {
            return invalid(
                format!(
                    "candidate {index} has the base index {base_index}, and the tape has {bases} bases"
                ),
                "give the index of a base of the tape, from 0",
            );
        }
        if !fits(offset, value_type.size()) {
            return invalid(
                format!("candidate {index} at the offset {offset} ends after the {len} bytes read"),
                "give an offset within the range, or record a longer one",
            );
        }
        // A team is judged at all bases of the groups, so each of them is the same candidate.
        let base = (semantic != Team).then_some(base_index);
        if !seen.insert((semantic, base, offset, value_type)) {
            return invalid(
                format!("candidate {index} is the same as one before it"),
                "give each candidate once, and a team once for all bases",
            );
        }
    }

    let (mut names, mut grouped) = (BTreeSet::new(), BTreeSet::new());
    for group in &request.groups {
        if !names.insert(&group.name) {
            return invalid(
                format!("two groups are named `{}`", group.name),
                "give each group its own name",
            );
        }
        for base in &group.bases {
            if *base >= bases || !grouped.insert(*base) {
                return invalid(
                    format!(
                        "the group `{}` has the base {base}, which is not in the tape or already in a group",
                        group.name
                    ),
                    "give each base of the tape to one group at most",
                );
            }
        }
    }

    let mut expected = BTreeSet::new();
    for ActionExpectation { sample, .. } in &request.actions {
        let label = tape.labels.samples.get(*sample).and_then(Option::as_deref);
        // The first sample has none before it to differ from.
        if *sample == 0
            || ![Some(MOVEMENT), Some(CAMERA_ROTATION)].contains(&label)
            || !expected.insert(*sample)
        {
            return invalid(
                format!(
                    "the action at sample {sample} is given twice, or is no `{MOVEMENT}` or `{CAMERA_ROTATION}` after another sample"
                ),
                "give one direction for a sample with one of these labels",
            );
        }
    }
    if let Some(action) = request.state_action.as_deref()
        && (action == IDLE || INVALIDATING.contains(&action))
    {
        return invalid(
            format!("`{action}` is no action that turns a state on"),
            "give the label of the samples in which the state is on",
        );
    }
    if let Some(offset) = request.identity_offset
        && !fits(offset, IDENTITY_BYTES)
    {
        return invalid(
            format!("the identity at the offset {offset} ends after the {len} bytes read"),
            "give an offset with 8 bytes in the range",
        );
    }
    Ok(())
}

struct Judge<'a> {
    tape: &'a Tape,
    /// By sample, then by base, then by byte. What could not be read is `None`.
    memory: Vec<Vec<Vec<Option<u8>>>>,
    request: &'a PropertyRequest,
    /// The first sample that counts.
    start: usize,
}

impl<'a> Judge<'a> {
    fn new(
        tape: &'a Tape,
        memory: Vec<Vec<Vec<Option<u8>>>>,
        request: &'a PropertyRequest,
    ) -> Self {
        let mut judge = Self {
            tape,
            memory,
            request,
            start: 0,
        };
        judge.start = (0..judge.memory.len())
            .rev()
            .find(|sample| {
                judge
                    .label(*sample)
                    .is_some_and(|label| INVALIDATING.contains(&label))
            })
            .unwrap_or(0);
        judge
    }

    fn label(&self, sample: usize) -> Option<&'a str> {
        self.tape.labels.samples.get(sample)?.as_deref()
    }

    /// The samples that count.
    fn window(&self) -> Range<usize> {
        self.start..self.memory.len()
    }

    /// The last samples of the intervals of `action` that count after the sample `from`.
    fn intervals(&self, action: &str, from: usize) -> Vec<usize> {
        (from + 1..self.memory.len())
            .filter(|sample| self.label(*sample) == Some(action))
            .collect()
    }

    /// The value of a candidate at `base`, which for a team is not only its own.
    fn read(
        &self,
        candidate: &PropertyCandidate,
        base: usize,
        sample: usize,
    ) -> Result<f64, PropertyRejection> {
        let (at, kind) = (candidate.offset, candidate.value_type);
        let bits =
            value(&self.memory[sample][base][at..at + kind.size()]).ok_or(Why::Unreadable)?;
        let taken = &self.tape.samples[sample];
        if taken.split || taken.took_us > MAX_SAMPLE_US {
            return Err(Why::Torn);
        }
        kind.number(bits).ok_or(Why::Invalid)
    }

    /// How the value differs from that of the sample before, if both are known.
    fn delta(&self, candidate: &PropertyCandidate, sample: usize) -> Option<Ordering> {
        let read = |sample| self.read(candidate, candidate.base_index, sample).ok();
        read(sample)?.partial_cmp(&read(sample - 1)?)
    }

    fn changes(&self, candidate: &PropertyCandidate) -> Vec<PropertyChange> {
        (1..self.memory.len())
            .filter_map(|sample| {
                Some(PropertyChange {
                    sample,
                    action: self.label(sample).map(String::from),
                    direction: direction(self.delta(candidate, sample)?)?,
                })
            })
            .collect()
    }

    fn judge(
        &self,
        candidate: &PropertyCandidate,
        semantic: PropertySemantic,
    ) -> Result<(), PropertyRejection> {
        match semantic {
            LocalPlayer => self.judge_action(candidate, MOVEMENT, CAMERA_ROTATION),
            CameraOwned => self.judge_action(candidate, CAMERA_ROTATION, MOVEMENT),
            Team => self.judge_team(candidate),
            State => self.judge_state(candidate),
            Unlabelled => Err(Why::Unlabelled),
        }
    }

    /// Whether `base` has been the same object in all samples that count.
    fn check_identity(&self, base: usize) -> Result<(), PropertyRejection> {
        let Some(at) = self.request.identity_offset else {
            return Ok(());
        };
        let read = |sample: usize| {
            value(&self.memory[sample][base][at..at + IDENTITY_BYTES]).ok_or(Why::Unreadable)
        };
        let first = read(self.start)?;
        for sample in self.window() {
            if read(sample)? != first {
                return Err(Why::AddressReused);
            }
        }
        Ok(())
    }

    /// Whether `count(from)`, the number of tests after the sample `from`, is enough.
    fn check_count(&self, count: impl Fn(usize) -> usize) -> Result<(), PropertyRejection> {
        match count(self.start) {
            MIN_REPEATS.. => Ok(()),
            _ if count(0) >= MIN_REPEATS => Err(Why::Invalidated),
            0 => Err(Why::Untested),
            _ => Err(Why::Insufficient),
        }
    }

    /// Why a value that never changed lost.
    fn unchanged(&self, candidate: &PropertyCandidate, action: &str) -> PropertyRejection {
        let changed = |sample: &usize| {
            self.delta(candidate, *sample)
                .is_some_and(|delta| delta != Ordering::Equal)
        };
        let before = self.intervals(action, 0);
        if before
            .iter()
            .take_while(|sample| **sample < self.start)
            .any(changed)
        {
            Why::PooledStale
        } else {
            Why::Static
        }
    }

    /// A value that changes with `action` and with neither `other` nor nothing.
    fn judge_action(
        &self,
        candidate: &PropertyCandidate,
        action: &str,
        other: &str,
    ) -> Result<(), PropertyRejection> {
        self.check_count(|from| self.intervals(action, from).len())?;
        self.check_identity(candidate.base_index)?;
        let deltas = |action: &str| -> Result<Vec<(usize, Ordering)>, PropertyRejection> {
            self.intervals(action, self.start)
                .into_iter()
                .map(|sample| {
                    let read = |sample| self.read(candidate, candidate.base_index, sample);
                    let (before, after) = (read(sample - 1)?, read(sample)?);
                    Ok((sample, after.partial_cmp(&before).ok_or(Why::Invalid)?))
                })
                .collect()
        };
        let (acted, idle, others) = (deltas(action)?, deltas(IDLE)?, deltas(other)?);
        let still = |deltas: &[(usize, Ordering)]| deltas.iter().all(|(_, d)| d.is_eq());
        if !still(&idle) {
            return Err(Why::ChangedWhileIdle);
        }
        if !still(&others) {
            return Err(Why::ChangedByOtherAction);
        }
        if still(&acted) {
            return Err(self.unchanged(candidate, action));
        }
        if acted.iter().any(|(_, delta)| delta.is_eq()) {
            return Err(Why::Missed);
        }
        let mut free = None;
        for (sample, delta) in &acted {
            let found = direction(*delta);
            let expected = self.request.actions.iter().find(|e| e.sample == *sample);
            let wanted = match expected {
                Some(expected) => Some(expected.direction),
                None => *free.get_or_insert(found),
            };
            if found != wanted {
                return Err(Why::WrongDirection);
            }
        }
        if idle.len() < MIN_REPEATS || others.len() < MIN_REPEATS {
            return Err(Why::Uncontrolled);
        }

        // A timer goes one way, so a value that went both ways is none.
        let seen: Vec<(usize, Ordering)> = (self.start + 1..self.memory.len())
            .filter_map(|sample| Some((sample, self.delta(candidate, sample)?)))
            .collect();
        let one_way = [Ordering::Less, Ordering::Greater]
            .iter()
            .any(|way| seen.iter().all(|(_, delta)| delta != way));
        let hits: Vec<(usize, bool)> = seen.iter().map(|(s, d)| (*s, d.is_ne())).collect();
        if one_way && periodic(&hits) {
            return Err(Why::Periodic);
        }
        Ok(())
    }

    /// A value that is the same whenever the state is on, and another whenever it is not.
    fn judge_state(&self, candidate: &PropertyCandidate) -> Result<(), PropertyRejection> {
        let action = self
            .request
            .state_action
            .as_deref()
            .ok_or(Why::NoExpectation)?;
        // Samples that follow each other with the state on have only turned it on once.
        self.check_count(|from| {
            self.intervals(action, from)
                .into_iter()
                .filter(|sample| self.label(sample - 1) != Some(action))
                .count()
        })?;
        self.check_identity(candidate.base_index)?;
        let (mut on, mut idle, mut others) = (Vec::new(), Vec::new(), Vec::new());
        for sample in self.window() {
            let values = match self.label(sample) {
                Some(label) if label == action => &mut on,
                Some(IDLE) => &mut idle,
                Some(label) if !INVALIDATING.contains(&label) => &mut others,
                _ => continue,
            };
            values.push(self.read(candidate, candidate.base_index, sample)?);
        }
        let (first, all) = (on[0], |values: &[f64], value: f64| {
            values.iter().all(|v| *v == value)
        });
        if [&on, &idle, &others].iter().all(|v| all(v, first)) {
            return Err(self.unchanged(candidate, action));
        }
        if idle.len() < MIN_REPEATS {
            return Err(Why::Uncontrolled);
        }
        if !all(&on, first) || !all(&idle, idle[0]) {
            return Err(Why::Inconsistent);
        }
        if !all(&others, idle[0]) {
            return Err(Why::ChangedByOtherAction);
        }
        let hits: Vec<(usize, bool)> = self
            .window()
            .filter_map(|sample| {
                let value = self.read(candidate, candidate.base_index, sample).ok()?;
                Some((sample, value == first))
            })
            .collect();
        if periodic(&hits) {
            return Err(Why::Periodic);
        }
        Ok(())
    }

    /// A value that only depends on the group of its base.
    fn judge_team(&self, candidate: &PropertyCandidate) -> Result<(), PropertyRejection> {
        let groups = &self.request.groups;
        let grouped = groups
            .iter()
            .any(|group| group.bases.contains(&candidate.base_index));
        if groups.len() < 2 || !grouped {
            return Err(Why::NoExpectation);
        }
        if groups.iter().any(|group| group.bases.len() < MIN_REPEATS) {
            return Err(Why::Insufficient);
        }
        self.check_count(|from| self.memory.len() - from)?;
        let mut addresses = BTreeSet::new();
        for base in groups.iter().flat_map(|group| &group.bases) {
            let address = self.tape.resolved[*base]
                .as_ref()
                .map_err(|_| Why::Unreadable)?;
            if !addresses.insert(*address) {
                return Err(Why::SharedAddress);
            }
            self.check_identity(*base)?;
        }
        // By group, then by base.
        let mut values: Vec<Vec<f64>> = Vec::with_capacity(groups.len());
        for group in groups {
            let mut members = Vec::with_capacity(group.bases.len());
            for base in &group.bases {
                let first = self.read(candidate, *base, self.start)?;
                for sample in self.window() {
                    if self.read(candidate, *base, sample)? != first {
                        return Err(Why::Unstable);
                    }
                }
                members.push(first);
            }
            values.push(members);
        }
        if values
            .iter()
            .any(|group| group.iter().any(|v| *v != group[0]))
        {
            return Err(Why::GroupMixed);
        }
        for (index, group) in values.iter().enumerate() {
            if values[..index].iter().any(|other| other[0] == group[0]) {
                return Err(Why::GroupsEqual);
            }
        }
        Ok(())
    }
}

fn direction(delta: Ordering) -> Option<Direction> {
    match delta {
        Ordering::Less => Some(Direction::Decrease),
        Ordering::Equal => None,
        Ordering::Greater => Some(Direction::Increase),
    }
}

/// Whether the hits are just those that come every so many samples. Each of `seen` is a sample
/// and whether it is a hit.
fn periodic(seen: &[(usize, bool)]) -> bool {
    let Some((first, _)) = seen.iter().find(|(_, hit)| *hit) else {
        return false;
    };
    let last = seen.last().map_or(0, |(sample, _)| *sample);
    (2..=last).any(|period| {
        seen.iter()
            .all(|(sample, hit)| *hit == (sample % period == first % period))
    })
}
