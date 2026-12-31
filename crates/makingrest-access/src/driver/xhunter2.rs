//! MakingRest's configured-bridge adapter for the signed Wellbia `xhunter2.sys` driver.
//!
//! The authentication trampoline and request format are based on BlackSnufkin's MIT-licensed
//! AxHunter_v2 PoC. The driver and its WBMF authentication module are embedded so the bridge
//! has no downloaded runtime dependencies. This adapter only reads target memory; it does not
//! use AxHunter's process termination, injection, or privilege-escalation commands.

#[cfg(any(windows, test))]
use crate::roots::bridge::{
    BRIDGE_PROTOCOL_VERSION, BridgeErrorKind, BridgeModule, BridgeOp, BridgeRegion, BridgeReply,
    BridgeRequest, BridgeResponse,
};
#[cfg(any(windows, test))]
use crate::roots::{ModuleInfo, Region};
#[cfg(any(windows, test))]
use std::io::{BufRead, Write};

#[cfg(windows)]
use windows_imp::Session;

#[cfg(any(windows, test))]
trait Backend {
    fn read(&self, address: u64, len: usize) -> Result<Vec<u8>, String>;
    fn modules(&self) -> Result<Vec<ModuleInfo>, String>;
    fn regions(&self) -> Result<Vec<Region>, String>;
}

#[cfg(windows)]
impl Backend for Session {
    fn read(&self, address: u64, len: usize) -> Result<Vec<u8>, String> {
        self.read(address, len)
    }

    fn modules(&self) -> Result<Vec<ModuleInfo>, String> {
        self.modules()
    }

    fn regions(&self) -> Result<Vec<Region>, String> {
        self.regions()
    }
}

