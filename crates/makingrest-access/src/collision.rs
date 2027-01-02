//! Collision bodies of any engine as plain values, and their geometry in the world.
//! Nothing here reads a target: an engine adapter, or a JSON fixture, supplies a
//! [`CollisionRecording`]. The result is geometry with its provenance, never a scene or a fact.
//!
//! What scene queries hit and what the solver simulates can differ, and so can the frames of the
//! game and the physics thread. Each [`CollisionFrame`] is one purpose on one thread, and nothing
//! is taken from another frame: frame numbers of two threads are never compared. A body on a bone
//! is placed only with accepted bones of the same capture, entity, model, instance, thread, and
//! frame. Every other body keeps the reason.
//!
//! Transforms map a point `p` to `translation + rotation * (scale * p)`.

use crate::scene::Vector3;
use makingrest_wbcore::ids::hex;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

pub const COLLISION_SCHEMA: u32 = 1;
/// The most bytes of a JSON recording.
pub const MAX_COLLISION_BYTES: usize = 8 * 1024 * 1024;
/// The most bodies of one frame.
pub const MAX_COLLISION_BODIES: usize = 4096;
/// The most bone snapshots of one frame.
pub const MAX_SKELETONS: usize = 1024;
/// The most bones of one snapshot.
pub const MAX_BONES: usize = 1024;
/// The most disabled pairs of one frame.
pub const MAX_DISABLED_PAIRS: usize = 65_536;
/// The most transforms between a bone and a body.
pub const MAX_ATTACHMENT_LINKS: usize = 8;
pub const MAX_CONVEX_VERTICES: usize = 256;
/// The most bytes of a capture ID or a model.
pub const MAX_COLLISION_TEXT: usize = 512;

/// The largest coordinate or size. With the scale limits, no composition can overflow.
const MAX_COORDINATE: f64 = 1e12;
const SCALES: std::ops::RangeInclusive<f64> = 1e-6..=1e6;
/// How far from 1 the length of a stored rotation can be.
const UNIT_TOLERANCE: f64 = 1e-3;

/// A rotation as a unit quaternion.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rotation {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

/// A child to parent transform. The scale is uniform: an adapter cannot give another one here,
/// because engines do not agree on what it does to a round shape.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollisionTransform {
    pub translation: Vector3,
    pub rotation: Rotation,
    pub scale: f64,
}

/// What the bodies of a frame are used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionPurpose {
    /// Ray casts, sweeps, and overlaps.
    Query,
    /// Contacts of the solver.
    Physics,
}

/// The thread whose counter numbers a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameThread {
    Game,
    Physics,
}

/// When and for which frame something was read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameRead {
    pub capture_id: String,
    pub thread: FrameThread,
    /// The frame counter of the thread before the read.
    pub frame_before: u64,
    /// The same counter after it. The read is torn if it changed.
    pub frame_after: u64,
    /// On a clock that all reads share, in microseconds.
    pub captured_at_us: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionSpace {
    World,
    /// The space of the solver, which can have its own origin and unit.
    Solver,
    /// Relative to the root of the model.
    Model,
    /// Relative to the parent bone.
    ParentBone,
}

/// The space that the bodies and the bones of a frame must be in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum FrameSpace {
    World,
    /// The origin can move, so it has a read of its own.
    Solver {
        to_world: CollisionTransform,
        read: FrameRead,
    },
}

