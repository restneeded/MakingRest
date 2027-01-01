//! Reads the bytes of a visual role that is at one address and has a fixed size.

use crate::roots::{MemoryAccess, resolve_address, resolve_pointer_path};
use crate::scene::{self, Matrix4, ProjectionStatus, ScreenPoint, Vector3};
use crate::unity::{
    self, BoneHierarchy, ErrorValue, read_i32, read_plausible_pointer, read_u64, unity_bytes,
    unity_pointer,
};
use makingrest_bindb::visual::{
    BONE_FLAGS, FLAGS, IL2CPP_DICTIONARY, Location, ROBRUN_CAMERA, ROBRUN_ENTITIES,
    ROBRUN_LOCAL_PLAYER, ROBRUN_RIG, ReadyRole, SOURCE2_BONES, SOURCE2_PAGED, UNITY_CAMERA,
    VisualStatus,
};
use makingrest_wbcore::{TypedFailure, WbResult, now_ms};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;

const POINTER_SIZE: usize = 8;
/// The most entries an entity list can be asked for.
const MAX_ENTITIES: usize = 3000;
/// The most bones that are read of one entity.
const MAX_BONES: usize = 128;
/// A bone is three floats, and the next one is right after it.
const BONE_TYPE: &str = "f32[3]";
const BONE_SIZE: usize = 12;
/// Where a Source 2 entity system has the pointer to its pages.
const SOURCE2_PAGES: u64 = 0x10;
/// Where the pointers to the single pages start from there.
const SOURCE2_PAGE_TABLE: u64 = 0x78;
/// The entries of one page, and the bytes from one to the next. An entry starts with the pointer
/// to its entity.
const SOURCE2_PAGE_ENTRIES: usize = 512;
const SOURCE2_ENTRY_SIZE: u64 = 0x78;
/// Unity keeps its managed camera's native object at +0x10, then view and projection at +0x70/+0xb0.
const UNITY_NATIVE: u64 = 0x10;
const UNITY_VIEW: u64 = 0x70;
const UNITY_PROJECTION: u64 = 0xb0;
/// IL2CPP dictionary entries, entry count, entry size and first entry. The entries are a managed
/// array, so the first one is after its header.
const DICTIONARY_ENTRIES: u64 = 0x18;
const DICTIONARY_COUNT: u64 = 0x20;
const DICTIONARY_ENTRY_SIZE: u64 = 0x18;
const DICTIONARY_FIRST: u64 = 0x20;
const ROBRUN_GOM_RVA: u64 = 0x2277bb8;
const ROBRUN_UP: u64 = 0x30;
const ROBRUN_FORWARD: u64 = 0x40;
const ROBRUN_POSITION: u64 = 0x5c;
const ROBRUN_RIGHT: u64 = 0x68;
const ROBRUN_FOV_DEGREES: f64 = 60.0;

/// The bytes a role had when it was read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvaluatedRole {
    pub role: &'static str,
    /// The virtual address the bytes were read from.
    pub address: u64,
    pub ty: String,
    /// As many bytes as `ty` has, undecoded.
    pub bytes: Vec<u8>,
}

/// When a frame was read. The caller must raise `sequence` with every frame of one check, and
/// must not lower `timestamp_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameStamp {
    pub sequence: u64,
    /// Milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
}

/// The camera and the entities of one pass over an entity list.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneFrame {
    /// The place of the frame in its check, from its [`FrameStamp`].
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub camera: EvaluatedRole,
    /// The entities that could be read, in the order of the list.
    pub entities: Vec<SceneEntity>,
    /// One error for each entity that could not. An entity of which only the visibility, bones,
    /// or the visibility of bones could not be read is here and in `entities`, once for each of
    /// them.
    pub errors: Vec<SceneError>,
}

impl SceneFrame {
    /// Whether both frames read the same, whenever that was. The generations of the visibility
    /// are not compared: they can count on while nothing in the scene changes.
    pub fn same_scene(&self, other: &Self) -> bool {
        self.camera == other.camera
            && self.entities.len() == other.entities.len()
            && self
                .entities
                .iter()
                .zip(&other.entities)
                .all(|(found, other)| found.same_entity(other))
            && self.errors == other.errors
    }
}

/// Whether the game says that an entity or a bone can be seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// The flag is not 0, or the recipe has none.
    Visible,
    /// The flag is 0.
    Occluded,
    /// The flag could not be read, and the reason is in the errors of the frame. Or it is of a
    /// bone that the mask of the recipe has no bit for, which is not an error.
    Unknown,
}

/// The value that changes when the game updates the visibility of an entity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VisibilityGeneration {
    pub raw: EvaluatedRole,
    /// The visibility is stale when the bytes have not changed for so long.
    pub max_age_ms: u64,
}

/// One bone of an entity. The screen point is `None` unless the status is `OnScreen`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneBone {
    /// The index of the bone in the array of its entity, as in `bone_links`.
    pub index: u32,
    /// `None` when the status is `ReadFailed`. The reason is in the errors of the frame.
    pub raw: Option<EvaluatedRole>,
    pub screen: Option<ScreenPoint>,
    pub status: ProjectionStatus,
    /// Does not depend on whether the position could be read.
    pub visibility: Visibility,
}

/// The positions, the visibility, and the bones of one entity. A screen point is `None` unless
/// the status of the position is `OnScreen`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneEntity {
    pub entity: u64,
    pub world: EvaluatedRole,
    pub world_screen: Option<ScreenPoint>,
    pub world_status: ProjectionStatus,
    /// `None` when the recipe has no head position.
    pub head: Option<EvaluatedRole>,
    pub head_screen: Option<ScreenPoint>,
    /// `None` when the recipe has no head position.
    pub head_status: Option<ProjectionStatus>,
    pub visibility: Visibility,
    /// Whether the recipe has a visibility. Without one, `visibility` is only the default.
    pub visibility_bound: bool,
    /// `None` when the recipe has no generation, or when it or the visibility could not be read.
    pub visibility_generation: Option<VisibilityGeneration>,
    /// The bones that the links and the hitbox of the recipe name, each one once. Empty when the
    /// recipe has no skeleton, or the entity has none that can be found.
    pub bones: Vec<SceneBone>,
    /// Whether the recipe has a visibility of bones. Without one, that of each bone is only the
    /// default.
    pub bone_visibility_bound: bool,
    /// The pairs of bone indexes to join, from the recipe.
    pub bone_links: Vec<(u32, u32)>,
}

impl SceneEntity {
    /// Whether everything that was read but the generation of the visibility is the same.
    fn same_entity(&self, other: &Self) -> bool {
        // Without `..`, so that a new field cannot be forgotten here.
        let Self {
            entity,
            world,
            world_screen,
            world_status,
            head,
            head_screen,
            head_status,
            visibility,
            visibility_bound: _,
            visibility_generation: _,
            bones,
            bone_visibility_bound: _,
            bone_links,
        } = self;
        *entity == other.entity
            && *world == other.world
            && *world_screen == other.world_screen
            && *world_status == other.world_status
            && *head == other.head
            && *head_screen == other.head_screen
            && *head_status == other.head_status
            && *visibility == other.visibility
            && *bones == other.bones
            && *bone_links == other.bone_links
    }
}

/// Why an entity of the list is not in the scene, or why its visibility, a bone, or the
/// visibility of a bone is unknown.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SceneError {
    pub entity: u64,
    /// The role that could not be read. For `visibility`, `visibility_generation`,
    /// `skeleton_root` and `bone_visibility` the entity is still in the scene.
    pub role: &'static str,
    /// The index of the bone that could not be read. `None` for `skeleton_root` when the array
    /// of the bones could not be found, and for `bone_visibility` when its mask could not be read
    /// or its array could not be found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bone: Option<u32>,
    /// Always `ReadFailed`.
    pub status: ProjectionStatus,
    pub error: TypedFailure,
}

/// One native hierarchy candidate, identified independently of its current hierarchy index.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CandidateJoint {
    pub id: u64,
    pub index: u32,
    pub parent: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub world: Option<[f32; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<ScreenPoint>,
    pub status: ProjectionStatus,
}

/// A coherent candidate sample for visual finishing. Links are explicit, not inferred from parents.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CandidateFrame {
    pub sequence: u64,
    pub timestamp_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<u64>,
    pub hierarchy: u64,
    pub camera: EvaluatedRole,
    pub joints: Vec<CandidateJoint>,
    /// The initial semantic-joint proposal, in `SemanticJoint` order.
    pub proposal: Vec<Option<u64>>,
    pub links: Vec<[u64; 2]>,
}

/// Samples and projects one native candidate subtree using the current camera.
pub fn evaluate_candidates_at(
    root: &dyn MemoryAccess,
    native: u64,
    entity: Option<u64>,
    links: &[[u64; 2]],
    width: u32,
    height: u32,
    stamp: FrameStamp,
    sample_camera: impl FnOnce() -> WbResult<EvaluatedRole>,
) -> WbResult<CandidateFrame> {
    let hierarchy = unity::candidate_hierarchy(root, native).ok_or_else(|| {
        TypedFailure::read_failed(
            native,
            1,
            "the candidate Transform hierarchy is unavailable",
        )
    })?;
    let known = hierarchy
        .joints
        .iter()
        .map(|joint| joint.id)
        .collect::<std::collections::HashSet<_>>();
    if links.iter().flatten().any(|id| !known.contains(id)) || links.iter().any(|[a, b]| a == b) {
        return Err(TypedFailure::invalid_argument(
            "a candidate link refers to an unknown joint or itself",
            "use only distinct joint identifiers from this candidate subtree",
        ));
    }
    let proposal = ROBRUN_JOINT_NAMES
        .iter()
        .map(|name| {
            let mut matches = hierarchy
                .joints
                .iter()
                .filter(|joint| joint.name.as_deref() == Some(*name))
                .map(|joint| joint.id);
            match matches.next() {
                Some(first) if matches.next().is_none() => Some(first),
                _ => None,
            }
        })
        .collect();
    let positions = unity::sample_candidate_joints(root, &hierarchy).ok_or_else(|| {
        TypedFailure::read_failed(
            native,
            1,
            "the candidate Transform hierarchy changed during sampling",
        )
    })?;
    // The camera is deliberately newer than the potentially large hierarchy sample.
    let camera = sample_camera()?;
    let matrix = decode_matrix(&camera)?;
    let joints = hierarchy
        .joints
        .into_iter()
        .zip(positions)
        .map(|(joint, world)| {
            let projected = world.map(|[x, y, z]| {
                scene::project_with_status(
                    &matrix,
                    Vector3 {
                        x: x.into(),
                        y: y.into(),
                        z: z.into(),
                    },
                    width,
                    height,
                )
            });
            let (screen, status) = match projected {
                Some(Ok(screen)) => (Some(screen), ProjectionStatus::OnScreen),
                Some(Err(status)) => (None, status),
                None => (None, ProjectionStatus::ReadFailed),
            };
            CandidateJoint {
                id: joint.id,
                index: joint.index,
                parent: joint.parent,
                name: joint.name,
                world,
                screen,
                status,
            }
        })
        .collect();
    Ok(CandidateFrame {
        sequence: stamp.sequence,
        timestamp_ms: stamp.timestamp_ms,
        entity,
        hierarchy: hierarchy.address,
        camera,
        joints,
        proposal,
        links: links.to_vec(),
    })
}

/// Which native candidate subtree to sample, and the screen to project it to.
#[derive(Debug, Clone, Copy)]
pub struct CandidateRequest<'a> {
    /// The native Transform at the root of the subtree.
    pub native: u64,
    /// Only repeated in the frame.
    pub entity: Option<u64>,
    /// Pairs of joint identifiers from the subtree.
    pub links: &'a [[u64; 2]],
    pub width: u32,
    pub height: u32,
}

/// Resolves the candidate subtree owned by one visible entity.
pub fn candidate_native_at_cached(
    root: &dyn MemoryAccess,
    visual: &VisualStatus,
    entity: u64,
    cache: &mut SceneEvaluationCache,
) -> WbResult<u64> {
    let find = |name| {
        visual
            .roles
            .iter()
            .find(|role| role.role == name && role.location != Location::Absent)
    };
    let view_matrix = find("view_matrix").ok_or_else(|| {
        TypedFailure::invalid_argument("the visual data has no view_matrix", "bind it first")
    })?;
    let entity_list = find("entity_list").ok_or_else(|| {
        TypedFailure::invalid_argument("the visual data has no entity_list", "bind it first")
    })?;
    let Some(battle) = robrun_cached_battle(root, view_matrix, cache)? else {
        return Err(TypedFailure::new(
            "Unsupported",
            "this recipe has no native candidate adapter",
            "pass a native Transform address instead",
        ));
    };
    let joint_names = find("bone_links")
        .and_then(|role| match &role.location {
            Location::Links { joint_names, .. } => Some(joint_names.clone()),
            _ => None,
        })
        .unwrap_or_default();
    if cache.robrun_joint_names != joint_names {
        cache.robrun_rigs.clear();
        cache.robrun_retries.clear();
        cache.robrun_native_rigs = None;
        cache.robrun_joint_names = joint_names;
    }
    evaluate_robrun_rigs(root, entity_list, battle, &[entity], now_ms(), true, cache);
    let rig = cache.robrun_rigs.get(&entity).ok_or_else(|| {
        TypedFailure::read_failed(entity, 1, "the entity has no current candidate hierarchy")
    })?;
    let pointers = read_u64(root, rig.bones.address + 0x30)?;
    read_u64(
        root,
        pointers + rig.bones.first as u64 * POINTER_SIZE as u64,
    )
}

/// Like [`evaluate_candidates_at`], with the camera of a ready recipe. The cache may be shared
/// between the frames of one stream; the hierarchy and the camera are still read for every frame.
pub fn evaluate_candidates_at_cached(
    root: &dyn MemoryAccess,
    visual: &VisualStatus,
    request: CandidateRequest<'_>,
    stamp: FrameStamp,
    cache: &mut SceneEvaluationCache,
) -> WbResult<CandidateFrame> {
    let view_matrix = visual
        .roles
        .iter()
        .find(|role| role.role == "view_matrix" && role.location != Location::Absent)
        .ok_or_else(|| {
            TypedFailure::invalid_argument(
                "the visual data has no view_matrix",
                "store the view_matrix role first",
            )
        })?;
    // Found before the hierarchy is read, so that only the camera itself is read after it.
    let battle = robrun_cached_battle(root, view_matrix, cache)?;
    let CandidateRequest {
        native,
        entity,
        links,
        width,
        height,
    } = request;
    evaluate_candidates_at(
        root,
        native,
        entity,
        links,
        width,
        height,
        stamp,
        || match battle {
            Some(battle) => robrun_camera_at(root, view_matrix, width, height, battle),
            None => matrix_camera(root, view_matrix),
        },
    )
}

/// The camera of any recipe but ROB RUN's, which needs its battle model.
fn matrix_camera(root: &dyn MemoryAccess, view_matrix: &ReadyRole) -> WbResult<EvaluatedRole> {
    match view_matrix.ty.as_deref() {
        Some(UNITY_CAMERA) => unity_camera(root, view_matrix),
        _ => evaluate_role(root, view_matrix),
    }
}

/// ROB RUN's battle model, looked up again at most once a second. `None` for any other camera.
fn robrun_cached_battle(
    root: &dyn MemoryAccess,
    view_matrix: &ReadyRole,
    cache: &mut SceneEvaluationCache,
) -> WbResult<Option<u64>> {
    if view_matrix.ty.as_deref() != Some(ROBRUN_CAMERA) {
        return Ok(None);
    }
    let battle = match cache.robrun_battle {
        Some(battle) => battle,
        None => {
            let battle = robrun_battle_root(root, view_matrix, &[])?;
            cache.robrun_battle = Some(battle);
            battle
        }
    };
    let now = now_ms();
    if now.saturating_sub(cache.robrun_battle_refresh_at) < 1_000 {
        return Ok(Some(battle));
    }
    cache.robrun_battle_refresh_at = now;
    let current = robrun_battle_root(root, view_matrix, &[])?;
    if battle != current {
        cache.robrun_battle = Some(current);
        cache.robrun_local = None;
        cache.robrun_views = None;
        cache.robrun_rigs.clear();
        cache.robrun_retries.clear();
        cache.robrun_native_rigs = None;
        cache.world_addresses.clear();
    }
    Ok(Some(current))
}

