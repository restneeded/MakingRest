//! Process-handle root. Uses `OpenProcess`, `VirtualQueryEx`, `ReadProcessMemory`, and
//! `WriteProcessMemory`; never injects or hooks.

use super::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};

#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
#[cfg(windows)]
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
#[cfg(windows)]
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE,
    PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS,
    PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQueryEx,
};
#[cfg(windows)]
use windows::Win32::System::ProcessStatus::{
    EnumProcessModulesEx, GetModuleFileNameExW, GetModuleInformation, LIST_MODULES_ALL, MODULEINFO,
};
#[cfg(windows)]
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessTimes, OpenProcess, PROCESS_QUERY_INFORMATION,
    PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};

/// A live process opened for reading and writing.
pub struct ProcessRoot {
    #[cfg(windows)]
    handle: HANDLE,
    pid: u32,
}

// A process handle can be used from any thread for these calls.
unsafe impl Send for ProcessRoot {}

impl std::fmt::Debug for ProcessRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessRoot")
            .field("pid", &self.pid)
            .finish()
    }
}

impl ProcessRoot {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn current() -> WbResult<Self> {
        #[cfg(windows)]
        {
            let pid = unsafe { GetCurrentProcessId() };
            Self::open(pid)
        }
        #[cfg(not(windows))]
        {
            Err(TypedFailure::unsupported(
                "process memory access is built for Windows",
                "run the helper on Windows",
            ))
        }
    }

