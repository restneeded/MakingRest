//! The Windows backend: a debugger with one hardware watchpoint in every thread.
//!
//! The watchpoint must be gone before the debugger is. A thread that hits it without a debugger
//! gets an exception nobody handles, which ends the target. So detaching first clears the debug
//! registers, then takes the hits that are still queued, and only then stops debugging.

use super::{
    MAX_NATIVE_EVENTS, NATIVE_STACK_SLOTS, NativeAccess, NativeHit, NativeProbe, NativeRegisters,
    NativeWatchPlan, ProbeCoverage, ProbePoll, RSP, USER_END, ends_with_call,
};
use makingrest_wbcore::{TypedFailure, WbResult};
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, DBG_CONTINUE, DBG_EXCEPTION_NOT_HANDLED, EXCEPTION_BREAKPOINT,
    EXCEPTION_SINGLE_STEP, HANDLE, NTSTATUS, STILL_ACTIVE,
};
use windows::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_DEBUG_REGISTERS_AMD64, CONTEXT_FLAGS,
    CONTEXT_FULL_AMD64, CREATE_PROCESS_DEBUG_EVENT, CREATE_THREAD_DEBUG_EVENT, ContinueDebugEvent,
    DEBUG_EVENT, DebugActiveProcess, DebugActiveProcessStop, DebugSetProcessKillOnExit,
    EXCEPTION_DEBUG_EVENT, EXCEPTION_DEBUG_INFO, EXIT_PROCESS_DEBUG_EVENT, EXIT_THREAD_DEBUG_EVENT,
    GetThreadContext, LOAD_DLL_DEBUG_EVENT, ReadProcessMemory, SetThreadContext, WaitForDebugEvent,
};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, VirtualQueryEx,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetExitCodeThread, IsWow64Process, OpenProcess, PROCESS_QUERY_INFORMATION,
    PROCESS_VM_READ, ResumeThread, SuspendThread,
};
use windows::core::BOOL;

/// How long attaching may take until the target has reported all its threads.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(5);
/// How long taking the queued hits may take at the end.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
/// The queue counts as empty after this long without an event.
const DRAIN_IDLE_MS: u32 = 20;
/// How much of the stack is searched for return addresses.
const SCANNED_SLOTS: usize = 64;
/// The most return addresses of one hit.
const MAX_RETURNS: usize = 4;
/// The most stack values whose check is remembered.
const MAX_KNOWN_RETURNS: usize = 4096;
/// Resumes past an execute watch without hitting it again.
const RESUME_FLAG: u32 = 1 << 16;
/// Set in DR6 when the target stepped by itself.
const DR6_SINGLE_STEP: u64 = 1 << 14;

/// `GetThreadContext` needs 16-byte alignment, which the struct of the bindings does not have.
#[repr(C, align(16))]
struct AlignedContext(CONTEXT);

struct Thread {
    handle: HANDLE,
    /// The debug register in use. `None` if the thread could not be armed.
    slot: Option<usize>,
}

/// Debugs one process. All calls have to come from one thread, as Windows requires, so this is
/// not `Send`.
pub struct WindowsProbe {
    pid: u32,
    /// For reading. The handles in debug events belong to the system.
    process: Option<HANDLE>,
    plan: Option<NativeWatchPlan>,
    attached: bool,
    draining: bool,
    exited: Option<u32>,
    saw_breakpoint: bool,
    threads: HashMap<u32, Thread>,
    /// Hits that came in while attaching.
    pending: VecDeque<NativeHit>,
    dropped: u64,
    coverage: ProbeCoverage,
    known_returns: HashMap<u64, bool>,
}

impl WindowsProbe {
    pub fn new(pid: u32) -> Self {
        Self {
            pid,
            process: None,
            plan: None,
            attached: false,
            draining: false,
            exited: None,
            saw_breakpoint: false,
            threads: HashMap::new(),
            pending: VecDeque::new(),
            dropped: 0,
            coverage: ProbeCoverage::default(),
            known_returns: HashMap::new(),
        }
    }

    fn unavailable(&self, step: &str, error: &windows::core::Error) -> TypedFailure {
        TypedFailure::new(
            "NativeAttachUnavailable",
            format!("could not {step} process {}: {error}", self.pid),
            "the process may be protected, run with more rights, or have a debugger already; reading its memory does not need this",
        )
    }