/// Reads the camera, the entity list, and the positions, visibility and bones of each entity
/// once, and projects the positions to a `width` by `height` screen. An entity that cannot be
/// read is an entry in `errors`, and so is a visibility, a bone, or the visibility of a bone that
/// cannot. A camera, a list, or a role that cannot be evaluated is an error of the scene. The
/// frame is the first of its check, at the time of the system clock.
pub fn evaluate_scene(
    root: &dyn MemoryAccess,
    visual: &VisualStatus,
    width: u32,
    height: u32,
    maximum: usize,
) -> WbResult<SceneFrame> {
    let stamp = FrameStamp {
        sequence: 0,
        timestamp_ms: now_ms(),
    };
    evaluate_scene_at(root, visual, width, height, maximum, stamp)
}

/// Like [`evaluate_scene`], for one of several frames.
pub fn evaluate_scene_at(
    root: &dyn MemoryAccess,
    visual: &VisualStatus,
    width: u32,
    height: u32,
    maximum: usize,
    stamp: FrameStamp,
) -> WbResult<SceneFrame> {
    evaluate_scene_at_cached(
        root,
        visual,
        width,
        height,
        maximum,
        stamp,
        &mut SceneEvaluationCache::default(),
    )
}

/// Stable entity transform addresses reused by one continuous scene stream. Coordinates, the
/// camera, roster, visibility, and bones are still read afresh for every frame.
#[derive(Default)]
pub struct SceneEvaluationCache {
    world_addresses: HashMap<u64, u64>,
    robrun_battle: Option<u64>,
    robrun_battle_refresh_at: u64,
    robrun_battle_scan_at: u64,
    robrun_character_class: Option<u64>,
    robrun_views: Option<u64>,
    robrun_views_refresh_at: u64,
    robrun_local: Option<u64>,
    robrun_rigs: HashMap<u64, RobRunRig>,
    robrun_retries: HashMap<u64, RobRunRetry>,
    robrun_native_rigs: Option<Vec<BoneHierarchy>>,
    robrun_joint_names: Vec<Option<String>>,
}

#[derive(Debug, Clone)]
struct RobRunRig {
    id: i32,
    view: u64,
    /// The joints are in the order of `ROBRUN_JOINT_NAMES`.
    bones: BoneHierarchy,
}

#[derive(Debug, Clone, Copy)]
struct RobRunRetry {
    next_at: u64,
    delay_ms: u64,
    identity: Option<(i32, Option<u64>)>,
}

struct RobRunPose {
    world: EvaluatedRole,
    head: EvaluatedRole,
    bones: Vec<SceneBone>,
}

/// Like [`evaluate_scene_at`], retaining stable transform pointers between frames of one stream.
pub fn evaluate_scene_at_cached(
    root: &dyn MemoryAccess,
    visual: &VisualStatus,
    width: u32,
    height: u32,
    maximum: usize,
    stamp: FrameStamp,
    cache: &mut SceneEvaluationCache,
) -> WbResult<SceneFrame> {
    if !visual.ready() {
        return Err(TypedFailure::invalid_argument(
            format!(
                "the visual data is {} for {}",
                visual.status, visual.feature
            ),
            "store the roles that are missing or invalid first",
        ));
    }
    let find = |name: &str| {
        visual
            .roles
            .iter()
            .find(|role| role.role == name && role.location != Location::Absent)
    };
    let required = |name: &str| {
        find(name).ok_or_else(|| {
            TypedFailure::invalid_argument(
                format!("the visual data has no {name}"),
                format!("store the {name} role first"),
            )
        })
    };
    let view_matrix = required("view_matrix")?;
    let entity_list = required("entity_list")?;
    let list_stride = required("list_stride")?;
    let world_position = required("world_position")?;
    let head_position = find("head_position");
    let visibility = find("visibility");
    if let Some(role) = visibility {
        check_type(role, FLAGS)?;
    }
    let generation = find("visibility_generation")
        .map(|role| match role.max_age_ms {
            Some(max_age_ms) => Ok((role, max_age_ms)),
            None => Err(TypedFailure::invalid_argument(
                "the role visibility_generation has no max_age_ms",
                "store the role with the max_age_ms after which the visibility is stale",
            )),
        })
        .transpose()?;
    let skeleton = find("skeleton_root")
        .map(|role| Skeleton::new(role, find("bone_links"), find("hitbox_bone")))
        .transpose()?;
    let bone_visibility = find("bone_visibility")
        .map(BoneVisibility::new)
        .transpose()?;
    let joint_names = skeleton
        .as_ref()
        .map(|skeleton| skeleton.joint_names.clone())
        .unwrap_or_default();
    if cache.robrun_joint_names != joint_names {
        cache.robrun_rigs.clear();
        cache.robrun_retries.clear();
        cache.robrun_native_rigs = None;
        cache.robrun_joint_names = joint_names;
    }

    let mut robrun_battle = robrun_cached_battle(root, view_matrix, cache)?;
    let mut robrun_heap_entities = None;
    if let Some(battle) = robrun_battle
        && robrun_dictionary_entities(root, battle, maximum)
            .is_ok_and(|entities| entities.is_empty())
    {
        let now = now_ms();
        if now.saturating_sub(cache.robrun_battle_scan_at) >= 15_000 {
            cache.robrun_battle_scan_at = now;
            cache.robrun_views = None;
            cache.robrun_rigs.clear();
            cache.robrun_retries.clear();
            cache.robrun_native_rigs = None;
            if let Some(live) = robrun_find_live_battle(root, battle) {
                cache.robrun_battle = Some(live);
                cache.robrun_local = None;
                cache.robrun_rigs.clear();
                cache.robrun_retries.clear();
                cache.world_addresses.clear();
                robrun_battle = Some(live);
            } else {
                robrun_heap_entities = robrun_heap_characters(root, cache, maximum);
            }
        }
    }
    // ROB RUN's roster can be large. Sample its camera after the roster positions below, not
    // before every entity read, so a fast turn is projected with the newest possible camera.
    let mut camera = if view_matrix.ty.as_deref() == Some(ROBRUN_CAMERA) {
        None
    } else {
        Some(matrix_camera(root, view_matrix)?)
    };
    let local_player = find("local_player")
        .map(|role| {
            if let (Some(battle), Some(ROBRUN_LOCAL_PLAYER)) = (robrun_battle, role.ty.as_deref()) {
                evaluate_robrun_local(root, role, battle, &mut cache.robrun_local)
            } else {
                evaluate_role(root, role)
            }
        })
        .transpose()?
        .map(|local| {
            let bytes: [u8; 8] = local.bytes.as_slice().try_into().map_err(|_| {
                TypedFailure::invalid_argument(
                    "local_player is not one pointer",
                    "bind local_player as a pointer to the local entity",
                )
            })?;
            Ok::<_, TypedFailure>(u64::from_le_bytes(bytes))
        })
        .transpose()?;
    let listed = if let Some(entities) = robrun_heap_entities {
        entities
    } else if let (Some(battle), Some(ROBRUN_ENTITIES)) = (robrun_battle, entity_list.ty.as_deref())
    {
        let entities = robrun_dictionary_entities(root, battle, maximum)?;
        if let Some(&entity) = entities.first() {
            cache.robrun_character_class = read_u64(root, entity).ok();
        }
        entities
    } else {
        evaluate_entity_list(root, entity_list, list_stride, maximum)?
    };
    let mut batched_world = evaluate_entity_vectors(
        root,
        &listed,
        local_player,
        world_position,
        &mut cache.world_addresses,
    );
    // A recipe with bone links is a replay: its rigs come only from their owners.
    let allow_native_search = skeleton
        .as_ref()
        .is_none_or(|skeleton| skeleton.links.is_empty());
    let mut robrun_poses = if entity_list.ty.as_deref() == Some(ROBRUN_ENTITIES) {
        evaluate_robrun_rigs(
            root,
            entity_list,
            robrun_battle.unwrap(),
            &listed,
            stamp.timestamp_ms,
            allow_native_search,
            cache,
        )
    } else {
        HashMap::new()
    };
    if camera.is_none() {
        camera = Some(robrun_camera_at(
            root,
            view_matrix,
            width,
            height,
            robrun_battle.unwrap(),
        )?);
    }
    let camera = camera.unwrap();
    // Without entities nothing else would reject a camera of the wrong type.
    let matrix = decode_matrix(&camera)?;
    let project = |role: &EvaluatedRole| {
        project_role(&camera, role, width, height).map(|projected| match projected {
            Ok(point) => (Some(point), ProjectionStatus::OnScreen),
            Err(status) => (None, status),
        })
    };
    let mut entities = Vec::new();
    let mut errors = Vec::new();
    for entity in listed {
        if local_player == Some(entity) {
            continue;
        }
        let read = |role: &ReadyRole| {
            evaluate_entity_role(root, entity, role).map_err(|error| (role.role, error))
        };
        let failed = |(role, error): (&'static str, TypedFailure)| {
            // The role is at fault, not the entity, so every other one would fail too.
            if error.code == "Unsupported" {
                return Err(error);
            }
            Ok(SceneError {
                entity,
                role,
                bone: None,
                status: ProjectionStatus::ReadFailed,
                error,
            })
        };
        let positions = batched_world
            .remove(&entity)
            .map(Ok)
            .unwrap_or_else(|| read(world_position))
            .and_then(|world| Ok((world, head_position.map(read).transpose()?)));
        match positions {
            Ok((mut world, mut head)) => {
                // A per-entity fallback may have resolved a transform that changed during play.
                // Refresh its cache entry so later frames return to the fast batched path.
                cache.world_addresses.insert(entity, world.address);
                let rig = robrun_poses.remove(&entity);
                if let Some(pose) = &rig {
                    world = pose.world.clone();
                    head = Some(pose.head.clone());
                }
                let head = head.or_else(|| {
                    (entity_list.ty.as_deref() == Some(ROBRUN_ENTITIES))
                        .then(|| robrun_head(root, entity, &world))
                });
                let (world_screen, world_status) = project(&world)?;
                let projected = head.as_ref().map(project).transpose()?;
                let visibility_bound = visibility.is_some();
                let visibility = match visibility.map(read) {
                    None => Visibility::Visible,
                    Some(Ok(flag)) if flag.bytes.iter().all(|byte| *byte == 0) => {
                        Visibility::Occluded
                    }
                    Some(Ok(_)) => Visibility::Visible,
                    Some(Err(error)) => {
                        errors.push(failed(error)?);
                        Visibility::Unknown
                    }
                };
                // Without the visibility there is nothing that could be stale.
                let visibility_generation = match generation {
                    Some((role, max_age_ms)) if visibility != Visibility::Unknown => {
                        match read(role) {
                            Ok(raw) => Some(VisibilityGeneration { raw, max_age_ms }),
                            Err(error) => {
                                errors.push(failed(error)?);
                                None
                            }
                        }
                    }
                    _ => None,
                };
                let mut bones = rig
                    .as_ref()
                    .map(|pose| pose.bones.clone())
                    .unwrap_or_default();
                if bones.is_empty()
                    && entity_list.ty.as_deref() != Some(ROBRUN_ENTITIES)
                    && let Some(skeleton) = &skeleton
                {
                    let role = skeleton.root.role;
                    let base = match skeleton.base(root, entity) {
                        Ok(base) => base,
                        Err(error) => {
                            errors.push(failed((role, error))?);
                            None
                        }
                    };
                    let flags = match &bone_visibility {
                        Some(found) if base.is_some() && !skeleton.bones.is_empty() => {
                            match found.read(root, entity) {
                                Ok(flags) => flags,
                                Err(error) => {
                                    errors.push(failed((found.role.role, error))?);
                                    BoneFlags::Same(Visibility::Unknown)
                                }
                            }
                        }
                        _ => BoneFlags::Same(Visibility::Visible),
                    };
                    for (base, index) in base
                        .into_iter()
                        .flat_map(|base| skeleton.bones.iter().map(move |index| (base, *index)))
                    {
                        let (raw, projected) = match skeleton.read(root, base, index) {
                            Ok(raw) => {
                                let position = decode_vector(&raw)?;
                                let projected =
                                    scene::project_with_status(&matrix, position, width, height);
                                (Some(raw), projected)
                            }
                            Err(error) => {
                                errors.push(SceneError {
                                    bone: Some(index),
                                    ..failed((role, error))?
                                });
                                (None, Err(ProjectionStatus::ReadFailed))
                            }
                        };
                        let visibility = match flags.of(root, index) {
                            Ok(visibility) => visibility,
                            Err((role, error)) => {
                                errors.push(SceneError {
                                    bone: Some(index),
                                    ..failed((role, error))?
                                });
                                Visibility::Unknown
                            }
                        };
                        bones.push(SceneBone {
                            index,
                            raw,
                            screen: projected.ok(),
                            status: projected.err().unwrap_or(ProjectionStatus::OnScreen),
                            visibility,
                        });
                    }
                }
                for bone in &mut bones {
                    if let Some(raw) = &bone.raw {
                        let projected =
                            scene::project_with_status(&matrix, decode_vector(raw)?, width, height);
                        bone.screen = projected.ok();
                        bone.status = projected.err().unwrap_or(ProjectionStatus::OnScreen);
                    }
                }
                entities.push(SceneEntity {
                    entity,
                    world,
                    world_screen,
                    world_status,
                    head,
                    head_screen: projected.and_then(|(point, _)| point),
                    head_status: projected.map(|(_, status)| status),
                    visibility,
                    visibility_bound,
                    visibility_generation,
                    bones,
                    bone_visibility_bound: bone_visibility.is_some(),
                    bone_links: skeleton
                        .as_ref()
                        .map(|skeleton| skeleton.links.clone())
                        .unwrap_or_default(),
                });
            }
            Err(error) => errors.push(failed(error)?),
        }
    }
    Ok(SceneFrame {
        sequence: stamp.sequence,
        timestamp_ms: stamp.timestamp_ms,
        camera,
        entities,
        errors,
    })
}

/// The bones that a recipe reads of every entity.
struct Skeleton<'a> {
    root: &'a ReadyRole,
    /// The role is a pointer to the array, and not the array itself.
    pointed: bool,
    /// Bytes between the starts of two bone records.
    stride: usize,
    links: Vec<(u32, u32)>,
    joint_names: Vec<Option<String>>,
    /// The distinct bones of the links and the hitbox, in the order they are named.
    bones: Vec<u32>,
}

impl<'a> Skeleton<'a> {
    /// Refuses a root that is not an array, and more than `MAX_BONES` bones.
    fn new(
        root: &'a ReadyRole,
        links: Option<&ReadyRole>,
        hitbox: Option<&ReadyRole>,
    ) -> WbResult<Self> {
        let pointed = is_pointed(root)?;
        let stride = if root.ty.as_deref() == Some(SOURCE2_BONES) {
            32
        } else {
            BONE_SIZE
        };
        let (links, joint_names) = match links.map(|role| &role.location) {
            Some(Location::Links { links, joint_names }) => (links.clone(), joint_names.clone()),
            _ => (Vec::new(), Vec::new()),
        };
        let hitbox = match hitbox.map(|role| &role.location) {
            Some(Location::Bone { bone }) => Some(*bone),
            _ => None,
        };
        let mut bones = Vec::new();
        for bone in links.iter().flat_map(|(a, b)| [*a, *b]).chain(hitbox) {
            if !bones.contains(&bone) {
                bones.push(bone);
            }
        }
        if bones.len() > MAX_BONES {
            return Err(TypedFailure::invalid_argument(
                format!(
                    "the recipe names {} bones, but at most {MAX_BONES} are read of an entity",
                    bones.len()
                ),
                "store bone_links with fewer bones",
            ));
        }
        Ok(Self {
            root,
            pointed,
            stride,
            links,
            joint_names,
            bones,
        })
    }

    /// The address of the first bone of an entity, or `None` if the pointer to it is null.
    fn base(&self, root: &dyn MemoryAccess, entity: u64) -> WbResult<Option<u64>> {
        array_base(root, self.root, self.pointed, entity)
    }

    fn read(&self, root: &dyn MemoryAccess, base: u64, bone: u32) -> WbResult<EvaluatedRole> {
        let address = add_offset(self.root, base, u64::from(bone) * self.stride as u64)?;
        Ok(EvaluatedRole {
            role: self.root.role,
            address,
            ty: BONE_TYPE.into(),
            bytes: root.read_exact(address, BONE_SIZE)?,
        })
    }
}

