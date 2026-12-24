//! Whether the harness process is elevated and its token integrity.

#[cfg(windows)]
use makingrest_wbcore::TypedFailure;
use makingrest_wbcore::WbResult;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminObservation {
    pub elevated: bool,
    pub integrity: String,
}

/// Queries the current process token.
pub fn probe_admin() -> WbResult<AdminObservation> {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::Security::{
            GetTokenInformation, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
            TokenElevation,
        };
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.map_err(|e| {
            TypedFailure::new(
                "TokenOpenFailed",
                format!("could not open the process token: {e}"),
                "check process permissions",
            )
        })?;
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                Some(&mut elevation as *mut _ as *mut c_void),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
        };
        if let Err(e) = ok {
            unsafe {
                let _ = CloseHandle(token);
            }
            return Err(TypedFailure::new(
                "ElevationQueryFailed",
                format!("could not query token elevation: {e}"),
                "try again, or run the helper without elevation",
            ));
        }
        // TokenIntegrityLevel returns a SID whose last sub-authority is the RID.
        let mut integrity = "unknown".to_string();
        let mut buffer = [0u8; 256];
        let mut len = 0u32;
        if unsafe {
            GetTokenInformation(
                token,
                windows::Win32::Security::TokenIntegrityLevel,
                Some(buffer.as_mut_ptr() as *mut c_void),
                buffer.len() as u32,
                &mut len,
            )
        }
        .is_ok()
        {
            let til = unsafe { &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL) };
            let sid = til.Label.Sid;
            if !sid.0.is_null() {
                let s = unsafe { &*(sid.0 as *const windows::Win32::Security::SID) };
                let count = s.SubAuthorityCount as usize;
                if count > 0 {
                    let rid = s.SubAuthority[count - 1];
                    integrity = match rid {
                        0x0000..=0x0FFF => "low",
                        0x1000..=0x1FFF => "medium",
                        0x2000..=0x2FFF => "medium_plus",
                        0x3000..=0x3FFF => "high",
                        0x4000.. => "system",
                    }
                    .to_string();
                }
            }
        }
        unsafe {
            let _ = CloseHandle(token);
        }
        Ok(AdminObservation {
            elevated: elevation.TokenIsElevated != 0,
            integrity,
        })
    }
    #[cfg(not(windows))]
    {
        Ok(AdminObservation {
            elevated: false,
            integrity: "unknown".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probing_admin_always_returns_a_value() {
        let obs = probe_admin().unwrap();
        let _ = obs.elevated;
        assert!(!obs.integrity.is_empty());
    }
}