    fn open(&mut self) -> WbResult<()> {
        if self.pid == unsafe { GetCurrentProcessId() } {
            return Err(TypedFailure::invalid_argument(
                "a process cannot debug itself",
                "pass the pid of another process",
            ));
        }
        let access = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ;
        let process = unsafe { OpenProcess(access, false, self.pid) }.map_err(|e| {
            if win32_code(&e) == 87 {
                TypedFailure::process_not_found(self.pid)
            } else {
                self.unavailable("open", &e)
            }
        })?;
        self.process = Some(process);
        let mut wow64 = BOOL::default();
        unsafe { IsWow64Process(process, &mut wow64) }
            .map_err(|e| self.unavailable("inspect", &e))?;
        if wow64.as_bool() {
            return Err(TypedFailure::unsupported(
                format!(
                    "process {} is 32-bit, and native watches are for 64-bit ones",
                    self.pid
                ),
                "find the code with `mem trace-writer`",
            ));
        }
        Ok(())
    }

    fn start(&mut self) -> WbResult<()> {
        self.open()?;
        unsafe { DebugActiveProcess(self.pid) }.map_err(|e| self.unavailable("attach to", &e))?;
        self.attached = true;
        // Otherwise the target would end together with this process.
        unsafe { DebugSetProcessKillOnExit(false) }
            .map_err(|e| self.unavailable("safely attach to", &e))?;
        // All threads are reported before the breakpoint that ends attaching.
        let deadline = Instant::now() + ATTACH_TIMEOUT;
        while !self.saw_breakpoint && self.exited.is_none() {
            if Instant::now() >= deadline {
                return Err(TypedFailure::new(
                    "NativeAttachUnavailable",
                    format!("process {} did not finish attaching in time", self.pid),
                    "check that the process is not suspended; reading its memory does not need this",
                ));
            }
            if let Some(hit) = self.pump(50)? {
                self.queue(hit);
            }
        }
        if self.exited.is_none() && self.coverage.threads_armed == 0 {
            return Err(TypedFailure::new(
                "NativeAttachUnavailable",
                format!("no thread of process {} could be armed", self.pid),
                "all four debug registers may be in use; reading its memory does not need this",
            ));
        }
        Ok(())
    }

    fn queue(&mut self, hit: NativeHit) {
        if self.pending.len() < MAX_NATIVE_EVENTS {
            self.pending.push_back(hit);
        } else {
            self.dropped += 1;
        }
    }

    /// Handles one debug event, if there is one in time, and lets the target run on.
    fn pump(&mut self, wait_ms: u32) -> WbResult<Option<NativeHit>> {
        Ok(self.next_event(wait_ms)?.flatten())
    }

    /// `None` without an event, and `Some(None)` for one that is no hit.
    fn next_event(&mut self, wait_ms: u32) -> WbResult<Option<Option<NativeHit>>> {
        let failed = |step: &str, e: windows::core::Error| {
            TypedFailure::new(
                "NativeProbeFailed",
                format!("could not {step}: {e}"),
                "check that the target is still running and watch again",
            )
        };
        let mut event = DEBUG_EVENT::default();
        if let Err(e) = unsafe { WaitForDebugEvent(&mut event, wait_ms) } {
            // ERROR_SEM_TIMEOUT
            return if win32_code(&e) == 121 {
                Ok(None)
            } else {
                Err(failed("wait for the target", e))
            };
        }
        let (status, hit) = self.handle(&event);
        unsafe { ContinueDebugEvent(event.dwProcessId, event.dwThreadId, status) }
            .map_err(|e| failed("let the target run on", e))?;
        Ok(Some(hit))
    }

    fn handle(&mut self, event: &DEBUG_EVENT) -> (NTSTATUS, Option<NativeHit>) {
        let id = event.dwThreadId;
        // The code of the event says which member of the union is set.
        match event.dwDebugEventCode {
            CREATE_PROCESS_DEBUG_EVENT => {
                let info = unsafe { event.u.CreateProcessInfo };
                close(info.hFile);
                self.add_thread(id, info.hThread);
            }
            CREATE_THREAD_DEBUG_EVENT => {
                self.add_thread(id, unsafe { event.u.CreateThread }.hThread);
            }
            LOAD_DLL_DEBUG_EVENT => close(unsafe { event.u.LoadDll }.hFile),
            EXIT_THREAD_DEBUG_EVENT => {
                self.threads.remove(&id);
            }
            EXIT_PROCESS_DEBUG_EVENT => {
                self.exited = Some(unsafe { event.u.ExitProcess }.dwExitCode);
                self.threads.clear();
            }
            EXCEPTION_DEBUG_EVENT => {
                return self.exception(id, &unsafe { event.u.Exception });
            }
            _ => {}
        }
        (DBG_CONTINUE, None)
    }

