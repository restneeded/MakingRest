//! Post-mortem crash diagnosis from Windows minidumps, read locally.
//!
//! A dump is parsed and its crashing thread unwound here, without symbols and without
//! REA. What comes back is the compact part the model needs to start (exception, where
//! it faulted as module plus RVA, the top frames, registers, the main modules) and the
//! full stack walk and module list, which the caller keeps behind a handle. Frames in the
//! library of an IL2CPP game also get the names of their managed methods.

use crate::symbols::{self, ManagedFrame, ManagedSymbols, Native};
use makingrest_memory::CrashSignature;
use minidump::{Minidump, MinidumpException, MinidumpModule, Module};
use minidump_unwind::{FrameTrust, StackFrame, Symbolizer, simple_symbol_supplier};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::{SystemTime, UNIX_EPOCH};

/// Frames kept per thread in the full stack walk.
const FULL_FRAMES: usize = 256;
/// Frames of the crashing thread kept for correlation.
const SITE_FRAMES: usize = 32;
const MAX_REGISTERS: usize = 24;

/// Where in a module an address falls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    /// The module's path as the crashed process saw it.
    pub path: String,
    /// The file name, lowercased.
    pub name: String,
    pub base: u64,
    pub size: u64,
    pub rva: u64,
    pub address: u64,
    /// The module's PE timestamp, to check a local copy is the same build.
    pub timestamp: u32,
    /// A Windows or C runtime module, which is rarely where the bug is.
    pub system: bool,
    /// The managed methods with this code, in the library of an IL2CPP game.
    pub managed: Option<ManagedFrame>,
}

impl Site {
    fn of(module: &MinidumpModule, address: u64) -> Self {
        let path = module.code_file().to_string();
        let name = file_name(&path);
        Self {
            system: is_system_module(&path),
            name,
            path,
            base: module.base_address(),
            size: module.size(),
            rva: address.saturating_sub(module.base_address()),
            address,
            timestamp: module.raw.time_date_stamp,
            managed: None,
        }
    }

    /// `game.dll+0x1a2b3c`.
    pub fn label(&self) -> String {
        format!("{}+{:#x}", self.name, self.rva)
    }

    /// The label, then the managed method when it is known.
    pub fn described(&self) -> String {
        match &self.managed {
            Some(managed) => format!("{} {}", self.label(), managed.label()),
            None => self.label(),
        }
    }
}

/// The managed methods of the IL2CPP libraries on the stacks, by the base of the library.
struct Managed(HashMap<u64, Result<ManagedSymbols, Native>>);

impl Managed {
    fn at(&self, module: &MinidumpModule, address: u64) -> Option<ManagedFrame> {
        let symbols = self.0.get(&module.base_address())?.as_ref().ok()?;
        symbols.at(address.checked_sub(module.base_address())?)
    }

    fn of_frame(&self, frame: &StackFrame) -> Option<ManagedFrame> {
        self.at(frame.module.as_ref()?, frame.instruction)
    }

    fn site(&self, module: &MinidumpModule, address: u64) -> Site {
        Site {
            managed: self.at(module, address),
            ..Site::of(module, address)
        }
    }

    /// A process has one such library, so one status says it all. None without any.
    fn status(&self) -> Option<Value> {
        self.0.values().next().map(symbols::status_json)
    }
}

/// One analysed dump.
#[derive(Debug, Clone)]
pub struct CrashAnalysis {
    /// What the model is shown.
    pub summary: Value,
    /// Every thread's stack and every module, for the handle.
    pub full: Value,
    pub exception_code: Option<u32>,
    pub exception_name: String,
    /// Where the faulting instruction is.
    pub faulting: Option<Site>,
    /// The first frame outside Windows and the C runtime, when the fault itself is in
    /// one of them; otherwise the faulting site. Signatures and correlation use this.
    pub blamed: Option<Site>,
    /// The crashing thread's frames that fall in a module.
    pub frames: Vec<Site>,
    pub signature: Option<CrashSignature>,
}

/// Reads a minidump. `max_frames` and `max_modules` bound the summary only.
pub fn analyze(
    path: &Path,
    max_frames: usize,
    max_modules: usize,
) -> Result<CrashAnalysis, String> {
    let none = |_: &Site| Err(Native::new("unavailable", "no IL2CPP map was looked for"));
    analyze_with(path, max_frames, max_modules, &none)
}

