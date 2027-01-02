//! Finds the instruction that made an access from the code around a stopped thread.

use super::reduce::InstructionSource;
use super::{NativeAccess, NativeHit, NativeWatchPlan, REGISTER_NAMES};
use capstone::arch::x86::{X86OpMem, X86OperandType};
use capstone::prelude::*;
use capstone::{Insn, RegId};
use makingrest_wbcore::{TypedFailure, WbResult};

/// An instruction that fits the access.
pub(super) struct Found {
    pub address: u64,
    pub bytes: Vec<u8>,
    pub text: String,
    pub source: InstructionSource,
    pub access: Option<NativeAccess>,
    /// Where the operand points, if the registers still tell.
    pub accessed: Option<u64>,
    /// The index and the value of the operand's base register, if it still has its value.
    pub base: Option<(usize, u64)>,
}

pub(super) struct Decoder(Capstone);

impl Decoder {
    pub fn new() -> WbResult<Self> {
        Capstone::new()
            .x86()
            .mode(arch::x86::ArchMode::Mode64)
            .detail(true)
            .build()
            .map(Self)
            .map_err(|e| {
                TypedFailure::new(
                    "DisassemblerFailed",
                    format!("could not start the disassembler: {e}"),
                    "report this as a bug",
                )
            })
    }

    pub fn find(&self, hit: &NativeHit, plan: &NativeWatchPlan) -> Option<Found> {
        if plan.access() == NativeAccess::Execute {
            self.at_rip(hit)
        } else {
            self.before_rip(hit, plan)
        }
    }

    /// An execute watch stops before the instruction.
    fn at_rip(&self, hit: &NativeHit) -> Option<Found> {
        let decoded = self
            .0
            .disasm_count(&hit.code_after, hit.registers.rip, 1)
            .ok()?;
        let insn = decoded.iter().next()?;
        Some(Found {
            source: InstructionSource::AtRip,
            access: Some(NativeAccess::Execute),
            accessed: Some(insn.address()),
            base: None,
            ..described(insn)
        })
    }

    /// A data watch stops after the instruction. x86 code cannot be read backwards, so each
    /// length is tried, and one counts only if its operand points at what is watched. Of
    /// several the longest is taken: the shorter ones are the same without its prefixes.
    fn before_rip(&self, hit: &NativeHit, plan: &NativeWatchPlan) -> Option<Found> {
        let mut overwritten = None;
        for len in (1..=hit.code_before.len().min(15)).rev() {
            let code = &hit.code_before[hit.code_before.len() - len..];
            let Ok(decoded) =
                self.0
                    .disasm_count(code, hit.registers.rip.wrapping_sub(len as u64), 1)
            else {
                continue;
            };
            let Some(insn) = decoded.iter().next().filter(|insn| insn.len() == len) else {
                continue;
            };
            match self.operand(insn, hit, plan) {
                Some(found) if found.source == InstructionSource::OperandMatches => {
                    return Some(found);
                }
                Some(found) => {
                    overwritten.get_or_insert(found);
                }
                None => {}
            }
        }
        overwritten
    }

    fn operand(&self, insn: &Insn, hit: &NativeHit, plan: &NativeWatchPlan) -> Option<Found> {
        let mnemonic = insn.mnemonic()?;
        // These have a memory operand that they do not access.
        if mnemonic == "lea" || mnemonic.starts_with("nop") || mnemonic.starts_with("prefetch") {
            return None;
        }
        let detail = self.0.insn_detail(insn).ok()?;
        let arch = detail.arch_detail();
        let operands: Vec<_> = arch.x86()?.operands().collect();
        let written: Vec<usize> = operands
            .iter()
            .filter(|operand| operand.access.is_some_and(|access| access.is_writable()))
            .filter_map(|operand| match operand.op_type {
                X86OperandType::Reg(reg) => self.general(reg),
                _ => None,
            })
            .collect();
        for operand in &operands {
            let X86OperandType::Mem(memory) = &operand.op_type else {
                continue;
            };
            let access = operand.access.and_then(|access| {
                match (access.is_readable(), access.is_writable()) {
                    (true, true) => Some(NativeAccess::ReadWrite),
                    (true, false) => Some(NativeAccess::Read),
                    (false, true) => Some(NativeAccess::Write),
                    (false, false) => None,
                }
            });
            let base = self.general(memory.base());
            let index = self.general(memory.index());
            if [base, index]
                .into_iter()
                .flatten()
                .any(|r| written.contains(&r))
            {
                return Some(Found {
                    source: InstructionSource::OperandOverwritten,
                    access,
                    accessed: None,
                    base: None,
                    ..described(insn)
                });
            }
            if let Some(address) = self.effective(memory, hit)
                && plan.overlaps(address, u64::from(operand.size))
            {
                return Some(Found {
                    source: InstructionSource::OperandMatches,
                    access,
                    accessed: Some(address),
                    base: base.map(|index| (index, hit.registers.general[index])),
                    ..described(insn)
                });
            }
        }
        None
    }

    /// Where a memory operand points. `None` if that depends on more than the registers.
    fn effective(&self, memory: &X86OpMem, hit: &NativeHit) -> Option<u64> {
        if matches!(
            self.0.reg_name(memory.segment()).as_deref(),
            Some("fs" | "gs")
        ) {
            return None;
        }
        let value = |reg: RegId| match self.0.reg_name(reg).as_deref() {
            None => Some(0),
            // The stopped thread is at the next instruction, which is what this is relative to.
            Some("rip") => Some(hit.registers.rip),
            Some("riz") => Some(0),
            Some(name) => {
                let index = REGISTER_NAMES.iter().position(|known| *known == name)?;
                Some(hit.registers.general[index])
            }
        };
        Some(
            value(memory.base())?
                .wrapping_add(value(memory.index())?.wrapping_mul(memory.scale() as u64))
                .wrapping_add(memory.disp() as u64),
        )
    }

    /// The general register that `reg` is or is part of.
    fn general(&self, reg: RegId) -> Option<usize> {
        let name = self.0.reg_name(reg)?;
        if let Some(index) = REGISTER_NAMES.iter().position(|known| *known == name) {
            return Some(index);
        }
        if let Some(number) = name.strip_prefix('r') {
            return number
                .trim_end_matches(['d', 'w', 'b'])
                .parse()
                .ok()
                .filter(|index| (8..16).contains(index));
        }
        let parts: [&[&str]; 8] = [
            &["eax", "ax", "al", "ah"],
            &["ecx", "cx", "cl", "ch"],
            &["edx", "dx", "dl", "dh"],
            &["ebx", "bx", "bl", "bh"],
            &["esp", "sp", "spl"],
            &["ebp", "bp", "bpl"],
            &["esi", "si", "sil"],
            &["edi", "di", "dil"],
        ];
        parts
            .iter()
            .position(|names| names.contains(&name.as_str()))
    }
}

fn described(insn: &Insn) -> Found {
    let text = [insn.mnemonic(), insn.op_str()]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Found {
        address: insn.address(),
        bytes: insn.bytes().to_vec(),
        text,
        source: InstructionSource::AtRip,
        access: None,
        accessed: None,
        base: None,
    }
}
