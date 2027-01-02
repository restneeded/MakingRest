//! Turns the hits of a probe into a bounded report.

use super::instruction::{Decoder, Found};
use super::{
    MAX_NATIVE_CONTEXTS, MAX_NATIVE_CONTEXTS_PER_IP, MAX_NATIVE_EVENTS, NATIVE_STACK_SLOTS,
    NativeAccess, NativeHit, NativeRegisters, NativeWatchPlan, ProbeCoverage, RCX, REGISTER_NAMES,
    USER_END,
};
use crate::roots::{ModuleInfo, module_at};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Serialize, Serializer};
use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

/// How far below the address a register may point to count as the base of its object.
const NEAR_BASE: u64 = 0x1000;
/// The most callers a context shows.
const MAX_CALLERS: usize = 4;
/// The most thread ids a context shows.
const MAX_THREADS: usize = 8;

fn hex<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&format_args!("0x{value:x}"))
}

fn hex_option<S: Serializer>(value: &Option<u64>, serializer: S) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => hex(value, serializer),
        None => serializer.serialize_none(),
    }
}

fn hex_list<S: Serializer>(values: &[u64], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(values.iter().map(|value| format!("0x{value:x}")))
}

/// An address in code, and where that is in its module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodeAddress {
    #[serde(serialize_with = "hex")]
    pub address: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "hex_option")]
    pub rva: Option<u64>,
}

impl CodeAddress {
    fn new(address: u64, modules: &[ModuleInfo]) -> Self {
        let module = module_at(modules, address);
        Self {
            address,
            module: module.map(|module| module.name.clone()),
            rva: module.map(|module| address - module.base),
        }
    }
}

/// How the instruction is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionSource {
    /// The thread stopped at it.
    AtRip,
    /// It ends where the thread stopped, and its operand points at the watched bytes.
    OperandMatches,
    /// It ends where the thread stopped, but it loaded over a register of its own operand, so
    /// that it made the access is likely and not checked.
    OperandOverwritten,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstructionEvidence {
    #[serde(flatten)]
    pub at: CodeAddress,
    pub bytes: String,
    pub text: String,
    pub source: InstructionSource,
}

/// Why an address may be the base of the object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BaseSource {
    /// The base register of the accessing operand.
    MemoryOperand,
    /// A register that points a little below the accessed address.
    NearbyRegister,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BaseEvidence {
    pub register: &'static str,
    #[serde(serialize_with = "hex")]
    pub value: u64,
    /// The accessed address minus `value`.
    pub offset: i64,
    pub source: BaseSource,
}

/// A stack slot that points right after a call. Without unwind data a stale one is possible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallerEvidence {
    #[serde(flatten)]
    pub return_to: CodeAddress,
    pub stack_offset: usize,
}

/// The hits of one instruction with the same object and caller.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NativeContext {
    pub id: usize,
    pub hits: u64,
    pub first_us: u64,
    pub last_us: u64,
    pub threads: Vec<u32>,
    /// Where the thread stopped: after the instruction for data, at it for code.
    pub stopped_at: CodeAddress,
    /// `None` if no instruction before the stop fits, such as after a taken branch.
    pub instruction: Option<InstructionEvidence>,
    /// `None` if the instruction does not tell.
    pub access: Option<NativeAccess>,
    #[serde(serialize_with = "hex")]
    pub accessed_address: u64,
    /// Whether the address comes from the operand, and not just from what was watched.
    pub accessed_exact: bool,
    /// RCX if it could be a pointer: `this` in a method that has not reused it yet.
    #[serde(serialize_with = "hex_option")]
    pub this: Option<u64>,
    pub object_bases: Vec<BaseEvidence>,
    /// The nearest first.
    pub callers: Vec<CallerEvidence>,
    /// The registers of the first hit.
    #[serde(serialize_with = "registers")]
    pub registers: NativeRegisters,
    /// The registers that another hit of this context had different.
    pub varying: Vec<String>,
    /// The stack of the first hit.
    #[serde(serialize_with = "hex_list")]
    pub stack: Vec<u64>,
}

/// General registers by name. The XMM registers that are zero are left out, and `xmm_f32` has
/// the lowest float of the others.
fn registers<S: Serializer>(registers: &NativeRegisters, serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Shown {
        rip: String,
        rflags: String,
        #[serde(flatten)]
        general: BTreeMap<&'static str, String>,
        xmm: BTreeMap<String, String>,
        xmm_f32: BTreeMap<String, f32>,
    }
    let used = || {
        registers
            .xmm
            .iter()
            .enumerate()
            .filter(|(_, value)| **value != 0)
    };
    Shown {
        rip: format!("0x{:x}", registers.rip),
        rflags: format!("0x{:x}", registers.rflags),
        general: REGISTER_NAMES
            .into_iter()
            .zip(registers.general)
            .map(|(name, value)| (name, format!("0x{value:x}")))
            .collect(),
        xmm: used()
            .map(|(index, value)| (format!("xmm{index}"), format!("0x{value:032x}")))
            .collect(),
        xmm_f32: used()
            .map(|(index, value)| (format!("xmm{index}"), f32::from_bits(*value as u32)))
            .filter(|(_, value)| value.is_finite())
            .collect(),
    }
    .serialize(serializer)
}

