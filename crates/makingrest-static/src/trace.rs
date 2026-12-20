//! Static fallback for writer traces: when the CE debugger cannot attach, the model still
//! gets the direct call and RIP-relative reference sites around the watched address.

use crate::pe::PeFile;
use crate::xref::{Xref, direct_call_xrefs, rip_relative_xrefs};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceHint {
    pub target_rva: u64,
    pub xrefs: Vec<Xref>,
}

/// All statically found references to `target_rva`.
pub fn xref_hint(pe: &PeFile, target_rva: u64) -> TraceHint {
    let mut xrefs = direct_call_xrefs(pe, target_rva);
    xrefs.extend(rip_relative_xrefs(pe, target_rva));
    xrefs.sort_by_key(|x| x.from_rva);
    xrefs.dedup_by_key(|x| x.from_rva);
    TraceHint { target_rva, xrefs }
}
