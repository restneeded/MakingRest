//! Binary DB crate for MakingRest's workbench.
//!
//! Facts are keyed by a binary's SHA-256 and a title-agnostic kind/key pair. Every write
//! adds a revision with provenance; old revisions and sources are never deleted. Engine
//! family and anti-cheat class are separate columns, never one combined enum.

pub mod brief;
pub mod diff;
pub mod export;
pub mod facts;
pub mod game_link;
pub mod prebuilt;
mod projection;
pub mod query;
pub mod reconcile;
pub mod registry;
pub mod restmemory;
pub mod schema;
mod shared;
pub mod stats;
pub mod store;
pub mod survival;
pub mod visual;

pub use diff::{DumpDiff, FieldChange, diff_structs};
pub use export::{ExportedFact, ImportReport};
pub use facts::{
    BinaryRow, Explain, FactRecord, FactRevision, FactWrite, SourceRecord, mark_stale,
};
pub use store::BinaryDb;
pub use survival::{CarryReport, carry_from_signatures, carry_missing_signatures};
pub use visual::{FactKey, Feature, RoleBinding, VisualStatus};