/// One hit in the order it came.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NativeEvent {
    /// Counts the hits that were kept, from 0.
    pub sequence: u64,
    pub at_us: u64,
    pub thread_id: u32,
    #[serde(serialize_with = "hex")]
    pub stopped_at: u64,
    /// The `id` of its context. `None` if the limits left that out.
    pub context: Option<usize>,
}

/// Where every hit went: `hits` is `kept` + `filtered` + `dropped_by_probe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct NativeTotals {
    pub hits: u64,
    /// The hits that are in a context or in `without_context`.
    pub kept: u64,
    /// Hits that only wrote, in a watch for reads.
    pub filtered: u64,
    /// Hits the probe saw but could not hand over, such as while it detached.
    pub dropped_by_probe: u64,
    /// Kept hits that newer ones pushed out of `events`. Their contexts still count them.
    pub events_dropped: u64,
    /// Kept hits with a new context when the limit was reached.
    pub without_context: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum StopReason {
    Timeout,
    Cancelled,
    HitLimit,
    TargetExited { code: u32 },
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NativeWatch {
    pub backend: &'static str,
    #[serde(serialize_with = "hex")]
    pub address: u64,
    pub size: u8,
    pub access: NativeAccess,
    pub elapsed_us: u64,
    pub stop: StopReason,
    /// Why the probe failed. Left out of the JSON, as is `detach_error`: whoever prints the report
    /// has its own shape for failures.
    #[serde(skip)]
    pub error: Option<TypedFailure>,
    pub detached: bool,
    #[serde(skip)]
    pub detach_error: Option<TypedFailure>,
    #[serde(skip_serializing_if = "ProbeCoverage::is_by_code")]
    pub coverage: ProbeCoverage,
    pub totals: NativeTotals,
    pub contexts: Vec<NativeContext>,
    pub events: Vec<NativeEvent>,
}

/// What makes two hits the same context. Other registers may differ, as `varying` says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Key {
    rip: u64,
    accessed: u64,
    this: Option<u64>,
    base: Option<u64>,
    caller: Option<u64>,
}

struct Entry {
    key: Key,
    context: NativeContext,
    general_varies: [bool; 16],
    flags_vary: bool,
    xmm_varies: [bool; 16],
}

/// Collects hits within fixed limits.
pub struct NativeReducer<'a> {
    plan: NativeWatchPlan,
    modules: &'a [ModuleInfo],
    decoder: Decoder,
    entries: Vec<Entry>,
    events: VecDeque<NativeEvent>,
    totals: NativeTotals,
}

impl<'a> NativeReducer<'a> {
    pub fn new(plan: NativeWatchPlan, modules: &'a [ModuleInfo]) -> WbResult<Self> {
        Ok(Self {
            plan,
            modules,
            decoder: Decoder::new()?,
            entries: Vec::new(),
            events: VecDeque::with_capacity(MAX_NATIVE_EVENTS),
            totals: NativeTotals::default(),
        })
    }

    /// The hits taken so far, with the filtered ones.
    pub fn delivered(&self) -> u64 {
        self.totals.kept + self.totals.filtered
    }

    /// Takes one hit, which came `at` after the start.
    pub fn push(&mut self, at: Duration, hit: NativeHit) {
        let found = self.decoder.find(&hit, &self.plan);
        let access = found.as_ref().and_then(|found| found.access);
        if self.plan.access() == NativeAccess::Read && access == Some(NativeAccess::Write) {
            self.totals.filtered += 1;
            return;
        }
        let at_us = at.as_micros() as u64;
        let (thread_id, stopped_at) = (hit.thread_id, hit.registers.rip);
        let context = self.place(at_us, hit, found);
        if context.is_none() {
            self.totals.without_context += 1;
        }
        if self.events.len() == MAX_NATIVE_EVENTS {
            self.events.pop_front();
            self.totals.events_dropped += 1;
        }
        self.events.push_back(NativeEvent {
            sequence: self.totals.kept,
            at_us,
            thread_id,
            stopped_at,
            context,
        });
        self.totals.kept += 1;
    }