/// The visibility of bones that a recipe reads of every entity.
struct BoneVisibility<'a> {
    role: &'a ReadyRole,
    /// Whether the array is behind a pointer, or `None` for a mask.
    pointed: Option<bool>,
}

impl<'a> BoneVisibility<'a> {
    /// Refuses a role that is neither a mask nor an array.
    fn new(role: &'a ReadyRole) -> WbResult<Self> {
        check_type(role, BONE_FLAGS)?;
        let pointed = match role.ty.as_deref() {
            Some("ptr") => Some(true),
            Some("inline") => Some(false),
            _ => None,
        };
        Ok(Self { role, pointed })
    }

    /// Reads the mask of an entity, or finds its array. Unlike a skeleton, an array that is not
    /// there is an error: the entity has bones, and nothing says whether they can be seen.
    fn read(&self, root: &dyn MemoryAccess, entity: u64) -> WbResult<BoneFlags<'a>> {
        let Some(pointed) = self.pointed else {
            return evaluate_entity_role(root, entity, self.role)
                .map(|mask| BoneFlags::Mask(mask.bytes));
        };
        match array_base(root, self.role, pointed, entity)? {
            Some(base) => Ok(BoneFlags::Array(self.role, base)),
            None => Err(TypedFailure::new(
                "PointerUnreadable",
                format!("the pointer to the array of {} is null", self.role.role),
                "check the offset of the role, or whether the entity is still in use",
            )),
        }
    }
}

/// The visibility of the bones of one entity.
enum BoneFlags<'a> {
    /// Every bone has the same one.
    Same(Visibility),
    /// The bytes of a little-endian number with a bit for each bone index.
    Mask(Vec<u8>),
    /// The address of the first of the bytes, one for each bone index.
    Array(&'a ReadyRole, u64),
}

impl BoneFlags<'_> {
    /// The visibility of one bone, or the role that could not be read and why.
    fn of(
        &self,
        root: &dyn MemoryAccess,
        bone: u32,
    ) -> Result<Visibility, (&'static str, TypedFailure)> {
        let set = match self {
            Self::Same(visibility) => return Ok(*visibility),
            Self::Mask(bytes) => match bytes.get(bone as usize / 8) {
                Some(byte) => byte & (1 << (bone % 8)) != 0,
                None => return Ok(Visibility::Unknown),
            },
            Self::Array(role, base) => add_offset(role, *base, bone.into())
                .and_then(|address| root.read_exact(address, 1))
                .map_err(|error| (role.role, error))?
                .iter()
                .any(|byte| *byte != 0),
        };
        Ok(if set {
            Visibility::Visible
        } else {
            Visibility::Occluded
        })
    }
}

/// The address of the first item of an array of an entity, or `None` if the pointer to it is
/// null.
fn array_base(
    root: &dyn MemoryAccess,
    role: &ReadyRole,
    pointed: bool,
    entity: u64,
) -> WbResult<Option<u64>> {
    let (first, rest) = entity_place(entity, role)?;
    let address = follow(root, role, first, rest)?;
    let base = if pointed {
        read_u64(root, address)?
    } else {
        address
    };
    Ok((base != 0).then_some(base))
}

/// Whether an array role is a pointer to the array, and not the array itself.
fn is_pointed(role: &ReadyRole) -> WbResult<bool> {
    match role.ty.as_deref() {
        Some("ptr") | Some(SOURCE2_BONES) | Some(ROBRUN_RIG) => Ok(true),
        Some("inline") => Ok(false),
        ty => Err(TypedFailure::unsupported(
            format!(
                "{} cannot have the type {}",
                role.role,
                ty.unwrap_or("none")
            ),
            "use ptr for a pointer to the array, or inline for the array itself",
        )),
    }
}

/// Refuses a role whose type is not one of `types`.
fn check_type(role: &ReadyRole, types: &[&str]) -> WbResult<()> {
    let ty = role.ty.as_deref().unwrap_or("none");
    if types.contains(&ty) {
        return Ok(());
    }
    Err(TypedFailure::unsupported(
        format!("role {} cannot have the type {ty}", role.role),
        format!("use one of {}", types.join(", ")),
    ))
}

fn evaluate_robrun_local(
    root: &dyn MemoryAccess,
    ready: &ReadyRole,
    battle: u64,
    cached: &mut Option<u64>,
) -> WbResult<EvaluatedRole> {
    let entity = match *cached {
        Some(entity) => entity,
        None => {
            let entity = robrun_battle_tail(root, ready, battle, &[0x4a0, 0x88, 0x20])?;
            *cached = Some(entity);
            entity
        }
    };
    Ok(EvaluatedRole {
        role: ready.role,
        address: entity,
        ty: "ptr".into(),
        bytes: entity.to_le_bytes().to_vec(),
    })
}

/// Resolves a role that is an address or a pointer path, and reads exactly the bytes of its
/// type. Any other location or type is refused before the target is read, and so is a read
/// that is larger than the root allows.
pub fn evaluate_role(root: &dyn MemoryAccess, ready: &ReadyRole) -> WbResult<EvaluatedRole> {
    if ready.ty.as_deref() == Some(ROBRUN_LOCAL_PLAYER) {
        let entity = robrun_battle_root(root, ready, &[0x4a0, 0x88, 0x20])?;
        return Ok(EvaluatedRole {
            role: ready.role,
            address: entity,
            ty: "ptr".into(),
            bytes: entity.to_le_bytes().to_vec(),
        });
    }
    let hops = match &ready.location {
        Location::Address { .. } => false,
        Location::PointerPath { path } => !path.offsets.is_empty(),
        _ => {
            return Err(unsupported_location(
                ready,
                "at one address",
                "evaluate only roles located by an address or a pointer path",
            ));
        }
    };
    read_fixed(root, ready, hops, || resolve_global(root, ready))
}

/// Reads exactly the bytes of a role that is at an offset in the entity at `entity_base`, or at
/// the end of a path through its components. Any other location or type is refused before the
/// target is read, and so is a read that is larger than the root allows.
pub fn evaluate_entity_role(
    root: &dyn MemoryAccess,
    entity_base: u64,
    role: &ReadyRole,
) -> WbResult<EvaluatedRole> {
    let (first, rest) = entity_place(entity_base, role)?;
    read_fixed(root, role, !rest.is_empty(), || {
        follow(root, role, first, rest)
    })
}

/// The address of the first field on the way to a role of an entity, and the offsets after it.
/// Nothing is read.
fn entity_place(entity_base: u64, role: &ReadyRole) -> WbResult<(u64, &[u64])> {
    if entity_base == 0 {
        return Err(TypedFailure::invalid_argument(
            "the entity base is null",
            "pass the address of a live entity",
        ));
    }
    let offsets = match &role.location {
        Location::Offset { offset } => std::slice::from_ref(offset),
        Location::ComponentPath { offsets } => offsets.as_slice(),
        _ => {
            return Err(unsupported_location(
                role,
                "at an offset in an entity",
                "evaluate only roles located by an offset or a component path",
            ));
        }
    };
    let Some((first, rest)) = offsets.split_first() else {
        return Err(TypedFailure::invalid_argument(
            format!("the component path of role {} is empty", role.role),
            "give the path at least the offset of the field",
        ));
    };
    Ok((add_offset(role, entity_base, *first)?, rest))
}

/// Resolves a roster's two-hop vectors with two provider batches. Any unsupported layout or
/// failed item is left for the ordinary per-entity path, which also preserves its exact error.
fn evaluate_entity_vectors(
    root: &dyn MemoryAccess,
    entities: &[u64],
    local_player: Option<u64>,
    role: &ReadyRole,
    cache: &mut HashMap<u64, u64>,
) -> HashMap<u64, EvaluatedRole> {
    let mut resolved = HashMap::new();
    if role.ty.as_deref() != Some(BONE_TYPE) {
        return resolved;
    }
    let pending = entities
        .iter()
        .filter(|entity| Some(**entity) != local_player)
        .filter_map(|&entity| match entity_place(entity, role) {
            Ok((first, [offset])) => Some((entity, first, *offset)),
            _ => None,
        })
        .collect::<Vec<_>>();
    cache.retain(|entity, _| pending.iter().any(|(found, _, _)| found == entity));
    let uncached = pending
        .iter()
        .filter(|(entity, _, _)| !cache.contains_key(entity))
        .copied()
        .collect::<Vec<_>>();
    let Ok(pointers) = root.read_batch(
        &uncached
            .iter()
            .map(|&(_, first, _)| (first, POINTER_SIZE))
            .collect::<Vec<_>>(),
    ) else {
        return resolved;
    };
    for (&(entity, _, offset), bytes) in uncached.iter().zip(pointers) {
        let Ok(pointer) = bytes.try_into().map(u64::from_le_bytes) else {
            continue;
        };
        if let Some(address) = pointer.checked_add(offset) {
            cache.insert(entity, address);
        }
    }
    let addresses = pending
        .iter()
        .filter_map(|&(entity, _, _)| Some((entity, cache.get(&entity).copied()?)))
        .collect::<Vec<_>>();
    let Ok(vectors) = root.read_batch(
        &addresses
            .iter()
            .map(|&(_, address)| (address, BONE_SIZE))
            .collect::<Vec<_>>(),
    ) else {
        return resolved;
    };
    for ((entity, address), bytes) in addresses.into_iter().zip(vectors) {
        resolved.insert(
            entity,
            EvaluatedRole {
                role: role.role,
                address,
                ty: role.ty.clone().unwrap_or_else(|| BONE_TYPE.into()),
                bytes,
            },
        );
    }
    resolved
}

/// Follows a pointer for each of `offsets`, from the one at `first`.
fn follow(root: &dyn MemoryAccess, role: &ReadyRole, first: u64, offsets: &[u64]) -> WbResult<u64> {
    offsets
        .iter()
        .enumerate()
        .try_fold(first, |address, (step, offset)| {
            add_offset(role, read_pointer(root, step, address)?, *offset)
        })
}

fn add_offset(role: &ReadyRole, base: u64, offset: u64) -> WbResult<u64> {
    base.checked_add(offset).ok_or_else(|| {
        TypedFailure::invalid_argument(
            format!(
                "role {} is past the end of the address space: 0x{base:x} + 0x{offset:x}",
                role.role
            ),
            "check the entity base and the offset of the role",
        )
    })
}

/// Reads the distinct entity pointers of a list, in order. The list is at the address in
/// `entity_list_role` if its type is `ptr`, and at the role itself if it is `inline`.
/// A null ends the list, and one with more than `maximum` entries is an error and is never cut
/// short. A sparse list has no end of its own: its first `maximum` entries are read, and the
/// nulls among them are skipped.
///
/// If the type is [`SOURCE2_PAGED`], the address in the role is of the entity system. The first
/// `maximum` indexes of it are read like those of a sparse list, and the stride must be valid but
/// is not used.
pub fn evaluate_entity_list(
    root: &dyn MemoryAccess,
    entity_list_role: &ReadyRole,
    stride_role: &ReadyRole,
    maximum: usize,
) -> WbResult<Vec<u64>> {
    for (role, wanted) in [
        (entity_list_role, "entity_list"),
        (stride_role, "list_stride"),
    ] {
        if role.role != wanted {
            return Err(TypedFailure::invalid_argument(
                format!("role {} is not {wanted}", role.role),
                "pass the entity_list role and then the list_stride role",
            ));
        }
    }
    if !(1..=MAX_ENTITIES).contains(&maximum) {
        return Err(TypedFailure::invalid_argument(
            format!("the maximum of {maximum} entities is not from 1 to {MAX_ENTITIES}"),
            format!("pass a maximum from 1 to {MAX_ENTITIES}"),
        ));
    }
    let stride = match &stride_role.location {
        Location::Stride { stride: 0 } => {
            return Err(TypedFailure::invalid_argument(
                "the stride of the entity list is zero",
                "give list_stride the distance between two entries",
            ));
        }
        Location::Stride { stride } => *stride,
        _ => {
            return Err(unsupported_location(
                stride_role,
                "a stride",
                "give list_stride the distance between two entries",
            ));
        }
    };
    if entity_list_role.ty.as_deref() == Some(ROBRUN_ENTITIES) {
        let dictionary = robrun_battle_root(root, entity_list_role, &[0x518, 0x18])?;
        return il2cpp_dictionary_entities(root, dictionary, maximum);
    }
    let paged = entity_list_role.ty.as_deref() == Some(SOURCE2_PAGED);
    let dictionary = entity_list_role.ty.as_deref() == Some(IL2CPP_DICTIONARY);
    let pointed = match entity_list_role.ty.as_deref() {
        Some("ptr" | SOURCE2_PAGED | IL2CPP_DICTIONARY) => true,
        Some("inline") => false,
        ty => {
            return Err(TypedFailure::unsupported(
                format!("entity_list cannot have the type {}", ty.unwrap_or("none")),
                format!(
                    "use ptr for a pointer to the list, inline for the list itself, or \
                     {SOURCE2_PAGED} for a pointer to a Source 2 entity system"
                ),
            ));
        }
    };
    if !matches!(
        entity_list_role.location,
        Location::Address { .. } | Location::PointerPath { .. }
    ) {
        return Err(unsupported_location(
            entity_list_role,
            "at one address",
            "evaluate only lists located by an address or a pointer path",
        ));
    }
    check_limit(root, entity_list_role, POINTER_SIZE)?;
    let address = resolve_global(root, entity_list_role)?;
    let array_base = if pointed {
        read_u64(root, address)?
    } else {
        address
    };
    let mut entities = Vec::new();
    if array_base == 0 {
        return Ok(entities);
    }
    if paged {
        return source2_entities(root, entity_list_role, array_base, maximum);
    }
    if dictionary {
        return il2cpp_dictionary_entities(root, array_base, maximum);
    }
    let sparse = entity_list_role.sparse;
    // Unless the list is sparse, the entry after the last allowed one must be the null that
    // ends it.
    let count = if sparse { maximum } else { maximum + 1 };
    for index in 0..count {
        let entry = (index as u64)
            .checked_mul(stride)
            .and_then(|offset| array_base.checked_add(offset))
            .ok_or_else(|| {
                TypedFailure::invalid_argument(
                    format!(
                        "entry {index} of the entity list is past the end of the address space: \
                         0x{array_base:x} + {index} * 0x{stride:x}"
                    ),
                    "check the address of entity_list and the list_stride",
                )
            })?;
        let entity = read_u64(root, entry)?;
        if entity == 0 {
            if sparse {
                continue;
            }
            break;
        }
        if index == maximum {
            return Err(TypedFailure::new(
                "EntityListTooLong",
                format!("the entity list at 0x{array_base:x} has more than {maximum} entries"),
                "check entity_list and list_stride, or raise the maximum",
            ));
        }
        if !entities.contains(&entity) {
            entities.push(entity);
        }
    }
    Ok(entities)
}

/// Reads the occupied values in an IL2CPP `Dictionary<Int32, entity>` in slot order.
fn robrun_dictionary_entities(
    root: &dyn MemoryAccess,
    battle: u64,
    maximum: usize,
) -> WbResult<Vec<u64>> {
    if let Ok(world) = read_u64(root, battle + 0x60)
        && let Ok(dictionary) = read_u64(root, world + 0x18)
        && let Ok(entities) = il2cpp_dictionary_entities(root, dictionary, maximum)
        && !entities.is_empty()
    {
        return Ok(entities);
    }
    if let Ok(models) = read_u64(root, battle + 0x518)
        && let Ok(dictionary) = read_u64(root, models + 0x18)
        && let Ok(entities) = il2cpp_dictionary_entities(root, dictionary, maximum)
    {
        return Ok(entities);
    }
    Ok(Vec::new())
}

fn il2cpp_dictionary_entities(
    root: &dyn MemoryAccess,
    dictionary: u64,
    maximum: usize,
) -> WbResult<Vec<u64>> {
    let count = u32::from_le_bytes(
        root.read_exact(dictionary + DICTIONARY_COUNT, 4)?
            .try_into()
            .unwrap(),
    ) as usize;
    if count > maximum {
        return Err(TypedFailure::new(
            "EntityListTooLong",
            format!("the IL2CPP dictionary at 0x{dictionary:x} has more than {maximum} entries"),
            "raise the maximum or check entity_list",
        ));
    }
    let entries = read_u64(root, dictionary + DICTIONARY_ENTRIES)?;
    let mut entities = Vec::new();
    if count == 0 {
        return Ok(entities);
    }
    let stride = DICTIONARY_ENTRY_SIZE as usize;
    let bytes = root.read_exact(entries + DICTIONARY_FIRST, count * stride)?;
    for slot in bytes.chunks_exact(stride) {
        let entity = u64::from_le_bytes(slot[16..24].try_into().unwrap());
        if entity != 0 && !entities.contains(&entity) {
            entities.push(entity);
        }
    }
    Ok(entities)
}

