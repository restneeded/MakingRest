//! An optional probe that tells which native code touches an address, and a bounded reducer
//! for what it sees. It is separate from [`MemoryAccess`](crate::roots::MemoryAccess): a target
//! that cannot be attached to can still be read.
//!
//! The Windows backend is an ordinary debugger with one hardware watchpoint. It does not hide
//! itself, and the target can tell that it is being debugged. The Frida backend hooks the entry of
//! one function instead, which is faster but changes the code of the target for that time.

#[cfg(all(windows, target_arch = "x86_64"))]
mod frida;
mod instruction;
#[cfg(all(windows, target_arch = "x86_64"))]
mod process;
mod reduce;
mod synthetic;
#[cfg(all(windows, target_arch = "x86_64"))]
mod windows;

#[cfg(all(windows, target_arch = "x86_64"))]
pub use frida::FridaProbe;
pub use reduce::{
    BaseEvidence, BaseSource, CallerEvidence, CodeAddress, InstructionEvidence, InstructionSource,
    NativeContext, NativeEvent, NativeReducer, NativeTotals, NativeWatch, StopReason,
};
pub use synthetic::{SyntheticProbe, SyntheticStep};
#[cfg(all(windows, target_arch = "x86_64"))]
pub use windows::WindowsProbe;

use crate::roots::{ModuleInfo, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::Serialize;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The most events a report lists. Later ones push out the oldest.
pub const MAX_NATIVE_EVENTS: usize = 256;
/// The most distinct contexts a report has.
pub const MAX_NATIVE_CONTEXTS: usize = 64;
/// The most distinct contexts of one instruction, so that a busy one leaves room for others.
pub const MAX_NATIVE_CONTEXTS_PER_IP: usize = 16;
/// The longest a watch can last.
pub const MAX_NATIVE_TTL: Duration = Duration::from_secs(10);
/// The most hits before a watch ends. Each one stops the target for a moment.
pub const MAX_NATIVE_HITS: u64 = 10_000;
/// How many stack slots a context shows.
pub const NATIVE_STACK_SLOTS: usize = 16;

/// The end of the user half of the address space.
const USER_END: u64 = 0x7fff_ffff_0000;
/// The longest one poll waits, which bounds how late a cancellation is noticed.
const POLL_SLICE: Duration = Duration::from_millis(25);

/// The general registers in the order of their encoding.
pub const REGISTER_NAMES: [&str; 16] = [
    "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13",
    "r14", "r15",
];
pub(crate) const RCX: usize = 1;
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) const RSP: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeAccess {
    /// x86 has no watchpoint for reads only, so this watches both and drops what is known to
    /// have only written.
    Read,
    Write,
    ReadWrite,
    Execute,
}

/// What to watch and for how long. Only made by [`NativeWatchPlan::new`], so it is valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeWatchPlan {
    address: u64,
    size: u8,
    access: NativeAccess,
    ttl: Duration,
    max_hits: u64,
}

impl NativeWatchPlan {
    pub fn new(
        address: u64,
        size: u8,
        access: NativeAccess,
        ttl: Duration,
        max_hits: u64,
    ) -> WbResult<Self> {
        let invalid =
            |message: String, fix: &str| Err(TypedFailure::invalid_argument(message, fix));
        if !matches!(size, 1 | 2 | 4 | 8) {
            return invalid(
                format!("a watch cannot cover {size} bytes"),
                "watch 1, 2, 4 or 8 bytes",
            );
        }
        if access == NativeAccess::Execute && size != 1 {
            return invalid(
                format!("an execute watch cannot cover {size} bytes"),
                "watch 1 byte at the first byte of the instruction",
            );
        }
        if !address.is_multiple_of(u64::from(size)) {
            return invalid(
                format!("0x{address:x} is not aligned to {size} bytes"),
                "watch an aligned address, or fewer bytes",
            );
        }
        if !(0x1_0000..USER_END).contains(&address) {
            return invalid(
                format!("0x{address:x} is not a user-mode address"),
                "pass an address inside the target process",
            );
        }
        if ttl.is_zero() || ttl > MAX_NATIVE_TTL {
            return invalid(
                format!("a watch cannot last {} ms", ttl.as_millis()),
                "watch for 1 to 10000 ms",
            );
        }
        if !(1..=MAX_NATIVE_HITS).contains(&max_hits) {
            return invalid(
                format!("a watch cannot end after {max_hits} hits"),
                "end after 1 to 10000 hits",
            );
        }
        Ok(Self {
            address,
            size,
            access,
            ttl,
            max_hits,
        })
    }

