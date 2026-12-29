//! Xrefs: a fast direct-call scan and a RIP-relative scan of PE sections.

use crate::pe::PeFile;
use makingrest_wbcore::address::AddressRef;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Xref {
    /// The calling instruction's RVA.
    pub from_rva: u64,
    /// The target RVA.
    pub to_rva: u64,
    /// `call`, `jmp`, or `rip_relative`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl Xref {
    pub fn as_address_ref(&self, module: &str) -> AddressRef {
        AddressRef::module_rva(module, self.from_rva)
    }
}

/// Scans executable sections for direct `E8 rel32` calls and `E9 rel32` jumps to
/// `target_rva`, which catches the common case.
pub fn direct_call_xrefs(pe: &PeFile, target_rva: u64) -> Vec<Xref> {
    let mut out = Vec::new();
    for section in pe.sections.iter().filter(|s| s.executable) {
        let Some(raw) = pe.read_at_rva(section.rva, section.raw_size as usize) else {
            continue;
        };
        let base = section.rva;
        let mut i = 0usize;
        while i + 5 <= raw.len() {
            let op = raw[i];
            if op == 0xE8 || op == 0xE9 {
                let rel = i32::from_le_bytes(raw[i + 1..i + 5].try_into().unwrap());
                let from_rva = base + i as u64;
                let dest = (from_rva as i64 + 5 + rel as i64) as u64;
                if dest == target_rva {
                    out.push(Xref {
                        from_rva,
                        to_rva: target_rva,
                        kind: if op == 0xE8 { "call" } else { "jmp" }.into(),
                        source: Some("direct-scan".into()),
                    });
                }
                i += 5;
            } else {
                i += 1;
            }
        }
    }
    out.sort_by_key(|x| x.from_rva);
    out.dedup_by_key(|x| x.from_rva);
    out
}

/// Calls `direct_call_xrefs` and returns a typed failure when there are none? No: an
/// empty list is a valid answer for `static xrefs` (the symbol may only be data-referenced).
pub fn call_xrefs(pe: &PeFile, target_rva: u64) -> Vec<Xref> {
    direct_call_xrefs(pe, target_rva)
}

/// Naive `lea/mov` RIP-relative reference scan for a target RVA (common data references).
pub fn rip_relative_xrefs(pe: &PeFile, target_rva: u64) -> Vec<Xref> {
    let mut out = Vec::new();
    for section in pe.sections.iter().filter(|s| s.executable) {
        let Some(raw) = pe.read_at_rva(section.rva, section.raw_size as usize) else {
            continue;
        };
        let base = section.rva;
        let mut i = 0usize;
        while i + 7 <= raw.len() {
            let mut op_at = i;
            if matches!(raw[op_at], 0x48 | 0x4C | 0x40 | 0x44) && op_at + 1 < raw.len() {
                op_at += 1;
            }
            if matches!(raw[op_at], 0x8B | 0x89 | 0x8D | 0x3B | 0x39)
                && op_at + 6 <= raw.len()
                && (raw[op_at + 1] & 0xC7) == 0x05
            {
                let disp = i32::from_le_bytes(raw[op_at + 2..op_at + 6].try_into().unwrap());
                let next = base + (op_at + 6) as u64;
                let dest = (next as i64 + disp as i64) as u64;
                if dest == target_rva {
                    out.push(Xref {
                        from_rva: base + i as u64,
                        to_rva: target_rva,
                        kind: "rip_relative".into(),
                        source: Some("direct-scan".into()),
                    });
                    i += 7;
                    continue;
                }
            }
            i += 1;
        }
    }
    out
}