#[cfg(any(windows, test))]
fn serve_with<B, F>(
    input: impl BufRead,
    mut output: impl Write,
    mut connect: F,
) -> Result<(), String>
where
    B: Backend,
    F: FnMut(u32) -> Result<B, String>,
{
    let mut backend = None;
    for line in input.lines() {
        let line = line.map_err(|e| format!("could not read a bridge request: {e}"))?;
        let request: BridgeRequest = serde_json::from_str(&line)
            .map_err(|e| format!("could not decode a bridge request: {e}"))?;
        if request.version != BRIDGE_PROTOCOL_VERSION {
            return Err(format!("unsupported bridge protocol {}", request.version));
        }
        let response = match request.request {
            BridgeOp::Hello { pid } => match connect(pid) {
                Ok(connected) => {
                    backend = Some(connected);
                    BridgeReply::Ready {
                        writable: false,
                        modules: true,
                        regions: true,
                    }
                }
                Err(message) => failure(message),
            },
            BridgeOp::Read { address, len } => match backend.as_ref() {
                Some(backend) => match backend.read(address, len) {
                    Ok(data) if data.len() == len => BridgeReply::Data { data },
                    Ok(data) => failure(format!(
                        "the driver returned {} bytes when {len} were requested",
                        data.len()
                    )),
                    Err(message) => failure(message),
                },
                None => failure("the target is not attached"),
            },
            BridgeOp::ReadBatch { reads } => match backend.as_ref() {
                Some(backend) => {
                    let mut joined = Vec::new();
                    let mut failed = None;
                    for read in reads {
                        match backend.read(read.address, read.len) {
                            Ok(data) if data.len() == read.len => joined.extend(data),
                            Ok(data) => {
                                failed = Some(format!(
                                    "the driver returned {} bytes when {} were requested",
                                    data.len(),
                                    read.len
                                ));
                                break;
                            }
                            Err(message) => {
                                failed = Some(message);
                                break;
                            }
                        }
                    }
                    match failed {
                        Some(message) => failure(message),
                        None => BridgeReply::Data { data: joined },
                    }
                }
                None => failure("the target is not attached"),
            },
            BridgeOp::Modules => match backend.as_ref() {
                Some(backend) => match backend.modules() {
                    Ok(modules) if !modules.is_empty() => BridgeReply::Modules {
                        modules: modules
                            .into_iter()
                            .map(|m| BridgeModule {
                                name: m.name,
                                base: m.base,
                                size: m.size,
                                path: m.path,
                            })
                            .collect(),
                    },
                    Ok(_) => failure("the target has no loaded modules"),
                    Err(message) => failure(message),
                },
                None => failure("the target is not attached"),
            },
            BridgeOp::Regions => match backend.as_ref() {
                Some(backend) => match backend.regions() {
                    Ok(regions) if !regions.is_empty() => BridgeReply::Regions {
                        regions: regions
                            .into_iter()
                            .map(|r| BridgeRegion {
                                base: r.base,
                                size: r.size,
                                protection: r.protection,
                                state: r.state,
                                kind: r.kind,
                            })
                            .collect(),
                    },
                    Ok(_) => failure("the target has no memory regions"),
                    Err(message) => failure(message),
                },
                None => failure("the target is not attached"),
            },
            BridgeOp::Write { .. } => BridgeReply::Error {
                kind: BridgeErrorKind::Unsupported,
                message: "the xhunter2 bridge is read-only".into(),
            },
        };
        serde_json::to_writer(
            &mut output,
            &BridgeResponse {
                version: BRIDGE_PROTOCOL_VERSION,
                id: request.id,
                response,
            },
        )
        .map_err(|e| format!("could not encode a bridge response: {e}"))?;
        output
            .write_all(b"\n")
            .and_then(|()| output.flush())
            .map_err(|e| format!("could not write a bridge response: {e}"))?;
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn failure(message: impl Into<String>) -> BridgeReply {
    BridgeReply::Error {
        kind: BridgeErrorKind::Failed,
        message: message.into(),
    }
}

/// Runs the configured-bridge protocol on stdin/stdout until stdin closes.
pub fn run_bridge() -> Result<(), String> {
    #[cfg(windows)]
    {
        serve_with(
            std::io::stdin().lock(),
            std::io::stdout().lock(),
            Session::connect,
        )
    }
    #[cfg(not(windows))]
    {
        Err("the xhunter2 bridge only runs on Windows".into())
    }
}

#[cfg(windows)]
mod windows_imp {
    use super::*;
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Storage::FileSystem::WriteFile;
    use windows::Win32::System::Memory::{
        MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEM_RELEASE, MEM_RESERVE,
        MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
        PAGE_WRITECOPY, VirtualAlloc, VirtualFree, VirtualProtect,
    };
    use windows::Win32::System::Services::{
        CloseServiceHandle, CreateServiceW, OpenSCManagerW, OpenServiceW, SC_HANDLE,
        SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE, SERVICE_DEMAND_START, SERVICE_ERROR_NORMAL,
        SERVICE_KERNEL_DRIVER, SERVICE_QUERY_STATUS, SERVICE_START, StartServiceW,
    };
    use windows::Win32::System::Threading::{
        CreateThread, GetCurrentProcessId, INFINITE, THREAD_CREATE_RUN_IMMEDIATELY,
        WaitForSingleObject,
    };
    use windows::core::PCWSTR;

    type Handle = isize;
    type NtStatus = i32;

    const REQ_SZ: usize = 1184;
    const RESP_SZ: usize = 786;
    const SEED_KEY: u32 = 0x41414141;
    const MAGIC_XOR: u32 = 0x70506202;
    const OPCODE_OFF: usize = 36;
    const RESP_PTR_OFF: usize = 40;
    const WBCC_OFF: usize = 48;
    const WBCC_LEN: usize = 536;
    const ARG_OFF: usize = 584;
    const CMD_REGISTER: u32 = 777;
    const CMD_SET_FLAGS: u32 = 775;
    const CMD_FLAG_30: u32 = 779;
    const CMD_OPEN_PROC: u32 = 785;
    const CMD_READ_MEM: u32 = 787;
    const PROC_ALL_ACCESS: u32 = 0x1FFFFF;
    const SERVICE_NAME: &str = "xhunter2";
    const DEVICE_NAME: &str = r"\Device\xhunter2";

    static DRIVER: &[u8] = include_bytes!("xhunter2/xhunter2.sys");
    static WBMF_DLL: &[u8] = include_bytes!("xhunter2/wbmf_module.dll");

    #[repr(C)]
    struct UNICODE_STRING {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }
    #[repr(C)]
    struct OBJECT_ATTRIBUTES {
        length: u32,
        root_directory: Handle,
        object_name: *const UNICODE_STRING,
        attributes: u32,
        security_descriptor: *const c_void,
        security_quality_of_service: *const c_void,
    }
    #[repr(C)]
    struct IO_STATUS_BLOCK {
        status: NtStatus,
        information: usize,
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtCreateFile(
            file_handle: *mut Handle,
            desired_access: u32,
            object_attributes: *const OBJECT_ATTRIBUTES,
            io_status_block: *mut IO_STATUS_BLOCK,
            allocation_size: *const i64,
            file_attributes: u32,
            share_access: u32,
            create_disposition: u32,
            create_options: u32,
            ea_buffer: *const c_void,
            ea_length: u32,
        ) -> NtStatus;
        fn NtClose(handle: Handle) -> NtStatus;
        fn NtQueryInformationProcess(
            process_handle: Handle,
            process_information_class: u32,
            process_information: *mut c_void,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> NtStatus;
        fn NtReadVirtualMemory(
            process_handle: Handle,
            base_address: *const c_void,
            buffer: *mut c_void,
            number_of_bytes_to_read: usize,
            number_of_bytes_read: *mut usize,
        ) -> NtStatus;
        fn NtQueryVirtualMemory(
            process_handle: Handle,
            base_address: *const c_void,
            memory_information_class: u32,
            memory_information: *mut c_void,
            memory_information_length: usize,
            return_length: *mut usize,
        ) -> NtStatus;
    }

    struct Scm(SC_HANDLE);
    impl Drop for Scm {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn ensure_driver() -> Result<(), String> {
        let name = wide(SERVICE_NAME);
        let scm = unsafe {
            OpenSCManagerW(
                PCWSTR::null(),
                PCWSTR::null(),
                SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE,
            )
        }
        .map_err(|e| format!("could not open the service manager (run elevated): {e}"))?;
        let scm = Scm(scm);
        let service = unsafe {
            OpenServiceW(
                scm.0,
                PCWSTR(name.as_ptr()),
                SERVICE_START | SERVICE_QUERY_STATUS,
            )
        };
        let service = match service {
            Ok(service) => service,
            Err(_) => {
                let path = driver_path()?;
                std::fs::write(&path, DRIVER)
                    .map_err(|e| format!("could not stage xhunter2.sys: {e}"))?;
                let path = wide(&path.to_string_lossy());
                unsafe {
                    CreateServiceW(
                        scm.0,
                        PCWSTR(name.as_ptr()),
                        PCWSTR(name.as_ptr()),
                        SERVICE_START | SERVICE_QUERY_STATUS,
                        SERVICE_KERNEL_DRIVER,
                        SERVICE_DEMAND_START,
                        SERVICE_ERROR_NORMAL,
                        PCWSTR(path.as_ptr()),
                        PCWSTR::null(),
                        None,
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR::null(),
                    )
                }
                .map_err(|e| format!("could not install xhunter2.sys (run elevated): {e}"))?
            }
        };
        let service = Scm(service);
        if let Err(e) = unsafe { StartServiceW(service.0, None) } {
            // ERROR_SERVICE_ALREADY_RUNNING (1056) is success for this shared device.
            if (e.code().0 as u32) & 0xFFFF != 1056 {
                return Err(format!("could not start xhunter2.sys: {e}"));
            }
        }
        Ok(())
    }

    fn driver_path() -> Result<PathBuf, String> {
        let path = std::env::temp_dir().join("xhunter2.sys");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("could not create the driver staging directory: {e}"))?;
        }
        Ok(path)
    }

    struct OpenArgs {
        ea: Box<[u8; 549]>,
        path: Vec<u16>,
    }

    unsafe extern "system" fn open_worker(parameter: *mut c_void) -> u32 {
        let args = unsafe { &*(parameter as *const OpenArgs) };
        let us = UNICODE_STRING {
            length: ((args.path.len() - 1) * 2) as u16,
            maximum_length: ((args.path.len() - 1) * 2) as u16,
            buffer: args.path.as_ptr() as *mut u16,
        };
        let oa = OBJECT_ATTRIBUTES {
            length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            root_directory: 0,
            object_name: &us,
            attributes: 0x40,
            security_descriptor: ptr::null(),
            security_quality_of_service: ptr::null(),
        };
        let mut iosb = IO_STATUS_BLOCK {
            status: 0,
            information: 0,
        };
        let mut handle = 0;
        let status = unsafe {
            NtCreateFile(
                &mut handle,
                0xC0100000,
                &oa,
                &mut iosb,
                ptr::null(),
                0,
                0,
                1,
                0x20,
                args.ea.as_ptr() as *const c_void,
                args.ea.len() as u32,
            )
        };
        DEVICE_HANDLE.store(handle, Ordering::SeqCst);
        OPEN_STATUS.store(status, Ordering::SeqCst);
        0
    }

    static OPEN_STATUS: AtomicI32 = AtomicI32::new(i32::MIN);
    static DEVICE_HANDLE: AtomicIsize = AtomicIsize::new(0);
    static WRITE_SUCCEEDED: AtomicBool = AtomicBool::new(false);

    struct WriteArgs {
        device: Handle,
        request: Box<[u8; REQ_SZ]>,
        response: Box<[u8; RESP_SZ]>,
    }

    unsafe extern "system" fn write_worker(parameter: *mut c_void) -> u32 {
        let args = unsafe { &mut *(parameter as *mut WriteArgs) };
        let mut written = 0u32;
        let succeeded = unsafe {
            WriteFile(
                HANDLE(args.device as *mut c_void),
                Some(args.request.as_slice()),
                Some(&mut written),
                None,
            )
        }
        .is_ok();
        WRITE_SUCCEEDED.store(succeeded, Ordering::SeqCst);
        0
    }

    struct Device {
        handle: Handle,
        pe: *mut u8,
        image_size: usize,
    }
    unsafe impl Send for Device {}

    impl Drop for Device {
        fn drop(&mut self) {
            unsafe {
                let _ = NtClose(self.handle);
                let _ = VirtualFree(self.pe as *mut c_void, 0, MEM_RELEASE);
            }
        }
    }

    impl Device {
        fn write(
            &self,
            request: Box<[u8; REQ_SZ]>,
            response: Box<[u8; RESP_SZ]>,
        ) -> Result<Box<[u8; RESP_SZ]>, String> {
            install_trampoline(self.pe, write_worker as *const () as u64);
            let mut args = Box::new(WriteArgs {
                device: self.handle,
                request,
                response,
            });
            WRITE_SUCCEEDED.store(false, Ordering::SeqCst);
            let parameter = Box::as_mut(&mut args) as *mut WriteArgs as *const c_void;
            unsafe {
                set_page_rx(self.pe, self.image_size);
            }
            let thread = unsafe {
                CreateThread(
                    None,
                    0,
                    Some(std::mem::transmute::<
                        usize,
                        unsafe extern "system" fn(*mut c_void) -> u32,
                    >(self.pe as usize + 0x500)),
                    Some(parameter),
                    THREAD_CREATE_RUN_IMMEDIATELY,
                    None,
                )
            }
            .map_err(|e| format!("could not start the WBMF request thread: {e}"));
            let thread = match thread {
                Ok(thread) => thread,
                Err(error) => {
                    unsafe {
                        set_page_rw(self.pe, self.image_size);
                    }
                    return Err(error);
                }
            };
            unsafe {
                WaitForSingleObject(thread, INFINITE);
                let _ = CloseHandle(thread);
                set_page_rw(self.pe, self.image_size);
            }
            if !WRITE_SUCCEEDED.load(Ordering::SeqCst) {
                return Err("the xhunter2 request write failed".into());
            }
            Ok(args.response.clone())
        }

        fn open() -> Result<Self, String> {
            ensure_driver()?;
            let (pe, image_size) = map_wbmf()?;
            let trampoline = pe as u64 + 0x500;
            install_trampoline(pe, open_worker as *const () as u64);
            let mut ea = Box::new([0u8; 549]);
            ea[5] = 4;
            ea[6..8].copy_from_slice(&(WBCC_LEN as u16).to_le_bytes());
            ea[8..13].copy_from_slice(b"WBCT\0");
            let wbct = &mut ea[13..];
            wbct[0..4].copy_from_slice(b"WBCT");
            wbct[4..6].copy_from_slice(&(WBCC_LEN as u16).to_le_bytes());
            wbct[6..8].copy_from_slice(&2u16.to_le_bytes());
            wbct[16..24].copy_from_slice(&(pe as u64).to_le_bytes());
            wbct[24..32].copy_from_slice(&(pe as u64).to_le_bytes());
            let args = Box::new(OpenArgs {
                ea,
                path: wide(DEVICE_NAME),
            });
            unsafe {
                set_page_rx(pe, image_size);
            }
            let thread = unsafe {
                CreateThread(
                    None,
                    0,
                    Some(std::mem::transmute::<
                        usize,
                        unsafe extern "system" fn(*mut c_void) -> u32,
                    >(trampoline as usize)),
                    Some(Box::as_ptr(&args) as *const c_void),
                    THREAD_CREATE_RUN_IMMEDIATELY,
                    None,
                )
            };
            let thread = match thread {
                Ok(thread) => thread,
                Err(e) => {
                    unsafe {
                        set_page_rw(pe, image_size);
                        let _ = VirtualFree(pe as *mut c_void, 0, MEM_RELEASE);
                    }
                    return Err(format!(
                        "could not start the WBMF authentication thread: {e}"
                    ));
                }
            };
            unsafe {
                WaitForSingleObject(thread, INFINITE);
                let _ = CloseHandle(thread);
                set_page_rw(pe, image_size);
            }
            drop(args);
            let status = OPEN_STATUS.load(Ordering::SeqCst);
            let handle = DEVICE_HANDLE.load(Ordering::SeqCst);
            if status != 0 || handle == 0 {
                unsafe {
                    let _ = VirtualFree(pe as *mut c_void, 0, MEM_RELEASE);
                }
                return Err(format!(
                    "xhunter2 refused the authenticated device open: NTSTATUS {status:#010x}"
                ));
            }
            Ok(Self {
                handle,
                pe,
                image_size,
            })
        }
    }

    fn map_wbmf() -> Result<(*mut u8, usize), String> {
        let data = WBMF_DLL;
        if data.len() < 0x40 {
            return Err("the embedded WBMF module is too small".into());
        }
        let lfanew = u32::from_le_bytes(data[0x3c..0x40].try_into().unwrap()) as usize;
        if lfanew + 0x60 > data.len() || &data[lfanew..lfanew + 4] != b"PE\0\0" {
            return Err("the embedded WBMF module is not a PE image".into());
        }
        let image_base =
            u32::from_le_bytes(data[lfanew + 52..lfanew + 56].try_into().unwrap()) as u64;
        let image_size =
            u32::from_le_bytes(data[lfanew + 80..lfanew + 84].try_into().unwrap()) as usize;
        if image_size == 0 || image_size > 0x10_000_000 {
            return Err("the embedded WBMF module has an invalid image size".into());
        }
        let base = unsafe {
            let preferred = VirtualAlloc(
                Some(image_base as *const c_void),
                image_size,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            if !preferred.is_null() {
                preferred as *mut u8
            } else {
                let other =
                    VirtualAlloc(None, image_size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
                if other.is_null() {
                    return Err("could not map the WBMF authentication module".into());
                }
                other as *mut u8
            }
        };
        unsafe {
            ptr::copy_nonoverlapping(data.as_ptr(), base, data.len().min(image_size));
        }
        let valid = unsafe {
            0x290A0 + 4 <= image_size && std::slice::from_raw_parts(base.add(0x290A0), 4) == b"WBMF"
        };
        if !valid {
            unsafe {
                let _ = VirtualFree(base as *mut c_void, 0, MEM_RELEASE);
            }
            return Err("the embedded WBMF module failed its magic check".into());
        }
        Ok((base, image_size))
    }

    fn install_trampoline(pe: *mut u8, target: u64) {
        let mut trampoline = [0u8; 14];
        trampoline[0] = 0xFF;
        trampoline[1] = 0x25;
        trampoline[6..14].copy_from_slice(&target.to_le_bytes());
        unsafe {
            ptr::copy_nonoverlapping(trampoline.as_ptr(), pe.add(0x500), 14);
        }
    }

    unsafe fn set_page_rx(base: *mut u8, size: usize) {
        let mut old = PAGE_READWRITE;
        unsafe {
            let _ = VirtualProtect(base as *const c_void, size, PAGE_EXECUTE_READ, &mut old);
        }
    }

    unsafe fn set_page_rw(base: *mut u8, size: usize) {
        let mut old = PAGE_EXECUTE_READ;
        unsafe {
            let _ = VirtualProtect(base as *const c_void, size, PAGE_READWRITE, &mut old);
        }
    }

    fn make_wbcc(pe_base: u64) -> [u8; WBCC_LEN] {
        let mut wbcc = [0u8; WBCC_LEN];
        wbcc[0..4].copy_from_slice(b"WBCC");
        wbcc[4..6].copy_from_slice(&(WBCC_LEN as u16).to_le_bytes());
        wbcc[6..8].copy_from_slice(&1u16.to_le_bytes());
        wbcc[16..24].copy_from_slice(&pe_base.to_le_bytes());
        wbcc
    }

    fn send_cmd(
        device: &Device,
        opcode: u32,
        wbcc: &[u8; WBCC_LEN],
        fill: impl FnOnce(&mut [u8]),
    ) -> Result<(i32, u64), String> {
        let response = Box::new([0u8; RESP_SZ]);
        let mut request = Box::new([0u8; REQ_SZ]);
        request[24..28].copy_from_slice(&(REQ_SZ as u32).to_le_bytes());
        request[28..32].copy_from_slice(&(MAGIC_XOR ^ SEED_KEY).to_le_bytes());
        request[32..36].copy_from_slice(&SEED_KEY.to_le_bytes());
        request[OPCODE_OFF..OPCODE_OFF + 4].copy_from_slice(&opcode.to_le_bytes());
        request[RESP_PTR_OFF..RESP_PTR_OFF + 8]
            .copy_from_slice(&(response.as_ptr() as u64).to_le_bytes());
        request[WBCC_OFF..WBCC_OFF + WBCC_LEN].copy_from_slice(wbcc);
        fill(request.as_mut_slice());
        let seed = u32::from_le_bytes(request[32..36].try_into().unwrap());
        let mut state = 1864026567u32.wrapping_sub(1640531535u32.wrapping_mul(seed ^ 0x7B85F243));
        for byte in &mut request[36..] {
            state = 1664525u32.wrapping_mul(state).wrapping_add(1013904223);
            *byte ^= ((state >> 23) & 0xFF) as u8;
        }
        let mut response = device.write(request, response)?;
        let mut state =
            1864026567u32.wrapping_sub(1640531535u32.wrapping_mul(SEED_KEY ^ 0x847A0DBC));
        for byte in &mut response[36..] {
            state = 1664525u32.wrapping_mul(state).wrapping_add(1013904223);
            *byte ^= ((state >> 23) & 0xFF) as u8;
        }
        Ok((
            i32::from_le_bytes(response[36..40].try_into().unwrap()),
            u64::from_le_bytes(response[40..48].try_into().unwrap()),
        ))
    }

    pub struct Session {
        device: Device,
        wbcc: [u8; WBCC_LEN],
        process: u64,
    }

    impl Session {
        pub fn connect(pid: u32) -> Result<Self, String> {
            let device = Device::open()?;
            let wbcc = make_wbcc(device.pe as u64);
            let our_pid = unsafe { GetCurrentProcessId() };
            let (register, _) = send_cmd(&device, CMD_REGISTER, &wbcc, |_| {})?;
            let user_buffer = [0u8; 64];
            let (flag_30, _) = send_cmd(&device, CMD_FLAG_30, &wbcc, |request| {
                request[ARG_OFF..ARG_OFF + 8]
                    .copy_from_slice(&(user_buffer.as_ptr() as u64).to_le_bytes());
                request[ARG_OFF + 8..ARG_OFF + 12].copy_from_slice(&64u32.to_le_bytes());
            })?;
            let (set_flags, _) = send_cmd(&device, CMD_SET_FLAGS, &wbcc, |request| {
                request[ARG_OFF..ARG_OFF + 4].copy_from_slice(&our_pid.to_le_bytes());
                request[ARG_OFF + 4..ARG_OFF + 8].copy_from_slice(&8u32.to_le_bytes());
            })?;
            if register != 0 || flag_30 != 0 || set_flags != 0 {
                return Err(format!(
                    "xhunter2 authentication failed: {register:#010x}/{flag_30:#010x}/{set_flags:#010x}"
                ));
            }
            let (status, process) = send_cmd(&device, CMD_OPEN_PROC, &wbcc, |request| {
                request[ARG_OFF..ARG_OFF + 4].copy_from_slice(&pid.to_le_bytes());
                request[ARG_OFF + 4..ARG_OFF + 8].copy_from_slice(&PROC_ALL_ACCESS.to_le_bytes());
            })?;
            if status != 0 || process == 0 {
                return Err(format!(
                    "xhunter2 could not open process {pid}: NTSTATUS {status:#010x}"
                ));
            }
            Ok(Self {
                device,
                wbcc,
                process,
            })
        }

        pub fn read(&self, address: u64, len: usize) -> Result<Vec<u8>, String> {
            if len == 0 {
                return Ok(Vec::new());
            }
            if address == 0 || address.checked_add(len as u64 - 1).is_none() {
                return Err("the requested address range is invalid".into());
            }
            let mut output = vec![0u8; len];
            // CMD_OPEN_PROC returns a full-access handle in this process. Reading through it avoids
            // one encrypted driver round trip for every small field in a streamed scene. Keep the
            // driver read as the compatibility path if a handle does not permit virtual reads.
            let mut direct = 0usize;
            let status = unsafe {
                NtReadVirtualMemory(
                    self.process as Handle,
                    address as *const c_void,
                    output.as_mut_ptr() as *mut c_void,
                    len,
                    &mut direct,
                )
            };
            if status == 0 && direct == len {
                return Ok(output);
            }
            let mut offset = 0usize;
            while offset < len {
                let chunk = (len - offset).min(0x1000);
                let source = address + offset as u64;
                let destination = output.as_mut_ptr() as u64 + offset as u64;
                let (status, raw) = send_cmd(&self.device, CMD_READ_MEM, &self.wbcc, |request| {
                    request[ARG_OFF..ARG_OFF + 8].copy_from_slice(&self.process.to_le_bytes());
                    request[ARG_OFF + 8..ARG_OFF + 16].copy_from_slice(&source.to_le_bytes());
                    request[ARG_OFF + 16..ARG_OFF + 24].copy_from_slice(&destination.to_le_bytes());
                    request[ARG_OFF + 24..ARG_OFF + 28]
                        .copy_from_slice(&(chunk as u32).to_le_bytes());
                })?;
                let read = raw as u32 as usize;
                if status != 0 || read == 0 || read > chunk {
                    return Err(format!(
                        "xhunter2 read {read}/{chunk} bytes at {source:#x}: NTSTATUS {status:#010x}"
                    ));
                }
                offset += read;
            }
            Ok(output)
        }

        fn read_array<const N: usize>(&self, address: u64) -> Result<[u8; N], String> {
            Ok(self.read(address, N)?.try_into().unwrap())
        }

        fn read_u64(&self, address: u64) -> Result<u64, String> {
            Ok(u64::from_le_bytes(self.read_array(address)?))
        }

        fn read_u16(&self, address: u64) -> Result<u16, String> {
            Ok(u16::from_le_bytes(self.read_array(address)?))
        }

        fn read_unicode(&self, address: u64) -> Result<String, String> {
            let len = self.read_u16(address)? as usize;
            if len == 0 {
                return Ok(String::new());
            }
            if len > 32_768 || !len.is_multiple_of(2) {
                return Err("the target module has an invalid name".into());
            }
            let pointer = self.read_u64(address + 8)?;
            let bytes = self.read(pointer, len)?;
            Ok(String::from_utf16_lossy(
                &bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .collect::<Vec<_>>(),
            ))
        }

        pub fn modules(&self) -> Result<Vec<ModuleInfo>, String> {
            let mut basic = [0u8; 48];
            let mut returned = 0u32;
            let status = unsafe {
                NtQueryInformationProcess(
                    self.process as Handle,
                    0,
                    basic.as_mut_ptr() as *mut c_void,
                    basic.len() as u32,
                    &mut returned,
                )
            };
            if status != 0 {
                return Err(format!(
                    "could not query the target PEB: NTSTATUS {status:#010x}"
                ));
            }
            let peb = u64::from_le_bytes(basic[8..16].try_into().unwrap());
            let ldr = self.read_u64(peb + 0x18)?;
            if ldr == 0 {
                return Err("the target loader is not initialized".into());
            }
            let head = ldr + 0x20;
            let mut link = self.read_u64(head)?;
            let mut modules = Vec::new();
            for _ in 0..1024 {
                if link == 0 || link == head {
                    break;
                }
                let base = self.read_u64(link + 0x20)?;
                let size = self.read_u64(link + 0x30)?;
                let path = self.read_unicode(link + 0x38).unwrap_or_default();
                let name = self
                    .read_unicode(link + 0x48)
                    .unwrap_or_else(|_| path.rsplit(['\\', '/']).next().unwrap_or_default().into());
                if base != 0 && size != 0 && !name.is_empty() {
                    modules.push(ModuleInfo {
                        name,
                        base,
                        size,
                        path,
                    });
                }
                let next = self.read_u64(link)?;
                if next == link {
                    break;
                }
                link = next;
            }
            Ok(modules)
        }

        pub fn regions(&self) -> Result<Vec<Region>, String> {
            let mut regions = Vec::new();
            let mut address = 0u64;
            loop {
                let mut info = MEMORY_BASIC_INFORMATION::default();
                let mut returned = 0usize;
                let status = unsafe {
                    NtQueryVirtualMemory(
                        self.process as Handle,
                        address as *const c_void,
                        0,
                        &mut info as *mut MEMORY_BASIC_INFORMATION as *mut c_void,
                        std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                        &mut returned,
                    )
                };
                if status != 0 {
                    break;
                }
                let base = info.BaseAddress as usize as u64;
                let size = info.RegionSize as u64;
                if size == 0 {
                    break;
                }
                let state = if info.State == MEM_COMMIT {
                    "commit"
                } else {
                    "reserve"
                };
                let kind = if info.Type == MEM_IMAGE {
                    "image"
                } else if info.Type == MEM_MAPPED {
                    "mapped"
                } else if info.Type == MEM_PRIVATE {
                    "private"
                } else {
                    "free"
                };
                regions.push(Region {
                    base,
                    size,
                    protection: protection_name(info.Protect),
                    state: state.into(),
                    kind: kind.into(),
                });
                let next = base.saturating_add(size);
                if next <= address || next >= 0x7fff_ffff_ffff {
                    break;
                }
                address = next;
            }
            Ok(regions)
        }
    }

    pub(super) fn protection_name(
        protection: windows::Win32::System::Memory::PAGE_PROTECTION_FLAGS,
    ) -> String {
        // Match the process provider: PAGE_GUARD is a modifier, not a base permission.
        // In particular, a guard-only region is `noaccess+guard`, never bare `+guard`.
        let guard = protection.contains(PAGE_GUARD);
        let base = protection.0 & !PAGE_GUARD.0;
        let mut name = if base == 0 || base == PAGE_NOACCESS.0 {
            "noaccess".to_string()
        } else if base == PAGE_READONLY.0 {
            "r".into()
        } else if base == PAGE_READWRITE.0 {
            "rw".into()
        } else if base == PAGE_WRITECOPY.0 {
            "rwc".into()
        } else if base == PAGE_EXECUTE_READ.0 {
            "rx".into()
        } else if base == PAGE_EXECUTE_READWRITE.0 {
            "rwx".into()
        } else if base == PAGE_EXECUTE_WRITECOPY.0 {
            "rwxc".into()
        } else {
            format!("0x{:x}", protection.0)
        };
        if guard {
            name.push_str("+guard");
        }
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};
    use windows::Win32::System::Memory::{
        PAGE_GUARD, PAGE_NOACCESS, PAGE_PROTECTION_FLAGS, PAGE_READONLY,
    };
    use windows_imp::protection_name;

    #[test]
    fn guard_regions_have_a_base_permission() {
        assert_eq!(protection_name(PAGE_GUARD), "noaccess+guard");
        assert_eq!(
            protection_name(PAGE_PROTECTION_FLAGS(PAGE_GUARD.0 | PAGE_NOACCESS.0)),
            "noaccess+guard"
        );
        assert_eq!(
            protection_name(PAGE_PROTECTION_FLAGS(PAGE_GUARD.0 | PAGE_READONLY.0)),
            "r+guard"
        );
    }

    struct Fake {
        memory: Vec<u8>,
        reads: Arc<Mutex<Vec<(u64, usize)>>>,
    }

    impl Backend for Fake {
        fn read(&self, address: u64, len: usize) -> Result<Vec<u8>, String> {
            self.reads.lock().unwrap().push((address, len));
            let start = address.checked_sub(0x1000).unwrap() as usize;
            Ok(self.memory[start..start + len].to_vec())
        }

        fn modules(&self) -> Result<Vec<ModuleInfo>, String> {
            Ok(vec![ModuleInfo {
                name: "game.exe".into(),
                base: 0x1000,
                size: self.memory.len() as u64,
                path: "C:\\game.exe".into(),
            }])
        }

        fn regions(&self) -> Result<Vec<Region>, String> {
            Ok(vec![Region {
                base: 0x1000,
                size: self.memory.len() as u64,
                protection: "rw".into(),
                state: "commit".into(),
                kind: "image".into(),
            }])
        }
    }

    #[test]
    fn the_bridge_serves_known_bytes_and_lists_without_process_access() {
        let requests = concat!(
            "{\"version\":2,\"id\":1,\"request\":{\"op\":\"hello\",\"pid\":42}}\n",
            "{\"version\":2,\"id\":2,\"request\":{\"op\":\"modules\"}}\n",
            "{\"version\":2,\"id\":3,\"request\":{\"op\":\"regions\"}}\n",
            "{\"version\":2,\"id\":4,\"request\":{\"op\":\"read\",\"address\":4098,\"len\":4}}\n",
            "{\"version\":2,\"id\":5,\"request\":{\"op\":\"write\",\"address\":4096,\"data\":\"00\"}}\n"
        );
        let reads = Arc::new(Mutex::new(Vec::new()));
        let mut output = Vec::new();
        serve_with(Cursor::new(requests), &mut output, |pid| {
            assert_eq!(pid, 42);
            Ok(Fake {
                memory: (0..64).collect(),
                reads: reads.clone(),
            })
        })
        .unwrap();
        let replies: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&output)
            .into_iter()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(replies[0]["response"]["result"], "ready");
        assert_eq!(replies[0]["response"]["writable"], false);
        assert_eq!(replies[1]["response"]["modules"][0]["name"], "game.exe");
        assert_eq!(replies[2]["response"]["regions"][0]["base"], 4096);
        assert_eq!(replies[3]["response"]["data"], "02030405");
        assert_eq!(replies[4]["response"]["kind"], "unsupported");
        assert_eq!(*reads.lock().unwrap(), [(0x1002, 4)]);
    }

    #[test]
    fn a_failed_driver_read_is_an_error_not_a_process_fallback() {
        struct Failed;
        impl Backend for Failed {
            fn read(&self, _: u64, _: usize) -> Result<Vec<u8>, String> {
                Err("driver read failed".into())
            }
            fn modules(&self) -> Result<Vec<ModuleInfo>, String> {
                unreachable!()
            }
            fn regions(&self) -> Result<Vec<Region>, String> {
                unreachable!()
            }
        }
        let requests = concat!(
            "{\"version\":2,\"id\":1,\"request\":{\"op\":\"hello\",\"pid\":42}}\n",
            "{\"version\":2,\"id\":2,\"request\":{\"op\":\"read\",\"address\":4096,\"len\":4}}\n"
        );
        let mut output = Vec::new();
        serve_with(Cursor::new(requests), &mut output, |_| Ok(Failed)).unwrap();
        let replies: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&output)
            .into_iter()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(replies[1]["response"]["result"], "error");
        assert_eq!(replies[1]["response"]["message"], "driver read failed");
    }
}