    pub fn address(&self) -> u64 {
        self.address
    }

    pub fn size(&self) -> u8 {
        self.size
    }

    pub fn access(&self) -> NativeAccess {
        self.access
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    pub fn max_hits(&self) -> u64 {
        self.max_hits
    }

    /// Whether `len` bytes at `address` overlap what is watched.
    pub(crate) fn overlaps(&self, address: u64, len: u64) -> bool {
        address < self.address + u64::from(self.size)
            && address.saturating_add(len.max(1)) > self.address
    }
}

/// The registers of a thread when it stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NativeRegisters {
    /// In the order of [`REGISTER_NAMES`].
    pub general: [u64; 16],
    pub rip: u64,
    pub rflags: u32,
    pub xmm: [u128; 16],
}

/// One stop of a thread, as a backend saw it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NativeHit {
    pub thread_id: u32,
    pub registers: NativeRegisters,
    /// The code that ends at `rip`. For data it holds the instruction that made the access,
    /// since the processor stops after it. Empty if unreadable.
    pub code_before: Vec<u8>,
    /// The code at `rip`. Empty if unreadable.
    pub code_after: Vec<u8>,
    /// The first slots at `rsp`.
    pub stack: Vec<u64>,
    /// Stack slots, as an index and its value, that point right after a call.
    pub returns: Vec<(usize, u64)>,
}

/// What one poll of a probe brought.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbePoll {
    Hit(Box<NativeHit>),
    Idle,
    /// The target ended by itself.
    Exited(u32),
}

/// How much of the target a probe covers. Both are 0 for a probe that is in the code, which every
/// thread runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct ProbeCoverage {
    pub threads_armed: u64,
    /// Threads whose accesses are not seen, because they could not be armed.
    pub threads_unarmed: u64,
}

impl ProbeCoverage {
    pub(crate) fn is_by_code(&self) -> bool {
        *self == Self::default()
    }
}

/// A way to see which code touches an address of one process. A backend may need all calls to
/// come from one thread.
pub trait NativeProbe {
    fn kind(&self) -> &'static str;

    /// Starts watching. When this fails nothing of the probe may stay in the target.
    fn attach(&mut self, plan: &NativeWatchPlan) -> WbResult<()>;

    /// Waits up to `wait` for the next hit. The target runs on before this returns.
    fn poll(&mut self, wait: Duration) -> WbResult<ProbePoll>;

    /// Takes the probe out of the target. Does nothing if it is not attached.
    fn detach(&mut self) -> WbResult<()>;

    /// Hits that were seen but never returned by `poll`.
    fn dropped(&self) -> u64 {
        0
    }

    fn coverage(&self) -> ProbeCoverage {
        ProbeCoverage::default()
    }
}

/// The failure for a target that no probe can attach to, such as one read over DMA.
pub fn native_probe_unsupported(root_kind: &str) -> TypedFailure {
    TypedFailure::unsupported(
        format!("native code cannot be watched in a target that is read through `{root_kind}`"),
        "watch a process on this machine, or find the code with `mem trace-writer`",
    )
}

/// The probe for an open root. Fails with `Unsupported` if the root has no process here.
pub fn open_native_probe(root: &RootInfo) -> WbResult<Box<dyn NativeProbe>> {
    let Some(pid) = root.pid.filter(|_| root.kind != "dma") else {
        return Err(native_probe_unsupported(&root.kind));
    };
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        Ok(Box::new(WindowsProbe::new(pid)))
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        let _ = pid;
        Err(TypedFailure::unsupported(
            "native watches are built for Windows on x86-64",
            "run the helper on Windows",
        ))
    }
}