    pub fn open(pid: u32) -> WbResult<Self> {
        #[cfg(windows)]
        {
            let access = PROCESS_QUERY_INFORMATION
                | PROCESS_VM_READ
                | PROCESS_VM_WRITE
                | PROCESS_VM_OPERATION;
            match unsafe { OpenProcess(access, false, pid) } {
                Ok(handle) => Ok(Self { handle, pid }),
                Err(e) => {
                    let code = (e.code().0 as u32) & 0xFFFF;
                    // 87 = ERROR_INVALID_PARAMETER (no such process); 5 = access denied.
                    if code == 87 {
                        Err(TypedFailure::process_not_found(pid))
                    } else if code == 5 {
                        Err(TypedFailure::access_denied(pid))
                    } else {
                        Err(TypedFailure::new(
                            "ProcessOpenFailed",
                            format!("could not open process {pid}: {e}"),
                            "check the pid and try again",
                        ))
                    }
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = pid;
            Err(TypedFailure::unsupported(
                "process memory access is built for Windows",
                "run the helper on Windows",
            ))
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessRoot {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

impl MemoryAccess for ProcessRoot {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: "process".into(),
            pid: Some(self.pid),
            writable: true,
            detail: Some("OpenProcess handle".into()),
        }
    }

    /// Asks the handle the reads go through, so it is always about the same process.
    fn start_time(&self) -> Option<u64> {
        #[cfg(windows)]
        {
            let mut creation = FILETIME::default();
            let mut exit = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            unsafe {
                GetProcessTimes(
                    self.handle,
                    &mut creation,
                    &mut exit,
                    &mut kernel,
                    &mut user,
                )
            }
            .ok()?;
            Some(u64::from(creation.dwLowDateTime) | (u64::from(creation.dwHighDateTime) << 32))
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        #[cfg(windows)]
        {
            let mut out = Vec::new();
            let mut addr: u64 = 0;
            loop {
                let mut mbi = MEMORY_BASIC_INFORMATION::default();
                let got = unsafe {
                    VirtualQueryEx(
                        self.handle,
                        Some(addr as *const c_void),
                        &mut mbi,
                        std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                    )
                };
                if got == 0 {
                    break;
                }
                let base = mbi.BaseAddress as usize as u64;
                let size = mbi.RegionSize as u64;
                if size == 0 {
                    break;
                }
                let state = if mbi.State == MEM_COMMIT {
                    "commit"
                } else {
                    "reserve"
                };
                let kind = if mbi.Type == MEM_IMAGE {
                    "image"
                } else if mbi.Type == MEM_MAPPED {
                    "mapped"
                } else if mbi.Type == MEM_PRIVATE {
                    "private"
                } else {
                    "free"
                };
                out.push(Region {
                    base,
                    size,
                    protection: protection_name(mbi.Protect),
                    state: state.into(),
                    kind: kind.into(),
                });
                let next = base.saturating_add(size);
                if next <= addr || next >= 0x7fff_ffff_ffff {
                    break;
                }
                addr = next;
            }
            if out.is_empty() {
                return Err(TypedFailure::new(
                    "RegionsUnavailable",
                    format!("VirtualQueryEx returned no regions for pid {}", self.pid),
                    "check that the process is still alive and not protected",
                ));
            }
            Ok(out)
        }
        #[cfg(not(windows))]
        {
            Err(TypedFailure::unsupported(
                "region enumeration is built for Windows",
                "run the helper on Windows",
            ))
        }
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        #[cfg(windows)]
        {
            let mut needed = 0u32;
            unsafe {
                let _ = EnumProcessModulesEx(
                    self.handle,
                    std::ptr::null_mut(),
                    0,
                    &mut needed,
                    LIST_MODULES_ALL,
                );
            }
            if needed == 0 {
                return Ok(Vec::new());
            }
            let count =
                (needed as usize) / std::mem::size_of::<windows::Win32::Foundation::HMODULE>();
            let mut hmods = vec![windows::Win32::Foundation::HMODULE::default(); count];
            let cb =
                (hmods.len() * std::mem::size_of::<windows::Win32::Foundation::HMODULE>()) as u32;
            unsafe {
                EnumProcessModulesEx(
                    self.handle,
                    hmods.as_mut_ptr(),
                    cb,
                    &mut needed,
                    LIST_MODULES_ALL,
                )
                .map_err(|e| {
                    TypedFailure::new(
                        "ModulesUnavailable",
                        format!("EnumProcessModulesEx failed: {e}"),
                        "check that the process is alive and the helper has query rights",
                    )
                })?;
            }
            let real = ((needed as usize)
                / std::mem::size_of::<windows::Win32::Foundation::HMODULE>())
            .min(hmods.len());
            let mut out = Vec::new();
            for h in hmods.into_iter().take(real) {
                let mut path_buf = vec![0u16; 1024];
                let n = unsafe { GetModuleFileNameExW(Some(self.handle), Some(h), &mut path_buf) };
                if n == 0 {
                    continue;
                }
                let path = String::from_utf16_lossy(&path_buf[..n as usize]);
                let mut info = MODULEINFO::default();
                let ok = unsafe {
                    GetModuleInformation(
                        self.handle,
                        h,
                        &mut info,
                        std::mem::size_of::<MODULEINFO>() as u32,
                    )
                };
                let (base, size) = match ok {
                    Ok(()) => (info.lpBaseOfDll as usize as u64, info.SizeOfImage as u64),
                    Err(_) => (h.0 as usize as u64, 0),
                };
                let name = path.rsplit(['\\', '/']).next().unwrap_or(&path).to_string();
                out.push(ModuleInfo {
                    name,
                    base,
                    size,
                    path,
                });
            }
            Ok(out)
        }
        #[cfg(not(windows))]
        {
            Err(TypedFailure::unsupported(
                "module enumeration is built for Windows",
                "run the helper on Windows",
            ))
        }
    }

    fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
        #[cfg(windows)]
        {
            if len == 0 {
                return Ok(Vec::new());
            }
            let mut buf = vec![0u8; len];
            let mut got = 0usize;
            let ok = unsafe {
                ReadProcessMemory(
                    self.handle,
                    addr as *const c_void,
                    buf.as_mut_ptr() as *mut c_void,
                    len,
                    Some(&mut got),
                )
            };
            if ok.is_err() && got == 0 {
                let reason = ok.err().map(|e| e.to_string()).unwrap_or_default();
                return Err(TypedFailure::read_failed(addr, len, reason));
            }
            buf.truncate(got);
            Ok(buf)
        }
        #[cfg(not(windows))]
        {
            let _ = (addr, len);
            Err(TypedFailure::unsupported(
                "process memory access is built for Windows",
                "run the helper on Windows",
            ))
        }
    }

    fn write(&self, addr: u64, bytes: &[u8]) -> WbResult<()> {
        #[cfg(windows)]
        {
            let mut written = 0usize;
            unsafe {
                WriteProcessMemory(
                    self.handle,
                    addr as *const c_void,
                    bytes.as_ptr() as *const c_void,
                    bytes.len(),
                    Some(&mut written),
                )
            }
            .map_err(|e| TypedFailure::write_failed(addr, e.to_string()))?;
            if written != bytes.len() {
                return Err(TypedFailure::write_failed(
                    addr,
                    format!("wrote {written} of {} bytes", bytes.len()),
                ));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (addr, bytes);
            Err(TypedFailure::unsupported(
                "process memory writes are built for Windows",
                "run the helper on Windows",
            ))
        }
    }
}

#[cfg(windows)]
fn protection_name(protect: windows::Win32::System::Memory::PAGE_PROTECTION_FLAGS) -> String {
    let guard = (protect.0 & PAGE_GUARD.0) != 0;
    let base = protect.0 & 0xff;
    let mut name = if protect.0 == PAGE_NOACCESS.0 || base == 0 {
        "noaccess".to_string()
    } else if base == PAGE_READONLY.0 {
        "r".into()
    } else if base == PAGE_READWRITE.0 {
        "rw".into()
    } else if base == PAGE_WRITECOPY.0 {
        "rwc".into()
    } else if base == PAGE_EXECUTE.0 {
        "x".into()
    } else if base == PAGE_EXECUTE_READ.0 {
        "rx".into()
    } else if base == PAGE_EXECUTE_READWRITE.0 {
        "rwx".into()
    } else if base == PAGE_EXECUTE_WRITECOPY.0 {
        "rwxc".into()
    } else {
        format!("0x{:x}", protect.0)
    };
    if guard {
        name.push_str("+guard");
    }
    name
}

/// One running process from the toolhelp snapshot.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProcessEntry {
    pub pid: u32,
    pub name: String,
    pub parent_pid: u32,
}

/// Lists running processes (Windows) or returns an empty list elsewhere.
pub fn list_processes() -> WbResult<Vec<ProcessEntry>> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        };
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
            .map_err(|e| TypedFailure::new("ProcessListFailed", e.to_string(), "try again"))?;
        if snap == INVALID_HANDLE_VALUE {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) }.is_ok();
        while ok {
            let len = entry
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(entry.szExeFile.len());
            out.push(ProcessEntry {
                pid: entry.th32ProcessID,
                name: String::from_utf16_lossy(&entry.szExeFile[..len]),
                parent_pid: entry.th32ParentProcessID,
            });
            ok = unsafe { Process32NextW(snap, &mut entry) }.is_ok();
        }
        unsafe {
            let _ = CloseHandle(snap);
        }
        Ok(out)
    }
    #[cfg(not(windows))]
    {
        Ok(Vec::new())
    }
}