/// Reads the distinct entities at the first `maximum` indexes of the Source 2 entity system at
/// `system`, in order. A null page has no entities, and each page pointer is read once.
fn source2_entities(
    root: &dyn MemoryAccess,
    role: &ReadyRole,
    system: u64,
    maximum: usize,
) -> WbResult<Vec<u64>> {
    let mut entities = Vec::new();
    let pages = read_u64(root, add_offset(role, system, SOURCE2_PAGES)?)?;
    if pages == 0 {
        return Ok(entities);
    }
    let table = add_offset(role, pages, SOURCE2_PAGE_TABLE)?;
    let maximum = maximum as u64;
    for (number, first) in (0..maximum).step_by(SOURCE2_PAGE_ENTRIES).enumerate() {
        let slot = add_offset(role, table, number as u64 * POINTER_SIZE as u64)?;
        let page = read_u64(root, slot)?;
        if page == 0 {
            continue;
        }
        for index in 0..(maximum - first).min(SOURCE2_PAGE_ENTRIES as u64) {
            let entity = read_u64(root, add_offset(role, page, index * SOURCE2_ENTRY_SIZE)?)?;
            if entity != 0 && !entities.contains(&entity) {
                entities.push(entity);
            }
        }
    }
    Ok(entities)
}

/// Projects the position in `position_role` to the screen with the matrix in `matrix_role`.
/// The roles must be a `view_matrix` of 16 floats, and a `world_position` or `head_position`
/// of 3, with exactly the bytes of their types.
pub fn project_world(
    matrix_role: &EvaluatedRole,
    position_role: &EvaluatedRole,
    width: u32,
    height: u32,
) -> WbResult<Option<ScreenPoint>> {
    project_role(matrix_role, position_role, width, height).map(Result::ok)
}

/// Like [`project_world`], with the reason when there is no point.
fn project_role(
    matrix_role: &EvaluatedRole,
    position_role: &EvaluatedRole,
    width: u32,
    height: u32,
) -> WbResult<Result<ScreenPoint, ProjectionStatus>> {
    if matrix_role.role != "view_matrix" {
        return Err(TypedFailure::invalid_argument(
            format!("role {} is not view_matrix", matrix_role.role),
            "pass the view_matrix role and then the position role",
        ));
    }
    if !matches!(position_role.role, "world_position" | "head_position") {
        return Err(TypedFailure::invalid_argument(
            format!(
                "role {} is not world_position or head_position",
                position_role.role
            ),
            "pass the view_matrix role and then the position role",
        ));
    }
    let matrix = decode_matrix(matrix_role)?;
    let position = decode_vector(position_role)?;
    Ok(scene::project_with_status(&matrix, position, width, height))
}

const ROBRUN_JOINT_NAMES: [&str; 22] = [
    "M_spine_1_jnt",
    "M_spine_2_jnt",
    "M_spine_3_jnt",
    "M_neck_jnt",
    "M_head_1_jnt",
    "M_head_2_jnt",
    "L_arm_0_jnt",
    "L_arm_1_jnt",
    "L_arm_2_jnt",
    "L_arm_3_jnt",
    "R_arm_0_jnt",
    "R_arm_1_jnt",
    "R_arm_2_jnt",
    "R_arm_3_jnt",
    "L_leg_1_jnt",
    "L_leg_2_jnt",
    "L_leg_3_jnt",
    "R_leg_1_jnt",
    "R_leg_2_jnt",
    "R_leg_3_jnt",
    "L_foot_1_jnt",
    "R_foot_1_jnt",
];

/// The end of the head, which some characters do not have.
const ROBRUN_OPTIONAL_JOINTS: [&str; 1] = ["M_head_2_jnt"];

fn robrun_joint_names(overrides: &[Option<String>]) -> Vec<&str> {
    ROBRUN_JOINT_NAMES
        .iter()
        .enumerate()
        .map(|(index, default)| {
            overrides
                .get(index)
                .and_then(Option::as_deref)
                .unwrap_or(default)
        })
        .collect()
}

/// Inspects one character view, retaining its movement, managed Transform and native Transform.
pub fn inspect_unity_object(root: &dyn MemoryAccess, view: u64) -> WbResult<Value> {
    Ok(unity_view_report(root, view))
}

fn unity_view_report(root: &dyn MemoryAccess, view: u64) -> Value {
    let mut report = json!({"view": format!("0x{view:x}")});
    let movement = match unity_pointer(root, view, 0x20, "view_movement") {
        Ok(value) => value,
        Err(error) => {
            report["error"] = error;
            return report;
        }
    };
    report["movement"] = json!(format!("0x{movement:x}"));
    let transform = match unity_pointer(root, movement, 0x20, "movement_transform") {
        Ok(value) => value,
        Err(error) => {
            report["error"] = error;
            return report;
        }
    };
    report["transform"] = json!(format!("0x{transform:x}"));
    let native = match unity_pointer(root, transform, 0x10, "transform_native") {
        Ok(value) => value,
        Err(error) => {
            report["error"] = error;
            return report;
        }
    };
    report["native_transform"] = json!(format!("0x{native:x}"));
    report["hierarchy"] = unity::inspect_native_transform(root, native, 1);
    report
}

/// Exposes the live UnityEntry, battle, character-view and native-transform relationships used by
/// ROB RUN acquisition. Unlike scene evaluation, every resolved hop and the first failed hop is
/// retained in the output so a caller does not have to repeat the whole discovery to diagnose it.
pub fn inspect_unity_objects(
    root: &dyn MemoryAccess,
    role: &ReadyRole,
    name: Option<&str>,
    limit: usize,
) -> WbResult<Value> {
    let game = robrun_root(root, role, &[0x28])?;
    let mut out = json!({
        "ok": true,
        "game": format!("0x{game:x}"),
        "objects": [],
    });
    if let Err(error) = unity_view_objects(root, role, game, name, limit, &mut out) {
        out["ok"] = json!(false);
        out["error"] = error;
    }
    Ok(out)
}

/// Adds every hop to `out` as soon as it is resolved, so that a failure keeps the earlier ones.
fn unity_view_objects(
    root: &dyn MemoryAccess,
    role: &ReadyRole,
    game: u64,
    name: Option<&str>,
    limit: usize,
    out: &mut Value,
) -> Result<(), Value> {
    let battle = robrun_battle_root(root, role, &[])
        .map_err(|error| json!({"stage": "battle_root", "error": ErrorValue::from(error)}))?;
    out["battle"] = json!(format!("0x{battle:x}"));
    let battle_entities = unity_pointer(root, battle, 0xc0, "battle_entities")?;
    out["battle_entities"] = json!(format!("0x{battle_entities:x}"));
    let processor = unity_pointer(root, game, 0x88, "game_processor")?;
    out["processor"] = json!(format!("0x{processor:x}"));
    let manager = unity_pointer(root, processor, 0x50, "processor_screen_manager")?;
    out["screen_manager"] = json!(format!("0x{manager:x}"));
    let updater = unity_pointer(root, manager, 0x58, "screen_current_updater")?;
    out["current_updater"] = json!(format!("0x{updater:x}"));
    let dictionary = match robrun_views_updater(root, updater, battle_entities, 8, &mut 128) {
        Some(updater) => {
            out["view_updater"] = json!(format!("0x{updater:x}"));
            unity_pointer(root, updater, 0xe8, "character_view_dictionary")?
        }
        None => robrun_find_view_dictionary(root, role, battle).ok_or_else(|| {
            json!({
                "stage": "character_view_updater",
                "address": format!("0x{updater:x}"),
                "error": {"code": "UnityObjectNotFound", "message": "no updater owns the current battle entities"},
            })
        })?,
    };
    out["view_dictionary"] = json!(format!("0x{dictionary:x}"));
    let count = unity_bytes(
        root,
        dictionary,
        DICTIONARY_COUNT,
        4,
        "character_view_count",
    )?;
    let count = i32::from_le_bytes(count.try_into().unwrap());
    out["view_count"] = json!(count);
    if !(0..=4096).contains(&count) {
        return Err(json!({
            "stage": "character_view_dictionary",
            "address": format!("0x{dictionary:x}"),
            "error": {"code": "InvalidUnityCollection", "message": format!("invalid view count {count}")},
        }));
    }
    let limit = limit.min(256);
    if limit == 0 || count == 0 {
        return Ok(());
    }
    let entries = unity_pointer(
        root,
        dictionary,
        DICTIONARY_ENTRIES,
        "character_view_entries",
    )?;
    out["view_entries"] = json!(format!("0x{entries:x}"));
    let bytes = unity_bytes(
        root,
        entries,
        DICTIONARY_FIRST,
        count as usize * DICTIONARY_ENTRY_SIZE as usize,
        "character_view_entries",
    )?;
    let mut objects = Vec::new();
    for entry in bytes.as_chunks::<{ DICTIONARY_ENTRY_SIZE as usize }>().0 {
        let id = i32::from_le_bytes(entry[8..12].try_into().unwrap());
        let view = u64::from_le_bytes(entry[16..24].try_into().unwrap());
        if view == 0 {
            continue;
        }
        let mut report = unity_view_report(root, view);
        report["id"] = json!(id);
        // An object whose name could not be read is kept, since its report says why.
        if let Some(filter) = name
            && let Some(object_name) = report["hierarchy"]["nodes"][0]["name"].as_str()
            && !object_name.contains(filter)
        {
            continue;
        }
        objects.push(report);
        if objects.len() == limit {
            break;
        }
    }
    out["objects"] = json!(objects);
    Ok(())
}

/// Dumps a native Unity Transform hierarchy, including names, parent edges and local TRS. A
/// managed Transform or a character view is accepted as well; each candidate's failure is kept.
pub fn inspect_unity_transform(
    root: &dyn MemoryAccess,
    address: u64,
    limit: usize,
) -> WbResult<Value> {
    let mut seen = Vec::new();
    let mut reports = Vec::new();
    let mut ok = false;
    for form in ["native_transform", "managed_transform", "character_view"] {
        let native = match form {
            "native_transform" => Ok(address),
            "managed_transform" => unity_pointer(root, address, 0x10, "transform_native"),
            _ => unity_pointer(root, address, 0x20, "view_movement")
                .and_then(|movement| unity_pointer(root, movement, 0x20, "movement_transform"))
                .and_then(|transform| unity_pointer(root, transform, 0x10, "transform_native")),
        };
        let mut report = match native {
            Ok(native) if seen.contains(&native) => continue,
            Ok(native) => {
                seen.push(native);
                unity::inspect_native_transform(root, native, limit)
            }
            Err(error) => json!({"ok": false, "error": error}),
        };
        report["form"] = json!(form);
        ok = report["ok"] == true;
        reports.push(report);
        if ok {
            break;
        }
    }
    Ok(json!({"ok": ok, "candidates": reports}))
}

fn robrun_class_named(root: &dyn MemoryAccess, object: u64, wanted: &str) -> bool {
    let Ok(class) = read_u64(root, object) else {
        return false;
    };
    let Ok(name) = read_u64(root, class + 0x10) else {
        return false;
    };
    let Ok(bytes) = root.read_exact(name, wanted.len() + 1) else {
        return false;
    };
    bytes.get(wanted.len()) == Some(&0) && &bytes[..wanted.len()] == wanted.as_bytes()
}

fn robrun_views_updater(
    root: &dyn MemoryAccess,
    updater: u64,
    battle_entities: u64,
    depth: usize,
    budget: &mut usize,
) -> Option<u64> {
    if updater == 0 || depth == 0 || *budget == 0 {
        return None;
    }
    *budget -= 1;
    let valid = |updater| {
        read_u64(root, updater + 0x150).ok() == Some(battle_entities)
            && read_u64(root, updater + 0xe8).is_ok_and(|dictionary| {
                read_i32(root, dictionary + DICTIONARY_COUNT)
                    .is_ok_and(|count| (0..=4096).contains(&count))
            })
    };
    if valid(updater) {
        return Some(updater);
    }
    if robrun_class_named(root, updater, "zet") {
        let views = read_u64(root, updater + 0x208).ok()?;
        return valid(views).then_some(views);
    }
    if robrun_class_named(root, updater, "zex") {
        return robrun_views_updater(
            root,
            read_u64(root, updater + 0x20).ok()?,
            battle_entities,
            depth - 1,
            budget,
        );
    }
    let list_offset = if robrun_class_named(root, updater, "zeg") {
        0x38
    } else if robrun_class_named(root, updater, "vri") {
        0x10
    } else {
        return None;
    };
    let list = read_u64(root, updater + list_offset).ok()?;
    let items = read_u64(root, list + 0x10).ok()?;
    let count = read_i32(root, list + 0x18).ok()?;
    for index in 0..count.clamp(0, 128) {
        let child = read_u64(root, items + 0x20 + index as u64 * 8).ok()?;
        if let Some(found) = robrun_views_updater(root, child, battle_entities, depth - 1, budget) {
            return Some(found);
        }
    }
    None
}

fn robrun_find_view_dictionary(
    root: &dyn MemoryAccess,
    role: &ReadyRole,
    battle: u64,
) -> Option<u64> {
    let battle_entities = read_u64(root, battle + 0xc0).ok()?;
    let manager = robrun_root(root, role, &[0x28])
        .and_then(|game| read_u64(root, game + 0x88))
        .and_then(|processor| read_u64(root, processor + 0x50))
        .ok();
    if let Some(manager) = manager {
        for offset in (0x10..=0x100).step_by(8) {
            let Ok(candidate) = read_u64(root, manager + offset) else {
                continue;
            };
            if let Some(updater) =
                robrun_views_updater(root, candidate, battle_entities, 8, &mut 128)
            {
                return read_u64(root, updater + 0xe8).ok();
            }
        }
    }
    None
}