    fn exception(&mut self, id: u32, info: &EXCEPTION_DEBUG_INFO) -> (NTSTATUS, Option<NativeHit>) {
        match info.ExceptionRecord.ExceptionCode {
            // The one that attaching makes. Later ones are the target's own.
            EXCEPTION_BREAKPOINT if !self.saw_breakpoint => {
                self.saw_breakpoint = true;
                (DBG_CONTINUE, None)
            }
            EXCEPTION_SINGLE_STEP => self.single_step(id),
            _ => (DBG_EXCEPTION_NOT_HANDLED, None),
        }
    }

    fn single_step(&mut self, id: u32) -> (NTSTATUS, Option<NativeHit>) {
        let Some((handle, slot)) = self
            .threads
            .get(&id)
            .and_then(|thread| Some((thread.handle, thread.slot?)))
        else {
            return (DBG_EXCEPTION_NOT_HANDLED, None);
        };
        let Ok(mut context) =
            thread_context(handle, CONTEXT_FULL_AMD64 | CONTEXT_DEBUG_REGISTERS_AMD64)
        else {
            // Most likely the watchpoint. Passing it on would end the target.
            self.dropped += 1;
            return (DBG_CONTINUE, None);
        };
        let hit = context.0.Dr6 & (1 << slot) != 0;
        if !hit && (!self.draining || context.0.Dr6 & DR6_SINGLE_STEP != 0) {
            return (DBG_EXCEPTION_NOT_HANDLED, None);
        }
        let captured = if self.draining {
            self.dropped += 1;
            None
        } else {
            Some(self.capture(id, &context.0))
        };
        context.0.Dr6 = 0;
        context.0.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
        if self.access() == Some(NativeAccess::Execute) {
            context.0.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64 | CONTEXT_CONTROL_AMD64;
            context.0.EFlags |= RESUME_FLAG;
        }
        let _ = unsafe { SetThreadContext(handle, &context.0) };
        (DBG_CONTINUE, captured)
    }

    fn access(&self) -> Option<NativeAccess> {
        self.plan.map(|plan| plan.access())
    }

    fn capture(&mut self, thread_id: u32, context: &CONTEXT) -> NativeHit {
        let registers = registers(context);
        let rip = registers.rip;
        let bytes = self.read_stack(registers.general[RSP]);
        let stack: Vec<u64> = bytes
            .chunks_exact(8)
            .map(|slot| u64::from_le_bytes(slot.try_into().expect("a slot has 8 bytes")))
            .collect();
        let mut returns = Vec::new();
        for (slot, value) in stack.iter().enumerate() {
            if returns.len() == MAX_RETURNS {
                break;
            }
            if self.is_return(*value) {
                returns.push((slot, *value));
            }
        }
        NativeHit {
            thread_id,
            registers,
            code_before: self.read(rip.wrapping_sub(15), 15),
            code_after: self.read(rip, 16),
            stack: stack.into_iter().take(NATIVE_STACK_SLOTS).collect(),
            returns,
        }
    }

    /// Near the end of the stack only the slots on its last page are there.
    fn read_stack(&self, rsp: u64) -> Vec<u8> {
        let all = self.read(rsp, SCANNED_SLOTS * 8);
        if !all.is_empty() {
            return all;
        }
        let on_page = (0x1000 - (rsp & 0xfff)) as usize;
        self.read(rsp, on_page.min(SCANNED_SLOTS * 8))
    }

    /// Whether `value` points into code right after a call.
    fn is_return(&mut self, value: u64) -> bool {
        if !(0x1_0000..USER_END).contains(&value) {
            return false;
        }
        if let Some(known) = self.known_returns.get(&value) {
            return *known;
        }
        let is = self.is_code(value) && ends_with_call(&self.read(value - 7, 7));
        if self.known_returns.len() >= MAX_KNOWN_RETURNS {
            self.known_returns.clear();
        }
        self.known_returns.insert(value, is);
        is
    }

    fn is_code(&self, address: u64) -> bool {
        let Some(process) = self.process else {
            return false;
        };
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
        let got =
            unsafe { VirtualQueryEx(process, Some(address as *const c_void), &mut info, size) };
        let execute = PAGE_EXECUTE.0
            | PAGE_EXECUTE_READ.0
            | PAGE_EXECUTE_READWRITE.0
            | PAGE_EXECUTE_WRITECOPY.0;
        got != 0 && info.State == MEM_COMMIT && info.Protect.0 & execute != 0
    }

