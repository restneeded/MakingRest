//! Static analysis for the workbench. Nothing here attaches to a target: inspection,
//! disassembly, signatures, and xrefs read files; `sig find` takes an already-open root.

pub mod clr;
pub mod die;
pub mod disasm;
pub mod ghidra;
mod jobs;
pub mod pe;
pub mod process;
pub mod relocate;
pub mod restdecomp;
pub mod signature;
pub mod trace;
pub mod unreal;
pub mod xref;

pub use die::{DieReport, parse_die_json, run_die};
pub use disasm::{DisasmReport, InstructionInfo, disasm};
pub use ghidra::{
    FUNCTION_INDEX_CAP, GHIDRA_CACHE_VERSION, GhidraCounters, GhidraFunction, GhidraIndex,
    GhidraSession, GhidraTool, NoFunctionAtRva, XrefRow, export_all, parse_export, parse_index,
    parse_xrefs, parse_xrefs_batch, run_decompile,
};
pub use pe::{Export, ImportDll, PeFile, PeSection, inspect};
pub use relocate::{relocate_signatures, same_file, signature_scan, stored_path};
pub use restdecomp::{RestDecomp, RestDecompError};
pub use signature::{
    Signature, find_all, find_unique, make_signature, make_signature_from_file, parse_pattern,
    scan_live, scan_module, signature_to_hex,
};
pub use trace::xref_hint;
pub use xref::{Xref, call_xrefs, direct_call_xrefs, rip_relative_xrefs};