/// Samples the rig of each listed entity, and maps at most one that is not cached yet.
///
/// Without `allow_native_search`, an entity whose own view and fields lead to no rig has no pose:
/// the hierarchies of the scene are neither searched nor matched by position.
fn evaluate_robrun_rigs(
    root: &dyn MemoryAccess,
    role: &ReadyRole,
    battle: u64,
    listed: &[u64],
    now: u64,
    allow_native_search: bool,
    cache: &mut SceneEvaluationCache,
) -> HashMap<u64, RobRunPose> {
    const INITIAL_RETRY_MS: u64 = 100;
    const MAX_RETRY_MS: u64 = 2_000;

    let joint_names = cache.robrun_joint_names.clone();
    fn retry(
        cache: &mut SceneEvaluationCache,
        entity: u64,
        now: u64,
        identity: Option<(i32, Option<u64>)>,
    ) {
        let delay = cache
            .robrun_retries
            .get(&entity)
            .map_or(INITIAL_RETRY_MS, |retry| retry.delay_ms);
        cache.robrun_retries.insert(
            entity,
            RobRunRetry {
                next_at: now.saturating_add(delay),
                delay_ms: delay.saturating_mul(2).min(MAX_RETRY_MS),
                identity,
            },
        );
    }

    let mut poses = HashMap::new();
    cache
        .robrun_rigs
        .retain(|entity, _| listed.contains(entity));
    cache
        .robrun_retries
        .retain(|entity, _| listed.contains(entity));
    if listed.is_empty() || std::env::var_os("MAKINGREST_ROBRUN_NO_RIGS").is_some() {
        return poses;
    }
    let mut sample_failed = Vec::new();
    for &entity in listed {
        if let Some(rig) = cache.robrun_rigs.get(&entity) {
            if let Some(pose) = robrun_sample_rig(root, rig) {
                poses.insert(entity, pose);
                cache.robrun_retries.remove(&entity);
            } else {
                sample_failed.push((entity, rig.id, rig.view));
                cache.robrun_rigs.remove(&entity);
            }
        }
    }
    if poses.len() == listed.len() {
        return poses;
    }
    let dictionary = match cache.robrun_views {
        Some(dictionary) if dictionary != 0 => dictionary,
        cached => {
            if cached.is_some() && now.saturating_sub(cache.robrun_views_refresh_at) < 1_000 {
                0
            } else {
                cache.robrun_views_refresh_at = now;
                let dictionary = robrun_find_view_dictionary(root, role, battle).unwrap_or(0);
                // A screen can publish its views after the battle roster. Retry a transient miss,
                // but not on every streamed frame.
                cache.robrun_views = Some(dictionary);
                dictionary
            }
        }
    };
    let mut views = HashMap::new();
    let mut views_available = false;
    if dictionary != 0
        && let Ok(count) = read_i32(root, dictionary + DICTIONARY_COUNT)
        && (0..=4096).contains(&count)
        && let Ok(entries) = read_u64(root, dictionary + DICTIONARY_ENTRIES)
        && let Ok(bytes) = root.read_exact(
            entries + DICTIONARY_FIRST,
            count as usize * DICTIONARY_ENTRY_SIZE as usize,
        )
    {
        views_available = true;
        for entry in bytes.as_chunks::<{ DICTIONARY_ENTRY_SIZE as usize }>().0 {
            let id = i32::from_le_bytes(entry[8..12].try_into().unwrap());
            let view = u64::from_le_bytes(entry[16..24].try_into().unwrap());
            if view != 0 {
                views.insert(id, view);
            }
        }
    }
    let mut mapped = false;
    // The longest-waiting entity without a dictionary view. It is mapped only when no
    // dictionary view was, so that a frame still maps at most one rig.
    let mut fallback = None;
    for &entity in listed {
        let identity = read_i32(root, entity + 0x38)
            .ok()
            .map(|id| (id, views.get(&id).copied()));
        if cache.robrun_retries.get(&entity).is_some_and(|retry| {
            if views_available {
                retry.identity != identity
            } else {
                retry.identity.map(|(id, _)| id) != identity.map(|(id, _)| id)
            }
        }) {
            cache.robrun_retries.remove(&entity);
        }
        let mut changed = false;
        if let Some((id, view)) = identity {
            let previous = cache
                .robrun_rigs
                .get(&entity)
                .map(|rig| (rig.id, rig.view))
                .or_else(|| {
                    sample_failed
                        .iter()
                        .find(|(failed, _, _)| *failed == entity)
                        .map(|(_, id, view)| (*id, *view))
                });
            changed = previous.is_some_and(|(old_id, old_view)| {
                // A rig found through the entity's fields has no dictionary view, so its view is 0.
                // An unreadable dictionary says nothing about a view.
                old_id != id || views_available && view.unwrap_or(0) != old_view
            });
            if changed {
                cache.robrun_rigs.remove(&entity);
                cache.robrun_retries.remove(&entity);
                poses.remove(&entity);
            }
        }
        if poses.contains_key(&entity) {
            continue;
        }
        if sample_failed.iter().any(|(failed, _, _)| *failed == entity) && !changed {
            retry(cache, entity, now, identity);
            continue;
        }
        if mapped
            || cache
                .robrun_retries
                .get(&entity)
                .is_some_and(|retry| now < retry.next_at)
        {
            continue;
        }
        let Some((id, view)) = identity else {
            retry(cache, entity, now, identity);
            continue;
        };
        let Some(view) = view else {
            let due = cache
                .robrun_retries
                .get(&entity)
                .map_or(0, |retry| retry.next_at);
            if fallback.is_none_or(|(earliest, _, _)| due < earliest) {
                fallback = Some((due, entity, id));
            }
            continue;
        };
        mapped = true;
        let Some(rig) = robrun_map_rig(root, id, view, &joint_names) else {
            retry(cache, entity, now, identity);
            continue;
        };
        if let Some(pose) = robrun_sample_rig(root, &rig) {
            // The dictionary is authoritative over a rig found through another entity's fields.
            cache.robrun_rigs.retain(|other, found| {
                let stolen = found.view == 0
                    && found.bones.address == rig.bones.address
                    && found.bones.bones == rig.bones.bones;
                if stolen {
                    poses.remove(other);
                }
                !stolen
            });
            poses.insert(entity, pose);
            cache.robrun_rigs.insert(entity, rig);
            cache.robrun_retries.remove(&entity);
        } else {
            retry(cache, entity, now, identity);
        }
    }
    if !mapped && let Some((_, entity, id)) = fallback {
        let mut found = robrun_resolve_entity_rig(root, id, entity, &views, &joint_names)
            .filter(|rig| {
                !cache.robrun_rigs.values().any(|other| {
                    other.bones.address == rig.bones.address && other.bones.bones == rig.bones.bones
                })
            })
            .and_then(|rig| robrun_sample_rig(root, &rig).map(|pose| (rig, pose)));
        if found.is_none() && allow_native_search {
            if cache.robrun_native_rigs.is_none() {
                robrun_refresh_native_rigs(root, cache);
            }
            found = robrun_match_native_rig(
                root,
                id,
                entity,
                cache.robrun_native_rigs.as_deref().unwrap_or_default(),
                &cache.robrun_rigs,
            );
        }
        if let Some((rig, pose)) = found {
            poses.insert(entity, pose);
            cache
                .robrun_rigs
                .insert(entity, RobRunRig { view: 0, ..rig });
            cache.robrun_retries.remove(&entity);
        } else {
            retry(cache, entity, now, Some((id, None)));
        }
    }
    poses
}

fn robrun_map_rig(
    root: &dyn MemoryAccess,
    id: i32,
    view: u64,
    joint_names: &[Option<String>],
) -> Option<RobRunRig> {
    let movement = read_plausible_pointer(root, view + 0x20)?;
    let transform = read_plausible_pointer(root, movement + 0x20)?;
    let native = read_plausible_pointer(root, transform + 0x10)?;
    robrun_scene_debug(&format!(
        "view={view:x} movement={movement:x} transform={transform:x} native={native:x}"
    ));
    let bones = if joint_names.iter().any(Option::is_some) {
        let names = robrun_joint_names(joint_names);
        unity::map_candidate_bones(root, native, &names, &ROBRUN_OPTIONAL_JOINTS)?
    } else {
        unity::map_bones(
            root,
            native,
            &ROBRUN_JOINT_NAMES,
            &ROBRUN_OPTIONAL_JOINTS,
            robrun_scene_debug,
        )?
    };
    Some(RobRunRig { id, view, bones })
}

/// Finds an entity's rig through declared fields, nearest objects first.
///
/// `views` belong to other entities, so they are never followed. Neither is another object of
/// the entity's own class, whose rig would be the wrong one.
fn robrun_resolve_entity_rig(
    root: &dyn MemoryAccess,
    id: i32,
    entity: u64,
    views: &HashMap<i32, u64>,
    joint_names: &[Option<String>],
) -> Option<RobRunRig> {
    unity::find_reference(root, entity, views.values().copied(), |object, offsets| {
        // A character view declares its movement at 0x20.
        offsets
            .contains(&0x20)
            .then(|| robrun_map_rig(root, id, object, joint_names))
            .flatten()
            .or_else(|| {
                if joint_names.iter().any(Option::is_some) {
                    let names = robrun_joint_names(joint_names);
                    unity::map_component_candidate_bones(
                        root,
                        object,
                        &names,
                        &ROBRUN_OPTIONAL_JOINTS,
                    )
                } else {
                    unity::map_component_bones(
                        root,
                        object,
                        &ROBRUN_JOINT_NAMES,
                        &ROBRUN_OPTIONAL_JOINTS,
                        robrun_scene_debug,
                    )
                }
                .map(|bones| RobRunRig { id, view: 0, bones })
            })
    })
}

/// Refreshes the scene's character hierarchies once; individual entities are matched by position.
fn robrun_refresh_native_rigs(root: &dyn MemoryAccess, cache: &mut SceneEvaluationCache) {
    let hierarchies = crate::roots::module_rva(
        &root.modules().unwrap_or_default(),
        "UnityPlayer.dll",
        ROBRUN_GOM_RVA,
    )
    .ok()
    .and_then(|slot| {
        unity::find_bone_hierarchies(
            root,
            unity::GameObjectManager::PointedToBy(slot),
            0x20,
            &ROBRUN_JOINT_NAMES,
            &ROBRUN_OPTIONAL_JOINTS,
        )
        .ok()
    })
    .unwrap_or_default();
    robrun_scene_debug(&format!("native character rigs={}", hierarchies.len()));
    cache.robrun_native_rigs = Some(hierarchies);
}

/// Matches a replicated entity to one unassigned hierarchy using its replicated and rendered feet.
fn robrun_match_native_rig(
    root: &dyn MemoryAccess,
    id: i32,
    entity: u64,
    candidates: &[BoneHierarchy],
    assigned: &HashMap<u64, RobRunRig>,
) -> Option<(RobRunRig, RobRunPose)> {
    let movement = read_u64(root, entity + 0x58).ok()?;
    let position = root.read_exact(movement + 0x10, 12).ok()?;
    let expected: Vec<f32> = position
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect();
    for bones in candidates {
        if assigned
            .values()
            .any(|rig| rig.bones.address == bones.address && rig.bones.bones == bones.bones)
        {
            continue;
        }
        let rig = RobRunRig {
            id,
            view: 0,
            bones: bones.clone(),
        };
        let Some(pose) = robrun_sample_rig(root, &rig) else {
            continue;
        };
        let actual: Vec<f32> = pose
            .world
            .bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect();
        let distance_squared: f32 = expected
            .iter()
            .zip(&actual)
            .map(|(expected, actual)| (expected - actual).powi(2))
            .sum();
        if distance_squared <= 4.0 {
            return Some((rig, pose));
        }
    }
    None
}

fn robrun_sample_rig(root: &dyn MemoryAccess, rig: &RobRunRig) -> Option<RobRunPose> {
    let points = unity::sample_bones(root, &rig.bones)?;
    let (head, left_foot, right_foot) = (points[4]?, points[20]?, points[21]?);
    let role = |point: [f32; 3], address: u64| EvaluatedRole {
        role: "world_position",
        address,
        ty: BONE_TYPE.into(),
        bytes: point.into_iter().flat_map(f32::to_le_bytes).collect(),
    };
    let world_point = [
        (left_foot[0] + right_foot[0]) * 0.5,
        (left_foot[1] + right_foot[1]) * 0.5,
        (left_foot[2] + right_foot[2]) * 0.5,
    ];
    let head_point = if let Some(end) = points[5] {
        let delta = [end[0] - head[0], end[1] - head[1], end[2] - head[2]];
        if delta.iter().map(|value| value * value).sum::<f32>() >= 0.09 {
            head
        } else {
            [
                head[0] + delta[0] * 0.5,
                head[1] + delta[1] * 0.5,
                head[2] + delta[2] * 0.5,
            ]
        }
    } else {
        head
    };
    let bones = points
        .iter()
        .zip(&rig.bones.bones)
        .enumerate()
        .filter_map(|(index, (point, native))| Some((index, (*point)?, *native)))
        .map(|(index, point, native)| SceneBone {
            index: index as u32,
            raw: Some(EvaluatedRole {
                role: "skeleton_root",
                address: rig.bones.transform_address(native as usize),
                ty: BONE_TYPE.into(),
                bytes: point.into_iter().flat_map(f32::to_le_bytes).collect(),
            }),
            screen: None,
            status: ProjectionStatus::ReadFailed,
            visibility: Visibility::Visible,
        })
        .collect();
    Some(RobRunPose {
        world: role(world_point, rig.bones.address),
        head: EvaluatedRole {
            role: "head_position",
            ..role(head_point, rig.bones.address)
        },
        bones,
    })
}

/// Resolves ROB RUN's UnityEntry and follows its current battle-model chain.
fn robrun_root(root: &dyn MemoryAccess, role: &ReadyRole, offsets: &[u64]) -> WbResult<u64> {
    if !matches!(
        role.location,
        Location::Address { .. } | Location::PointerPath { .. }
    ) {
        return Err(unsupported_location(
            role,
            "at one address",
            "use the ROB RUN root",
        ));
    }
    check_limit(root, role, 64)?;
    let gom = read_u64(
        root,
        crate::roots::module_rva(&root.modules()?, "UnityPlayer.dll", ROBRUN_GOM_RVA)?,
    )?;
    for list_offset in unity::GAME_OBJECT_LISTS {
        let Ok(nodes) = unity::GameObjectNodes::new(root, gom, list_offset, 4096) else {
            continue;
        };
        // A node or a component array that cannot be read ends its list, not the search.
        for node in nodes {
            let Ok(object) = node.object else {
                break;
            };
            let named = unity_pointer(root, object, 0x50, "gameobject_name")
                .is_ok_and(|name| root.read_exact(name, 10).is_ok_and(|n| n == b"UnityEntry"));
            if !named {
                continue;
            }
            let (Ok(components), Ok(count)) = (
                unity::component_array(root, object),
                unity::component_count(root, object),
            ) else {
                break;
            };
            for index in 0..count.min(256) {
                let address = unity::component_at(root, components, index)
                    .and_then(|native| unity::managed_handle(root, native))
                    .and_then(|handle| unity::managed_object(root, handle))
                    .ok()
                    .flatten()
                    .and_then(|managed| {
                        offsets
                            .iter()
                            .try_fold(managed, |address, &offset| read_u64(root, address + offset))
                            .ok()
                    });
                if let Some(address) = address
                    && address != 0
                {
                    return Ok(address);
                }
            }
        }
    }
    Err(TypedFailure::new(
        "PointerUnreadable",
        "ROB RUN UnityEntry or battle model is unavailable",
        "enter a battle and retry",
    ))
}

fn robrun_battle_root(root: &dyn MemoryAccess, role: &ReadyRole, tail: &[u64]) -> WbResult<u64> {
    robrun_root(
        root,
        role,
        &[0x28, 0xd0, 0x50]
            .into_iter()
            .chain(tail.iter().copied())
            .collect::<Vec<_>>(),
    )
}

fn robrun_heap_search<T>(
    root: &dyn MemoryAccess,
    mut search: impl FnMut(u64, &[u8]) -> Option<T>,
) -> Option<T> {
    for region in root.regions().ok()? {
        if !region.readable() || !region.writable() || region.size < 0x1000 {
            continue;
        }
        let lo = region.base & !7;
        let hi = region.base.saturating_add(region.size);
        for address in (lo..hi).step_by(0x10000) {
            let size = (hi - address).min(0x10000) as usize;
            let Ok(bytes) = root.read_exact(address, size) else {
                continue;
            };
            if let Some(found) = search(address, &bytes) {
                return Some(found);
            }
        }
    }
    None
}

fn robrun_character_class(root: &dyn MemoryAccess) -> Option<u64> {
    let mut names = Vec::new();
    robrun_heap_search(root, |address, bytes| {
        for (index, window) in bytes.windows(4).enumerate() {
            if window == b"ilb\0" {
                names.push(address + index as u64);
                if names.len() == 32 {
                    return Some(());
                }
            }
        }
        None
    });
    robrun_heap_search(root, |address, bytes| {
        for (index, value) in bytes.as_chunks::<8>().0.iter().enumerate() {
            let value = u64::from_le_bytes(*value);
            if names.contains(&value) {
                return (address + index as u64 * 8).checked_sub(0x10);
            }
        }
        None
    })
}

fn robrun_scene_debug(message: &str) {
    if std::env::var_os("MAKINGREST_DEBUG_ROBRUN_SCENE").is_some() {
        eprintln!("ROBRUN scene: {message}");
    }
}