    /// All of the bytes, or none.
    fn read(&self, address: u64, len: usize) -> Vec<u8> {
        let Some(process) = self.process else {
            return Vec::new();
        };
        let mut bytes = vec![0u8; len];
        let read = unsafe {
            ReadProcessMemory(
                process,
                address as *const c_void,
                bytes.as_mut_ptr().cast(),
                len,
                None,
            )
        };
        if read.is_err() {
            bytes.clear();
        }
        bytes
    }

    fn add_thread(&mut self, id: u32, handle: HANDLE) {
        let slot = self
            .plan
            .filter(|_| !self.draining)
            .and_then(|plan| arm(handle, &plan));
        if slot.is_some() {
            self.coverage.threads_armed += 1;
        } else if !self.draining {
            self.coverage.threads_unarmed += 1;
        }
        self.threads.insert(id, Thread { handle, slot });
    }

    /// Clears the watchpoint in every thread, and returns how many still have it.
    fn disarm_all(&self) -> usize {
        self.threads
            .values()
            .filter(|thread| {
                thread
                    .slot
                    .is_some_and(|slot| !disarm(thread.handle, slot) && is_running(thread.handle))
            })
            .count()
    }

    /// Takes the events that are still queued. Returns whether the queue got empty.
    fn drain(&mut self) -> bool {
        let deadline = Instant::now() + DRAIN_TIMEOUT;
        while self.exited.is_none() && Instant::now() < deadline {
            match self.next_event(DRAIN_IDLE_MS) {
                Ok(Some(_)) => {}
                Ok(None) => return true,
                Err(_) => return false,
            }
        }
        self.exited.is_some()
    }

    fn stop(&mut self) -> WbResult<()> {
        if !std::mem::take(&mut self.attached) {
            return Ok(());
        }
        self.draining = true;
        self.dropped += self.pending.len() as u64;
        self.pending.clear();
        if self.exited.is_some() {
            return Ok(());
        }
        let first = self.disarm_all();
        let mut emptied = self.drain();
        // A thread that could not be changed the first time may be reachable now.
        let armed = if first > 0 && self.exited.is_none() {
            let armed = self.disarm_all();
            emptied = self.drain();
            armed
        } else {
            0
        };
        if self.exited.is_some() {
            return Ok(());
        }
        self.threads.clear();
        let failed = |message: String| {
            TypedFailure::new(
                "NativeDetachFailed",
                message,
                "restart the target before relying on it",
            )
        };
        unsafe { DebugActiveProcessStop(self.pid) }.map_err(|e| {
            failed(format!(
                "could not stop debugging process {}: {e}",
                self.pid
            ))
        })?;
        if armed > 0 {
            return Err(failed(format!(
                "{armed} threads of process {} may still have the watchpoint",
                self.pid
            )));
        }
        if !emptied {
            return Err(failed(format!(
                "process {} still had debug events queued when it was let go",
                self.pid
            )));
        }
        Ok(())
    }

    fn close_process(&mut self) {
        if let Some(process) = self.process.take() {
            close(process);
        }
    }
}

impl NativeProbe for WindowsProbe {
    fn kind(&self) -> &'static str {
        "windows_debug_registers"
    }

    fn attach(&mut self, plan: &NativeWatchPlan) -> WbResult<()> {
        if self.attached {
            return Err(TypedFailure::invalid_argument(
                "the probe is attached already",
                "detach it first",
            ));
        }
        *self = Self::new(self.pid);
        self.plan = Some(*plan);
        self.start().inspect_err(|_| {
            let _ = self.detach();
        })
    }

    fn poll(&mut self, wait: Duration) -> WbResult<ProbePoll> {
        if let Some(hit) = self.pending.pop_front() {
            return Ok(ProbePoll::Hit(Box::new(hit)));
        }
        if let Some(code) = self.exited {
            return Ok(ProbePoll::Exited(code));
        }
        if !self.attached {
            return Err(TypedFailure::invalid_argument(
                "the probe is not attached",
                "attach it first",
            ));
        }
        let wait_ms = wait.as_millis().clamp(1, 1000) as u32;
        Ok(match self.pump(wait_ms)? {
            Some(hit) => ProbePoll::Hit(Box::new(hit)),
            None => ProbePoll::Idle,
        })
    }

    fn detach(&mut self) -> WbResult<()> {
        let result = self.stop();
        self.close_process();
        result
    }

    fn dropped(&self) -> u64 {
        self.dropped
    }

    fn coverage(&self) -> ProbeCoverage {
        self.coverage
    }
}

