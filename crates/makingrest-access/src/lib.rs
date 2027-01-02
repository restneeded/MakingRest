//! Read and write target memory through a root. The harness never injects or hooks. The optional
//! [`native_probe`] attaches as a debugger for a short time, and nothing else needs it.

pub mod classify;
pub mod collision;
pub mod compare;
pub mod driver;
pub mod evaluate;
pub mod indexed_entity;
pub mod managed_paths;
pub mod managed_refs;
pub mod managed_snapshot;
pub mod managed_watch;
pub mod native_probe;
pub mod property;
pub mod roblox_runtime;
pub mod roots;
pub mod scene;
pub mod snapshot;
pub mod tournament;
pub mod trace;
pub mod ui_tree;
pub mod unity;
pub mod unreal_object;
pub mod unreal_replication;
pub mod value;

pub use classify::{SceneFailure, classify_scene};
pub use collision::{
    BodyAttachment, BodyProvenance, BoneAcceptance, BoneSnapshot, CollisionBody, CollisionBone,
    CollisionFilter, CollisionFrame, CollisionOwner, CollisionPurpose, CollisionRecording,
    CollisionRejection, CollisionRejectionReason, CollisionShape, CollisionSpace,
    CollisionTransform, FrameRead, FrameSpace, FrameThread, MaskRule, PairState, PlacedShape,
    PoseSource, ReduceOptions, ReducedFrame, RejectedBody, RejectedPart, Rotation, ShapeAxis,
    TransformedBody, parse_collision_recording, reduce_collision,
};
pub use compare::{
    ComparePage, ComparePlan, Comparison, Tape, TapeLabels, TargetIdentity, TimedSample,
    compare_bases, compare_tape, record_bases,
};
pub use evaluate::{
    EvaluatedRole, FrameStamp, SceneEvaluationCache, SceneFrame, evaluate_role, evaluate_scene,
    evaluate_scene_at, evaluate_scene_at_cached,
};
pub use indexed_entity::{
    IndexedEntity, IndexedLayout, indexed_minidump_unsupported, resolve_indexed,
};
pub use managed_paths::{ManagedPath, ManagedPaths, PathGap, PathHop, managed_paths};
pub use managed_refs::{
    EdgeKind, ManagedRefs, NodeState, RefEdge, RefNode, check_ref_depth, managed_refs,
};
pub use managed_snapshot::{
    ManagedChange, ManagedDiff, ManagedSnapshot, PathStep, diff_managed, managed_snapshot,
};
pub use managed_watch::{ManagedWatch, WatchEvent, WatchFrame, WatchPlan, watch_managed};
pub use native_probe::{
    NativeAccess, NativeProbe, NativeWatch, NativeWatchPlan, StopReason, native_probe_unsupported,
    open_entry_probe, open_native_probe, watch_native,
};
pub use property::{
    ActionExpectation, Direction, PropertyCandidate, PropertyChange, PropertyClass,
    PropertyFinding, PropertyGroup, PropertyOutcome, PropertyRejection, PropertyReport,
    PropertyRequest, PropertySemantic, PropertyType, classify_properties,
};
pub use roblox_runtime::{
    RobloxCamera, RobloxCharacter, RobloxLayout, read_roblox_camera, read_roblox_character,
    roblox_minidump_unsupported,
};
pub use roots::process::ProcessRoot;
pub use roots::{
    AttemptOutcome, AttemptStage, KnownBytes, MemoryAccess, ModuleInfo, ProviderAttempt,
    ProviderId, ProviderStatus, Region, RootInfo, find_module, module_rva, open_auto, open_local,
    probe_local, read_at, read_string, read_value_at, resolve_address, resolve_pointer_path,
    write_at,
};
pub use snapshot::{
    Change, DiffFilter, DiffResult, LaunchMatch, NoChange, Snapshot, SnapshotRegion, diff, snapshot,
};
pub use tournament::{
    Candidate, CandidateKind, Rejection, RejectionReason, TournamentOutcome, TournamentRequest,
    Winner, run_tournament,
};
pub use trace::{TraceOutcome, WriteSite};
pub use ui_tree::{
    EntityOnScreen, EntitySnapshot, HitRejection, HitShape, JoinOptions, LabelJoin, LabelOwner,
    NoOwnerReason, NodeVisibility, OwnerJoin, ReducedNode, RejectedHit, ScreenPick, ScreenRect,
    UiFocus, UiFrame, UiGeometry, UiRecording, UiSnapshot, UiText, UiTree, UiTreeNode, join_owners,
    parse_ui_recording, pick_screen, reduce_ui,
};
pub use unreal_object::{
    UnrealDiscoveredObject, UnrealLayout, UnrealObject, UnrealObjectFilter, UnrealObjectList,
    UnrealPage, UnrealRefs, UnrealSessionLayout, UnrealValue, inspect_unreal_object,
    list_unreal_objects, unreal_minidump_unsupported, unreal_refs,
};
pub use unreal_replication::{
    NetIdentity, NetObject, ObjectReplication, ReplicationEvent, ReplicationJoinOptions,
    ReplicationKind, ReplicationReport, ReplicationState, ReplicationTimeline, join_replication,
    parse_replication_binary, parse_replication_json,
};
pub use value::{DecodedValue, decode, encode, parse_path_offsets};