fn robrun_heap_characters(
    root: &dyn MemoryAccess,
    cache: &mut SceneEvaluationCache,
    maximum: usize,
) -> Option<Vec<u64>> {
    let class = match cache.robrun_character_class {
        Some(class) => class,
        None => {
            let class = robrun_character_class(root);
            robrun_scene_debug(&format!("discovered class={class:?}"));
            let class = class?;
            cache.robrun_character_class = Some(class);
            class
        }
    };
    robrun_scene_debug(&format!("character class={class:x}"));
    let mut entities = Vec::new();
    robrun_heap_search(root, |address, bytes| {
        for (index, value) in bytes.as_chunks::<8>().0.iter().enumerate() {
            if u64::from_le_bytes(*value) != class {
                continue;
            }
            let entity = address + index as u64 * 8;
            let Ok(transform) = read_u64(root, entity + 0x58) else {
                continue;
            };
            let Ok(position) = root.read_exact(transform + 0x10, 12) else {
                continue;
            };
            if !position.as_chunks::<4>().0.iter().all(|bytes| {
                let value = f32::from_le_bytes(*bytes);
                value.is_finite() && value.abs() < 1_000_000.0
            }) {
                continue;
            }
            let local = read_u64(root, entity + 0x260).is_ok_and(|value| value != 0);
            if local {
                continue;
            }
            let replicated = read_u64(root, entity + 0x40)
                .and_then(|data| read_u64(root, data + 0x20))
                .and_then(|common| read_u64(root, common + 0x20))
                .and_then(|role| read_u64(root, role + 0x18))
                .and_then(|description| read_u64(root, description + 0x10))
                .is_ok_and(|name| name != 0);
            if replicated && !entities.contains(&entity) {
                entities.push(entity);
                if entities.len() == maximum {
                    return Some(());
                }
            }
        }
        None
    });
    robrun_scene_debug(&format!("heap characters={}", entities.len()));
    (!entities.is_empty()).then_some(entities)
}

fn robrun_find_live_battle(root: &dyn MemoryAccess, battle: u64) -> Option<u64> {
    let class = read_u64(root, battle).ok()?;
    let lo = battle.saturating_sub(0x0800_0000) & !7;
    let hi = battle.saturating_add(0x0800_0000);
    robrun_find_battle_range(root, battle, class, lo, hi).or_else(|| {
        let regions = root.regions().ok()?;
        for region in regions {
            if region.readable() && region.writable() && region.size >= 0x1000 {
                let lo = region.base & !7;
                let hi = region.base.saturating_add(region.size);
                if let Some(found) = robrun_find_battle_range(root, battle, class, lo, hi) {
                    return Some(found);
                }
            }
        }
        None
    })
}

fn robrun_find_battle_range(
    root: &dyn MemoryAccess,
    battle: u64,
    class: u64,
    lo: u64,
    hi: u64,
) -> Option<u64> {
    for address in (lo..hi).step_by(0x10000) {
        let size = (hi - address).min(0x10000) as usize;
        let Ok(bytes) = root.read_exact(address, size) else {
            continue;
        };
        for (index, value) in bytes.as_chunks::<8>().0.iter().enumerate() {
            if u64::from_le_bytes(*value) != class {
                continue;
            }
            let candidate = address + index as u64 * 8;
            if candidate == battle {
                continue;
            }
            if robrun_dictionary_entities(root, candidate, 4096)
                .is_ok_and(|entities| !entities.is_empty())
            {
                return Some(candidate);
            }
        }
    }
    None
}

fn robrun_battle_tail(
    root: &dyn MemoryAccess,
    _role: &ReadyRole,
    battle: u64,
    tail: &[u64],
) -> WbResult<u64> {
    tail.iter()
        .try_fold(battle, |address, &offset| read_u64(root, address + offset))
}

/// ROB RUN has no separate head recipe. Use its standing estimate only when no rendered pose is
/// available, and the shorter seated estimate when InVehicleModel names a current vehicle.
fn robrun_head(root: &dyn MemoryAccess, entity: u64, world: &EvaluatedRole) -> EvaluatedRole {
    let seated = read_u64(root, entity + 0x1d0)
        .and_then(|model| read_u64(root, model + 0x10))
        .and_then(|id| read_i32(root, id + 0x18))
        .is_ok_and(|id| id >= 0);
    let mut head = world.clone();
    head.role = "head_position";
    if let Some(bytes) = head.bytes.get_mut(4..8) {
        let height =
            f32::from_le_bytes(bytes.try_into().unwrap()) + if seated { 1.05 } else { 1.75 };
        bytes.copy_from_slice(&height.to_le_bytes());
    }
    head
}

fn robrun_camera_at(
    root: &dyn MemoryAccess,
    role: &ReadyRole,
    width: u32,
    height: u32,
    battle: u64,
) -> WbResult<EvaluatedRole> {
    let model = robrun_battle_tail(root, role, battle, &[0x360])?;
    let camera = root.read_exact(model + ROBRUN_UP, 0x44)?;
    let vector = |offset: u64| {
        let start = (offset - ROBRUN_UP) as usize;
        let (chunks, []) = camera[start..start + 12].as_chunks::<4>() else {
            unreachable!()
        };
        [
            f32::from_le_bytes(chunks[0]).into(),
            f32::from_le_bytes(chunks[1]).into(),
            f32::from_le_bytes(chunks[2]).into(),
        ]
    };
    let position = vector(ROBRUN_POSITION);
    let forward = vector(ROBRUN_FORWARD);
    let right = vector(ROBRUN_RIGHT);
    let up = vector(ROBRUN_UP);
    let normalize = |v: [f64; 3]| {
        let length = v.iter().map(|x| x * x).sum::<f64>().sqrt();
        (length > 1e-6 && length.is_finite()).then(|| v.map(|x| x / length))
    };
    let Some((forward, right, up)) = normalize(forward)
        .zip(normalize(right))
        .zip(normalize(up))
        .map(|((forward, right), up)| (forward, right, up))
    else {
        return Err(TypedFailure::new(
            "ReadFailed",
            "ROB RUN camera basis is invalid",
            "retry in battle",
        ));
    };
    let tangent = (ROBRUN_FOV_DEGREES.to_radians() / 2.0).tan();
    let horizontal = tangent * f64::from(width) / f64::from(height);
    let matrix = [
        right[0] / horizontal,
        right[1] / horizontal,
        right[2] / horizontal,
        -(right[0] * position[0] + right[1] * position[1] + right[2] * position[2]) / horizontal,
        up[0] / tangent,
        up[1] / tangent,
        up[2] / tangent,
        -(up[0] * position[0] + up[1] * position[1] + up[2] * position[2]) / tangent,
        0.0,
        0.0,
        0.0,
        0.0,
        forward[0],
        forward[1],
        forward[2],
        -(forward[0] * position[0] + forward[1] * position[1] + forward[2] * position[2]),
    ];
    let bytes = matrix
        .into_iter()
        .flat_map(|value| (value as f32).to_le_bytes())
        .collect();
    Ok(EvaluatedRole {
        role: role.role,
        address: model,
        ty: "f32[16]".into(),
        bytes,
    })
}

/// Reads a Unity camera and transposes its combined projection*view into the scene convention.
fn unity_camera(root: &dyn MemoryAccess, role: &ReadyRole) -> WbResult<EvaluatedRole> {
    if !matches!(
        role.location,
        Location::Address { .. } | Location::PointerPath { .. }
    ) {
        return Err(unsupported_location(
            role,
            "at one address",
            "evaluate only cameras located by an address or a pointer path",
        ));
    }
    check_limit(root, role, 64)?;
    let managed = resolve_global(root, role)?;
    let native = read_u64(
        root,
        managed.checked_add(UNITY_NATIVE).ok_or_else(|| {
            TypedFailure::invalid_argument("Unity camera address overflowed", "check view_matrix")
        })?,
    )?;
    let matrix = |offset| {
        let address = native.checked_add(offset).ok_or_else(|| {
            TypedFailure::invalid_argument("Unity camera address overflowed", "check view_matrix")
        })?;
        let mut values = [0.0; 16];
        let bytes = root.read_exact(address, 64)?;
        let (chunks, []) = bytes.as_chunks::<4>() else {
            unreachable!("a matrix is 16 floats")
        };
        for (value, bytes) in values.iter_mut().zip(chunks) {
            *value = f32::from_le_bytes(*bytes).into();
        }
        Ok::<_, TypedFailure>(values)
    };
    let view = matrix(UNITY_VIEW)?;
    let projection = matrix(UNITY_PROJECTION)?;
    let mut bytes = Vec::with_capacity(64);
    for row in 0..4 {
        for column in 0..4 {
            let value: f64 = (0..4)
                .map(|index| projection[index * 4 + row] * view[column * 4 + index])
                .sum();
            bytes.extend_from_slice(&(value as f32).to_le_bytes());
        }
    }
    Ok(EvaluatedRole {
        role: role.role,
        address: native,
        ty: "f32[16]".into(),
        bytes,
    })
}

fn decode_vector(role: &EvaluatedRole) -> WbResult<Vector3> {
    let [x, y, z] = decode_floats(role)?;
    Ok(Vector3 { x, y, z })
}

pub(crate) fn decode_matrix(role: &EvaluatedRole) -> WbResult<Matrix4> {
    Ok(Matrix4(decode_floats::<16>(role)?))
}

/// Decodes the bytes of an array of `N` little-endian f32 or f64 values.
fn decode_floats<const N: usize>(role: &EvaluatedRole) -> WbResult<[f64; N]> {
    let single = role.ty == format!("f32[{N}]");
    if !single && role.ty != format!("f64[{N}]") {
        return Err(TypedFailure::unsupported(
            format!("role {} cannot have the type {}", role.role, role.ty),
            format!("use f32[{N}] or f64[{N}]"),
        ));
    }
    let size = if single { 4 } else { 8 };
    if role.bytes.len() != N * size {
        return Err(TypedFailure::invalid_argument(
            format!(
                "role {} has {} bytes, but {} has {}",
                role.role,
                role.bytes.len(),
                role.ty,
                N * size
            ),
            "pass the role as it was evaluated",
        ));
    }
    let mut values = [0.0; N];
    for (value, bytes) in values.iter_mut().zip(role.bytes.chunks_exact(size)) {
        *value = if single {
            let mut raw = [0; 4];
            raw.copy_from_slice(bytes);
            f32::from_le_bytes(raw).into()
        } else {
            let mut raw = [0; 8];
            raw.copy_from_slice(bytes);
            f64::from_le_bytes(raw)
        };
    }
    Ok(values)
}

/// The address of a role that is an address or a pointer path.
fn resolve_global(root: &dyn MemoryAccess, ready: &ReadyRole) -> WbResult<u64> {
    match &ready.location {
        Location::PointerPath { path } => resolve_pointer_path(root, path),
        Location::Address { address } => resolve_address(root, address),
        _ => unreachable!("other locations are refused by the callers"),
    }
}

/// Reads the pointer to the next component. A null one stops the path.
fn read_pointer(root: &dyn MemoryAccess, step: usize, address: u64) -> WbResult<u64> {
    match read_u64(root, address)? {
        0 => Err(TypedFailure::pointer_unreadable(
            step,
            address,
            "null pointer",
        )),
        pointer => Ok(pointer),
    }
}

fn unsupported_location(ready: &ReadyRole, wanted: &str, hint: &str) -> TypedFailure {
    TypedFailure::unsupported(
        format!("role {} is not {wanted}: {}", ready.role, ready.location),
        hint,
    )
}

/// Reads the bytes of a role's type at `address`, which is resolved only after the type and
/// the size of the read are accepted. `hops` says that resolving it reads pointers.
fn read_fixed(
    root: &dyn MemoryAccess,
    ready: &ReadyRole,
    hops: bool,
    address: impl FnOnce() -> WbResult<u64>,
) -> WbResult<EvaluatedRole> {
    let ty = ready.ty.as_deref().unwrap_or("none");
    let len = fixed_len(ty).ok_or_else(|| {
        TypedFailure::unsupported(
            format!("role {} has no fixed size: its type is {ty}", ready.role),
            "use a number, bool, ptr, or an f32 or f64 array of 2, 3 or 16",
        )
    })?;
    // Following a path reads pointers, which can be larger than the value.
    let largest = if hops { len.max(POINTER_SIZE) } else { len };
    check_limit(root, ready, largest)?;
    let address = address()?;
    Ok(EvaluatedRole {
        role: ready.role,
        address,
        ty: ty.into(),
        bytes: root.read_exact(address, len)?,
    })
}

/// Refuses a role whose largest read is larger than the root allows.
fn check_limit(root: &dyn MemoryAccess, ready: &ReadyRole, largest: usize) -> WbResult<()> {
    let limit = root.max_read();
    if largest > limit {
        return Err(TypedFailure::invalid_argument(
            format!(
                "role {} needs a read of {largest} bytes, but this root reads at most {limit}",
                ready.role
            ),
            "use a root that allows larger reads",
        ));
    }
    Ok(())
}

/// The size of a type that always has the same one.
fn fixed_len(ty: &str) -> Option<usize> {
    Some(match ty {
        "bool" | "u8" | "i8" => 1,
        "u16" | "i16" => 2,
        "u32" | "i32" | "f32" => 4,
        "u64" | "i64" | "f64" => 8,
        "ptr" => POINTER_SIZE,
        "f32[2]" => 8,
        "f32[3]" => 12,
        "f32[16]" => 64,
        "f64[2]" => 16,
        "f64[3]" => 24,
        "f64[16]" => 128,
        _ => return None,
    })
}

#[cfg(test)]
mod robrun_rig_tests {
    use super::*;
    use crate::roots::{ModuleInfo, Region, RootInfo};
    use makingrest_bindb::visual::Feature;
    use makingrest_wbcore::FactStatus;

    const BASE: u64 = 0x1000_0000;
    const ENTITY: u64 = BASE + 0x100;
    const DICTIONARY: u64 = BASE + 0x1000;
    const ENTRIES: u64 = BASE + 0x1100;
    struct RigMemory(Vec<u8>);

    impl RigMemory {
        fn new() -> Self {
            Self(vec![0; 0x10000])
        }

        fn put(&mut self, address: u64, bytes: &[u8]) {
            let at = (address - BASE) as usize;
            self.0[at..at + bytes.len()].copy_from_slice(bytes);
        }

        fn pointer(&mut self, address: u64, value: u64) {
            self.put(address, &value.to_le_bytes());
        }

        fn entry(id: i32) -> u64 {
            ENTRIES + DICTIONARY_FIRST + (id as u64 - 1) * DICTIONARY_ENTRY_SIZE
        }

        fn view(id: i32) -> u64 {
            BASE + 0x2000 + id as u64 * 0x100
        }

        fn rig(id: i32) -> u64 {
            BASE + 0x4000 + (id as u64 - 1) * 0x3000
        }

        fn add_entity(&mut self, id: i32) {
            self.put(ENTITY + id as u64 * 0x100 + 0x38, &id.to_le_bytes());
        }

        fn add_view(&mut self, id: i32) {
            self.add_entity(id);
            self.pointer(DICTIONARY + DICTIONARY_ENTRIES, ENTRIES);
            self.put(DICTIONARY + DICTIONARY_COUNT, &id.to_le_bytes());
            self.put(Self::entry(id) + 8, &id.to_le_bytes());
            self.pointer(Self::entry(id) + 16, Self::view(id));

            let view = Self::view(id);
            self.pointer(view + 0x20, view + 0x20);
            self.pointer(view + 0x40, view + 0x40);
            let rig = Self::rig(id);
            let hierarchy = rig;
            let transforms = rig + 0x100;
            let parents = rig + 0x600;
            let pointers = rig + 0x700;
            let native = rig + 0x800;
            self.pointer(view + 0x50, native);
            self.put(hierarchy + 0x10, &22i32.to_le_bytes());
            self.pointer(hierarchy + 0x18, transforms);
            self.pointer(hierarchy + 0x20, parents);
            self.pointer(hierarchy + 0x30, pointers);
            self.put(parents, &(-1i32).to_le_bytes());
            for joint in 0..22 {
                let native = native + joint * 0x80;
                let object = rig + 0x1800 + joint * 0x40;
                let name = rig + 0x2000 + joint * 0x40;
                self.pointer(hierarchy + 0x28, hierarchy);
                self.put(native + 0x30, &0i32.to_le_bytes());
                self.pointer(native + 0x28, hierarchy);
                self.pointer(native + 0x20, object);
                self.pointer(object + 0x50, name);
                self.put(name, ROBRUN_JOINT_NAMES[joint as usize].as_bytes());
                self.put(name + ROBRUN_JOINT_NAMES[joint as usize].len() as u64, &[0]);
                self.pointer(pointers + joint * 8, native);
                if joint > 0 {
                    self.put(parents + joint * 4, &0i32.to_le_bytes());
                }
                let mut trs = [0u8; 48];
                for (offset, value) in [
                    (0, 1.0f32),
                    (4, 2.0),
                    (8, 3.0),
                    (24, 1.0),
                    (28, 1.0),
                    (32, 1.0),
                    (36, 1.0),
                ] {
                    trs[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
                }
                self.put(transforms + joint * 48, &trs);
            }
        }

        fn remove_view(&mut self, id: i32) {
            self.pointer(Self::entry(id) + 16, 0);
        }

        fn break_sample(&mut self, id: i32) {
            self.put(Self::rig(id) + 0x100, &f32::NAN.to_le_bytes());
        }

        fn restore_sample(&mut self, id: i32) {
            self.put(Self::rig(id) + 0x100, &1.0f32.to_le_bytes());
        }
    }

