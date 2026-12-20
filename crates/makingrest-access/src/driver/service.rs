//! Service control for the CE fork's renamed DBK driver.

use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};

/// The state of a read/write driver service.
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

/// Starts the service if it is installed and stopped. A missing service is a typed
/// failure naming the repair; a permission denial is `DriverNeedsAdmin`.
pub fn ensure_running(name: &str) -> WbResult<()> {
    let status = query(name)?;
    if status.running {
        return Ok(());
    }
    if !status.installed {
        return Err(TypedFailure::new(
            "ServiceStartFailed",
            format!("driver service `{name}` is not installed"),
            format!(
                "install the bundled CE fork driver (`sc create {name} type= kernel binPath= <payload>\\tools\\cheat-engine-driver\\makingrest-dbk.sys`) or set [cheat_engine] driver_service"
            ),
        ));
    }
    start(name)?;
    Ok(())
}

/// Starts an installed service. Requires admin.
pub fn start(name: &str) -> WbResult<()> {
    #[cfg(windows)]
    {
        use windows::Win32::System::Services::{
            CloseServiceHandle, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT, SERVICE_START,
            StartServiceW,
        };
        use windows::core::PCWSTR;
        if query(name)?.running {
            return Ok(());
        }
        let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
            .map_err(|e| {
                TypedFailure::new(
                    "ServiceStartFailed",
                    format!("could not open the service manager: {e}"),
                    "run elevated to start the driver service",
                )
            })?;
        let svc = unsafe { OpenServiceW(scm, PCWSTR(name_w.as_ptr()), SERVICE_START) };
        let handle = match svc {
            Ok(h) => h,
            Err(e) => {
                unsafe {
                    let _ = CloseServiceHandle(scm);
                }
                let code = (e.code().0 as u32) & 0xFFFF;
                if code == 5 {
                    return Err(TypedFailure::new(
                        "DriverNeedsAdmin",
                        format!("starting service `{name}` needs administrator rights"),
                        format!("run the helper elevated, or start it once: sc start {name}"),
                    ));
                }
                return Err(TypedFailure::new(
                    "ServiceStartFailed",
                    format!("could not open service `{name}`: {e}"),
                    format!("check the service name with `sc query {name}`"),
                ));
            }
        };
        let result = unsafe { StartServiceW(handle, None) };
        unsafe {
            let _ = CloseServiceHandle(handle);
            let _ = CloseServiceHandle(scm);
        }
        result.map_err(|e| {
            let code = (e.code().0 as u32) & 0xFFFF;
            if code == 5 {
                TypedFailure::new(
                    "DriverNeedsAdmin",
                    format!("starting service `{name}` needs administrator rights"),
                    format!("run the helper elevated, or start it once: sc start {name}"),
                )
            } else {
                TypedFailure::new(
                    "ServiceStartFailed",
                    format!("could not start service `{name}`: {e}"),
                    format!(
                        "check the driver installation (`sc query {name}`) or use --root ce/process"
                    ),
                )
            }
        })
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        Err(TypedFailure::unsupported(
            "driver services are built for Windows",
            "use --root process on this platform",
        ))
    }
}

/// Stops a running service. Used when the session started it.
pub fn stop(name: &str) -> WbResult<()> {
    #[cfg(windows)]
    {
        use windows::Win32::System::Services::{
            CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT,
            SERVICE_STATUS, SERVICE_STOP,
        };
        use windows::core::PCWSTR;
        let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) }
            .map_err(|e| TypedFailure::new("ServiceStopFailed", e.to_string(), "run elevated"))?;
        let handle =
            unsafe { OpenServiceW(scm, PCWSTR(name_w.as_ptr()), SERVICE_STOP) }.map_err(|e| {
                unsafe {
                    let _ = CloseServiceHandle(scm);
                }
                TypedFailure::new(
                    "ServiceStopFailed",
                    format!("could not open service `{name}`: {e}"),
                    "run elevated to stop the driver service",
                )
            })?;
        let mut status = SERVICE_STATUS::default();
        let result = unsafe {
            ControlService(
                handle,
                windows::Win32::System::Services::SERVICE_CONTROL_STOP,
                &mut status,
            )
        };
        unsafe {
            let _ = CloseServiceHandle(handle);
            let _ = CloseServiceHandle(scm);
        }
        result.map_err(|e| {
            TypedFailure::new(
                "ServiceStopFailed",
                format!("could not stop service `{name}`: {e}"),
                "run elevated to stop the driver service",
            )
        })
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        Ok(())
    }
}
