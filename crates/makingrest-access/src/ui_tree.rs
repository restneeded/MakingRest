//! UI trees of any engine as plain values, and the join of their labels to entities on the screen.
//! Nothing here reads a target: an engine adapter, or a JSON fixture, supplies a [`UiRecording`].
//!
//! All positions are pixels of the snapshot's viewport, from the top left with `y` down. Text and
//! geometry each name the capture that they were read in, so old text is never used with new
//! bounds. A label gets an owner only if its text is the name of an entity, and the two stayed
//! together on the screen over several samples. Every other label keeps the reason.

use crate::scene::{ProjectionStatus, ScreenPoint};
use makingrest_wbcore::ids::hex;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

pub const UI_SCHEMA: u32 = 1;
/// The most bytes of a JSON recording.
pub const MAX_UI_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_UI_FRAMES: usize = 32;
/// The most nodes of one snapshot.
pub const MAX_UI_NODES: usize = 4096;
/// The most ancestors of a node.
pub const MAX_UI_DEPTH: usize = 64;
/// The most entities of one frame.
pub const MAX_UI_ENTITIES: usize = 1024;
/// The most bytes of a text, a name, a class, or a capture ID.
pub const MAX_UI_TEXT: usize = 512;
pub const MAX_HIT_POINTS: usize = 32;

/// The left and top edges are inside, and the right and bottom ones are not.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl ScreenRect {
    pub fn contains(&self, point: ScreenPoint) -> bool {
        (self.left..self.right).contains(&point.x) && (self.top..self.bottom).contains(&point.y)
    }

    pub fn center(&self) -> ScreenPoint {
        ScreenPoint {
            x: self.left.midpoint(self.right),
            y: self.top.midpoint(self.bottom),
        }
    }

    /// The common part. It can have no area.
    fn clipped_to(&self, other: &Self) -> Self {
        let (left, top) = (self.left.max(other.left), self.top.max(other.top));
        Self {
            left,
            top,
            right: self.right.min(other.right).max(left),
            bottom: self.bottom.min(other.bottom).max(top),
        }
    }

    fn has_area(&self) -> bool {
        self.left < self.right && self.top < self.bottom
    }

    fn is_valid(&self) -> bool {
        [self.left, self.top, self.right, self.bottom]
            .iter()
            .all(|edge| edge.is_finite())
            && self.left <= self.right
            && self.top <= self.bottom
    }
}