/// `analyze`, with `symbols` to find the managed methods of an IL2CPP library. It is asked
/// only when a frame is in one, and must check that what it gives is for the same build.
pub fn analyze_with(
    path: &Path,
    max_frames: usize,
    max_modules: usize,
    symbols: &dyn Fn(&Site) -> Result<ManagedSymbols, Native>,
) -> Result<CrashAnalysis, String> {
    let dump = Minidump::read_path(path)
        .map_err(|e| format!("{} is not a readable minidump: {e}", path.display()))?;
    let exception = dump.get_stream::<MinidumpException>().ok();
    let symbolizer = Symbolizer::new(simple_symbol_supplier(Vec::new()));
    let state = block_on(minidump_processor::process_minidump(&dump, &symbolizer))
        .map_err(|e| format!("could not process {}: {e}", path.display()))?;

    let record = exception.as_ref().map(|e| &e.raw.exception_record);
    let code = record.map(|r| r.exception_code);
    let params: Vec<u64> = record
        .map(|r| r.exception_information[..(r.number_parameters as usize).min(15)].to_vec())
        .unwrap_or_default();
    let exception_thread = exception.as_ref().map(|e| e.thread_id);

    let crashing = state
        .requesting_thread
        .and_then(|i| state.threads.get(i))
        .or_else(|| {
            exception_thread.and_then(|id| state.threads.iter().find(|t| t.thread_id == id))
        })
        .or_else(|| state.threads.first());

    let frames: &[StackFrame] = crashing.map(|t| t.frames.as_slice()).unwrap_or(&[]);

    // The faulting instruction: the exception record's address, or the top frame's.
    let fault_ip = record
        .map(|r| r.exception_address)
        .filter(|a| *a != 0)
        .or_else(|| frames.first().map(|f| f.instruction));
    let fault_module = fault_ip.and_then(|ip| state.modules.module_at_address(ip).map(|m| (m, ip)));

    let mut managed = Managed(HashMap::new());
    let walked = state.threads.iter().flat_map(|t| &t.frames);
    for (module, address) in walked
        .filter_map(|f| f.module.as_ref().map(|m| (m, f.instruction)))
        .chain(fault_module)
    {
        if managed.0.contains_key(&module.base_address()) {
            continue;
        }
        let site = Site::of(module, address);
        if symbols::is_library(&site) {
            managed.0.insert(site.base, symbols(&site));
        }
    }

    let sites: Vec<Site> = frames
        .iter()
        .filter_map(|f| {
            let module = f.module.as_ref()?;
            Some(managed.site(module, f.instruction))
        })
        .take(SITE_FRAMES)
        .collect();
    let faulting = fault_module.map(|(m, ip)| managed.site(m, ip));
    let blamed = match &faulting {
        Some(site) if !site.system => Some(site.clone()),
        _ => sites
            .iter()
            .find(|s| !s.system)
            .cloned()
            .or_else(|| faulting.clone()),
    };

    let reason = state.exception_info.as_ref().map(|e| e.reason.to_string());
    let exception_name = code
        .and_then(exception_name)
        .map(str::to_string)
        .or(reason.clone())
        .unwrap_or_else(|| "no exception".into());
    let signature = match (&blamed, code) {
        (Some(site), Some(code)) => Some(CrashSignature {
            module: site.name.clone(),
            rva: site.rva,
            exception_code: code,
        }),
        _ => None,
    };

    // ---- the summary -----------------------------------------------------------------
    let mut out = Map::new();
    out.insert("dump".into(), json!(path.display().to_string()));
    if let Some(code) = code {
        let mut exc = json!({
            "code": format!("{code:#010x}"),
            "name": exception_name,
            "meaning": exception_meaning(code, &params),
        });
        if let Some(reason) = &reason
            && Some(reason.as_str()) != self::exception_name(code)
        {
            exc["reason"] = json!(reason);
        }
        if let Some(info) = &state.exception_info {
            if let Some(text) = &info.instruction_str {
                exc["instruction"] = json!(text);
            }
            if info.address.0 != fault_ip.unwrap_or(0) {
                exc["address"] = json!(format!("{:#x}", info.address.0));
            }
        }
        out.insert("exception".into(), exc);
    } else {
        out.insert(
            "exception".into(),
            json!("none: a snapshot dump (a hang, or written on request), so look at the threads' stacks rather than a fault"),
        );
    }
    if let Some(ip) = fault_ip {
        out.insert(
            "faulting".into(),
            match &faulting {
                Some(site) => site_json(site),
                None => json!({
                    "address": format!("{ip:#x}"),
                    "module": "none: the address is in no loaded module (a bad function pointer, freed code, or JIT code)",
                }),
            },
        );
    }
    if let Some(site) = &blamed
        && faulting.as_ref() != Some(site)
    {
        let mut b = site_json(site);
        b["why"] = json!("first frame outside Windows and the C runtime");
        out.insert("blamed".into(), b);
    }
    if let Some(sig) = &signature {
        out.insert("signature".into(), json!(sig.key()));
    }
    if let Some(thread) = crashing {
        let mut t = json!({"id": thread.thread_id});
        if let Some(name) = &thread.thread_name {
            t["name"] = json!(name);
        }
        out.insert("thread".into(), t);
    }
    let mut guessed = false;
    let top: Vec<String> = frames
        .iter()
        .take(max_frames.max(1))
        .enumerate()
        .map(|(i, f)| {
            guessed |= scanned(f.trust);
            frame_line(i, f, managed.of_frame(f).as_ref())
        })
        .collect();
    out.insert("frames".into(), json!(top));
    let managed_status = managed.status();
    if let Some(status) = &managed_status {
        out.insert("managed_symbols".into(), status.clone());
    }
    if frames.len() > max_frames {
        out.insert("frames_total".into(), json!(frames.len()));
    }
    if guessed {
        out.insert(
            "legend".into(),
            json!(
                "~ marks frames found by scanning the stack, which may be stale return addresses"
            ),
        );
    }
    if let Some(top) = frames.first() {
        let regs: Map<String, Value> = top
            .context
            .valid_registers()
            .take(MAX_REGISTERS)
            .map(|(name, value)| (name.to_string(), json!(format!("{value:#x}"))))
            .collect();
        if !regs.is_empty() {
            out.insert("registers".into(), Value::Object(regs));
        }
    }

    let modules: Vec<&MinidumpModule> = state.modules.by_addr().collect();
    let mut order: Vec<&MinidumpModule> = Vec::new();
    let mut push = |m: &MinidumpModule| {
        if let Some(found) = modules
            .iter()
            .find(|x| x.base_address() == m.base_address())
            && !order.iter().any(|o| o.base_address() == m.base_address())
        {
            order.push(found);
        }
    };
    for f in frames {
        if let Some(m) = &f.module {
            push(m);
        }
    }
    for m in &modules {
        if !is_system_module(&m.code_file()) {
            push(m);
        }
    }
    let shown: Vec<String> = order
        .iter()
        .take(max_modules.max(1))
        .map(|m| module_line(m))
        .collect();
    out.insert("modules".into(), json!(shown));
    out.insert("modules_total".into(), json!(modules.len()));
    out.insert(
        "process".into(),
        json!({
            "pid": state.process_id,
            "time": iso_utc(state.time),
            "os": format!("{} {}", state.system_info.os, state.system_info.os_version.clone().unwrap_or_default()).trim().to_string(),
            "cpu": state.system_info.cpu.to_string(),
            "threads": state.threads.len(),
        }),
    );

    // ---- the full record -------------------------------------------------------------
    // What each address can be, once, as the lines name only some of many candidates.
    let mut managed_frames: BTreeMap<String, Value> = BTreeMap::new();
    let threads: Vec<Value> = state
        .threads
        .iter()
        .map(|t| {
            json!({
                "id": t.thread_id,
                "name": t.thread_name,
                "crashed": crashing.is_some_and(|c| c.thread_id == t.thread_id),
                "frames": t.frames.iter().take(FULL_FRAMES).enumerate().map(|(i, f)| {
                    let found = managed.of_frame(f);
                    if let (Some(found), Some(module)) = (&found, &f.module) {
                        let rva = f.instruction - module.base_address();
                        managed_frames
                            .entry(format!("{rva:#x}"))
                            .or_insert_with(|| found.full_json());
                    }
                    frame_line(i, f, found.as_ref())
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    let all_modules: Vec<Value> = modules
        .iter()
        .map(|m| {
            json!({
                "name": file_name(&m.code_file()),
                "path": m.code_file(),
                "base": format!("{:#x}", m.base_address()),
                "size": format!("{:#x}", m.size()),
                "timestamp": format!("{:08x}", m.raw.time_date_stamp),
                "version": m.version(),
                "debug_file": m.debug_file(),
                "debug_id": m.debug_identifier().map(|d| d.breakpad().to_string()),
            })
        })
        .collect();
    let unloaded: Vec<String> = state
        .unloaded_modules
        .by_addr()
        .map(|m| format!("{} {:#x}", file_name(&m.code_file()), m.base_address()))
        .collect();
    let mut full = json!({
        "dump": path.display().to_string(),
        "exception_params": params.iter().map(|p| format!("{p:#x}")).collect::<Vec<_>>(),
        "threads": threads,
        "modules": all_modules,
        "unloaded_modules": unloaded,
    });
    if let Some(status) = managed_status {
        full["managed_symbols"] = status;
        full["managed_frames"] = json!(managed_frames);
    }

    Ok(CrashAnalysis {
        summary: Value::Object(out),
        full,
        exception_code: code,
        exception_name,
        faulting,
        blamed,
        frames: sites,
        signature,
    })
}

fn site_json(site: &Site) -> Value {
    let mut out = json!({
        "module": site.name,
        "path": site.path,
        "base": format!("{:#x}", site.base),
        "rva": format!("{:#x}", site.rva),
        "address": format!("{:#x}", site.address),
    });
    if let Some(managed) = &site.managed {
        out["managed"] = managed.to_json();
    }
    out
}

fn scanned(trust: FrameTrust) -> bool {
    matches!(trust, FrameTrust::Scan | FrameTrust::CfiScan)
}

/// `3 game.dll+0x1a2b3c Update ~`. The address is the instruction's, which for a caller is
/// the return address minus one, and an offset into a managed method is that address's.
fn frame_line(i: usize, frame: &StackFrame, managed: Option<&ManagedFrame>) -> String {
    let mut line = match &frame.module {
        Some(m) => format!(
            "{i} {}+{:#x}",
            file_name(&m.code_file()),
            frame.instruction.saturating_sub(m.base_address())
        ),
        None => format!("{i} {:#x}", frame.instruction),
    };
    if let Some(name) = &frame.function_name {
        line.push(' ');
        line.push_str(&crate::clip(name, 120));
    }
    if let Some(managed) = managed {
        line.push(' ');
        line.push_str(&managed.label());
    }
    if scanned(frame.trust) {
        line.push_str(" ~");
    }
    line
}

/// `game.dll 0x7ff6a0000000+0x2b4000 1.4.2.0`.
fn module_line(m: &MinidumpModule) -> String {
    let mut line = format!(
        "{} {:#x}+{:#x}",
        file_name(&m.code_file()),
        m.base_address(),
        m.size()
    );
    if let Some(v) = m.version() {
        line.push(' ');
        line.push_str(&v);
    }
    line
}

/// The lowercased file name of a Windows or Unix path.
pub fn file_name(path: &str) -> String {
    path.rsplit(['\\', '/'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase()
}

/// Windows itself and the C and C++ runtimes. A crash that surfaces in one of these
/// was almost always caused by the caller.
pub fn is_system_module(path: &str) -> bool {
    let lower = path.to_ascii_lowercase().replace('/', "\\");
    if lower.contains("\\windows\\system32\\")
        || lower.contains("\\windows\\syswow64\\")
        || lower.contains("\\windows\\winsxs\\")
    {
        return true;
    }
    let name = file_name(&lower);
    const NAMES: [&str; 12] = [
        "ntdll.dll",
        "kernelbase.dll",
        "kernel32.dll",
        "ucrtbase.dll",
        "ucrtbased.dll",
        "user32.dll",
        "win32u.dll",
        "combase.dll",
        "msvcrt.dll",
        "rpcrt4.dll",
        "clr.dll",
        "coreclr.dll",
    ];
    NAMES.contains(&name.as_str())
        || name.starts_with("vcruntime")
        || name.starts_with("msvcp")
        || name.starts_with("api-ms-win-")
}

/// The symbolic name of a Windows exception code.
pub fn exception_name(code: u32) -> Option<&'static str> {
    Some(match code {
        0x8000_0001 => "STATUS_GUARD_PAGE_VIOLATION",
        0x8000_0002 => "EXCEPTION_DATATYPE_MISALIGNMENT",
        0x8000_0003 => "EXCEPTION_BREAKPOINT",
        0x8000_0004 => "EXCEPTION_SINGLE_STEP",
        0x4000_0015 => "STATUS_FATAL_APP_EXIT",
        0x4001_0005 => "DBG_CONTROL_C",
        0x406D_1388 => "MS_VC_EXCEPTION (thread naming)",
        0xC000_0005 => "EXCEPTION_ACCESS_VIOLATION",
        0xC000_0006 => "EXCEPTION_IN_PAGE_ERROR",
        0xC000_0008 => "STATUS_INVALID_HANDLE",
        0xC000_0017 => "STATUS_NO_MEMORY",
        0xC000_001D => "EXCEPTION_ILLEGAL_INSTRUCTION",
        0xC000_0025 => "EXCEPTION_NONCONTINUABLE_EXCEPTION",
        0xC000_0026 => "EXCEPTION_INVALID_DISPOSITION",
        0xC000_008C => "EXCEPTION_ARRAY_BOUNDS_EXCEEDED",
        0xC000_008D => "EXCEPTION_FLT_DENORMAL_OPERAND",
        0xC000_008E => "EXCEPTION_FLT_DIVIDE_BY_ZERO",
        0xC000_008F => "EXCEPTION_FLT_INEXACT_RESULT",
        0xC000_0090 => "EXCEPTION_FLT_INVALID_OPERATION",
        0xC000_0091 => "EXCEPTION_FLT_OVERFLOW",
        0xC000_0092 => "EXCEPTION_FLT_STACK_CHECK",
        0xC000_0093 => "EXCEPTION_FLT_UNDERFLOW",
        0xC000_0094 => "EXCEPTION_INT_DIVIDE_BY_ZERO",
        0xC000_0095 => "EXCEPTION_INT_OVERFLOW",
        0xC000_0096 => "EXCEPTION_PRIV_INSTRUCTION",
        0xC000_00FD => "EXCEPTION_STACK_OVERFLOW",
        0xC000_0135 => "STATUS_DLL_NOT_FOUND",
        0xC000_0139 => "STATUS_ENTRYPOINT_NOT_FOUND",
        0xC000_013A => "STATUS_CONTROL_C_EXIT",
        0xC000_0142 => "STATUS_DLL_INIT_FAILED",
        0xC000_0194 => "STATUS_POSSIBLE_DEADLOCK",
        0xC000_0374 => "STATUS_HEAP_CORRUPTION",
        0xC000_0409 => "STATUS_STACK_BUFFER_OVERRUN",
        0xC000_0417 => "STATUS_INVALID_CRUNTIME_PARAMETER",
        0xC000_041D => "STATUS_FATAL_USER_CALLBACK_EXCEPTION",
        0xC000_0420 => "STATUS_ASSERTION_FAILURE",
        0xC000_0602 => "STATUS_FAIL_FAST_EXCEPTION",
        0xC06D_007E => "delay load: module not found",
        0xC06D_007F => "delay load: procedure not found",
        0xCFFF_FFFF => "application hang",
        0xE043_4352 => "CLR exception (.NET)",
        0xE043_4F4D => "CLR exception (.NET 1.x/2.0)",
        0xE06D_7363 => "C++ exception (MSVC throw)",
        _ => return None,
    })
}

/// A sentence saying what the exception means here, using its parameters.
pub fn exception_meaning(code: u32, params: &[u64]) -> String {
    let p = |i: usize| params.get(i).copied();
    match code {
        0xC000_0005 | 0xC000_0006 => {
            let what = match p(0) {
                Some(0) => "read from",
                Some(1) => "write to",
                Some(8) => "execute (DEP) at",
                _ => "access to",
            };
            match p(1) {
                Some(addr) => {
                    let hint = if addr < 0x10000 {
                        " (a null pointer plus a field offset)"
                    } else if addr >= 0xFFFF_8000_0000_0000 || addr == 0xFFFF_FFFF_FFFF_FFFF {
                        " (a kernel or poisoned address: an uninitialised or freed pointer)"
                    } else {
                        ""
                    };
                    let mut text = format!("invalid {what} address {addr:#x}{hint}");
                    if code == 0xC000_0006
                        && let Some(status) = p(2)
                    {
                        text.push_str(&format!(", I/O status {status:#x}"));
                    }
                    text
                }
                None => format!("invalid memory {what} an unknown address"),
            }
        }
        0xC000_0409 => {
            let kind = match p(0) {
                Some(0) => "legacy /GS violation",
                Some(1) => "vtable guard check failure",
                Some(2) => "stack cookie check failure: a stack buffer overrun",
                Some(3) => "corrupt list entry",
                Some(4) => "incorrect stack",
                Some(5) => "invalid argument to a CRT function",
                Some(6) => "/GS cookie initialisation",
                Some(7) => "fatal app exit (abort() or std::terminate)",
                Some(8) => "range check failure",
                Some(9) => "unsafe registry access",
                Some(10) => "Control Flow Guard indirect call check failure",
                Some(11) => "Control Flow Guard write check failure",
                Some(12) => "invalid fiber switch",
                Some(13) => "invalid set of context",
                Some(14) => "invalid reference count",
                Some(18) => "invalid jump buffer",
                Some(19) => "mrdata modified",
                Some(_) => "fast fail",
                None => "stack buffer overrun or __fastfail",
            };
            format!("__fastfail: {kind}")
        }
        0xC000_00FD => "stack overflow: unbounded recursion or a huge stack allocation".into(),
        0xC000_0374 => "heap corruption detected by the Windows heap: an overrun, double free, or use after free earlier on".into(),
        0xC000_0094 => "integer division by zero".into(),
        0xC000_001D => "illegal instruction: a jump into data, or an instruction the CPU lacks".into(),
        0x8000_0003 => "breakpoint: an assert, a debug break, or __debugbreak left in".into(),
        0xE06D_7363 => "an unhandled C++ exception; the blamed frame is where it was thrown from".into(),
        0xE043_4352 | 0xE043_4F4D => "an unhandled .NET exception; its type and message are in the .NET Runtime event (1026)".into(),
        0xC000_0135 | 0xC06D_007E => "a DLL could not be found when loading".into(),
        0xC000_0139 | 0xC06D_007F => "a DLL lacks a function the program imports: a version mismatch".into(),
        0xC000_0142 => "a DLL's initialisation (DllMain) failed".into(),
        _ => exception_name(code)
            .map(|n| n.to_string())
            .unwrap_or_else(|| format!("exception {code:#010x}")),
    }
}

/// Runs a future to completion on this thread. The dump processor is async but does no
/// I/O of its own here, so no runtime is needed.
pub fn block_on<F: Future>(future: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::park(),
        }
    }
}

/// `2026-12-12T10:01:02Z`.
pub fn iso_utc(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    iso_secs(secs)
}

pub fn iso_secs(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Days to civil date, after Howard Hinnant's algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use minidump_synth::{
        DumpSection, DumpString, Exception, Memory, Module as SynthModule, SynthMinidump,
        SystemInfo, Thread,
    };
    use test_assembler::{Endian, Section};

    pub const GAME_BASE: u64 = 0x7ff6_a000_0000;
    pub const NTDLL_BASE: u64 = 0x7ffd_1000_0000;

    /// An amd64 dump of `game.exe` faulting in `game.dll` at RVA 0x1a2b3c with an
    /// access violation reading 0x18, or, with `in_ntdll`, faulting in ntdll called from
    /// game.dll.
    pub fn synth_dump(code: u32, in_ntdll: bool) -> Vec<u8> {
        synth(&Synth {
            code,
            in_ntdll,
            ..Synth::default()
        })
    }

    /// What a synthetic dump holds.
    pub struct Synth {
        pub code: u32,
        /// The path of the module that `in_ntdll` and the RVAs call game.dll.
        pub game_name: &'static str,
        /// The fault is in ntdll, called from game.dll at `return_rva`.
        pub in_ntdll: bool,
        pub fault_rva: u64,
        /// The return address in game.dll on top of the stack.
        pub return_rva: u64,
        /// Those of the callers above it.
        pub more_returns: &'static [u64],
        pub game_size: u32,
        pub game_timestamp: u32,
    }

    impl Default for Synth {
        fn default() -> Self {
            Self {
                code: 0xC000_0005,
                game_name: "C:\\Games\\Demo\\game.dll",
                in_ntdll: false,
                fault_rva: 0x1a2b3c,
                return_rva: 0x1a2b3c + 0x40,
                more_returns: &[],
                game_size: 0x40_0000,
                game_timestamp: 0x6512_3456,
            }
        }
    }

    /// The dumps of the offline eval in `evals/re-toolpack`. Their game.dll is the eval's
    /// `bin/game.dll` (`tiny_pe`): same timestamp (none), faults inside `UpdateTick`.
    pub fn eval_dumps() -> Vec<(&'static str, Vec<u8>)> {
        let base = Synth {
            fault_rva: 0x1024,
            return_rva: 0x1060,
            game_size: 0x2000,
            game_timestamp: 0,
            ..Synth::default()
        };
        vec![
            ("access-violation.dmp", synth(&base)),
            (
                "heap-corruption.dmp",
                synth(&Synth {
                    code: 0xC000_0374,
                    in_ntdll: true,
                    ..base
                }),
            ),
        ]
    }

    pub fn synth(spec: &Synth) -> Vec<u8> {
        let code = spec.code;
        let fault = if spec.in_ntdll {
            NTDLL_BASE + 0x9f2c4
        } else {
            GAME_BASE + spec.fault_rva
        };
        let caller = GAME_BASE + spec.return_rva;
        // A stack whose first slot is a return address into game.dll, so the walker
        // finds a caller frame by scanning.
        let stack_base = 0x0000_00e0_0000_0000u64;
        let mut slots = Section::with_endian(Endian::Little).D64(caller);
        for rva in spec.more_returns {
            slots = slots.D64(GAME_BASE + rva);
        }
        let used = 8 * (1 + spec.more_returns.len());
        let stack = Memory::with_section(slots.append_repeated(0, 0x1000 - used), stack_base);
        let context = minidump_synth::amd64_context_with_registers(
            Endian::Little,
            &[
                ("rip", fault),
                ("rsp", stack_base),
                ("rcx", 0x10),
                ("rax", 0),
            ],
        );
        let thread = Thread::new(Endian::Little, 0x2a10, &stack, &context);
        let context_size = context.file_size();
        let context_label = context.file_offset();
        // Adding the context to the dump is what resolves these labels.
        let dump = SynthMinidump::with_endian(Endian::Little).add(context);
        let game_name = DumpString::new(spec.game_name, Endian::Little);
        let exe_name = DumpString::new("C:\\Games\\Demo\\game.exe", Endian::Little);
        let ntdll_name = DumpString::new("C:\\Windows\\System32\\ntdll.dll", Endian::Little);
        let game = SynthModule::new(
            Endian::Little,
            GAME_BASE,
            spec.game_size,
            &game_name,
            spec.game_timestamp,
            0,
            None,
        );
        let exe = SynthModule::new(
            Endian::Little,
            0x7ff6_9000_0000,
            0x10_0000,
            &exe_name,
            0x6512_0000,
            0,
            None,
        );
        let ntdll = SynthModule::new(
            Endian::Little,
            NTDLL_BASE,
            0x20_0000,
            &ntdll_name,
            0x1234_5678,
            0,
            None,
        );

        let mut ex = Exception::new(Endian::Little);
        ex.thread_id = 0x2a10;
        ex.exception_record.exception_code = code;
        ex.exception_record.exception_address = fault;
        ex.exception_record.number_parameters = 2;
        ex.exception_record.exception_information[0] = 0;
        ex.exception_record.exception_information[1] = 0x18;
        ex.thread_context = (
            context_size.value().unwrap() as u32,
            context_label.value().unwrap() as u32,
        );
        dump.add(game_name)
            .add(exe_name)
            .add(ntdll_name)
            .add_module(exe)
            .add_module(game)
            .add_module(ntdll)
            .add_thread(thread)
            .add_exception(ex)
            .add_memory(stack)
            .add_system_info(SystemInfo::new(Endian::Little).set_processor_architecture(
                minidump::format::ProcessorArchitecture::PROCESSOR_ARCHITECTURE_AMD64 as u16,
            ))
            .finish()
            .unwrap()
    }

    pub fn write_dump(dir: &Path, name: &str, code: u32, in_ntdll: bool) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, synth_dump(code, in_ntdll)).unwrap();
        path
    }

    #[test]
    fn extracts_the_exception_and_the_faulting_rva() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_dump(dir.path(), "crash.dmp", 0xC000_0005, false);
        let a = analyze(&path, 8, 8).unwrap();
        assert_eq!(a.exception_code, Some(0xC000_0005));
        assert_eq!(a.exception_name, "EXCEPTION_ACCESS_VIOLATION");
        let site = a.faulting.clone().unwrap();
        assert_eq!(site.name, "game.dll");
        assert_eq!(site.base, GAME_BASE);
        assert_eq!(site.rva, 0x1a2b3c);
        assert_eq!(a.blamed, a.faulting);
        assert_eq!(
            a.signature.as_ref().unwrap().key(),
            "game.dll+0x1a2b3c:c0000005"
        );
        let s = &a.summary;
        assert_eq!(s["exception"]["code"], "0xc0000005");
        assert!(
            s["exception"]["meaning"]
                .as_str()
                .unwrap()
                .contains("read from address 0x18")
        );
        assert!(
            s["exception"]["meaning"]
                .as_str()
                .unwrap()
                .contains("null pointer")
        );
        assert_eq!(s["faulting"]["rva"], "0x1a2b3c");
        assert_eq!(s["faulting"]["base"], format!("{GAME_BASE:#x}"));
        assert_eq!(s["thread"]["id"], 0x2a10);
        assert_eq!(s["frames"][0], "0 game.dll+0x1a2b3c");
        assert_eq!(s["registers"]["rcx"], "0x10");
        assert!(s.get("blamed").is_none());
        // ntdll is a system module, so it is not in the short module list.
        let modules = s["modules"].as_array().unwrap();
        assert!(
            modules
                .iter()
                .any(|m| m.as_str().unwrap().starts_with("game.dll "))
        );
        assert!(
            !modules
                .iter()
                .any(|m| m.as_str().unwrap().starts_with("ntdll.dll"))
        );
        assert_eq!(s["modules_total"], 3);
        assert_eq!(a.full["modules"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn a_fault_inside_windows_is_blamed_on_the_calling_module() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_dump(dir.path(), "heap.dmp", 0xC000_0374, true);
        let a = analyze(&path, 8, 8).unwrap();
        assert_eq!(a.faulting.as_ref().unwrap().name, "ntdll.dll");
        assert!(a.faulting.as_ref().unwrap().system);
        let blamed = a.blamed.clone().unwrap();
        assert_eq!(blamed.name, "game.dll");
        // A caller frame points into its call instruction: the return address minus one.
        assert_eq!(blamed.rva, 0x1a2b3c + 0x40 - 1);
        assert_eq!(a.summary["blamed"]["module"], "game.dll");
        assert_eq!(
            a.signature.unwrap().key(),
            format!("game.dll+{:#x}:c0000374", 0x1a2b3c + 0x40 - 1)
        );
        assert!(
            a.summary["exception"]["meaning"]
                .as_str()
                .unwrap()
                .contains("heap corruption")
        );
    }

    #[test]
    fn the_summary_respects_its_limits_and_a_bad_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_dump(dir.path(), "crash.dmp", 0xC000_0005, true);
        let a = analyze(&path, 1, 1).unwrap();
        assert_eq!(a.summary["frames"].as_array().unwrap().len(), 1);
        assert_eq!(a.summary["modules"].as_array().unwrap().len(), 1);
        assert!(a.summary.to_string().len() < 2000);
        let junk = dir.path().join("junk.dmp");
        std::fs::write(&junk, b"not a dump").unwrap();
        assert!(
            analyze(&junk, 8, 8)
                .unwrap_err()
                .contains("not a readable minidump")
        );
    }

    /// The eval's dumps and binary are made by these generators; this keeps the files in
    /// the repository the same as what the generators make now.
    #[test]
    fn eval_fixtures_are_current() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/re-toolpack");
        let mut files: Vec<(std::path::PathBuf, Vec<u8>)> = eval_dumps()
            .into_iter()
            .map(|(name, bytes)| (root.join("dumps").join(name), bytes))
            .collect();
        files.push((
            root.join("bin").join("game.dll"),
            crate::probe::tests::tiny_pe(false),
        ));
        let write = std::env::var_os("MAKINGREST_WRITE_FIXTURES").is_some();
        for (path, bytes) in files {
            if write {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, &bytes).unwrap();
            }
            let on_disk = std::fs::read(&path).unwrap_or_default();
            assert!(
                on_disk == bytes,
                "{} is out of date; rewrite it with MAKINGREST_WRITE_FIXTURES=1 cargo test -p makingrest-re eval_fixtures",
                path.display()
            );
        }
    }

    #[test]
    fn exception_tables_and_dates() {
        assert_eq!(
            exception_name(0xE06D_7363),
            Some("C++ exception (MSVC throw)")
        );
        assert!(exception_meaning(0xC000_0409, &[2]).contains("stack cookie"));
        assert!(
            exception_meaning(0xC000_0005, &[1, 0x7ff6_0000_1000]).starts_with("invalid write to")
        );
        assert!(exception_meaning(0xC000_0005, &[8, 0x1234_5678]).contains("DEP"));
        assert_eq!(iso_secs(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_secs(1_797_033_600), "2026-12-12T00:00:00Z");
        assert!(is_system_module("C:\\Windows\\System32\\KERNELBASE.dll"));
        assert!(is_system_module("vcruntime140_1.dll"));
        assert!(!is_system_module("C:\\Games\\Demo\\game.dll"));
    }
}
