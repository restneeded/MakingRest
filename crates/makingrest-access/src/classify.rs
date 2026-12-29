//! Says what is wrong with the frames of a scene, from their values alone.

use crate::evaluate::{SceneFrame, Visibility, decode_matrix};
use crate::scene::ProjectionStatus;
use serde::Serialize;

/// What is wrong with the frames of a scene. The names are stable codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SceneFailure {
    /// Nothing below was found.
    NoFailure,
    /// The entity list is empty in every frame.
    EmptyTargets,
    /// The camera of a frame has a value that is not finite, or gives every position a `w` of 0.
    WrongCamera,
    /// Every frame has the same camera and entities, and at least one entity could be read.
    StaleTransform,
    /// The list keeps an entity that failed the same way in at least 2 frames and was never read
    /// whole. One without its visibility was not.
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
            Self::StaleTransform => "StaleTransform",
            Self::PooledEntity => "PooledEntity",
            Self::Tearing => "Tearing",
            Self::NoProjectedTargets => "NoProjectedTargets",
        }
    }
}

/// The first failure that `frames` show, in the order of [`SceneFailure`]. The frames must be of
/// one check, in the order they were read. One frame cannot show a stale transform, a pooled
/// entity, or tearing.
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

fn has_pooled_entity(frames: &[SceneFrame]) -> bool {
    // Each entity is in a frame once, so its errors are of different frames.
    let mut failed = std::collections::HashMap::new();
    for error in frames.iter().flat_map(|frame| &frame.errors) {
        let ways: &mut Vec<(bool, &str)> = failed.entry(error.entity).or_default();
        // Without its visibility an entity is in the scene, and without a position it is not.
        ways.push((error.role == "visibility", &error.error.code));
    }
    for found in frames.iter().flat_map(|frame| &frame.entities) {
        if found.visibility != Visibility::Unknown {
            failed.remove(&found.entity);
        }
    }
    failed
        .values()
        .any(|ways| ways.len() > 1 && ways.iter().all(|way| *way == ways[0]))
}
