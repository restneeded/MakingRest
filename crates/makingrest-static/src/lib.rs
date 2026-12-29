//! Static analysis for the workbench. Nothing here attaches to a target: inspection,
//! disassembly, signatures, and xrefs read files; `sig find` takes an already-open root.

pub mod clr;
pub mod die;
pub mod disasm;
pub mod pe;
pub mod process;
pub mod relocate;
pub mod signature;
pub mod trace;
pub mod xref;

pub use die::{DieReport, parse_die_json, run_die};
pub use disasm::{DisasmReport, InstructionInfo, disasm};
pub use pe::{Export, ImportDll, PeFile, PeSection, inspect};
pub use relocate::{
    relocate_signatures, relocate_signatures_from_copy, same_file, signature_scan, stored_path,
};
pub use signature::{
    Signature, find_all, find_unique, make_signature, make_signature_from_file, parse_pattern,
    scan_live, scan_module, signature_to_hex,
};
pub use trace::xref_hint;
pub use xref::{Xref, call_xrefs, direct_call_xrefs, rip_relative_xrefs};
