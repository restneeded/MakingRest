//! Read-only service status queries. Nothing here starts, stops, or installs a service.

use makingrest_wbcore::WbResult;
use serde::{Deserialize, Serialize};

/// The state of a service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceStatus {
    pub name: String,
    pub installed: bool,
    pub running: bool,
}

/// Whether a service exists and whether it is running.
pub fn query(name: &str) -> WbResult<ServiceStatus> {
    #[cfg(windows)]
    {
        use makingrest_wbcore::TypedFailure;
        use windows::Win32::System::Services::{
            CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
            SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_STATUS,
        };
        use windows::core::PCWSTR;
        let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
            .map_err(|e| {
                TypedFailure::new(
                    "ServiceQueryFailed",
                    format!("could not open the service manager: {e}"),
                    "check that the Service Control Manager is running",
                )
            })?;
        let svc = unsafe { OpenServiceW(scm, PCWSTR(name_w.as_ptr()), SERVICE_QUERY_STATUS) };
        let status = match svc {
            Ok(handle) => {
                let mut st = SERVICE_STATUS::default();
                let ok = unsafe { QueryServiceStatus(handle, &mut st) }.is_ok();
                let running =
                    ok && st.dwCurrentState == windows::Win32::System::Services::SERVICE_RUNNING;
                unsafe {
                    let _ = CloseServiceHandle(handle);
                }
                ServiceStatus {
                    name: name.into(),
                    installed: true,
                    running,
                }
            }
            Err(_) => ServiceStatus {
                name: name.into(),
                installed: false,
                running: false,
            },
        };
        unsafe {
            let _ = CloseServiceHandle(scm);
        }
        Ok(status)
    }
    #[cfg(not(windows))]
    {
        Ok(ServiceStatus {
            name: name.into(),
            installed: false,
            running: false,
        })
    }
}