    /// Adds the hit to its context, or makes one if there is room.
    fn place(&mut self, at_us: u64, hit: NativeHit, found: Option<Found>) -> Option<usize> {
        let registers = hit.registers;
        let exact = found.as_ref().and_then(|found| found.accessed);
        let accessed = exact.unwrap_or(self.plan.address());
        let this =
            Some(registers.general[RCX]).filter(|value| (0x1_0000..USER_END).contains(value));
        let key = Key {
            rip: registers.rip,
            accessed,
            this,
            base: found
                .as_ref()
                .and_then(|found| found.base)
                .map(|(_, value)| value),
            caller: hit.returns.first().map(|(_, address)| *address),
        };
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.key == key) {
            entry.add(at_us, hit.thread_id, &registers);
            return Some(entry.context.id);
        }
        let of_this_ip = self
            .entries
            .iter()
            .filter(|entry| entry.key.rip == key.rip)
            .count();
        if self.entries.len() >= MAX_NATIVE_CONTEXTS || of_this_ip >= MAX_NATIVE_CONTEXTS_PER_IP {
            return None;
        }
        let id = self.entries.len();
        let object_bases = if self.plan.access() == NativeAccess::Execute {
            Vec::new()
        } else {
            object_bases(&registers, accessed, found.as_ref())
        };
        let mut stack = hit.stack;
        stack.truncate(NATIVE_STACK_SLOTS);
        self.entries.push(Entry {
            key,
            context: NativeContext {
                id,
                hits: 1,
                first_us: at_us,
                last_us: at_us,
                threads: vec![hit.thread_id],
                stopped_at: CodeAddress::new(registers.rip, self.modules),
                access: found.as_ref().and_then(|found| found.access),
                instruction: found.map(|found| InstructionEvidence {
                    at: CodeAddress::new(found.address, self.modules),
                    bytes: found.bytes.iter().map(|b| format!("{b:02x}")).collect(),
                    text: found.text,
                    source: found.source,
                }),
                accessed_address: accessed,
                accessed_exact: exact.is_some(),
                this,
                object_bases,
                callers: hit
                    .returns
                    .iter()
                    .take(MAX_CALLERS)
                    .map(|(slot, address)| CallerEvidence {
                        return_to: CodeAddress::new(*address, self.modules),
                        stack_offset: slot * 8,
                    })
                    .collect(),
                registers,
                varying: Vec::new(),
                stack,
            },
            general_varies: [false; 16],
            flags_vary: false,
            xmm_varies: [false; 16],
        });
        Some(id)
    }

    /// The report. `dropped_by_probe` are the hits that never got here.
    pub fn finish(
        mut self,
        stop: StopReason,
        elapsed: Duration,
        dropped_by_probe: u64,
    ) -> NativeWatch {
        self.totals.dropped_by_probe = dropped_by_probe;
        self.totals.hits = self.delivered() + dropped_by_probe;
        NativeWatch {
            backend: "none",
            address: self.plan.address(),
            size: self.plan.size(),
            access: self.plan.access(),
            elapsed_us: elapsed.as_micros() as u64,
            stop,
            error: None,
            detached: false,
            detach_error: None,
            coverage: ProbeCoverage::default(),
            totals: self.totals,
            contexts: self.entries.into_iter().map(Entry::into_context).collect(),
            events: self.events.into(),
        }
    }
}

impl Entry {
    fn add(&mut self, at_us: u64, thread_id: u32, registers: &NativeRegisters) {
        let context = &mut self.context;
        context.hits += 1;
        context.last_us = at_us;
        if context.threads.len() < MAX_THREADS && !context.threads.contains(&thread_id) {
            context.threads.push(thread_id);
        }
        let first = &context.registers;
        for index in 0..16 {
            self.general_varies[index] |= first.general[index] != registers.general[index];
            self.xmm_varies[index] |= first.xmm[index] != registers.xmm[index];
        }
        self.flags_vary |= first.rflags != registers.rflags;
    }

    fn into_context(mut self) -> NativeContext {
        let general = (0..16)
            .filter(|index| self.general_varies[*index])
            .map(|index| REGISTER_NAMES[index].to_string());
        let flags = self.flags_vary.then(|| "rflags".to_string());
        let xmm = (0..16)
            .filter(|index| self.xmm_varies[*index])
            .map(|index| format!("xmm{index}"));
        self.context.varying = general.chain(flags).chain(xmm).collect();
        self.context
    }
}

/// The operand's base register first, then others that point just below the address.
fn object_bases(
    registers: &NativeRegisters,
    accessed: u64,
    found: Option<&Found>,
) -> Vec<BaseEvidence> {
    let evidence = |index: usize, source| {
        let value = registers.general[index];
        BaseEvidence {
            register: REGISTER_NAMES[index],
            value,
            offset: accessed.wrapping_sub(value) as i64,
            source,
        }
    };
    let operand = found.and_then(|found| found.base).map(|(index, _)| index);
    operand
        .map(|index| evidence(index, BaseSource::MemoryOperand))
        .into_iter()
        .chain(
            (0..16)
                .filter(|index| Some(*index) != operand)
                .filter(|index| {
                    accessed
                        .checked_sub(registers.general[*index])
                        .is_some_and(|offset| offset < NEAR_BASE)
                })
                .map(|index| evidence(index, BaseSource::NearbyRegister)),
        )
        .collect()
}