/// The probe of a function's entry for an open root, made with the `frida-inject` at `helper`. It
/// takes a plan for [`NativeAccess::Execute`]. Attaching ends early once `cancelled` says so. Fails
/// with `Unsupported` if the root has no process here.
pub fn open_entry_probe(
    root: &RootInfo,
    helper: PathBuf,
    cancelled: fn() -> bool,
) -> WbResult<Box<dyn NativeProbe>> {
    let Some(pid) = root.pid.filter(|_| root.kind != "dma") else {
        return Err(native_probe_unsupported(&root.kind));
    };
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        Ok(Box::new(FridaProbe::new(helper, pid, cancelled)))
    }
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    {
        let _ = (pid, helper, cancelled);
        Err(TypedFailure::unsupported(
            "native probes are built for Windows on x86-64",
            "run the helper on Windows",
        ))
    }
}

/// Detaches even if the watch unwinds.
struct Attached<'a>(&'a mut dyn NativeProbe);

impl Drop for Attached<'_> {
    fn drop(&mut self) {
        let _ = self.0.detach();
    }
}

/// Watches until the time is over, `cancelled` says so, there were enough hits, the target ends
/// or the probe fails, and detaches in every case. Fails only if the probe cannot attach. What
/// was seen before a later failure is kept, with the failure in `error`.
pub fn watch_native(
    probe: &mut dyn NativeProbe,
    plan: NativeWatchPlan,
    modules: &[ModuleInfo],
    cancelled: &dyn Fn() -> bool,
) -> WbResult<NativeWatch> {
    let mut reducer = NativeReducer::new(plan, modules)?;
    let probe = Attached(probe);
    probe.0.attach(&plan)?;
    let started = Instant::now();
    let mut error = None;
    let stop = loop {
        if cancelled() {
            break StopReason::Cancelled;
        }
        let left = plan.ttl.saturating_sub(started.elapsed());
        if left.is_zero() {
            break StopReason::Timeout;
        }
        match probe.0.poll(left.min(POLL_SLICE)) {
            Ok(ProbePoll::Idle) => {}
            Ok(ProbePoll::Exited(code)) => break StopReason::TargetExited { code },
            Ok(ProbePoll::Hit(hit)) => {
                reducer.push(started.elapsed(), *hit);
                if reducer.delivered() >= plan.max_hits {
                    break StopReason::HitLimit;
                }
            }
            Err(failure) => {
                error = Some(failure);
                break StopReason::Error;
            }
        }
    };
    let elapsed = started.elapsed();
    let detach_error = probe.0.detach().err();
    // Hits that came in while detaching count too, so this is asked last.
    let dropped = probe.0.dropped();
    let mut watch = reducer.finish(stop, elapsed, dropped);
    watch.backend = probe.0.kind();
    watch.coverage = probe.0.coverage();
    watch.detached = detach_error.is_none();
    watch.detach_error = detach_error;
    watch.error = error;
    Ok(watch)
}

/// Whether `bytes`, the code before a return address, ends with a call.
pub fn ends_with_call(bytes: &[u8]) -> bool {
    let n = bytes.len();
    if n >= 5 && bytes[n - 5] == 0xe8 {
        return true;
    }
    // `ff /2`, whose length follows from its ModRM and SIB bytes.
    (2..=7.min(n)).any(|len| {
        let code = &bytes[n - len..];
        if code[0] != 0xff || (code[1] >> 3) & 7 != 2 {
            return false;
        }
        let (mode, rm) = (code[1] >> 6, code[1] & 7);
        let sib = usize::from(mode != 3 && rm == 4);
        let displacement = match mode {
            0 if rm == 5 => 4,
            0 if sib == 1 && code.get(2).is_some_and(|sib| sib & 7 == 5) => 4,
            1 => 1,
            2 => 4,
            _ => 0,
        };
        len == 2 + sib + displacement
    })
}