/// Whose body or skeleton it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollisionOwner {
    pub entity: u64,
    /// The identity of the model asset.
    pub model: String,
    /// The identity of this use of the model, which a respawn or a replacement changes.
    pub instance: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoneAcceptance {
    Accepted,
    /// Nothing checked yet that it is a coordinated snapshot.
    Unchecked,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollisionBone {
    pub index: u32,
    /// From the bone to the space of the snapshot, with all its ancestors applied.
    pub transform: CollisionTransform,
}

/// The bones of one entity, all from one read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoneSnapshot {
    pub owner: CollisionOwner,
    pub read: FrameRead,
    pub acceptance: BoneAcceptance,
    pub space: CollisionSpace,
    pub bones: Vec<CollisionBone>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShapeAxis {
    X,
    Y,
    Z,
}

/// A shape around the origin of its own space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum CollisionShape {
    Sphere {
        radius: f64,
    },
    Capsule {
        axis: ShapeAxis,
        radius: f64,
        /// From the center to the center of a cap, so without the radius.
        half_segment: f64,
    },
    Box {
        half_extents: Vector3,
    },
    /// The hull of these points, which are not all in one plane.
    Convex {
        vertices: Vec<Vector3>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum BodyAttachment {
    /// The solver gives the pose of the body.
    Free {
        space: CollisionSpace,
        pose: CollisionTransform,
    },
    /// The body follows a bone. Any number of bodies can follow the same one.
    Bone {
        bone: u32,
        /// From the bone outwards, such as a socket and then what turns in it. The last one is
        /// the body. With none, the body is at the bone.
        links: Vec<CollisionTransform>,
    },
}

/// Filter bits as the engine has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollisionFilter {
    /// What the body is.
    pub category: u64,
    /// What it collides with.
    pub mask: u64,
}

/// How the masks of two bodies decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaskRule {
    /// Each must have the category of the other in its mask.
    Both,
    /// One is enough.
    Either,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollisionBody {
    pub id: u64,
    /// A body of the level has none. One on a bone must have one.
    pub owner: Option<CollisionOwner>,
    /// The read of all that is in here.
    pub read: FrameRead,
    pub enabled: bool,
    pub attachment: BodyAttachment,
    /// From the shape to the body.
    pub shape_offset: CollisionTransform,
    pub shape: CollisionShape,
    pub filter: CollisionFilter,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollisionFrame {
    pub purpose: CollisionPurpose,
    pub read: FrameRead,
    pub space: FrameSpace,
    /// At most one of each entity.
    pub skeletons: Vec<BoneSnapshot>,
    pub bodies: Vec<CollisionBody>,
    pub mask_rule: MaskRule,
    /// Bodies that never collide with each other, whatever their filters are.
    pub disabled_pairs: Vec<[u64; 2]>,
}

/// At most one frame of each purpose and thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollisionRecording {
    pub schema: u32,
    pub frames: Vec<CollisionFrame>,
}

/// Reads a JSON recording. Unknown fields, and anything over the limits, are errors.
pub fn parse_collision_recording(bytes: &[u8]) -> WbResult<CollisionRecording> {
    ensure(bytes.len() <= MAX_COLLISION_BYTES, || {
        format!(
            "the collision recording has {} bytes, over {MAX_COLLISION_BYTES}",
            bytes.len()
        )
    })?;
    let recording: CollisionRecording = serde_json::from_slice(bytes)
        .map_err(|error| invalid(format!("the collision recording cannot be read: {error}")))?;
    recording.check()?;
    Ok(recording)
}

fn invalid(what: String) -> TypedFailure {
    TypedFailure::invalid_argument(
        what,
        "give a collision recording that fits the schema and limits",
    )
}

fn ensure(holds: bool, what: impl FnOnce() -> String) -> WbResult<()> {
    if holds { Ok(()) } else { Err(invalid(what())) }
}

fn is_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= MAX_COLLISION_TEXT
}

fn is_size(value: f64) -> bool {
    value > 0.0 && value <= MAX_COORDINATE
}

fn add(a: Vector3, b: Vector3) -> Vector3 {
    Vector3 {
        x: a.x + b.x,
        y: a.y + b.y,
        z: a.z + b.z,
    }
}

fn scaled(v: Vector3, by: f64) -> Vector3 {
    Vector3 {
        x: v.x * by,
        y: v.y * by,
        z: v.z * by,
    }
}

fn cross(a: Vector3, b: Vector3) -> Vector3 {
    Vector3 {
        x: a.y * b.z - a.z * b.y,
        y: a.z * b.x - a.x * b.z,
        z: a.x * b.y - a.y * b.x,
    }
}

