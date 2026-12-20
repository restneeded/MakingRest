//! Process identity: pid, image path, architecture, start time, and binary hash.

use makingrest_access::MemoryAccess;
use makingrest_access::roots::process::{
    ProcessRoot, is_alive, list_processes, process_image_path,
};
use makingrest_wbcore::{BinaryId, TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// A live target process and the binary it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessTarget {
    pub pid: u32,
    pub name: String,
    pub image_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<u64>,
    pub arch: String,
    pub binary_id: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_base: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pe_timestamp: Option<u32>,
}

/// Probes a process by pid. Image hashing reads the file on disk, not target memory.
pub fn probe_process(pid: u32) -> WbResult<ProcessTarget> {
    if !is_alive(pid) {
        return Err(TypedFailure::process_not_found(pid));
    }
    let image_path = process_image_path(pid).map_err(|e| {
        if e.code == "ImageUnreadable" {
            TypedFailure::new(
                "ImageUnreadable",
                e.message,
                "run elevated, or pass --binary <path> if the process is protected",
            )
        } else {
            e
        }
    })?;
    let path = Path::new(&image_path);
    let meta = std::fs::metadata(path).map_err(|e| {
        TypedFailure::new(
            "ImageUnreadable",
            format!("could not stat {image_path}: {e}"),
            "check that the image still exists and is readable",
        )
    })?;
    let binary_id = BinaryId::of_file(path)
        .map_err(|e| {
            TypedFailure::new(
                "HashFailed",
                format!("could not hash {image_path}: {e}"),
                "check file permissions",
            )
        })?
        .0;
    let pe = pe_meta(path);
    let name = image_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(&image_path)
        .to_string();
    Ok(ProcessTarget {
        pid,
        name,
        image_path,
        start_time: process_start_time(pid),
        arch: pe
            .as_ref()
            .map(|p| arch_name(p.machine).to_string())
            .unwrap_or_else(|| "unknown".into()),
        binary_id,
        size: meta.len(),
        image_base: pe.as_ref().map(|p| p.image_base),
        pe_timestamp: pe.as_ref().map(|p| p.timestamp),
    })
}

/// Finds a target by image name (case-insensitive, `.exe` optional) and probes it.
pub fn find_target(name: &str) -> WbResult<ProcessTarget> {
    let needle = name.trim();
    if needle.is_empty() {
        return Err(TypedFailure::process_not_running(name));
    }
    let list = list_processes()?;
    let found = list.into_iter().find(|p| {
        p.name.eq_ignore_ascii_case(needle)
            || (!needle.contains('.')
                && p.name
                    .split('.')
                    .next()
                    .is_some_and(|stem| stem.eq_ignore_ascii_case(needle)))
    });
    match found {
        Some(entry) => probe_process(entry.pid),
        None => Err(TypedFailure::process_not_running(needle)),
    }
}

/// Opens a process root for `pid` (exported for probes that need module lists).
pub fn process_modules(pid: u32) -> WbResult<Vec<makingrest_access::ModuleInfo>> {
    let root = ProcessRoot::open(pid)?;
    root.modules()
}

pub(crate) struct PeMeta {
    pub machine: u16,
    pub image_base: u64,
    pub timestamp: u32,
}

pub(crate) fn pe_meta(path: &Path) -> Option<PeMeta> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let mut dos = [0u8; 64];
    file.read_exact(&mut dos).ok()?;
    if &dos[..2] != b"MZ" {
        return None;
    }
    let e_lfanew = u32::from_le_bytes(dos[60..64].try_into().ok()?) as u64;
    file.seek(SeekFrom::Start(e_lfanew)).ok()?;
    let mut nt = [0u8; 24];
    file.read_exact(&mut nt).ok()?;
    if &nt[..4] != b"PE\0\0" {
        return None;
    }
    let machine = u16::from_le_bytes([nt[4], nt[5]]);
    let timestamp = u32::from_le_bytes(nt[8..12].try_into().ok()?);
    let opt_size = u16::from_le_bytes([nt[20], nt[21]]) as usize;
    if opt_size < 32 {
        return None;
    }
    let mut opt = vec![0u8; opt_size.min(512)];
    file.read_exact(&mut opt).ok()?;
    let magic = u16::from_le_bytes([opt[0], opt[1]]);
    let image_base = if magic == 0x20b && opt.len() >= 32 {
        u64::from_le_bytes(opt[24..32].try_into().ok()?)
    } else if magic == 0x10b && opt.len() >= 32 {
        u32::from_le_bytes(opt[28..32].try_into().ok()?) as u64
    } else {
        0
    };
    Some(PeMeta {
        machine,
        image_base,
        timestamp,
    })
}

pub(crate) fn arch_name(machine: u16) -> &'static str {
    match machine {
        0x8664 => "x64",
        0x14c => "x86",
        0xaa64 => "arm64",
        0x1c0 | 0x1c4 => "arm",
        _ => "unknown",
    }
}

fn process_start_time(pid: u32) -> Option<u64> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut creation = windows::Win32::Foundation::FILETIME::default();
        let mut exit = windows::Win32::Foundation::FILETIME::default();
        let mut kernel = windows::Win32::Foundation::FILETIME::default();
        let mut user = windows::Win32::Foundation::FILETIME::default();
        let ok =
            unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) }
                .is_ok();
        unsafe {
            let _ = CloseHandle(handle);
        }
        if ok {
            return Some(
                u64::from(creation.dwLowDateTime) | (u64::from(creation.dwHighDateTime) << 32),
            );
        }
        None
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probing_this_test_process_returns_its_image_and_hash() {
        let target = probe_process(std::process::id()).unwrap();
        assert_eq!(target.pid, std::process::id());
        assert!(
            target.image_path.to_ascii_lowercase().ends_with(".exe")
                || target.image_path.contains('/')
        );
        let hash = BinaryId::of_file(Path::new(&target.image_path)).unwrap();
        assert_eq!(target.binary_id, hash.0);
        assert!(target.size > 0);
    }

    #[test]
    fn a_missing_pid_is_process_not_found() {
        let err = probe_process(0xFFF0_0000).unwrap_err();
        assert_eq!(err.code, "ProcessNotFound");
        let err = find_target("no-such-process-xyz").unwrap_err();
        assert_eq!(err.code, "ProcessNotRunning");
    }
}
