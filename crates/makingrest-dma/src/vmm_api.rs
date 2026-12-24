//! Optional `vmm.dll` API read root, used when a MemProcFS mount (Dokany) is unavailable.
//! The harness still prefers the mount; this path loads the bundled VMM DLL by absolute
//! path and calls its `VMMDLL_*` exports.

use crate::memprocfs::MemProcFsConfig;
use makingrest_access::roots::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use std::path::Path;

/// A vmm.dll-backed root. Region/module metadata is limited to what the API returns; the
/// mount remains the default read root.
pub struct VmmRoot {
    #[cfg(windows)]
    api: VmmApi,
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
    pid: u32,
    detail: String,
}

#[cfg(windows)]
struct VmmLibrary(windows::Win32::Foundation::HMODULE);

#[cfg(windows)]
impl Drop for VmmLibrary {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::FreeLibrary(self.0);
        }
    }
}

#[cfg(windows)]
struct VmmApi {
    _module: VmmLibrary,
    close: unsafe extern "system" fn(windows::Win32::Foundation::HANDLE),
    mem_read_ex: unsafe extern "system" fn(
        windows::Win32::Foundation::HANDLE,
        u32,
        u64,
        *mut u8,
        u32,
        *mut u32,
        u64,
    ) -> windows::core::BOOL,
}

#[cfg(windows)]
impl VmmApi {
    fn open(dll: &Path, device: &str) -> WbResult<(Self, windows::Win32::Foundation::HANDLE)> {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        use windows::core::{PCSTR, PCWSTR};
        let wide: Vec<u16> = dll
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let module = VmmLibrary(unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }.map_err(|e| {
            TypedFailure::new(
                "VmmLoadFailed",
                format!("could not load {}: {e}", dll.display()),
                "run `makingrest-wb payload verify memprocfs` or reinstall MakingRest",
            )
        })?);
        let init_sym =
            unsafe { GetProcAddress(module.0, PCSTR(c"VMMDLL_Initialize".as_ptr().cast())) }
                .ok_or_else(|| {
                    TypedFailure::new(
                        "VmmLoadFailed",
                        "vmm.dll has no VMMDLL_Initialize export",
                        "check the bundled MemProcFS version matches the harness",
                    )
                })?;
        let read_sym =
            unsafe { GetProcAddress(module.0, PCSTR(c"VMMDLL_MemReadEx".as_ptr().cast())) }
                .ok_or_else(|| {
                    TypedFailure::new(
                        "VmmLoadFailed",
                        "vmm.dll has no VMMDLL_MemReadEx export",
                        "check the bundled MemProcFS version matches the harness",
                    )
                })?;
        let close_sym = unsafe { GetProcAddress(module.0, PCSTR(c"VMMDLL_Close".as_ptr().cast())) }
            .ok_or_else(|| {
                TypedFailure::new(
                    "VmmLoadFailed",
                    "vmm.dll has no VMMDLL_Close export",
                    "check the bundled MemProcFS version matches the harness",
                )
            })?;
        let init: unsafe extern "system" fn(i32, *const *const i8) -> HANDLE =
            unsafe { std::mem::transmute(init_sym) };
        let mem_read_ex: unsafe extern "system" fn(
            HANDLE,
            u32,
            u64,
            *mut u8,
            u32,
            *mut u32,
            u64,
        ) -> windows::core::BOOL = unsafe { std::mem::transmute(read_sym) };
        let close: unsafe extern "system" fn(HANDLE) = unsafe { std::mem::transmute(close_sym) };
        // VMMDLL_Initialize(argc, argv): String[] in Rust -> char**
        let arg0 = std::ffi::CString::new("-device").unwrap();
        let arg1 = std::ffi::CString::new(if device.is_empty() { "fpga" } else { device }).unwrap();
        let args = [arg0.as_ptr(), arg1.as_ptr()];
        let handle = unsafe { init(2, args.as_ptr()) };
        if handle.is_invalid() {
            return Err(TypedFailure::new(
                "DeviceOpenFailed",
                format!("VMMDLL_Initialize failed for device `{device}`"),
                "check the DMA card and its driver; or mount MemProcFS and use [dma] memprocfs_root",
            ));
        }
        Ok((
            Self {
                _module: module,
                close,
                mem_read_ex,
            },
            handle,
        ))
    }
}

impl VmmRoot {
    /// Opens the card through `vmm.dll` with `-device <device>`.
    pub fn open(config: &MemProcFsConfig, dll: &Path, device: &str) -> WbResult<Self> {
        #[cfg(windows)]
        {
            let (api, handle) = VmmApi::open(dll, device)?;
            Ok(Self {
                api,
                handle,
                pid: config.pid,
                detail: format!("vmm.dll ({device})"),
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (config, dll, device);
            Err(TypedFailure::unsupported(
                "vmm.dll API mode is built for Windows",
                "use a synthetic MemProcFS fixture root in tests",
            ))
        }
    }
}

#[cfg(windows)]
impl Drop for VmmRoot {
    fn drop(&mut self) {
        unsafe {
            (self.api.close)(self.handle);
        }
    }
}

unsafe impl Send for VmmRoot {}

impl MemoryAccess for VmmRoot {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: "dma".into(),
            pid: Some(self.pid),
            writable: false,
            detail: Some(self.detail.clone()),
        }
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        Err(TypedFailure::unsupported(
            "vmm.dll root does not list regions",
            "mount MemProcFS and use [dma] memprocfs_root for regions and modules",
        ))
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        Err(TypedFailure::unsupported(
            "vmm.dll root does not list modules",
            "mount MemProcFS and use [dma] memprocfs_root for regions and modules",
        ))
    }

    fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
        #[cfg(windows)]
        {
            // `VMMDLL_MemReadEx` takes a DWORD count; never truncate a larger request.
            let want = u32::try_from(len).map_err(|_| {
                TypedFailure::new(
                    "DmaReadFailed",
                    format!("VMM read of {len} bytes at 0x{addr:x} is too large"),
                    "read fewer bytes",
                )
            })?;
            let mut buf = vec![0u8; len];
            let mut got = 0u32;
            let ok = unsafe {
                (self.api.mem_read_ex)(
                    self.handle,
                    self.pid,
                    addr,
                    buf.as_mut_ptr(),
                    want,
                    &mut got,
                    0,
                )
            };
            if !ok.as_bool() {
                return Err(TypedFailure::new(
                    "DmaReadFailed",
                    format!("VMMDLL_MemReadEx failed at 0x{addr:x} for {len} bytes"),
                    "check the address is mapped and the card is connected",
                ));
            }
            buf.truncate(got as usize);
            if buf.len() < len {
                return Err(TypedFailure::new(
                    "DmaReadFailed",
                    format!(
                        "short VMM read at 0x{addr:x}: wanted {len}, got {}",
                        buf.len()
                    ),
                    "read fewer bytes",
                ));
            }
            Ok(buf)
        }
        #[cfg(not(windows))]
        {
            let _ = (addr, len);
            Err(TypedFailure::unsupported(
                "vmm.dll API mode is built for Windows",
                "use a synthetic MemProcFS fixture root in tests",
            ))
        }
    }

    fn write(&self, _addr: u64, _bytes: &[u8]) -> WbResult<()> {
        Err(TypedFailure::new(
            "DmaReadOnly",
            "vmm.dll root is read-only in this build",
            "mount MemProcFS read/write, or revert through an input action",
        ))
    }
}
