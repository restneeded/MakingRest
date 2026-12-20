//! Architecture probe.

use crate::probes::process::{arch_name, pe_meta, probe_process};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Arch {
    X86,
    X64,
    Arm64,
}

impl Arch {
    pub fn as_str(&self) -> &'static str {
        match self {
            Arch::X86 => "x86",
            Arch::X64 => "x64",
            Arch::Arm64 => "arm64",
        }
    }
}

impl FromStr for Arch {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "x86" | "i386" | "x32" => Ok(Arch::X86),
            "x64" | "x86_64" | "amd64" => Ok(Arch::X64),
            "arm64" | "aarch64" => Ok(Arch::Arm64),
            other => Err(format!(
                "unknown architecture `{other}`; use x86, x64, or arm64"
            )),
        }
    }
}

/// Determines the target's architecture from its PE headers (or ELF machine bytes on
/// other platforms).
pub fn probe_arch(pid: u32) -> WbResult<Arch> {
    let target = probe_process(pid).map_err(|e| {
        if e.code == "ProcessNotFound" {
            e
        } else {
            TypedFailure::new(
                "ArchUnknown",
                format!("could not probe pid {pid}: {}", e.message),
                e.fix,
            )
        }
    })?;
    arch_of_file(Path::new(&target.image_path)).ok_or_else(|| {
        TypedFailure::new(
            "ArchUnknown",
            format!("could not read the machine type of {}", target.image_path),
            "pass --arch x64/x86/arm64, or check the image is readable",
        )
    })
}

/// Best-effort architecture from a file's headers.
pub fn arch_of_file(path: &Path) -> Option<Arch> {
    if let Some(pe) = pe_meta(path) {
        return match arch_name(pe.machine) {
            "x86" => Some(Arch::X86),
            "x64" => Some(Arch::X64),
            "arm64" => Some(Arch::Arm64),
            _ => None,
        };
    }
    #[cfg(not(windows))]
    {
        use std::io::Read;
        let mut head = [0u8; 20];
        std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
        if &head[..4] == b"\x7fELF" {
            let little = head[5] == 1;
            let machine = if little {
                u16::from_le_bytes([head[18], head[19]])
            } else {
                u16::from_be_bytes([head[18], head[19]])
            };
            return match machine {
                0x03 => Some(Arch::X86),
                0x3e => Some(Arch::X64),
                0xb7 => Some(Arch::Arm64),
                _ => None,
            };
        }
        None
    }
    #[cfg(windows)]
    {
        let _ = path;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arch_names_round_trip() {
        for arch in [Arch::X86, Arch::X64, Arch::Arm64] {
            assert_eq!(Arch::from_str(arch.as_str()).unwrap(), arch);
        }
        assert!(Arch::from_str("sparc").is_err());
    }

    #[test]
    fn probing_this_process_gives_a_known_architecture() {
        let arch = probe_arch(std::process::id()).unwrap();
        assert!(matches!(arch, Arch::X86 | Arch::X64 | Arch::Arm64));
    }
}