    impl MemoryAccess for RigMemory {
        fn info(&self) -> RootInfo {
            RootInfo {
                kind: "fake".into(),
                pid: None,
                writable: false,
                detail: None,
            }
        }

        fn regions(&self) -> WbResult<Vec<Region>> {
            Ok(vec![])
        }

        fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
            Ok(vec![])
        }

        fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
            let bytes = address
                .checked_sub(BASE)
                .and_then(|at| self.0.get(at as usize..))
                .ok_or_else(|| TypedFailure::read_failed(address, len, "out of range"))?;
            Ok(bytes[..len.min(bytes.len())].to_vec())
        }

        fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
            Err(TypedFailure::write_failed(address, "read only"))
        }
    }

    fn ready(role: &'static str, location: Location, ty: Option<&str>) -> ReadyRole {
        ReadyRole {
            role,
            at: String::new(),
            location,
            ty: ty.map(Into::into),
            min: None,
            max: None,
            max_age_ms: None,
            sparse: false,
            source: None,
            status: FactStatus::Confirmed,
            carried_from: None,
        }
    }

    fn evaluate(
        memory: &RigMemory,
        cache: &mut SceneEvaluationCache,
        listed: &[u64],
        now: u64,
    ) -> HashMap<u64, RobRunPose> {
        let role = ready("entity_list", Location::Absent, Some(ROBRUN_ENTITIES));
        evaluate_robrun_rigs(memory, &role, 0, listed, now, true, cache)
    }

    fn entity(id: i32) -> u64 {
        ENTITY + id as u64 * 0x100
    }

    #[test]
    fn candidate_frames_project_every_joint_with_explicit_links_and_entity_identity() {
        let mut memory = RigMemory::new();
        memory.add_view(1);
        let camera = EvaluatedRole {
            role: "view_matrix",
            address: 1,
            ty: "f32[16]".into(),
            bytes: [
                1.0f32, 0.0, 0.0, 0.0, //
                0.0, 1.0, 0.0, 0.0, //
                0.0, 0.0, 1.0, 0.0, //
                0.0, 0.0, 1.0, 0.0,
            ]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect(),
        };
        let first = RigMemory::rig(1) + 0x800;
        let frame = evaluate_candidates_at(
            &memory,
            first,
            Some(entity(1)),
            &[[first, first + 0x80]],
            800,
            600,
            FrameStamp {
                sequence: 7,
                timestamp_ms: 9,
            },
            || Ok(camera.clone()),
        )
        .unwrap();
        assert_eq!(frame.sequence, 7);
        assert_eq!(frame.entity, Some(entity(1)));
        assert_eq!(frame.joints.len(), 22);
        assert_eq!(frame.links, [[first, first + 0x80]]);
        assert_eq!(frame.joints[0].world, Some([1.0, 2.0, 3.0]));
        assert_eq!(frame.joints[0].status, ProjectionStatus::OnScreen);
        assert!(frame.joints[0].screen.is_some());
        assert!(
            evaluate_candidates_at(
                &memory,
                first,
                None,
                &[[first, first]],
                800,
                600,
                FrameStamp {
                    sequence: 8,
                    timestamp_ms: 10
                },
                || Ok(camera),
            )
            .is_err()
        );
    }

    #[test]
    fn candidate_cameras_follow_the_type_of_the_recipe() {
        use makingrest_wbcore::address::AddressRef;
        const CAMERA: u64 = BASE + 0xa000;
        let mut memory = RigMemory::new();
        memory.add_view(1);
        let floats = |values: &[f32]| -> Vec<u8> {
            values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect()
        };
        #[rustfmt::skip]
        let by_rows = [
            1.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
        ];
        memory.put(CAMERA, &floats(&by_rows));
        // A managed Unity camera, whose native one has its matrices by columns.
        let (managed, native) = (CAMERA + 0x100, CAMERA + 0x200);
        memory.pointer(managed + UNITY_NATIVE, native);
        let mut identity = [0.0; 16];
        let mut by_columns = [0.0; 16];
        for at in 0..4 {
            identity[at * 5] = 1.0;
            for column in 0..4 {
                by_columns[column * 4 + at] = by_rows[at * 4 + column];
            }
        }
        memory.put(native + UNITY_VIEW, &floats(&identity));
        memory.put(native + UNITY_PROJECTION, &floats(&by_columns));
        // ROB RUN's battle and its camera model, which looks along z from behind the joints.
        let (battle, model) = (CAMERA + 0x400, CAMERA + 0x800);
        memory.pointer(battle + 0x360, model);
        memory.put(model + ROBRUN_UP, &floats(&[0.0, 1.0, 0.0]));
        memory.put(model + ROBRUN_FORWARD, &floats(&[0.0, 0.0, 1.0]));
        memory.put(model + ROBRUN_RIGHT, &floats(&[1.0, 0.0, 0.0]));
        memory.put(model + ROBRUN_POSITION, &floats(&[0.0, 0.0, -20.0]));

        let first = RigMemory::rig(1) + 0x800;
        let links = [[first, first + 0x80]];
        let sample = |ty: &str, address: u64, links: &[[u64; 2]]| {
            let visual = VisualStatus {
                status: "READY",
                feature: Feature::Overlay,
                visibility: "READY",
                features: vec![],
                missing: vec![],
                invalid: vec![],
                roles: vec![ready(
                    "view_matrix",
                    Location::Address {
                        address: AddressRef::absolute(address),
                    },
                    Some(ty),
                )],
            };
            let mut cache = SceneEvaluationCache {
                robrun_battle: Some(battle),
                robrun_battle_refresh_at: now_ms() + 60_000,
                ..Default::default()
            };
            evaluate_candidates_at_cached(
                &memory,
                &visual,
                CandidateRequest {
                    native: first,
                    entity: None,
                    links,
                    width: 800,
                    height: 600,
                },
                FrameStamp {
                    sequence: 3,
                    timestamp_ms: 4,
                },
                &mut cache,
            )
        };
        for (ty, address, camera) in [
            ("f32[16]", CAMERA, CAMERA),
            (UNITY_CAMERA, managed, native),
            (ROBRUN_CAMERA, CAMERA, model),
        ] {
            let frame = sample(ty, address, &links).unwrap();
            assert_eq!((frame.sequence, frame.timestamp_ms), (3, 4), "{ty}");
            assert_eq!(frame.camera.address, camera, "{ty}");
            assert_eq!(frame.joints.len(), 22, "{ty}");
            assert_eq!(frame.joints[0].status, ProjectionStatus::OnScreen, "{ty}");
            assert_eq!(frame.links, links, "{ty}");
        }
        let screen = |ty, address| sample(ty, address, &[]).unwrap().joints[0].screen;
        assert_eq!(screen("f32[16]", CAMERA), screen(UNITY_CAMERA, managed));
        for links in [[first, first], [first, 1]] {
            let error = sample("f32[16]", CAMERA, &[links]).unwrap_err();
            assert_eq!(error.code, "InvalidArgument");
        }
    }

    #[test]
    fn native_rigs_are_matched_by_position_and_never_shared() {
        let mut memory = RigMemory::new();
        memory.add_view(1);
        memory.add_view(2);
        let candidates: Vec<BoneHierarchy> = [1, 2]
            .into_iter()
            .map(|id| {
                robrun_map_rig(&memory, id, RigMemory::view(id), &[])
                    .unwrap()
                    .bones
            })
            .collect();
        for id in [1, 2] {
            memory.pointer(entity(id) + 0x58, entity(id) + 0x80);
            memory.put(
                entity(id) + 0x90,
                &[2.0f32, 4.0, 6.0]
                    .into_iter()
                    .flat_map(f32::to_le_bytes)
                    .collect::<Vec<_>>(),
            );
        }
        let mut assigned = HashMap::new();
        let (rig, _) =
            robrun_match_native_rig(&memory, 1, entity(1), &candidates, &assigned).unwrap();
        assert_eq!(rig.bones.address, candidates[0].address);
        assigned.insert(entity(1), rig);
        let (rig, _) =
            robrun_match_native_rig(&memory, 2, entity(2), &candidates, &assigned).unwrap();
        assert_eq!(rig.bones.address, candidates[1].address);

        memory.put(
            entity(2) + 0x90,
            &[12.0f32, 4.0, 6.0]
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        assert!(
            robrun_match_native_rig(&memory, 2, entity(2), &candidates, &HashMap::new()).is_none()
        );
    }

    #[test]
    fn maps_only_one_entity_per_frame_including_the_local_player() {
        let mut memory = RigMemory::new();
        memory.add_view(1);
        memory.add_view(2);
        let mut cache = SceneEvaluationCache {
            robrun_views: Some(DICTIONARY),
            ..Default::default()
        };
        let listed = [entity(1), entity(2)];
        assert_eq!(evaluate(&memory, &mut cache, &listed, 0).len(), 1);
        assert_eq!(evaluate(&memory, &mut cache, &listed, 1).len(), 2);
    }

    #[test]
    fn failed_cached_sample_is_evicted_and_remapped_after_backoff() {
        let mut memory = RigMemory::new();
        memory.add_view(1);
        let mut cache = SceneEvaluationCache {
            robrun_views: Some(DICTIONARY),
            ..Default::default()
        };
        let listed = [entity(1)];
        assert_eq!(evaluate(&memory, &mut cache, &listed, 0).len(), 1);
        memory.break_sample(1);
        assert!(evaluate(&memory, &mut cache, &listed, 1).is_empty());
        assert!(!cache.robrun_rigs.contains_key(&entity(1)));
        memory.restore_sample(1);
        assert!(evaluate(&memory, &mut cache, &listed, 2).is_empty());
        assert_eq!(evaluate(&memory, &mut cache, &listed, 101).len(), 1);
    }

    #[test]
    fn cached_sample_survives_dictionary_read_failure() {
        let mut memory = RigMemory::new();
        memory.add_view(1);
        let mut cache = SceneEvaluationCache {
            robrun_views: Some(DICTIONARY),
            ..Default::default()
        };
        let listed = [entity(1)];
        assert_eq!(evaluate(&memory, &mut cache, &listed, 0).len(), 1);
        cache.robrun_views = None;
        assert_eq!(evaluate(&memory, &mut cache, &listed, 1).len(), 1);
        assert_eq!(cache.robrun_views, None);
    }

    #[test]
    fn roster_and_view_changes_invalidate_cached_rigs() {
        let mut memory = RigMemory::new();
        memory.add_view(1);
        let mut cache = SceneEvaluationCache {
            robrun_views: Some(DICTIONARY),
            ..Default::default()
        };
        let listed = [entity(1)];
        assert_eq!(evaluate(&memory, &mut cache, &listed, 0).len(), 1);
        assert!(evaluate(&memory, &mut cache, &[], 1).is_empty());
        assert!(cache.robrun_rigs.is_empty());

        assert_eq!(evaluate(&memory, &mut cache, &listed, 2).len(), 1);
        memory.add_entity(2);
        memory.remove_view(1);
        let changed_roster = [entity(1), entity(2)];
        assert!(evaluate(&memory, &mut cache, &changed_roster, 3).is_empty());
        assert!(cache.robrun_rigs.is_empty());
    }

    #[test]
    fn a_view_appearing_during_backoff_is_mapped_immediately() {
        let mut memory = RigMemory::new();
        memory.add_entity(1);
        memory.pointer(DICTIONARY + DICTIONARY_ENTRIES, ENTRIES);
        memory.put(DICTIONARY + DICTIONARY_COUNT, &0i32.to_le_bytes());
        let mut cache = SceneEvaluationCache {
            robrun_views: Some(DICTIONARY),
            ..Default::default()
        };
        let listed = [entity(1)];
        assert!(evaluate(&memory, &mut cache, &listed, 0).is_empty());
        assert_eq!(cache.robrun_retries[&entity(1)].next_at, 100);
        memory.add_view(1);
        assert_eq!(evaluate(&memory, &mut cache, &listed, 1).len(), 1);
    }

    mod entity_fields {
        use super::*;

        const CLASSES: u64 = BASE + 0xa000;
        const OBJECTS: u64 = BASE + 0xe000;

        /// Makes `object` an instance of its own class, named `name`, with these fields.
        fn declare(memory: &mut RigMemory, slot: u64, object: u64, name: &str, fields: &[u32]) {
            let class = CLASSES + slot * 0x800;
            memory.pointer(object, class);
            memory.pointer(class + 0x10, class + 0x200);
            memory.put(class + 0x200, name.as_bytes());
            memory.pointer(class + 0x80, class + 0x240);
            memory.put(class + 0x11a, &(fields.len() as u16).to_le_bytes());
            for (index, offset) in fields.iter().enumerate() {
                let field = class + 0x240 + index as u64 * 0x28;
                memory.pointer(field + 0x10, class);
                memory.put(field + 0x18, &offset.to_le_bytes());
            }
        }

        /// A rig that is reachable only through entity 1 -> state -> view.
        fn nested() -> RigMemory {
            let mut memory = RigMemory::new();
            memory.add_view(1);
            memory.remove_view(1);
            declare(&mut memory, 0, entity(1), "aoy", &[0x58]);
            memory.pointer(entity(1) + 0x58, OBJECTS);
            declare(&mut memory, 1, OBJECTS, "rzc", &[0x18]);
            memory.pointer(OBJECTS + 0x18, RigMemory::view(1));
            declare(&mut memory, 2, RigMemory::view(1), "view", &[0x20]);
            memory
        }

        fn resolve(memory: &RigMemory) -> Option<RobRunRig> {
            robrun_resolve_entity_rig(memory, 1, entity(1), &HashMap::new(), &[])
        }

        fn cache() -> SceneEvaluationCache {
            SceneEvaluationCache {
                robrun_views: Some(DICTIONARY),
                ..Default::default()
            }
        }

        #[test]
        fn declared_fields_lead_to_a_nested_view() {
            let rig = resolve(&nested()).unwrap();
            assert_eq!((rig.id, rig.view), (1, RigMemory::view(1)));
        }

        #[test]
        fn a_referenced_component_reaches_the_rig_of_its_owner() {
            let mut memory = nested();
            // The view-specific chain is absent, but the intermediate object is a Unity Component.
            memory.pointer(RigMemory::view(1) + 0x20, 0);
            let native = RigMemory::rig(1) + 0x800;
            let object = RigMemory::rig(1) + 0x1800;
            let components = RigMemory::rig(1) + 0x2800;
            memory.pointer(OBJECTS + 0x10, native);
            memory.pointer(object + 0x20, components);
            memory.put(object + 0x30, &1i32.to_le_bytes());
            memory.pointer(components + 8, native);

            let rig = resolve(&memory).unwrap();
            assert_eq!((rig.id, rig.view), (1, 0));
            assert_eq!(rig.bones.address, RigMemory::rig(1));
        }

        #[test]
        fn fields_of_a_parent_class_are_followed() {
            let mut memory = nested();
            let parent = CLASSES + 0x800;
            declare(&mut memory, 3, OBJECTS, "derived", &[]);
            memory.pointer(CLASSES + 3 * 0x800 + 0x58, parent);
            assert!(resolve(&memory).is_some());
        }

        #[test]
        fn cycles_scalars_and_nulls_are_skipped() {
            let mut memory = nested();
            declare(
                &mut memory,
                1,
                OBJECTS,
                "rzc",
                &[0x8, 0x10, 0x18, 0x20, 0x28, 0x30, 0x34, u32::MAX],
            );
            memory.pointer(OBJECTS + 0x10, entity(1));
            memory.pointer(OBJECTS + 0x20, OBJECTS);
            memory.pointer(OBJECTS + 0x28, 0x3f80_0000_3f80_0000);
            memory.pointer(OBJECTS + 0x30, u64::MAX);
            assert!(resolve(&memory).is_some());
            memory.pointer(OBJECTS + 0x18, 0);
            assert!(resolve(&memory).is_none());
        }

        #[test]
        fn a_second_object_of_the_same_class_is_followed() {
            let mut memory = nested();
            declare(&mut memory, 0, entity(1), "aoy", &[0x50, 0x58]);
            memory.pointer(entity(1) + 0x50, OBJECTS + 0x100);
            memory.pointer(OBJECTS + 0x100, CLASSES + 0x800);
            assert!(resolve(&memory).is_some());
        }

        #[test]
        fn another_entity_is_not_followed() {
            let mut memory = nested();
            memory.pointer(entity(2), CLASSES);
            memory.pointer(entity(2) + 0x58, entity(1));
            memory.pointer(entity(1) + 0x58, OBJECTS);
            assert!(
                robrun_resolve_entity_rig(&memory, 2, entity(2), &HashMap::new(), &[]).is_none()
            );
        }

        #[test]
        fn a_transient_dictionary_failure_keeps_the_backoff() {
            let mut memory = nested();
            memory.pointer(RigMemory::entry(1) + 16, RigMemory::view(1));
            memory.break_sample(1);
            let mut cache = cache();
            assert!(evaluate(&memory, &mut cache, &[entity(1)], 0).is_empty());
            memory.restore_sample(1);
            memory.put(DICTIONARY + DICTIONARY_COUNT, &(-1i32).to_le_bytes());
            assert!(evaluate(&memory, &mut cache, &[entity(1)], 1).is_empty());
            assert_eq!(evaluate(&memory, &mut cache, &[entity(1)], 100).len(), 1);
        }

        #[test]
        fn undeclared_pointers_are_not_followed() {
            let mut memory = nested();
            declare(&mut memory, 1, OBJECTS, "rzc", &[0x10]);
            assert!(resolve(&memory).is_none());

            let mut memory = nested();
            declare(&mut memory, 2, RigMemory::view(1), "view", &[0x28]);
            assert!(resolve(&memory).is_none());

            let mut memory = nested();
            memory.pointer(RigMemory::view(1), 0);
            assert!(resolve(&memory).is_none());
        }

        #[test]
        fn strings_arrays_and_mismatched_fields_are_rejected() {
            for name in ["String", "rzc[]"] {
                let mut memory = nested();
                declare(&mut memory, 1, OBJECTS, name, &[0x18]);
                assert!(resolve(&memory).is_none(), "{name}");
            }
            let mut memory = nested();
            let class = CLASSES + 0x800;
            memory.pointer(class + 0x18, class + 0x220);
            memory.put(class + 0x220, b"System.Collections");
            assert!(resolve(&memory).is_none());

            let mut memory = nested();
            memory.pointer(class + 0x240 + 0x10, CLASSES);
            assert!(resolve(&memory).is_none());
        }

        #[test]
        fn the_search_stops_at_three_references() {
            for (links, found) in [(2, true), (3, false)] {
                let mut memory = nested();
                for link in 0..links {
                    let object = OBJECTS + link * 0x100;
                    let next = if link + 1 == links {
                        RigMemory::view(1)
                    } else {
                        object + 0x100
                    };
                    declare(&mut memory, 3 + link, object, "link", &[0x18]);
                    memory.pointer(object + 0x18, next);
                }
                assert_eq!(resolve(&memory).is_some(), found, "{links}");
            }
        }

        #[test]
        fn the_search_stops_after_64_objects() {
            for (before, found) in [(63u64, true), (64, false)] {
                let mut memory = nested();
                let fields: Vec<u32> = (0..=before as u32).map(|at| 0x40 + at * 8).collect();
                // Slot 5 is the last one used, as this class's fields run past one slot.
                declare(&mut memory, 5, entity(1), "aoy", &fields);
                for at in 0..before {
                    memory.pointer(entity(1) + 0x40 + at * 8, OBJECTS + 0x800 + at * 8);
                }
                memory.pointer(entity(1) + 0x40 + before * 8, RigMemory::view(1));
                assert_eq!(resolve(&memory).is_some(), found, "{before}");
            }
        }

        #[test]
        fn an_entity_without_a_dictionary_view_uses_its_fields() {
            let memory = nested();
            let mut cache = cache();
            for now in 0..2 {
                assert_eq!(evaluate(&memory, &mut cache, &[entity(1)], now).len(), 1);
            }
            assert_eq!(cache.robrun_rigs[&entity(1)].view, 0);
        }

        /// Entity 9 has no rig, so listing it keeps every frame past the all-cached return.
        #[test]
        fn a_rig_from_fields_is_kept_until_the_dictionary_has_a_view() {
            let mut memory = nested();
            memory.add_entity(9);
            let listed = [entity(1), entity(9)];
            let mut cache = cache();
            for now in 0..3 {
                let poses = evaluate(&memory, &mut cache, &listed, now);
                assert!(poses.contains_key(&entity(1)), "{now}");
                assert_eq!(cache.robrun_rigs[&entity(1)].view, 0);
            }
            memory.pointer(RigMemory::entry(1) + 16, RigMemory::view(1));
            assert_eq!(evaluate(&memory, &mut cache, &listed, 3).len(), 1);
            assert_eq!(cache.robrun_rigs[&entity(1)].view, RigMemory::view(1));
        }

        #[test]
        fn an_unavailable_dictionary_allows_fields_and_keeps_mapped_rigs() {
            let mut memory = nested();
            memory.add_entity(9);
            memory.pointer(RigMemory::entry(1) + 16, RigMemory::view(1));
            let listed = [entity(1), entity(9)];
            let mut cache = cache();
            evaluate(&memory, &mut cache, &listed, 0);
            memory.put(DICTIONARY + DICTIONARY_COUNT, &(-1i32).to_le_bytes());
            evaluate(&memory, &mut cache, &listed, 1);
            assert_eq!(cache.robrun_rigs[&entity(1)].view, RigMemory::view(1));

            // A new id is seen without the dictionary, and the rig is found again.
            memory.put(entity(1) + 0x38, &5i32.to_le_bytes());
            evaluate(&memory, &mut cache, &listed, 2);
            let rig = &cache.robrun_rigs[&entity(1)];
            assert_eq!((rig.id, rig.view), (5, 0));
        }

        #[test]
        fn a_failed_search_backs_off() {
            let mut memory = nested();
            memory.pointer(OBJECTS + 0x18, 0);
            let mut cache = cache();
            assert!(evaluate(&memory, &mut cache, &[entity(1)], 0).is_empty());
            memory.pointer(OBJECTS + 0x18, RigMemory::view(1));
            assert!(evaluate(&memory, &mut cache, &[entity(1)], 99).is_empty());
            assert_eq!(evaluate(&memory, &mut cache, &[entity(1)], 100).len(), 1);
        }

        #[test]
        fn dictionary_views_go_first_and_are_never_borrowed() {
            let mut memory = nested();
            memory.add_view(2);
            let listed = [entity(1), entity(2)];
            let mut cache = cache();
            let poses = evaluate(&memory, &mut cache, &listed, 0);
            assert!(poses.len() == 1 && poses.contains_key(&entity(2)));
            assert_eq!(evaluate(&memory, &mut cache, &listed, 1).len(), 2);

            memory.pointer(OBJECTS + 0x18, RigMemory::view(2));
            declare(&mut memory, 3, RigMemory::view(2), "view", &[0x20]);
            let views = HashMap::from([(2, RigMemory::view(2))]);
            assert!(resolve(&memory).is_some());
            assert!(robrun_resolve_entity_rig(&memory, 1, entity(1), &views, &[]).is_none());
        }

        const BATTLE: u64 = BASE + 0x3000;
        const CAMERA: u64 = BASE + 0x3400;
        const WORLD: u64 = BASE + 0x3500;
        const ROSTER: u64 = BASE + 0x3600;
        const LINKS: [(u32, u32); 2] = [(0, 1), (1, 2)];

        fn floats(values: &[f32]) -> Vec<u8> {
            values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect()
        }

        /// A battle with a camera and entity 1, whose rig is reachable through its fields.
        fn battle() -> RigMemory {
            let mut memory = nested();
            memory.pointer(BATTLE + 0x60, WORLD);
            memory.pointer(WORLD + 0x18, ROSTER);
            memory.put(ROSTER + DICTIONARY_COUNT, &1i32.to_le_bytes());
            memory.pointer(ROSTER + DICTIONARY_ENTRIES, ROSTER + 0x40);
            memory.pointer(ROSTER + 0x40 + DICTIONARY_FIRST + 16, entity(1));
            memory.pointer(BATTLE + 0x360, CAMERA);
            memory.put(CAMERA + ROBRUN_UP, &floats(&[0.0, 1.0, 0.0]));
            memory.put(CAMERA + ROBRUN_FORWARD, &floats(&[0.0, 0.0, 1.0]));
            memory.put(CAMERA + ROBRUN_POSITION, &floats(&[0.0, 3.0, 0.0]));
            memory.put(CAMERA + ROBRUN_RIGHT, &floats(&[1.0, 0.0, 0.0]));
            memory
        }

        /// Puts entity 1 where its rig is drawn. This overwrites the reference to its view, so
        /// the rig can be found only by its position.
        fn only_position(memory: &mut RigMemory) {
            memory.put(OBJECTS + 0x10, &floats(&[2.0, 4.0, 6.0]));
            assert!(resolve(memory).is_none());
        }

        fn visual(links: Option<Location>) -> VisualStatus {
            let mut roles = vec![
                ready(
                    "view_matrix",
                    Location::Offset { offset: 0 },
                    Some(ROBRUN_CAMERA),
                ),
                ready(
                    "entity_list",
                    Location::Offset { offset: 0 },
                    Some(ROBRUN_ENTITIES),
                ),
                ready("list_stride", Location::Stride { stride: 8 }, None),
                ready(
                    "world_position",
                    Location::ComponentPath {
                        offsets: vec![0x58, 0x10],
                    },
                    Some(BONE_TYPE),
                ),
                ready(
                    "skeleton_root",
                    Location::Offset { offset: 0 },
                    Some(ROBRUN_RIG),
                ),
            ];
            roles.extend(links.map(|links| ready("bone_links", links, None)));
            VisualStatus {
                status: "READY",
                feature: Feature::Overlay,
                visibility: "READY",
                features: vec![],
                missing: vec![],
                invalid: vec![],
                roles,
            }
        }

        /// The only entity of a frame of a recipe with these bone links.
        fn scene(
            memory: &RigMemory,
            links: Option<Location>,
            cache: &mut SceneEvaluationCache,
        ) -> SceneEntity {
            let visual = visual(links);
            let stamp = FrameStamp {
                sequence: 0,
                timestamp_ms: 0,
            };
            let mut frame =
                evaluate_scene_at_cached(memory, &visual, 800, 400, 4, stamp, cache).unwrap();
            assert_eq!((frame.entities.len(), frame.errors.len()), (1, 0));
            frame.entities.remove(0)
        }

        /// The battle is known and is not looked up again, as this memory has no UnityEntry.
        fn battle_cache() -> SceneEvaluationCache {
            SceneEvaluationCache {
                robrun_battle: Some(BATTLE),
                robrun_battle_refresh_at: u64::MAX,
                ..cache()
            }
        }

        #[test]
        fn an_entity_resolves_its_owned_candidate_root() {
            let memory = battle();
            let mut cache = battle_cache();
            let native =
                candidate_native_at_cached(&memory, &visual(replayed()), entity(1), &mut cache)
                    .unwrap();
            assert_eq!(native, RigMemory::rig(1) + 0x800);
        }

        fn replayed() -> Option<Location> {
            Some(Location::Links {
                links: LINKS.into(),
                joint_names: Vec::new(),
            })
        }

        fn assert_rig(found: &SceneEntity) {
            assert_eq!(found.world.address, RigMemory::rig(1));
            assert_eq!(found.bones.len(), ROBRUN_JOINT_NAMES.len());
            for (index, bone) in found.bones.iter().enumerate() {
                // Every other joint is a child of the first one, with the same local position.
                let expected = if index == 0 {
                    [1.0, 2.0, 3.0]
                } else {
                    [2.0, 4.0, 6.0]
                };
                assert_eq!(bone.index as usize, index);
                assert_eq!(bone.raw.as_ref().unwrap().bytes, floats(&expected));
                assert_eq!(bone.status, ProjectionStatus::OnScreen);
            }
        }

        #[test]
        fn replayed_links_use_the_rig_of_the_owner_without_a_native_search() {
            let memory = battle();
            let mut cache = battle_cache();
            // The second frame samples the cached rig.
            for _ in 0..2 {
                let found = scene(&memory, replayed(), &mut cache);
                assert_rig(&found);
                assert_eq!(found.bone_links, LINKS);
                assert!(cache.robrun_native_rigs.is_none());
            }

            // The view of the dictionary is the other direct route.
            let mut memory = battle();
            memory.pointer(RigMemory::entry(1) + 16, RigMemory::view(1));
            let mut cache = battle_cache();
            assert_rig(&scene(&memory, replayed(), &mut cache));
            assert_eq!(cache.robrun_rigs[&entity(1)].view, RigMemory::view(1));
            assert!(cache.robrun_native_rigs.is_none());
        }

        #[test]
        fn replayed_joint_names_replace_the_default_unity_names() {
            let mut memory = battle();
            memory.put(RigMemory::rig(1) + 0x2000 + 4 * 0x40, b"corrected_head\0");
            let mut joint_names = vec![None; 22];
            joint_names[4] = Some("corrected_head".into());
            let names = robrun_joint_names(&joint_names);
            assert!(
                unity::map_candidate_bones(
                    &memory,
                    RigMemory::rig(1) + 0x800,
                    &names,
                    &ROBRUN_OPTIONAL_JOINTS,
                )
                .is_some()
            );
            let links = Some(Location::Links {
                links: LINKS.into(),
                joint_names,
            });
            let mut cache = battle_cache();
            assert_rig(&scene(&memory, links, &mut cache));
        }

        #[test]
        fn replayed_joint_names_keep_an_optional_joint_optional() {
            let mut memory = battle();
            memory.put(RigMemory::rig(1) + 0x2000 + 4 * 0x40, b"corrected_head\0");
            memory.put(RigMemory::rig(1) + 0x2000 + 5 * 0x40, &[0]);
            let mut joint_names = vec![None; 22];
            joint_names[4] = Some("corrected_head".into());
            let links = Some(Location::Links {
                links: LINKS.into(),
                joint_names,
            });
            let mut cache = battle_cache();
            let found = scene(&memory, links, &mut cache);
            assert_eq!(found.bones.len(), ROBRUN_JOINT_NAMES.len() - 1);
            assert!(found.bones.iter().any(|bone| bone.index == 4));
        }

        #[test]
        fn only_a_recipe_without_links_falls_back_to_native_rigs() {
            let mut memory = battle();
            let candidate = robrun_map_rig(&memory, 1, RigMemory::view(1), &[])
                .unwrap()
                .bones;
            only_position(&mut memory);
            for (links, native) in [
                (replayed(), false),
                (None, true),
                (Some(Location::Absent), true),
                (
                    Some(Location::Links {
                        links: vec![],
                        joint_names: Vec::new(),
                    }),
                    true,
                ),
            ] {
                // The search leaves its result in the cache, here an empty one without a module.
                let mut cache = battle_cache();
                assert!(scene(&memory, links.clone(), &mut cache).bones.is_empty());
                assert_eq!(cache.robrun_native_rigs.is_some(), native, "{links:?}");
                assert!(cache.robrun_retries.contains_key(&entity(1)));

                // A candidate at the position of the entity is matched only by the fallback.
                let mut cache = SceneEvaluationCache {
                    robrun_native_rigs: Some(vec![candidate.clone()]),
                    ..battle_cache()
                };
                let found = scene(&memory, links.clone(), &mut cache);
                if native {
                    assert_rig(&found);
                } else {
                    assert!(found.bones.is_empty());
                    assert!(cache.robrun_rigs.is_empty());
                }
            }
        }

        #[test]
        fn the_direct_helper_still_falls_back_to_native_rigs() {
            let mut memory = battle();
            let candidate = robrun_map_rig(&memory, 1, RigMemory::view(1), &[])
                .unwrap()
                .bones;
            only_position(&mut memory);
            let mut cache = SceneEvaluationCache {
                robrun_native_rigs: Some(vec![candidate]),
                ..cache()
            };
            assert_eq!(evaluate(&memory, &mut cache, &[entity(1)], 0).len(), 1);
        }
    }
}