fn dot(a: Vector3, b: Vector3) -> f64 {
    a.x * b.x + a.y * b.y + a.z * b.z
}

fn is_position(v: Vector3) -> bool {
    [v.x, v.y, v.z]
        .iter()
        .all(|part| part.abs() <= MAX_COORDINATE)
}

/// Whether the points are not all in one plane, for their size.
fn has_volume(points: &[Vector3]) -> bool {
    let Some(&first) = points.first() else {
        return false;
    };
    let edges: Vec<_> = points
        .iter()
        .map(|p| add(*p, scaled(first, -1.0)))
        .collect();
    let longest = |vectors: &mut dyn Iterator<Item = Vector3>| {
        vectors
            .max_by(|a, b| dot(*a, *a).total_cmp(&dot(*b, *b)))
            .unwrap_or(first)
    };
    let edge = longest(&mut edges.iter().copied());
    let normal = longest(&mut edges.iter().map(|other| cross(edge, *other)));
    let size = dot(edge, edge).sqrt();
    edges
        .iter()
        .any(|other| dot(normal, *other).abs() > 1e-9 * size * size * size)
}

impl Rotation {
    fn length(&self) -> f64 {
        (self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w).sqrt()
    }

    fn normalized(&self) -> Self {
        let length = self.length();
        Self {
            x: self.x / length,
            y: self.y / length,
            z: self.z / length,
            w: self.w / length,
        }
    }

    /// The rotation that does `inner` first.
    fn after(&self, inner: &Self) -> Self {
        let (a, b) = (self, inner);
        Self {
            x: a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
            y: a.w * b.y - a.x * b.z + a.y * b.w + a.z * b.x,
            z: a.w * b.z + a.x * b.y - a.y * b.x + a.z * b.w,
            w: a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z,
        }
        .normalized()
    }

    fn rotate(&self, v: Vector3) -> Vector3 {
        let axis = Vector3 {
            x: self.x,
            y: self.y,
            z: self.z,
        };
        let turn = scaled(cross(axis, v), 2.0);
        add(add(v, scaled(turn, self.w)), cross(axis, turn))
    }
}

impl CollisionTransform {
    pub const IDENTITY: Self = Self {
        translation: Vector3 {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
        rotation: Rotation {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        },
        scale: 1.0,
    };

    /// The transform that does `child` first. Both rotations must be units.
    pub fn compose(&self, child: &Self) -> Self {
        Self {
            translation: self.apply(child.translation),
            rotation: self.rotation.after(&child.rotation),
            scale: self.scale * child.scale,
        }
    }

    pub fn apply(&self, point: Vector3) -> Vector3 {
        add(
            self.translation,
            self.rotation.rotate(scaled(point, self.scale)),
        )
    }

    /// Without the rounding of a stored rotation.
    fn normalized(&self) -> Self {
        Self {
            rotation: self.rotation.normalized(),
            ..*self
        }
    }

    fn is_valid(&self) -> bool {
        is_position(self.translation)
            && (self.rotation.length() - 1.0).abs() <= UNIT_TOLERANCE
            && SCALES.contains(&self.scale)
    }
}

impl CollisionShape {
    fn is_valid(&self) -> bool {
        match self {
            Self::Sphere { radius } => is_size(*radius),
            Self::Capsule {
                radius,
                half_segment,
                ..
            } => is_size(*radius) && (*half_segment == 0.0 || is_size(*half_segment)),
            Self::Box { half_extents: half } => [half.x, half.y, half.z].into_iter().all(is_size),
            Self::Convex { vertices } => {
                (4..=MAX_CONVEX_VERTICES).contains(&vertices.len())
                    && vertices.iter().all(|vertex| is_position(*vertex))
                    && has_volume(vertices)
            }
        }
    }