/// Where a node takes the pointer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HitShape {
    /// Nowhere: the pointer goes to what is below.
    None,
    /// In the bounds of the node.
    Bounds,
    Rect(ScreenRect),
    /// At least 3 corners in order. The last joins the first.
    Polygon(Vec<ScreenPoint>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiFocus {
    None,
    /// It covers the nodes painted below it, where it is.
    Focused,
    /// Only it and its descendants can be used, wherever the others are.
    Modal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiText {
    pub value: String,
    /// The capture that the text was read in.
    pub capture_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiGeometry {
    pub bounds: ScreenRect,
    pub hit: HitShape,
    /// The capture that the bounds and the hit shape were read in.
    pub capture_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiTreeNode {
    /// The address of the widget. An engine can use it again for another label.
    pub address: u64,
    /// The address of the parent, which must be in the snapshot. A root has none.
    pub parent: Option<u64>,
    pub class: String,
    pub name: String,
    /// What the node itself paints, not what its descendants do.
    pub text: Option<UiText>,
    pub geometry: UiGeometry,
    /// Its own flag. A node with a hidden ancestor is hidden too.
    pub visible: bool,
    /// Whether its descendants show only inside its bounds.
    pub clips_children: bool,
    pub focus: UiFocus,
    /// The place in the order of painting, over the whole tree. Higher is on top.
    pub paint_order: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiSnapshot {
    /// The name that the adapter gave this capture. No other frame of a recording has it.
    pub capture_id: String,
    /// On a clock that does not go back, in microseconds.
    pub captured_at_us: u64,
    pub width: u32,
    pub height: u32,
    pub nodes: Vec<UiTreeNode>,
}

/// Where an entity is on the screen of the UI snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntityOnScreen {
    pub entity: u64,
    pub name: Option<String>,
    pub status: ProjectionStatus,
    /// Needed if it is on the screen, and allowed if it is off it. Otherwise there is none.
    pub position: Option<ScreenPoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntitySnapshot {
    /// The UI capture that these were read for.
    pub ui_capture_id: String,
    /// On the clock of the UI snapshot.
    pub captured_at_us: u64,
    pub entities: Vec<EntityOnScreen>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiFrame {
    pub ui: UiSnapshot,
    pub entities: EntitySnapshot,
}

/// Frames from old to new. The last is the current one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiRecording {
    pub schema: u32,
    pub frames: Vec<UiFrame>,
}

/// Reads a JSON recording. Unknown fields, and anything over the limits, are errors.
pub fn parse_ui_recording(bytes: &[u8]) -> WbResult<UiRecording> {
    if bytes.len() > MAX_UI_BYTES {
        return Err(invalid(format!(
            "the UI recording has {} bytes, over {MAX_UI_BYTES}",
            bytes.len()
        )));
    }
    let recording: UiRecording = serde_json::from_slice(bytes)
        .map_err(|error| invalid(format!("the UI recording cannot be read: {error}")))?;
    recording.check()?;
    Ok(recording)
}

fn invalid(what: String) -> TypedFailure {
    TypedFailure::invalid_argument(what, "give a UI recording that fits the schema and limits")
}

fn ensure(holds: bool, what: impl FnOnce() -> String) -> WbResult<()> {
    if holds { Ok(()) } else { Err(invalid(what())) }
}

fn is_id(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= MAX_UI_TEXT
}

fn is_finite(point: ScreenPoint) -> bool {
    point.x.is_finite() && point.y.is_finite()
}

impl UiRecording {
    fn check(&self) -> WbResult<()> {
        ensure(self.schema == UI_SCHEMA, || {
            format!("UI schema {} is not {UI_SCHEMA}", self.schema)
        })?;
        let count = self.frames.len();
        ensure((1..=MAX_UI_FRAMES).contains(&count), || {
            format!("{count} UI frames are not between 1 and {MAX_UI_FRAMES}")
        })?;
        let mut ids = HashSet::new();
        for (index, frame) in self.frames.iter().enumerate() {
            frame.ui.check()?;
            frame.entities.check()?;
            ensure(ids.insert(&frame.ui.capture_id), || {
                format!("the capture `{}` is there twice", frame.ui.capture_id)
            })?;
            ensure(
                index == 0 || self.frames[index - 1].ui.captured_at_us < frame.ui.captured_at_us,
                || format!("UI frame {index} is not later than the one before"),
            )?;
        }
        Ok(())
    }
}

impl UiSnapshot {
    /// A SHA-256 over the whole snapshot that does not depend on the order of its nodes.
    pub fn content_id(&self) -> WbResult<String> {
        let mut sorted = self.clone();
        sorted.nodes.sort_by_key(|node| node.address);
        let bytes = serde_json::to_vec(&sorted)
            .map_err(|error| invalid(format!("the UI snapshot cannot be written: {error}")))?;
        Ok(hex(&Sha256::digest(&bytes)))
    }

    fn check(&self) -> WbResult<()> {
        ensure(is_id(&self.capture_id), || {
            "a UI capture ID is empty or too long".into()
        })?;
        ensure(self.width > 0 && self.height > 0, || {
            format!("the UI snapshot `{}` has no size", self.capture_id)
        })?;
        ensure(self.nodes.len() <= MAX_UI_NODES, || {
            format!("{} UI nodes are over {MAX_UI_NODES}", self.nodes.len())
        })?;
        for node in &self.nodes {
            let text = node.text.as_ref();
            let fits = node.address != 0
                && is_id(&node.geometry.capture_id)
                && text.is_none_or(|text| is_id(&text.capture_id))
                && [Some(&node.class), Some(&node.name), text.map(|t| &t.value)]
                    .into_iter()
                    .flatten()
                    .all(|value| value.len() <= MAX_UI_TEXT);
            ensure(fits, || {
                format!(
                    "the UI node {:#x} has no address, or an empty or too long string",
                    node.address
                )
            })?;
            let shape = match &node.geometry.hit {
                HitShape::None | HitShape::Bounds => true,
                HitShape::Rect(rect) => rect.is_valid(),
                HitShape::Polygon(points) => {
                    (3..=MAX_HIT_POINTS).contains(&points.len())
                        && points.iter().all(|point| is_finite(*point))
                }
            };
            ensure(shape && node.geometry.bounds.is_valid(), || {
                format!("the UI node {:#x} has invalid geometry", node.address)
            })?;
        }
        Ok(())
    }
}

impl EntitySnapshot {
    fn check(&self) -> WbResult<()> {
        ensure(is_id(&self.ui_capture_id), || {
            "the UI capture ID of an entity snapshot is empty or too long".into()
        })?;
        ensure(self.entities.len() <= MAX_UI_ENTITIES, || {
            format!(
                "{} entities are over {MAX_UI_ENTITIES}",
                self.entities.len()
            )
        })?;
        let mut seen = HashSet::new();
        for found in &self.entities {
            let position = match found.status {
                ProjectionStatus::OnScreen => found.position.is_some(),
                ProjectionStatus::OffScreen => true,
                _ => found.position.is_none(),
            };
            let fits = position
                && found.position.is_none_or(is_finite)
                && found.name.as_ref().is_none_or(|n| n.len() <= MAX_UI_TEXT);
            ensure(fits, || {
                format!(
                    "the entity {:#x} has a too long name, or a position that does not fit its status",
                    found.entity
                )
            })?;
            ensure(seen.insert(found.entity), || {
                format!("the entity {:#x} is there twice", found.entity)
            })?;
        }
        Ok(())
    }
}

/// Whether a node shows. The first that applies is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeVisibility {
    /// It or an ancestor is not visible.
    Hidden,
    /// Its geometry, or that of an ancestor, is from another capture.
    Torn,
    /// Nothing of its bounds is left inside the viewport and the ancestors that clip it.
    Clipped,
    Visible,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReducedNode {
    pub address: u64,
    /// From the parent to the root.
    pub ancestry: Vec<u64>,
    pub visibility: NodeVisibility,
    /// What is left of its bounds after clipping. It can have no area.
    pub visible_bounds: ScreenRect,
    /// What the ancestors and the viewport clip it to.
    pub clip: ScreenRect,
}

/// A snapshot with what follows from its ancestry. The nodes are in the order of the snapshot.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UiTree {
    pub capture_id: String,
    pub content_id: String,
    pub captured_at_us: u64,
    pub nodes: Vec<ReducedNode>,
}

/// Resolves ancestry, visibility, and clipping. Duplicate addresses, missing parents, and cycles
/// are errors.
pub fn reduce_ui(snapshot: &UiSnapshot) -> WbResult<UiTree> {
    snapshot.check()?;
    let mut index = HashMap::new();
    for (at, node) in snapshot.nodes.iter().enumerate() {
        ensure(index.insert(node.address, at).is_none(), || {
            format!("the UI node {:#x} is there twice", node.address)
        })?;
    }
    let mut nodes = Vec::with_capacity(snapshot.nodes.len());
    for node in &snapshot.nodes {
        let mut ancestors = Vec::new();
        let mut next = node.parent;
        while let Some(address) = next {
            let at = *index.get(&address).ok_or_else(|| {
                invalid(format!(
                    "the parent {address:#x} of a UI node is not in the snapshot"
                ))
            })?;
            ensure(ancestors.len() < MAX_UI_DEPTH, || {
                format!(
                    "the UI node {:#x} is in a cycle, or deeper than {MAX_UI_DEPTH}",
                    node.address
                )
            })?;
            ancestors.push(&snapshot.nodes[at]);
            next = snapshot.nodes[at].parent;
        }
        let viewport = ScreenRect {
            left: 0.0,
            top: 0.0,
            right: snapshot.width as f32,
            bottom: snapshot.height as f32,
        };
        let clip = ancestors
            .iter()
            .filter(|ancestor| ancestor.clips_children)
            .fold(viewport, |clip, ancestor| {
                clip.clipped_to(&ancestor.geometry.bounds)
            });
        let visible_bounds = node.geometry.bounds.clipped_to(&clip);
        let any = |test: &dyn Fn(&UiTreeNode) -> bool| {
            test(node) || ancestors.iter().any(|ancestor| test(ancestor))
        };
        let visibility = if any(&|node| !node.visible) {
            NodeVisibility::Hidden
        } else if any(&|node| node.geometry.capture_id != snapshot.capture_id) {
            NodeVisibility::Torn
        } else if !visible_bounds.has_area() {
            NodeVisibility::Clipped
        } else {
            NodeVisibility::Visible
        };
        nodes.push(ReducedNode {
            address: node.address,
            ancestry: ancestors.iter().map(|ancestor| ancestor.address).collect(),
            visibility,
            visible_bounds,
            clip,
        });
    }
    Ok(UiTree {
        capture_id: snapshot.capture_id.clone(),
        content_id: snapshot.content_id()?,
        captured_at_us: snapshot.captured_at_us,
        nodes,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JoinOptions {
    /// The time of the join, on the clock of the recording.
    pub now_us: u64,
    /// The oldest that the last frame can be.
    pub max_age_us: u64,
    /// The longest between a UI snapshot and its entities.
    pub max_skew_us: u64,
    /// The longest between two frames that still follow each other.
    pub max_gap_us: u64,
    /// How many frames in a row, up to the last, must agree. At least 2.
    pub min_samples: usize,
    /// The farthest that the center of a label can be from its entity.
    pub max_distance_px: f32,
    /// How much nearer the owner must be than any other entity of the same name.
    pub min_margin_px: f32,
    /// How much the offset from the entity to the label can change between samples.
    pub max_drift_px: f32,
}

impl JoinOptions {
    /// Defaults for a recording at 30 Hz or faster, joined at `now_us`.
    pub fn at(now_us: u64) -> Self {
        Self {
            now_us,
            max_age_us: 100_000,
            max_skew_us: 8_000,
            max_gap_us: 100_000,
            min_samples: 3,
            max_distance_px: 120.0,
            min_margin_px: 16.0,
            max_drift_px: 12.0,
        }
    }

    fn check(&self, recording: &UiRecording) -> WbResult<()> {
        ensure((2..=MAX_UI_FRAMES).contains(&self.min_samples), || {
            format!("`min_samples` is not between 2 and {MAX_UI_FRAMES}")
        })?;
        let pixels = [self.max_distance_px, self.min_margin_px, self.max_drift_px];
        ensure(pixels.iter().all(|px| px.is_finite() && *px > 0.0), || {
            "a pixel limit of the join is not above 0".into()
        })?;
        let last = recording.frames.last().map_or(0, |f| f.ui.captured_at_us);
        ensure(last <= self.now_us, || {
            "the last UI frame is later than `now_us`, so the clocks differ".into()
        })
    }
}

/// Why a label has no owner. The first that applies is given, in about this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoOwnerReason {
    /// The last frame is too old.
    StaleSnapshot,
    /// The entities are of another capture, or too far from it in time.
    Uncoordinated,
    Hidden,
    /// Its text is from another capture than the snapshot.
    TornText,
    /// Its geometry, or that of an ancestor, is.
    TornGeometry,
    /// Its center does not show.
    Clipped,
    /// A focused node covers its center, or a modal one is open elsewhere.
    FocusOccluded,
    /// No entity has its text as the name.
    NoNameMatch,
    /// The position of an entity with the name could not be read, so it cannot be ruled out.
    PositionUnavailable,
    /// The nearest entity with the name is not on the screen, or none has a position.
    EntityOffScreen,
    OutOfRange,
    /// Another entity with the name is about as near.
    Ambiguous,
    /// Too few frames in a row have the same label and its entity.
    InsufficientHistory,
    /// Another entity with the name was as near, or nearer, in one of these frames.
    CrossingTracks,
    /// The label did not move with the entity.
    TrackMismatch,
    /// Another label with the text is at the same entity.
    DuplicateText,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LabelOwner {
    Owned {
        entity: u64,
        distance_px: f64,
        /// How many frames in a row agree.
        samples: usize,
    },
    NoOwner {
        reason: NoOwnerReason,
        /// The entities of the last frame with the name, the nearest first.
        candidates: Vec<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LabelJoin {
    pub address: u64,
    pub text: String,
    pub owner: LabelOwner,
}

/// Every node with text in the last frame, in the order of the snapshot.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OwnerJoin {
    pub capture_id: String,
    pub content_id: String,
    pub captured_at_us: u64,
    pub labels: Vec<LabelJoin>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HitRejection {
    /// Its bounds are there, but it lets the pointer through.
    NotHitTestable,
    Hidden,
    /// Its geometry is not of this capture. Nothing below it is picked either.
    Torn,
    Clipped,
    FocusOccluded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RejectedHit {
    pub address: u64,
    pub reason: HitRejection,
}

/// What is at a point of the screen. `labels` are those under the point that belong to the node:
/// itself, its ancestors, and its descendants.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ScreenPick {
    /// The last frame is too old to pick from.
    Stale,
    /// No node takes the pointer there. The topmost rejected one is first.
    NoHit {
        rejected: Vec<RejectedHit>,
    },
    /// Nodes without an order between them are on top.
    AmbiguousNodes {
        nodes: Vec<u64>,
    },
    /// The labels of the node have different owners.
    AmbiguousOwners {
        node: u64,
        entities: Vec<u64>,
    },
    NoOwner {
        node: u64,
        labels: Vec<LabelJoin>,
    },
    Owned {
        node: u64,
        entity: u64,
        labels: Vec<LabelJoin>,
    },
}

/// Joins each label of the last frame to the entity it names and moves with.
pub fn join_owners(recording: &UiRecording, options: &JoinOptions) -> WbResult<OwnerJoin> {
    Ok(Joiner::new(recording, options)?.join())
}

/// Finds the node at `point` in the last frame, and the entity of its label.
pub fn pick_screen(
    recording: &UiRecording,
    options: &JoinOptions,
    point: ScreenPoint,
) -> WbResult<ScreenPick> {
    ensure(is_finite(point), || "the point is not finite".into())?;
    Ok(Joiner::new(recording, options)?.pick(point))
}

fn distance(a: ScreenPoint, b: ScreenPoint) -> f64 {
    (f64::from(a.x) - f64::from(b.x)).hypot(f64::from(a.y) - f64::from(b.y))
}

/// Even-odd, so the part where a polygon overlaps itself is outside.
fn in_polygon(points: &[ScreenPoint], at: ScreenPoint) -> bool {
    let (x, y) = (f64::from(at.x), f64::from(at.y));
    let mut inside = false;
    let mut previous = points[points.len() - 1];
    for &corner in points {
        let (ax, ay) = (f64::from(corner.x), f64::from(corner.y));
        let (bx, by) = (f64::from(previous.x), f64::from(previous.y));
        if (ay > y) != (by > y) && x < (bx - ax) * (y - ay) / (by - ay) + ax {
            inside = !inside;
        }
        previous = corner;
    }
    inside
}

/// A frame with its lookups.
struct Frame<'a> {
    ui: &'a UiSnapshot,
    tree: UiTree,
    index: HashMap<u64, usize>,
    by_name: HashMap<&'a str, Vec<&'a EntityOnScreen>>,
    coordinated: bool,
    /// The nodes that are focused, and the modal ones on top.
    focused: Vec<usize>,
    modal: Vec<usize>,
}

impl<'a> Frame<'a> {
    fn new(frame: &'a UiFrame, max_skew_us: u64) -> WbResult<Self> {
        let (ui, entities) = (&frame.ui, &frame.entities);
        let tree = reduce_ui(ui)?;
        let mut by_name: HashMap<&str, Vec<&EntityOnScreen>> = HashMap::new();
        for found in &entities.entities {
            if let Some(name) = found.name.as_deref() {
                by_name.entry(name.trim()).or_default().push(found);
            }
        }
        // Where a torn node is now is not known, so it still counts.
        let with = |focus: UiFocus| -> Vec<usize> {
            (0..ui.nodes.len())
                .filter(|at| {
                    ui.nodes[*at].focus == focus
                        && matches!(
                            tree.nodes[*at].visibility,
                            NodeVisibility::Visible | NodeVisibility::Torn
                        )
                })
                .collect()
        };
        let mut modal = with(UiFocus::Modal);
        let top = modal.iter().map(|at| ui.nodes[*at].paint_order).max();
        modal.retain(|at| Some(ui.nodes[*at].paint_order) == top);
        Ok(Self {
            index: ui.nodes.iter().map(|n| n.address).zip(0..).collect(),
            by_name,
            coordinated: entities.ui_capture_id == ui.capture_id
                && entities.captured_at_us.abs_diff(ui.captured_at_us) <= max_skew_us,
            focused: with(UiFocus::Focused),
            modal,
            ui,
            tree,
        })
    }

    /// Whether `at` is `other` or one of its descendants.
    fn within(&self, at: usize, other: usize) -> bool {
        at == other
            || self.tree.nodes[at]
                .ancestry
                .contains(&self.tree.nodes[other].address)
    }

    fn occluded(&self, at: usize, point: ScreenPoint) -> bool {
        self.modal.iter().any(|modal| !self.within(at, *modal))
            || self.focused.iter().any(|other| {
                let reduced = &self.tree.nodes[*other];
                !self.within(at, *other)
                    && !self.within(*other, at)
                    && self.ui.nodes[*other].paint_order >= self.ui.nodes[at].paint_order
                    && (reduced.visibility == NodeVisibility::Torn
                        || reduced.visible_bounds.contains(point))
            })
    }

    fn text(&self, at: usize) -> Option<&'a str> {
        let text = self.ui.nodes[at].text.as_ref()?.value.trim();
        (!text.is_empty()).then_some(text)
    }

    /// The center of a label whose text and bounds are of this capture and show.
    fn label_center(&self, at: usize) -> Result<ScreenPoint, NoOwnerReason> {
        let (node, reduced) = (&self.ui.nodes[at], &self.tree.nodes[at]);
        if reduced.visibility == NodeVisibility::Hidden {
            return Err(NoOwnerReason::Hidden);
        }
        if node
            .text
            .as_ref()
            .is_some_and(|text| text.capture_id != self.ui.capture_id)
        {
            return Err(NoOwnerReason::TornText);
        }
        if reduced.visibility == NodeVisibility::Torn {
            return Err(NoOwnerReason::TornGeometry);
        }
        let center = node.geometry.bounds.center();
        if !reduced.visible_bounds.contains(center) {
            return Err(NoOwnerReason::Clipped);
        }
        if self.occluded(at, center) {
            return Err(NoOwnerReason::FocusOccluded);
        }
        Ok(center)
    }

    /// The entities named `text` with a position, the nearest to `center` first.
    fn nearest(
        &self,
        text: &str,
        center: ScreenPoint,
    ) -> Result<Vec<(f64, &'a EntityOnScreen)>, NoOwnerReason> {
        let named = self.by_name.get(text).ok_or(NoOwnerReason::NoNameMatch)?;
        if named.iter().any(|found| {
            matches!(
                found.status,
                ProjectionStatus::ReadFailed | ProjectionStatus::InvalidPosition
            )
        }) {
            return Err(NoOwnerReason::PositionUnavailable);
        }
        let mut near: Vec<_> = named
            .iter()
            .filter_map(|found| Some((distance(center, found.position?), *found)))
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.entity.cmp(&b.1.entity)));
        if near.is_empty() {
            return Err(NoOwnerReason::EntityOffScreen);
        }
        Ok(near)
    }
}

struct Joiner<'a> {
    options: &'a JoinOptions,
    /// From old to new, and never empty.
    frames: Vec<Frame<'a>>,
}

impl<'a> Joiner<'a> {
    fn new(recording: &'a UiRecording, options: &'a JoinOptions) -> WbResult<Self> {
        recording.check()?;
        options.check(recording)?;
        let frames = recording
            .frames
            .iter()
            .map(|frame| Frame::new(frame, options.max_skew_us))
            .collect::<WbResult<_>>()?;
        Ok(Self { options, frames })
    }

    fn last(&self) -> &Frame<'a> {
        &self.frames[self.frames.len() - 1]
    }

    fn is_stale(&self) -> bool {
        self.options.now_us - self.last().ui.captured_at_us > self.options.max_age_us
    }

    fn join(&self) -> OwnerJoin {
        let last = self.last();
        // How many labels are at each entity, with an owner or not.
        let mut claims: HashMap<u64, usize> = HashMap::new();
        let mut labels = Vec::new();
        for at in 0..last.ui.nodes.len() {
            let Some(text) = last.text(at) else {
                continue;
            };
            let mut candidates: Vec<u64> = last
                .by_name
                .get(text)
                .into_iter()
                .flatten()
                .map(|found| found.entity)
                .collect();
            candidates.sort_unstable();
            let owner = self
                .current(at, text)
                .and_then(|(center, near)| {
                    // Those without a position stay at the end.
                    let rank = |entity: &u64| {
                        near.iter()
                            .position(|(_, found)| found.entity == *entity)
                            .unwrap_or(usize::MAX)
                    };
                    candidates.sort_by_key(rank);
                    self.owner(at, text, center, &near, &mut claims)
                })
                .unwrap_or_else(|reason| LabelOwner::NoOwner { reason, candidates });
            labels.push(LabelJoin {
                address: last.ui.nodes[at].address,
                text: text.to_string(),
                owner,
            });
        }
        for label in &mut labels {
            if let LabelOwner::Owned { entity, .. } = label.owner
                && claims[&entity] > 1
            {
                label.owner = LabelOwner::NoOwner {
                    reason: NoOwnerReason::DuplicateText,
                    candidates: vec![entity],
                };
            }
        }
        OwnerJoin {
            capture_id: last.tree.capture_id.clone(),
            content_id: last.tree.content_id.clone(),
            captured_at_us: last.tree.captured_at_us,
            labels,
        }
    }

    /// The center of a label in the last frame, and the entities it could be of.
    #[allow(clippy::type_complexity)]
    fn current(
        &self,
        at: usize,
        text: &str,
    ) -> Result<(ScreenPoint, Vec<(f64, &'a EntityOnScreen)>), NoOwnerReason> {
        let last = self.last();
        if self.is_stale() {
            return Err(NoOwnerReason::StaleSnapshot);
        }
        if !last.coordinated {
            return Err(NoOwnerReason::Uncoordinated);
        }
        let center = last.label_center(at)?;
        Ok((center, last.nearest(text, center)?))
    }

    fn owner(
        &self,
        at: usize,
        text: &str,
        center: ScreenPoint,
        near: &[(f64, &EntityOnScreen)],
        claims: &mut HashMap<u64, usize>,
    ) -> Result<LabelOwner, NoOwnerReason> {
        let options = self.options;
        let (distance_px, best) = near[0];
        if distance_px > f64::from(options.max_distance_px) {
            return Err(NoOwnerReason::OutOfRange);
        }
        *claims.entry(best.entity).or_default() += 1;
        if !self.is_clear(near) {
            return Err(NoOwnerReason::Ambiguous);
        }
        let position = match best.position {
            Some(position) if best.status == ProjectionStatus::OnScreen => position,
            _ => return Err(NoOwnerReason::EntityOffScreen),
        };
        let offset = |label: ScreenPoint, entity: ScreenPoint| ScreenPoint {
            x: label.x - entity.x,
            y: label.y - entity.y,
        };
        let now = offset(center, position);

        let (mut samples, mut crossed, mut drifted) = (1, false, false);
        for pair in self.frames.windows(2).rev() {
            let Some((center, near)) = self.before(&pair[0], &pair[1], at, text) else {
                break;
            };
            let Some(position) = near
                .iter()
                .find(|(_, found)| found.entity == best.entity)
                .and_then(|(_, found)| found.position)
            else {
                break;
            };
            samples += 1;
            crossed |= near[0].1.entity != best.entity || !self.is_clear(&near);
            drifted |= distance(offset(center, position), now) > f64::from(options.max_drift_px);
        }
        if samples < options.min_samples {
            Err(NoOwnerReason::InsufficientHistory)
        } else if crossed {
            Err(NoOwnerReason::CrossingTracks)
        } else if drifted {
            Err(NoOwnerReason::TrackMismatch)
        } else {
            Ok(LabelOwner::Owned {
                entity: best.entity,
                distance_px,
                samples,
            })
        }
    }

    /// Whether the nearest is nearer than the next by the margin.
    fn is_clear(&self, near: &[(f64, &EntityOnScreen)]) -> bool {
        near.get(1)
            .is_none_or(|next| next.0 - near[0].0 >= f64::from(self.options.min_margin_px))
    }

    /// The label `at` of the last frame in `frame`, if that leads up to `next` without a break.
    /// A widget with another text, class, or parent is another label.
    fn before(
        &self,
        frame: &Frame<'a>,
        next: &Frame<'a>,
        at: usize,
        text: &str,
    ) -> Option<(ScreenPoint, Vec<(f64, &'a EntityOnScreen)>)> {
        let node = &self.last().ui.nodes[at];
        let at = *frame.index.get(&node.address)?;
        let old = &frame.ui.nodes[at];
        let follows = frame.coordinated
            && next.ui.captured_at_us - frame.ui.captured_at_us <= self.options.max_gap_us
            && (frame.ui.width, frame.ui.height) == (next.ui.width, next.ui.height)
            && (&old.class, old.parent) == (&node.class, node.parent)
            && frame.text(at) == Some(text);
        if !follows {
            return None;
        }
        let center = frame.label_center(at).ok()?;
        Some((center, frame.nearest(text, center).ok()?))
    }

    fn pick(&self, point: ScreenPoint) -> ScreenPick {
        if self.is_stale() {
            return ScreenPick::Stale;
        }
        let last = self.last();
        let (mut hits, rejected) = self.hits(point);
        // A parent is painted with its children, and the deepest takes the pointer.
        let all = hits.clone();
        hits.retain(|hit| {
            !all.iter()
                .any(|other| other != hit && last.within(*other, *hit))
        });
        let address = |at: &usize| last.ui.nodes[*at].address;
        let hit = match hits[..] {
            [] => return ScreenPick::NoHit { rejected },
            [hit] => hit,
            _ => {
                return ScreenPick::AmbiguousNodes {
                    nodes: hits.iter().map(address).collect(),
                };
            }
        };
        let mut labels = self.join().labels;
        labels.retain(|label| {
            let at = last.index[&label.address];
            at == hit
                || (last.within(at, hit) || last.within(hit, at))
                    && last.tree.nodes[at].visible_bounds.contains(point)
        });
        let mut entities: Vec<u64> = labels
            .iter()
            .filter_map(|label| match label.owner {
                LabelOwner::Owned { entity, .. } => Some(entity),
                LabelOwner::NoOwner { .. } => None,
            })
            .collect();
        entities.sort_unstable();
        entities.dedup();
        let node = address(&hit);
        match entities[..] {
            [] => ScreenPick::NoOwner { node, labels },
            [entity] => ScreenPick::Owned {
                node,
                entity,
                labels,
            },
            _ => ScreenPick::AmbiguousOwners { node, entities },
        }
    }

    /// The topmost nodes that take the pointer at `point`, and those above that do not.
    fn hits(&self, point: ScreenPoint) -> (Vec<usize>, Vec<RejectedHit>) {
        let last = self.last();
        let order = |at: usize| last.ui.nodes[at].paint_order;
        let mut all: Vec<usize> = (0..last.ui.nodes.len()).collect();
        all.sort_by_key(|at| (Reverse(order(*at)), last.ui.nodes[*at].address));
        let (mut hits, mut rejected): (Vec<usize>, _) = (Vec::new(), Vec::new());
        for at in all {
            if hits.first().is_some_and(|top| order(*top) != order(at)) {
                break;
            }
            let (node, reduced) = (&last.ui.nodes[at], &last.tree.nodes[at]);
            let bounds = &node.geometry.bounds;
            let there = match &node.geometry.hit {
                HitShape::None | HitShape::Bounds => bounds.contains(point),
                HitShape::Rect(rect) => rect.contains(point),
                HitShape::Polygon(points) => in_polygon(points, point),
            };
            if !there {
                continue;
            }
            let reason = if reduced.visibility == NodeVisibility::Hidden {
                HitRejection::Hidden
            } else if node.geometry.hit == HitShape::None {
                HitRejection::NotHitTestable
            } else if reduced.visibility == NodeVisibility::Torn {
                HitRejection::Torn
            } else if !reduced.clip.contains(point) {
                HitRejection::Clipped
            } else if last.occluded(at, point) {
                HitRejection::FocusOccluded
            } else {
                hits.push(at);
                continue;
            };
            rejected.push(RejectedHit {
                address: node.address,
                reason,
            });
            if reason == HitRejection::Torn {
                hits.clear();
                break;
            }
        }
        (hits, rejected)
    }
}