impl Drop for WindowsProbe {
    fn drop(&mut self) {
        let _ = self.detach();
    }
}

fn win32_code(error: &windows::core::Error) -> u32 {
    error.code().0 as u32 & 0xffff
}

fn close(handle: HANDLE) {
    if !handle.is_invalid() {
        let _ = unsafe { CloseHandle(handle) };
    }
}

fn thread_context(thread: HANDLE, flags: CONTEXT_FLAGS) -> windows::core::Result<AlignedContext> {
    let mut context = AlignedContext(CONTEXT {
        ContextFlags: flags,
        ..Default::default()
    });
    unsafe { GetThreadContext(thread, &mut context.0) }?;
    Ok(context)
}

fn address_register(context: &mut CONTEXT, slot: usize) -> &mut u64 {
    match slot {
        0 => &mut context.Dr0,
        1 => &mut context.Dr1,
        2 => &mut context.Dr2,
        _ => &mut context.Dr3,
    }
}

/// The bits of DR7 that belong to `slot`: whether it is enabled, and its kind and length.
fn control_mask(slot: usize) -> u64 {
    (0b11 << (slot * 2)) | (0b1111 << (16 + slot * 4))
}

/// Sets the watchpoint in a debug register the thread does not use, and returns which.
fn arm(thread: HANDLE, plan: &NativeWatchPlan) -> Option<usize> {
    let mut context = thread_context(thread, CONTEXT_DEBUG_REGISTERS_AMD64).ok()?;
    let context = &mut context.0;
    let slot = (0..4).find(|slot| context.Dr7 & (0b11 << (slot * 2)) == 0)?;
    let kind: u64 = match plan.access() {
        NativeAccess::Execute => 0b00,
        NativeAccess::Write => 0b01,
        NativeAccess::Read | NativeAccess::ReadWrite => 0b11,
    };
    let length: u64 = match plan.size() {
        1 => 0b00,
        2 => 0b01,
        8 => 0b10,
        _ => 0b11,
    };
    *address_register(context, slot) = plan.address();
    context.Dr6 = 0;
    context.Dr7 = (context.Dr7 & !control_mask(slot))
        | (1 << (slot * 2))
        | ((kind | (length << 2)) << (16 + slot * 4));
    unsafe { SetThreadContext(thread, context) }.ok()?;
    Some(slot)
}

/// Clears the watchpoint of a running thread. DR6 stays, as it tells what a queued hit was.
fn disarm(thread: HANDLE, slot: usize) -> bool {
    if unsafe { SuspendThread(thread) } == u32::MAX {
        return false;
    }
    let cleared = thread_context(thread, CONTEXT_DEBUG_REGISTERS_AMD64)
        .and_then(|mut context| {
            *address_register(&mut context.0, slot) = 0;
            context.0.Dr7 &= !control_mask(slot);
            unsafe { SetThreadContext(thread, &context.0) }
        })
        .is_ok();
    unsafe { ResumeThread(thread) };
    cleared
}

fn is_running(thread: HANDLE) -> bool {
    let mut code = 0u32;
    unsafe { GetExitCodeThread(thread, &mut code) }.is_ok() && code == STILL_ACTIVE.0 as u32
}

fn registers(context: &CONTEXT) -> NativeRegisters {
    // Both members of the union are plain data, and the flags asked for it.
    let xmm = unsafe { context.Anonymous.Anonymous };
    let xmm = [
        xmm.Xmm0, xmm.Xmm1, xmm.Xmm2, xmm.Xmm3, xmm.Xmm4, xmm.Xmm5, xmm.Xmm6, xmm.Xmm7, xmm.Xmm8,
        xmm.Xmm9, xmm.Xmm10, xmm.Xmm11, xmm.Xmm12, xmm.Xmm13, xmm.Xmm14, xmm.Xmm15,
    ];
    NativeRegisters {
        general: [
            context.Rax,
            context.Rcx,
            context.Rdx,
            context.Rbx,
            context.Rsp,
            context.Rbp,
            context.Rsi,
            context.Rdi,
            context.R8,
            context.R9,
            context.R10,
            context.R11,
            context.R12,
            context.R13,
            context.R14,
            context.R15,
        ],
        rip: context.Rip,
        rflags: context.EFlags,
        xmm: xmm.map(|value| (u128::from(value.High as u64) << 64) | u128::from(value.Low)),
    }
}