/// Finds the first running process whose name matches (case-insensitive; `.exe` optional).
pub fn find_process(name: &str) -> WbResult<ProcessEntry> {
    let needle = name.trim();
    let list = list_processes()?;
    let matches = |entry: &ProcessEntry| {
        entry.name.eq_ignore_ascii_case(needle)
            || (!needle.contains('.')
                && entry
                    .name
                    .split('.')
                    .next()
                    .is_some_and(|stem| stem.eq_ignore_ascii_case(needle)))
    };
    list.into_iter()
        .find(matches)
        .ok_or_else(|| TypedFailure::process_not_running(needle))
}

/// Whether `pid` is alive.
pub fn is_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return false;
        };
        let mut code = 0u32;
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) }.is_ok();
        unsafe {
            let _ = CloseHandle(handle);
        }
        ok && code == STILL_ACTIVE.0 as u32
    }
    #[cfg(not(windows))]
    {
        std::path::Path::new(&format!("/proc/{pid}")).exists()
    }
}

/// The full image path of a process, when readable.
pub fn process_image_path(pid: u32) -> WbResult<String> {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        };
        use windows::core::PWSTR;
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .map_err(|e| {
                let code = (e.code().0 as u32) & 0xFFFF;
                if code == 87 {
                    TypedFailure::process_not_found(pid)
                } else {
                    TypedFailure::access_denied(pid)
                }
            })?;
        let mut buf = vec![0u16; 2048];
        let mut size = buf.len() as u32;
        let res = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut size,
            )
        };
        unsafe {
            let _ = CloseHandle(handle);
        }
        res.map_err(|e| {
            TypedFailure::new(
                "ImageUnreadable",
                format!("could not read the image path of pid {pid}: {e}"),
                "run elevated if the process is protected",
            )
        })?;
        Ok(String::from_utf16_lossy(&buf[..size as usize]))
    }
    #[cfg(not(windows))]
    {
        match std::fs::read_link(format!("/proc/{pid}/exe")) {
            Ok(path) => Ok(path.to_string_lossy().into_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(TypedFailure::process_not_found(pid))
            }
            Err(e) => Err(TypedFailure::new(
                "ImageUnreadable",
                format!("could not read /proc/{pid}/exe: {e}"),
                "run with permission to read the process",
            )),
        }
    }
}
