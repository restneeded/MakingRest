//! Says what is wrong with the frames of a scene, from their values alone.

use crate::evaluate::{SceneFrame, decode_matrix};
use crate::scene::ProjectionStatus;
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};

/// What is wrong with the frames of a scene. The names are stable codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SceneFailure {
    /// Nothing below was found.
    NoFailure,
    /// The entity list is empty in every frame.
    EmptyTargets,
    /// The camera of a frame has a value that is not finite, or gives every position a `w` of 0.
    WrongCamera,
    /// The visibility generation of an entity did not change for its `max_age_ms` or longer.
    StaleVisibility,
    /// Every frame has the same camera and entities, and at least one entity could be read.
    StaleTransform,
    /// The list keeps an entity that has the same errors in at least 2 frames and was never read
    /// without them. One without its visibility, a bone, or the visibility of a bone has an
    /// error too.
    PooledEntity,
    /// The entities that could not be read whole, or the reasons, differ between frames.
    Tearing,
    /// There are entities, but none has a position on the screen in any frame.
    NoProjectedTargets,
}

impl SceneFailure {
    pub fn code(self) -> &'static str {
        match self {
            Self::NoFailure => "NoFailure",
            Self::EmptyTargets => "EmptyTargets",
            Self::WrongCamera => "WrongCamera",
            Self::StaleVisibility => "StaleVisibility",
            Self::StaleTransform => "StaleTransform",
            Self::PooledEntity => "PooledEntity",
            Self::Tearing => "Tearing",
            Self::NoProjectedTargets => "NoProjectedTargets",
        }
    }
}

/// The first failure that `frames` show, in the order of [`SceneFailure`]. The frames must be of
/// one check, in the order they were read. One frame cannot show a stale visibility, a stale
/// transform, a pooled entity, or tearing.
pub fn classify_scene(frames: &[SceneFrame]) -> SceneFailure {
    if frames
        .iter()
        .all(|frame| frame.entities.is_empty() && frame.errors.is_empty())
    {
        return SceneFailure::EmptyTargets;
    }
    if !frames.iter().all(has_usable_camera) {
        return SceneFailure::WrongCamera;
    }
    if let [first, rest @ ..] = frames
        && !rest.is_empty()
    {
        if has_stale_visibility(frames) {
            return SceneFailure::StaleVisibility;
        }
        if !first.entities.is_empty() && rest.iter().all(|frame| frame.same_scene(first)) {
            return SceneFailure::StaleTransform;
        }
        if has_pooled_entity(frames) {
            return SceneFailure::PooledEntity;
        }
        // Errors that are the same in every frame are of pooled entities, so these change.
        if frames.iter().any(|frame| !frame.errors.is_empty()) {
            return SceneFailure::Tearing;
        }
    }
    let shown = frames
        .iter()
        .flat_map(|frame| &frame.entities)
        .any(|found| {
            found.world_status == ProjectionStatus::OnScreen
                || found.head_status == Some(ProjectionStatus::OnScreen)
        });
    if shown {
        SceneFailure::NoFailure
    } else {
        SceneFailure::NoProjectedTargets
    }
}

/// Whether the camera can put any position in front of it.
fn has_usable_camera(frame: &SceneFrame) -> bool {
    decode_matrix(&frame.camera).is_ok_and(|matrix| {
        matrix.0.iter().all(|value| value.is_finite())
            && matrix.0[12..].iter().any(|value| *value != 0.0)
    })
}

/// Whether the generation of an entity stays the same for its maximum age. A frame without the
/// entity or its generation shows no change, so the age goes on from the last one that was read.
fn has_stale_visibility(frames: &[SceneFrame]) -> bool {
    // The last generation of each entity, and when it was first read.
    let mut since: HashMap<u64, (&[u8], u64)> = HashMap::new();
    for frame in frames {
        for found in &frame.entities {
            let Some(generation) = &found.visibility_generation else {
                continue;
            };
            let now = (generation.raw.bytes.as_slice(), frame.timestamp_ms);
            let first = since.entry(found.entity).or_insert(now);
            if first.0 != now.0 {
                *first = now;
            } else if now.1.saturating_sub(first.1) >= generation.max_age_ms {
                return true;
            }
        }
    }
    false
}

/// What could not be read of an entity in one frame: the role, its bone, and the code.
type Failures<'a> = BTreeSet<(&'a str, Option<u32>, &'a str)>;

/// Whether an entity has the same failures in every frame that lists it, and in at least 2.
fn has_pooled_entity(frames: &[SceneFrame]) -> bool {
    let mut listed: HashMap<u64, Vec<Failures>> = HashMap::new();
    for frame in frames {
        // An entity that is read whole has no failures, which is not the same as any.
        let mut found: HashMap<u64, Failures> = frame
            .entities
            .iter()
            .map(|found| (found.entity, Failures::new()))
            .collect();
        for error in &frame.errors {
            let failure = (error.role, error.bone, error.error.code.as_str());
            found.entry(error.entity).or_default().insert(failure);
        }
        for (entity, failures) in found {
            listed.entry(entity).or_default().push(failures);
        }
    }
    listed.values().any(|frames| {
        frames.len() > 1
            && !frames[0].is_empty()
            && frames.iter().all(|failures| *failures == frames[0])
    })
}
