//! Read and write target memory through a root. The harness never injects or hooks.

pub mod classify;
pub mod driver;
pub mod evaluate;
pub mod roots;
pub mod scene;
pub mod snapshot;
pub mod trace;
pub mod value;

pub use classify::{SceneFailure, classify_scene};
pub use driver::{DriverConfig, DriverRoot};
pub use evaluate::{
    EvaluatedRole, FrameStamp, SceneFrame, evaluate_role, evaluate_scene, evaluate_scene_at,
};
pub use roots::ce::{CeClient, CePipeTransport, CeRoot, CeTransport};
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
pub use trace::{TraceOutcome, WriteSite, trace_writer_with_ce};
pub use value::{DecodedValue, decode, encode, parse_path_offsets};
