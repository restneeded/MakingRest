//! IOCTL contract between the harness and the CE fork's renamed DBK driver.
//!
//! The fork adds two buffered IOCTLs for this harness (the rest of DBK's protocol is
//! unchanged). With `CTL_CODE(FILE_DEVICE_UNKNOWN = 0x22, function, METHOD_BUFFERED = 0,
//! FILE_ANY_ACCESS = 0)`:
//!
//! * `IOCTL_MAKINGREST_READ`  = 0x00222400: input `Request { address, length, pid }`,
//!   output the requested bytes. A zero success result shortens the output.
//! * `IOCTL_MAKINGREST_WRITE` = 0x00222404: input `Request` followed by the bytes to
//!   write, no output.
//!
//! The constants are below in one place so the fork patch and the harness cannot drift.

#[cfg(windows)]
use crate::driver::DriverIo;
#[cfg(windows)]
use makingrest_wbcore::{TypedFailure, WbResult};

/// Control codes added by the MakingRest CE fork patch.
pub const IOCTL_MAKINGREST_READ: u32 = 0x0022_2400;
pub const IOCTL_MAKINGREST_WRITE: u32 = 0x0022_2404;

/// The fixed header sent with both IOCTLs.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DriverRequest {
    pub address: u64,
    pub length: u32,
    pub pid: u32,
}

impl DriverRequest {
    pub fn to_bytes(&self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&self.address.to_le_bytes());
        out[8..12].copy_from_slice(&self.length.to_le_bytes());
        out[12..16].copy_from_slice(&self.pid.to_le_bytes());
        out
    }
}

/// A device handle opened through `CreateFileW` and driven with `DeviceIoControl`.
#[cfg(windows)]
pub struct DeviceIo {
    handle: windows::Win32::Foundation::HANDLE,
    device: String,
    service: String,
    pid: u32,
}

#[cfg(windows)]
unsafe impl Send for DeviceIo {}

#[cfg(windows)]
impl DeviceIo {
    pub fn open(device: &str, service: String, pid: u32) -> WbResult<Self> {
        use windows::Win32::Foundation::GENERIC_READ;
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        use windows::core::PCWSTR;
        let path: Vec<u16> = device.encode_utf16().chain(std::iter::once(0)).collect();
        match unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                GENERIC_READ.0 | windows::Win32::Foundation::GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        } {
            Ok(handle) => Ok(Self {
                handle,
                device: device.to_string(),
                service,
                pid,
            }),
            Err(e) => {
                let code = (e.code().0 as u32) & 0xFFFF;
                if code == 5 {
                    Err(TypedFailure::new(
                        "DriverNeedsAdmin",
                        format!("opening {device} needs administrator rights: {e}"),
                        format!(
                            "run the helper elevated, or start service `{}` once as admin; reads fall back to CE/process",
                            service
                        ),
                    ))
                } else {
                    Err(TypedFailure::new(
                        "DeviceOpenFailed",
                        format!("could not open driver device {device}: {e}"),
                        format!(
                            "start the `{service}` service (`sc start {service}` as admin) or set [cheat_engine] driver_service"
                        ),
                    ))
                }
            }
        }
    }

    fn request(&self, address: u64, len: usize) -> Result<DriverRequest, String> {
        let length = u32::try_from(len)
            .map_err(|_| format!("{len} bytes is too large for one driver request"))?;
        Ok(DriverRequest {
            address,
            length,
            pid: self.pid,
        })
    }

    fn ioctl(&self, code: u32, input: &[u8], output: Option<&mut [u8]>) -> WbResult<u32> {
        use std::ffi::c_void;
        use windows::Win32::System::IO::DeviceIoControl;
        let mut returned = 0u32;
        let (out_ptr, out_len) = match output {
            Some(buf) => (buf.as_mut_ptr() as *mut c_void, buf.len() as u32),
            None => (std::ptr::null_mut(), 0),
        };
        unsafe {
            DeviceIoControl(
                self.handle,
                code,
                Some(input.as_ptr() as *const c_void),
                input.len() as u32,
                Some(out_ptr),
                out_len,
                Some(&mut returned),
                None,
            )
        }
        .map_err(|e| {
            TypedFailure::new(
                "DriverReadFailed",
                format!(
                    "DeviceIoControl(0x{code:08x}) on {} failed: {e}",
                    self.device
                ),
                "check the driver version matches the harness, or fall back to the CE/process root",
            )
        })?;
        Ok(returned)
    }
}

#[cfg(windows)]
impl Drop for DeviceIo {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(windows)]
impl DriverIo for DeviceIo {
    fn read(&self, addr: u64, len: usize) -> Result<Vec<u8>, String> {
        let req = self.request(addr, len)?;
        let mut out = vec![0u8; len];
        let got = self
            .ioctl(IOCTL_MAKINGREST_READ, &req.to_bytes(), Some(&mut out))
            .map_err(|e| e.message)? as usize;
        if got > out.len() {
            return Err(format!("driver returned {got} bytes for a {len}-byte read"));
        }
        out.truncate(got);
        Ok(out)
    }

    fn write(&self, addr: u64, bytes: &[u8]) -> Result<(), String> {
        let req = self.request(addr, bytes.len())?;
        let mut input = req.to_bytes().to_vec();
        input.extend_from_slice(bytes);
        self.ioctl(IOCTL_MAKINGREST_WRITE, &input, None)
            .map(|_| ())
            .map_err(|e| e.message)
    }

    fn detail(&self) -> String {
        format!("{} (service {})", self.device, self.service)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ioctl_codes_match_the_ctl_code_macro() {
        // CTL_CODE(0x22, 0x900, METHOD_BUFFERED, FILE_ANY_ACCESS)
        assert_eq!(IOCTL_MAKINGREST_READ, (0x22 << 16) | (0x900 << 2));
        assert_eq!(IOCTL_MAKINGREST_WRITE, (0x22 << 16) | (0x901 << 2));
    }

    #[test]
    fn the_request_header_is_sixteen_little_endian_bytes() {
        let req = DriverRequest {
            address: 0x140001000,
            length: 4,
            pid: 0x1234,
        };
        let bytes = req.to_bytes();
        assert_eq!(bytes.len(), 16);
        assert_eq!(
            u64::from_le_bytes(bytes[..8].try_into().unwrap()),
            0x140001000
        );
        assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 4);
        assert_eq!(
            u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            0x1234
        );
    }

    #[cfg(windows)]
    #[test]
    fn device_requests_use_the_selected_pid() {
        let io = DeviceIo {
            handle: windows::Win32::Foundation::HANDLE::default(),
            device: r"\\.\test".into(),
            service: "test".into(),
            pid: 0x1234_5678,
        };
        #[cfg(target_pointer_width = "64")]
        assert!(io.request(0x140001000, u32::MAX as usize + 1).is_err());
        let request = io.request(0x140001000, 4).unwrap();
        assert_eq!(request.pid, 0x1234_5678);
        assert_eq!(
            u32::from_le_bytes(request.to_bytes()[12..16].try_into().unwrap()),
            0x1234_5678
        );
    }
}
