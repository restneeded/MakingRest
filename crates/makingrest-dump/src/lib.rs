//! Engine dumps: a normalized class/field model plus adapters for external dumpers.
//! No title-specific structs live in Rust; offsets always carry a source and confidence.

pub mod adapters;
pub mod cs2_dumper;
pub mod idamap;
pub mod il2cpp;
pub mod import;
pub mod jmap;
pub mod model;
pub mod named_offsets;
pub mod objectdump;
pub mod registry;
pub mod roblox;
pub mod source2;
pub mod source2_roots;
pub mod unity_assets;
pub mod unity_rig;
pub mod usmap;
mod zstd;

pub use import::{
    Applied, apply_to_db, import_file, import_json, import_text, number_type, split_type,
    value_type,
};
pub use model::{Class, EngineModel, EnumDef, Field, Method, Parents, simple_name};