    fn placed(&self, at: &CollisionTransform) -> PlacedShape {
        match self {
            Self::Sphere { radius } => PlacedShape::Sphere {
                center: at.translation,
                radius: radius * at.scale,
            },
            Self::Capsule {
                axis,
                radius,
                half_segment,
            } => {
                let end = |half: f64| {
                    let mut point = CollisionTransform::IDENTITY.translation;
                    match axis {
                        ShapeAxis::X => point.x = half,
                        ShapeAxis::Y => point.y = half,
                        ShapeAxis::Z => point.z = half,
                    }
                    at.apply(point)
                };
                PlacedShape::Capsule {
                    start: end(-half_segment),
                    end: end(*half_segment),
                    radius: radius * at.scale,
                }
            }
            Self::Box { half_extents } => PlacedShape::Box {
                center: at.translation,
                rotation: at.rotation,
                half_extents: scaled(*half_extents, at.scale),
            },
            Self::Convex { vertices } => PlacedShape::Convex {
                vertices: vertices.iter().map(|vertex| at.apply(*vertex)).collect(),
            },
        }
    }
}

impl FrameSpace {
    fn tag(&self) -> CollisionSpace {
        match self {
            Self::World => CollisionSpace::World,
            Self::Solver { .. } => CollisionSpace::Solver,
        }
    }
}

impl CollisionRecording {
    fn check(&self) -> WbResult<()> {
        ensure(self.schema == COLLISION_SCHEMA, || {
            format!("collision schema {} is not {COLLISION_SCHEMA}", self.schema)
        })?;
        ensure(!self.frames.is_empty(), || {
            "the collision recording has no frames".into()
        })?;
        let mut seen = HashSet::new();
        for frame in &self.frames {
            ensure(seen.insert((frame.purpose, frame.read.thread)), || {
                format!(
                    "two {:?} frames are of the {:?} thread",
                    frame.purpose, frame.read.thread
                )
            })?;
            frame.check()?;
        }
        Ok(())
    }
}

impl CollisionFrame {
    /// A SHA-256 over the whole frame, in the order that it has.
    pub fn content_id(&self) -> WbResult<String> {
        let bytes = serde_json::to_vec(self)
            .map_err(|error| invalid(format!("the collision frame cannot be written: {error}")))?;
        Ok(hex(&Sha256::digest(&bytes)))
    }

