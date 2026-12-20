//! Capstone disassembly.

use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionInfo {
    pub address: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rva: Option<u64>,
    pub bytes: String,
    pub mnemonic: String,
    pub op_str: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisasmReport {
    pub arch: String,
    pub base: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_rva: Option<u64>,
    pub bytes: usize,
    pub instructions: Vec<InstructionInfo>,
}

/// Disassembles `bytes` at `address` in 64-bit or 32-bit x86 mode.
pub fn disasm(bytes: &[u8], address: u64, x64: bool) -> WbResult<DisasmReport> {
    use capstone::arch::BuildsCapstone;
    let cs = if x64 {
        capstone::Capstone::new()
            .x86()
            .mode(capstone::arch::x86::ArchMode::Mode64)
            .detail(false)
            .build()
    } else {
        capstone::Capstone::new()
            .x86()
            .mode(capstone::arch::x86::ArchMode::Mode32)
            .detail(false)
            .build()
    }
    .map_err(|e| {
        TypedFailure::new(
            "DisasmFailed",
            format!("could not initialize the disassembler: {e}"),
            "reinstall MakingRest",
        )
    })?;
    let insns = cs.disasm_all(bytes, address).map_err(|e| {
        TypedFailure::new(
            "DisasmFailed",
            format!("disassembly failed at 0x{address:x}: {e}"),
            "check that the bytes are x86/x64 code",
        )
    })?;
    let mut instructions = Vec::new();
    for insn in insns.iter() {
        let raw = insn.bytes();
        let mnemonic = insn.mnemonic().unwrap_or("").to_string();
        let op_str = insn.op_str().unwrap_or("").to_string();
        instructions.push(InstructionInfo {
            address: insn.address(),
            rva: None,
            bytes: makingrest_wbcore::ids::hex(raw),
            text: if op_str.is_empty() {
                mnemonic.clone()
            } else {
                format!("{mnemonic} {op_str}")
            },
            mnemonic,
            op_str,
        });
    }
    Ok(DisasmReport {
        arch: if x64 { "x64".into() } else { "x86".into() },
        base: address,
        module_rva: None,
        bytes: bytes.len(),
        instructions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_bytes_decode_byte_for_byte() {
        // mov [rsp+8], rbx
        let bytes = [0x48, 0x89, 0x5c, 0x24, 0x08];
        let report = disasm(&bytes, 0x140001000, true).unwrap();
        assert_eq!(report.instructions.len(), 1);
        let insn = &report.instructions[0];
        assert_eq!(insn.address, 0x140001000);
        assert_eq!(insn.bytes, "48895c2408");
        assert_eq!(insn.mnemonic, "mov");
        assert!(insn.op_str.contains("rsp"), "op_str = {}", insn.op_str);
        assert!(insn.text.starts_with("mov "));
    }

    #[test]
    fn a_ret_is_decoded() {
        let report = disasm(&[0xc3], 0x1000, true).unwrap();
        assert_eq!(report.instructions[0].mnemonic, "ret");
    }
}
