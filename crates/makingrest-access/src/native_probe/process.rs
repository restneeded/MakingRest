//! A process as the backends see it from outside: its memory, and which values are return
//! addresses.

use super::{USER_END, ends_with_call};
use makingrest_wbcore::{TypedFailure, WbResult};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::time::Duration;
use windows::Wdk::System::Threading::{NtQueryInformationThread, ThreadQuerySetWin32StartAddress};
use windows::Win32::Foundation::{CloseHandle, HANDLE, STILL_ACTIVE, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_IMAGE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, VirtualQueryEx,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetExitCodeProcess, IsWow64Process, OpenProcess, OpenThread,
    PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_VM_READ, THREAD_QUERY_INFORMATION,
    THREAD_TERMINATE, TerminateThread, WaitForSingleObject,
};
use windows::core::BOOL;

/// How much of the stack is searched for return addresses.
pub(super) const SCANNED_SLOTS: usize = 64;
/// The most return addresses of one hit.
const MAX_RETURNS: usize = 4;
/// The most stack values whose check is remembered.
const MAX_KNOWN_RETURNS: usize = 4096;

pub(super) struct TargetProcess {
    pid: u32,
    handle: HANDLE,
    known_returns: HashMap<u64, bool>,
}

impl TargetProcess {
    /// Opens a 64-bit process other than this one.
    pub fn open(pid: u32) -> WbResult<Self> {
        if pid == unsafe { GetCurrentProcessId() } {
            return Err(TypedFailure::invalid_argument(
                "a process cannot watch itself",
                "pass the pid of another process",
            ));
        }
        let access = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ;
        let handle = unsafe { OpenProcess(access, false, pid) }.map_err(|e| {
            if win32_code(&e) == 87 {
                TypedFailure::process_not_found(pid)
            } else {
                unavailable(pid, "open", &e)
            }
        })?;
        let process = Self {
            pid,
            handle,
            known_returns: HashMap::new(),
        };
        let mut wow64 = BOOL::default();
        unsafe { IsWow64Process(handle, &mut wow64) }
            .map_err(|e| unavailable(pid, "inspect", &e))?;
        if wow64.as_bool() {
            return Err(TypedFailure::unsupported(
                format!("process {pid} is 32-bit, and native watches are for 64-bit ones"),
                "find the code with `mem trace-writer`",
            ));
        }
        Ok(process)
    }

    /// `None` while it runs.
    pub fn exit_code(&self) -> Option<u32> {
        let mut code = 0u32;
        unsafe { GetExitCodeProcess(self.handle, &mut code) }
            .is_ok()
            .then_some(code)
            .filter(|code| *code != STILL_ACTIVE.0 as u32)
    }

    /// Gives a process that has its exit code already `grace` to be gone, and then ends what is left
    /// of it. Code that was loaded into it can wait forever for a thread that the exit has ended.
    /// Does nothing to a process that still runs.
    pub fn finish_exit(&self, grace: Duration) {
        if self.exit_code().is_none() {
            return;
        }
        // The pid is not used again while `self.handle` is open.
        let Ok(process) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, self.pid) }) else {
            return;
        };
        let grace = grace.as_millis() as u32;
        if unsafe { WaitForSingleObject(process, grace) } != WAIT_OBJECT_0 {
            // Windows does not end a process again that is ending, only its threads.
            for id in self.threads() {
                if let Ok(thread) = unsafe { OpenThread(THREAD_TERMINATE, false, id) } {
                    unsafe {
                        let _ = TerminateThread(thread, 0);
                        let _ = CloseHandle(thread);
                    }
                }
            }
            unsafe { WaitForSingleObject(process, grace) };
        }
        let _ = unsafe { CloseHandle(process) };
    }

    /// The allocations outside of any module that threads started in. Code that was injected
    /// without the loader runs its threads from there.
    pub fn foreign_thread_homes(&self) -> HashSet<u64> {
        self.threads()
            .into_iter()
            .filter_map(thread_start)
            .filter_map(|start| self.query(start))
            .filter(|info| info.State == MEM_COMMIT && info.Type != MEM_IMAGE)
            .map(|info| info.AllocationBase as u64)
            .collect()
    }

    fn threads(&self) -> Vec<u32> {
        let mut ids = Vec::new();
        let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }) else {
            return ids;
        };
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut found = unsafe { Thread32First(snapshot, &mut entry) };
        while found.is_ok() {
            if entry.th32OwnerProcessID == self.pid {
                ids.push(entry.th32ThreadID);
            }
            found = unsafe { Thread32Next(snapshot, &mut entry) };
        }
        let _ = unsafe { CloseHandle(snapshot) };
        ids
    }

    fn query(&self, address: u64) -> Option<MEMORY_BASIC_INFORMATION> {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
        let address = Some(address as *const c_void);
        let got = unsafe { VirtualQueryEx(self.handle, address, &mut info, size) };
        (got != 0).then_some(info)
    }

    /// The first slots that point right after a call, as an index and its value.
    pub fn returns(&mut self, stack: &[u64]) -> Vec<(usize, u64)> {
        let mut returns = Vec::new();
        for (slot, value) in stack.iter().enumerate() {
            if returns.len() == MAX_RETURNS {
                break;
            }
            if self.is_return(*value) {
                returns.push((slot, *value));
            }
        }
        returns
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
        let execute = PAGE_EXECUTE.0
            | PAGE_EXECUTE_READ.0
            | PAGE_EXECUTE_READWRITE.0
            | PAGE_EXECUTE_WRITECOPY.0;
        self.query(address)
            .is_some_and(|info| info.State == MEM_COMMIT && info.Protect.0 & execute != 0)
    }

    /// All of the bytes, or none.
    pub fn read(&self, address: u64, len: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; len];
        let read = unsafe {
            ReadProcessMemory(
                self.handle,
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
}

impl Drop for TargetProcess {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// Where a thread began, or `None` once it has ended.
fn thread_start(id: u32) -> Option<u64> {
    let thread = unsafe { OpenThread(THREAD_QUERY_INFORMATION, false, id) }.ok()?;
    let mut start = 0u64;
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut start).cast(),
            std::mem::size_of_val(&start) as u32,
            std::ptr::null_mut(),
        )
    };
    let _ = unsafe { CloseHandle(thread) };
    status.is_ok().then_some(start)
}

pub(super) fn unavailable(pid: u32, step: &str, error: &windows::core::Error) -> TypedFailure {
    TypedFailure::new(
        "NativeAttachUnavailable",
        format!("could not {step} process {pid}: {error}"),
        "the process may be protected, run with more rights, or have a debugger already; reading its memory does not need this",
    )
}

pub(super) fn win32_code(error: &windows::core::Error) -> u32 {
    error.code().0 as u32 & 0xffff
}

pub(super) fn slots(bytes: &[u8]) -> Vec<u64> {
    bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|slot| u64::from_le_bytes(*slot))
        .collect()
}