    fn check(&self) -> WbResult<()> {
        let origin = match &self.space {
            FrameSpace::World => true,
            FrameSpace::Solver { to_world, read } => to_world.is_valid() && is_id(&read.capture_id),
        };
        ensure(origin && is_id(&self.read.capture_id), || {
            "a collision frame has an invalid capture ID or solver origin".into()
        })?;
        for (what, count, most) in [
            ("bodies", self.bodies.len(), MAX_COLLISION_BODIES),
            ("bone snapshots", self.skeletons.len(), MAX_SKELETONS),
            (
                "disabled pairs",
                self.disabled_pairs.len(),
                MAX_DISABLED_PAIRS,
            ),
        ] {
            ensure(count <= most, || format!("{count} {what} are over {most}"))?;
        }

        let mut entities = HashSet::new();
        for skeleton in &self.skeletons {
            let entity = skeleton.owner.entity;
            ensure(entities.insert(entity), || {
                format!("the entity {entity:#x} has two bone snapshots in a frame")
            })?;
            let mut indices = HashSet::new();
            let fits = is_id(&skeleton.owner.model)
                && is_id(&skeleton.read.capture_id)
                && skeleton.bones.len() <= MAX_BONES
                && skeleton
                    .bones
                    .iter()
                    .all(|bone| bone.transform.is_valid() && indices.insert(bone.index));
            ensure(fits, || {
                format!(
                    "the bones of the entity {entity:#x} have an invalid ID or transform, are \
                     there twice, or are over {MAX_BONES}"
                )
            })?;
        }

        let mut ids = HashSet::new();
        for body in &self.bodies {
            ensure(ids.insert(body.id), || {
                format!("the body {:#x} is there twice", body.id)
            })?;
            let attachment = match &body.attachment {
                BodyAttachment::Free { pose, .. } => pose.is_valid(),
                BodyAttachment::Bone { links, .. } => {
                    body.owner.is_some()
                        && links.len() <= MAX_ATTACHMENT_LINKS
                        && links.iter().all(CollisionTransform::is_valid)
                }
            };
            let fits = attachment
                && is_id(&body.read.capture_id)
                && body.owner.as_ref().is_none_or(|owner| is_id(&owner.model))
                && body.shape_offset.is_valid();
            ensure(fits, || {
                format!(
                    "the body {:#x} has an invalid ID, transform, or attachment",
                    body.id
                )
            })?;
            ensure(body.shape.is_valid(), || {
                format!("the body {:#x} has an invalid shape", body.id)
            })?;
        }

        let mut pairs = HashSet::new();
        for &[a, b] in &self.disabled_pairs {
            ensure(
                a != b
                    && ids.contains(&a)
                    && ids.contains(&b)
                    && pairs.insert((a.min(b), a.max(b))),
                || {
                    format!(
                        "the disabled pair {a:#x} and {b:#x} is there twice, or is not of two \
                         bodies of its frame"
                    )
                },
            )?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReduceOptions {
    /// The time of the reduction, on the clock of the recording.
    pub now_us: u64,
    /// The oldest that a frame can be.
    pub max_age_us: u64,
    /// The longest between the read of a frame and that of anything in it.
    pub max_skew_us: u64,
}

impl ReduceOptions {
    /// Defaults for a reduction at `now_us`.
    pub fn at(now_us: u64) -> Self {
        Self {
            now_us,
            max_age_us: 100_000,
            max_skew_us: 8_000,
        }
    }
}

/// What a body was rejected for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectedPart {
    /// The whole frame, so every body of it.
    Frame,
    /// The origin of the solver, so every body of the frame too.
    Origin,
    Body,
    Bones,
}

/// The first that applies is given, in about this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionRejectionReason {
    /// The frame has no bones of the entity. Those of another frame are not used.
    Missing,
    NotAccepted,
    WrongCapture,
    /// It was read for a frame of the other thread.
    CrossThread,
    /// The frame changed during the read.
    Torn,
    /// It is of an earlier frame, or the frame itself is too old.
    Stale,
    /// It is of a later frame than the one it is in.
    Ahead,
    /// It has the right frame number, but was read too far from it in time.
    Skewed,
    WrongSpace,
    /// The entity has another model now.
    ModelReplaced,
    /// It has the same model, but another instance of it.
    InstanceReplaced,
    /// The bones do not have the one that the body is on.
    BoneMissing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CollisionRejection {
    pub part: RejectedPart,
    pub reason: CollisionRejectionReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RejectedBody {
    pub id: u64,
    pub owner: Option<CollisionOwner>,
    pub rejection: CollisionRejection,
}

/// A shape in the world.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacedShape {
    Sphere {
        center: Vector3,
        radius: f64,
    },
    Capsule {
        /// The center of the cap at the negative end of the axis.
        start: Vector3,
        end: Vector3,
        radius: f64,
    },
    Box {
        center: Vector3,
        rotation: Rotation,
        half_extents: Vector3,
    },
    Convex {
        vertices: Vec<Vector3>,
    },
}

/// Where the pose of a body is from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PoseSource {
    Solver,
    Bone {
        bone: u32,
        /// The read of the bones.
        read: FrameRead,
        skeleton: CollisionOwner,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BodyProvenance {
    pub purpose: CollisionPurpose,
    /// The read of the body. Its thread and frame are those of the frame.
    pub read: FrameRead,
    pub pose: PoseSource,
    /// The space that the pose was in before it was put in the world.
    pub space: CollisionSpace,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TransformedBody {
    pub id: u64,
    pub owner: Option<CollisionOwner>,
    pub enabled: bool,
    pub filter: CollisionFilter,
    /// From the shape to the world.
    pub to_world: CollisionTransform,
    pub shape: PlacedShape,
    pub provenance: BodyProvenance,
}

/// Whether two bodies can collide. The first that applies is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PairState {
    /// One of them is off.
    BodyDisabled,
    PairDisabled,
    /// Their filters keep them apart.
    Filtered,
    Allowed,
}

/// One frame of the recording. The bodies are in the order that they have there.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReducedFrame {
    pub purpose: CollisionPurpose,
    pub read: FrameRead,
    /// The SHA-256 of the [`CollisionFrame`] that this is from.
    pub content_id: String,
    pub bodies: Vec<TransformedBody>,
    pub rejected: Vec<RejectedBody>,
    pub mask_rule: MaskRule,
    /// All of the frame, with those of rejected bodies.
    pub disabled_pairs: Vec<[u64; 2]>,
}

impl ReducedFrame {
    /// `None` if the two are one body, or if one was rejected or is not in this frame.
    pub fn pair(&self, a: u64, b: u64) -> Option<PairState> {
        let find = |id| self.bodies.iter().find(|body| body.id == id);
        let (first, second) = (find(a)?, find(b)?);
        if a == b {
            return None;
        }
        let takes = |from: &TransformedBody, other: &TransformedBody| {
            from.filter.mask & other.filter.category != 0
        };
        let (ab, ba) = (takes(first, second), takes(second, first));
        let passes = match self.mask_rule {
            MaskRule::Both => ab && ba,
            MaskRule::Either => ab || ba,
        };
        Some(if !(first.enabled && second.enabled) {
            PairState::BodyDisabled
        } else if self.disabled_pairs.contains(&[a, b]) || self.disabled_pairs.contains(&[b, a]) {
            PairState::PairDisabled
        } else if !passes {
            PairState::Filtered
        } else {
            PairState::Allowed
        })
    }
}

/// Places each body of each frame in the world, or says why not. An invalid recording, or a frame
/// later than `now_us`, is an error.
pub fn reduce_collision(
    recording: &CollisionRecording,
    options: &ReduceOptions,
) -> WbResult<Vec<ReducedFrame>> {
    recording.check()?;
    recording
        .frames
        .iter()
        .map(|frame| {
            ensure(frame.read.captured_at_us <= options.now_us, || {
                "a collision frame is later than `now_us`, so the clocks differ".into()
            })?;
            reduce_frame(frame, options)
        })
        .collect()
}

fn reduce_frame(frame: &CollisionFrame, options: &ReduceOptions) -> WbResult<ReducedFrame> {
    let origin = frame_origin(frame, options);
    let skeletons: HashMap<_, _> = frame
        .skeletons
        .iter()
        .map(|skeleton| (skeleton.owner.entity, skeleton))
        .collect();
    let (mut bodies, mut rejected) = (Vec::new(), Vec::new());
    for body in &frame.bodies {
        let placed = origin
            .and_then(|origin| place_body(frame, body, &skeletons, &origin, options.max_skew_us));
        match placed {
            Ok(body) => bodies.push(body),
            Err(rejection) => rejected.push(RejectedBody {
                id: body.id,
                owner: body.owner.clone(),
                rejection,
            }),
        }
    }
    Ok(ReducedFrame {
        purpose: frame.purpose,
        read: frame.read.clone(),
        content_id: frame.content_id()?,
        bodies,
        rejected,
        mask_rule: frame.mask_rule,
        disabled_pairs: frame.disabled_pairs.clone(),
    })
}

fn reject(part: RejectedPart, reason: CollisionRejectionReason) -> CollisionRejection {
    CollisionRejection { part, reason }
}

/// The transform from the space of the frame to the world.
fn frame_origin(
    frame: &CollisionFrame,
    options: &ReduceOptions,
) -> Result<CollisionTransform, CollisionRejection> {
    use CollisionRejectionReason::{Stale, Torn};
    let read = &frame.read;
    if read.frame_before != read.frame_after {
        return Err(reject(RejectedPart::Frame, Torn));
    }
    if options.now_us.saturating_sub(read.captured_at_us) > options.max_age_us {
        return Err(reject(RejectedPart::Frame, Stale));
    }
    match &frame.space {
        FrameSpace::World => Ok(CollisionTransform::IDENTITY),
        FrameSpace::Solver {
            to_world,
            read: origin,
        } => {
            check_read(origin, read, options.max_skew_us)
                .map_err(|reason| reject(RejectedPart::Origin, reason))?;
            Ok(to_world.normalized())
        }
    }
}

/// Whether `read` is of the frame that `frame` is of. That one is not torn.
fn check_read(
    read: &FrameRead,
    frame: &FrameRead,
    max_skew_us: u64,
) -> Result<(), CollisionRejectionReason> {
    use CollisionRejectionReason as Why;
    if read.capture_id != frame.capture_id {
        Err(Why::WrongCapture)
    } else if read.thread != frame.thread {
        Err(Why::CrossThread)
    } else if read.frame_before != read.frame_after {
        Err(Why::Torn)
    } else if read.frame_before < frame.frame_before {
        Err(Why::Stale)
    } else if read.frame_before > frame.frame_before {
        Err(Why::Ahead)
    } else if read.captured_at_us.abs_diff(frame.captured_at_us) > max_skew_us {
        Err(Why::Skewed)
    } else {
        Ok(())
    }
}

fn place_body(
    frame: &CollisionFrame,
    body: &CollisionBody,
    skeletons: &HashMap<u64, &BoneSnapshot>,
    origin: &CollisionTransform,
    max_skew_us: u64,
) -> Result<TransformedBody, CollisionRejection> {
    use CollisionRejectionReason as Why;
    let on_body = |reason| reject(RejectedPart::Body, reason);
    let on_bones = |reason| reject(RejectedPart::Bones, reason);
    check_read(&body.read, &frame.read, max_skew_us).map_err(on_body)?;
    let space = frame.space.tag();
    let (pose, source) = match &body.attachment {
        BodyAttachment::Free { space: of, pose } => {
            if *of != space {
                return Err(on_body(Why::WrongSpace));
            }
            (pose.normalized(), PoseSource::Solver)
        }
        BodyAttachment::Bone { bone, links } => {
            let (owner, skeleton) = body
                .owner
                .as_ref()
                .and_then(|owner| Some((owner, *skeletons.get(&owner.entity)?)))
                .ok_or(on_bones(Why::Missing))?;
            if skeleton.acceptance != BoneAcceptance::Accepted {
                return Err(on_bones(Why::NotAccepted));
            }
            check_read(&skeleton.read, &frame.read, max_skew_us).map_err(on_bones)?;
            if skeleton.space != space {
                return Err(on_bones(Why::WrongSpace));
            }
            if skeleton.owner.model != owner.model {
                return Err(on_bones(Why::ModelReplaced));
            }
            if skeleton.owner.instance != owner.instance {
                return Err(on_bones(Why::InstanceReplaced));
            }
            let found = skeleton
                .bones
                .iter()
                .find(|found| found.index == *bone)
                .ok_or(on_bones(Why::BoneMissing))?;
            let pose = links
                .iter()
                .fold(found.transform.normalized(), |pose, link| {
                    pose.compose(&link.normalized())
                });
            let source = PoseSource::Bone {
                bone: *bone,
                read: skeleton.read.clone(),
                skeleton: skeleton.owner.clone(),
            };
            (pose, source)
        }
    };
    let to_world = origin
        .compose(&pose)
        .compose(&body.shape_offset.normalized());
    Ok(TransformedBody {
        id: body.id,
        owner: body.owner.clone(),
        enabled: body.enabled,
        filter: body.filter,
        to_world,
        shape: body.shape.placed(&to_world),
        provenance: BodyProvenance {
            purpose: frame.purpose,
            read: body.read.clone(),
            pose: source,
            space,
        },
    })
}
