//! Streaming PE parser: headers, sections, imports, exports, load configuration,
//! resources, entropy, and image metadata. Large game binaries are read in place.

use makingrest_wbcore::ids::BinaryId;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Most imports listed per DLL, and exports in all, before the rest is only counted.
pub const LIST_CAP: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Export {
    pub name: String,
    pub ordinal: u32,
    pub rva: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportDll {
    pub dll: String,
    pub functions: Vec<String>,
}

enum PeSource {
    File(std::cell::RefCell<File>),
    Memory(Vec<u8>),
}

/// A PE file read in place, so a large game binary is never loaded whole.
pub struct PeFile {
    source: PeSource,
    len: u64,
    pub arch: String,
    pub size_of_image: u64,
    machine: u16,
    characteristics: u16,
    plus: bool,
    pub image_base: u64,
    pub entry_rva: u32,
    pub timestamp: u32,
    subsystem: u16,
    dirs: Vec<(u32, u32)>,
    pub sections: Vec<PeSection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeSection {
    pub name: String,
    pub rva: u64,
    pub virtual_size: u64,
    pub raw_offset: u64,
    pub raw_size: u64,
    pub characteristics: u32,
    pub executable: bool,
    pub readable: bool,
    pub writable: bool,
}

impl PeSection {
    pub fn flags(&self) -> String {
        let c = self.characteristics;
        let mut f = String::new();
        f.push(if c & 0x4000_0000 != 0 { 'r' } else { '-' });
        f.push(if c & 0x8000_0000 != 0 { 'w' } else { '-' });
        f.push(if c & 0x2000_0000 != 0 { 'x' } else { '-' });
        f
    }

    pub fn contains_rva(&self, rva: u64) -> bool {
        let size = self.virtual_size.max(self.raw_size);
        rva >= self.rva && rva < self.rva + size
    }
}

impl PeFile {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        Self::from_source(PeSource::File(std::cell::RefCell::new(file)), len)
    }

    /// Parses an in-memory image while retaining borrowed section reads for signature tools.
    pub fn parse(bytes: Vec<u8>) -> WbResult<Self> {
        let len = bytes.len() as u64;
        Self::from_source(PeSource::Memory(bytes), len).map_err(|e| {
            TypedFailure::new(
                "InvalidPe",
                format!("not a readable PE image: {e}"),
                "pass a Windows .exe or .dll",
            )
        })
    }

    fn from_source(source: PeSource, len: u64) -> Result<Self, String> {
        let mut pe = PeFile {
            source,
            len,
            arch: String::new(),
            size_of_image: 0,
            machine: 0,
            characteristics: 0,
            plus: false,
            image_base: 0,
            entry_rva: 0,
            timestamp: 0,
            subsystem: 0,
            dirs: Vec::new(),
            sections: Vec::new(),
        };
        if pe.bytes(0, 2)? != b"MZ" {
            return Err("no MZ header".into());
        }
        let nt = pe.u32(0x3c)? as u64;
        if pe.bytes(nt, 4)? != b"PE\0\0" {
            return Err("no PE signature".into());
        }
        let coff = nt + 4;
        pe.machine = pe.u16(coff)?;
        pe.arch = match pe.machine {
            0x8664 => "x64".into(),
            0x14c => "x86".into(),
            0xaa64 => "arm64".into(),
            _ => "unknown".into(),
        };
        let sections = pe.u16(coff + 2)? as u64;
        pe.timestamp = pe.u32(coff + 4)?;
        let opt_size = pe.u16(coff + 16)? as u64;
        pe.characteristics = pe.u16(coff + 18)?;
        let opt = coff + 20;
        let magic = pe.u16(opt)?;
        pe.plus = match magic {
            0x10b => false,
            0x20b => true,
            other => return Err(format!("unknown optional header magic {other:#x}")),
        };
        pe.entry_rva = pe.u32(opt + 16)?;
        pe.subsystem = pe.u16(opt + 68).unwrap_or(0);
        pe.image_base = if pe.plus {
            pe.u64(opt + 24)?
        } else {
            pe.u32(opt + 28)? as u64
        };
        pe.size_of_image = pe.u32(opt + 56)? as u64;
        let (count_at, dirs_at) = if pe.plus { (108, 112) } else { (92, 96) };
        let count = pe.u32(opt + count_at)?.min(16) as u64;
        for i in 0..count {
            let at = opt + dirs_at + i * 8;
            pe.dirs.push((pe.u32(at)?, pe.u32(at + 4)?));
        }
        let table = opt + opt_size;
        for i in 0..sections.min(96) {
            let at = table + i * 40;
            let raw_name = pe.bytes(at, 8)?;
            let name = String::from_utf8_lossy(&raw_name)
                .trim_end_matches('\0')
                .to_string();
            pe.sections.push(PeSection {
                name,
                virtual_size: pe.u32(at + 8)? as u64,
                rva: pe.u32(at + 12)? as u64,
                raw_size: pe.u32(at + 16)? as u64,
                raw_offset: pe.u32(at + 20)? as u64,
                characteristics: pe.u32(at + 36)?,
                executable: pe.u32(at + 36)? & 0x2000_0000 != 0,
                readable: pe.u32(at + 36)? & 0x4000_0000 != 0,
                writable: pe.u32(at + 36)? & 0x8000_0000 != 0,
            });
        }
        Ok(pe)
    }

    pub fn machine_name(&self) -> &'static str {
        match self.machine {
            0x14c => "x86",
            0x8664 => "x86_64",
            0xaa64 => "arm64",
            0x1c4 => "arm",
            _ => "other",
        }
    }

    pub fn is_dll(&self) -> bool {
        self.characteristics & 0x2000 != 0
    }

    pub fn is_dotnet(&self) -> bool {
        self.dirs
            .get(14)
            .is_some_and(|(rva, size)| *rva != 0 && *size != 0)
    }

    /// The section holding an RVA.
    pub fn section_of(&self, rva: u64) -> Option<&PeSection> {
        self.sections.iter().find(|s| s.contains_rva(rva))
    }

    pub fn section_by_name(&self, name: &str) -> Option<&PeSection> {
        self.sections.iter().find(|s| s.name == name)
    }

    pub fn rva_to_offset(&self, rva: impl Into<u64>) -> Option<u64> {
        let rva = rva.into();
        let s = self.section_of(rva)?;
        (rva >= s.rva && rva - s.rva < s.raw_size).then_some(rva - s.rva + s.raw_offset)
    }

    /// Borrowed bytes are available for in-memory images used by signature/disassembly APIs.
    pub fn bytes_at_rva(&self, rva: u64, len: usize) -> Option<&[u8]> {
        let PeSource::Memory(bytes) = &self.source else {
            return None;
        };
        let off = self.rva_to_offset(rva)? as usize;
        bytes.get(off..off.checked_add(len)?)
    }

    fn bytes(&self, at: u64, n: usize) -> Result<Vec<u8>, String> {
        if at.checked_add(n as u64).is_none_or(|end| end > self.len) {
            return Err(format!("read past the end at {at:#x}"));
        }
        match &self.source {
            PeSource::File(file) => {
                let mut file = file.borrow_mut();
                file.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
                let mut buf = vec![0u8; n];
                file.read_exact(&mut buf).map_err(|e| e.to_string())?;
                Ok(buf)
            }
            PeSource::Memory(bytes) => Ok(bytes[at as usize..at as usize + n].to_vec()),
        }
    }

    fn u16(&self, at: u64) -> Result<u16, String> {
        let b = self.bytes(at, 2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&self, at: u64) -> Result<u32, String> {
        let b = self.bytes(at, 4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&self, at: u64) -> Result<u64, String> {
        let b = self.bytes(at, 8)?;
        Ok(u64::from_le_bytes(b.try_into().expect("8 bytes")))
    }

    fn cstr_at_rva(&self, rva: u32) -> Option<String> {
        let off = self.rva_to_offset(rva)?;
        let n = (self.len.saturating_sub(off)).min(256) as usize;
        let b = self.bytes(off, n).ok()?;
        let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
        Some(String::from_utf8_lossy(&b[..end]).into_owned())
    }

    /// Imported DLLs, each with the names (or `#ordinal`s) it supplies.
    pub fn imports(&self) -> Vec<(String, Vec<String>)> {
        let Some(&(rva, _)) = self.dirs.get(1) else {
            return Vec::new();
        };
        let Some(mut at) = (rva != 0).then(|| self.rva_to_offset(rva)).flatten() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for _ in 0..1024 {
            let (Ok(lookup), Ok(name_rva), Ok(first)) =
                (self.u32(at), self.u32(at + 12), self.u32(at + 16))
            else {
                break;
            };
            if name_rva == 0 && first == 0 {
                break;
            }
            let dll = self.cstr_at_rva(name_rva).unwrap_or_else(|| "?".into());
            let thunks = if lookup != 0 { lookup } else { first };
            let mut names = Vec::new();
            if let Some(mut t) = self.rva_to_offset(thunks) {
                let width = if self.plus { 8 } else { 4 };
                for _ in 0..LIST_CAP {
                    let entry = if self.plus {
                        self.u64(t).unwrap_or(0)
                    } else {
                        self.u32(t).unwrap_or(0) as u64
                    };
                    if entry == 0 {
                        break;
                    }
                    let ordinal_flag = if self.plus { 1u64 << 63 } else { 1u64 << 31 };
                    if entry & ordinal_flag != 0 {
                        names.push(format!("#{}", entry & 0xffff));
                    } else {
                        names.push(
                            self.cstr_at_rva((entry as u32).wrapping_add(2))
                                .unwrap_or_else(|| "?".into()),
                        );
                    }
                    t += width;
                }
            }
            out.push((dll, names));
            at += 20;
        }
        out
    }

    /// Exported names with their RVAs.
    pub fn exports(&self) -> Vec<(String, u32)> {
        let Some(&(rva, _)) = self.dirs.first() else {
            return Vec::new();
        };
        let Some(dir) = (rva != 0).then(|| self.rva_to_offset(rva)).flatten() else {
            return Vec::new();
        };
        let (Ok(count), Ok(funcs), Ok(names), Ok(ords)) = (
            self.u32(dir + 24),
            self.u32(dir + 28),
            self.u32(dir + 32),
            self.u32(dir + 36),
        ) else {
            return Vec::new();
        };
        let (Some(funcs), Some(names), Some(ords)) = (
            self.rva_to_offset(funcs),
            self.rva_to_offset(names),
            self.rva_to_offset(ords),
        ) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for i in 0..(count as u64).min(LIST_CAP as u64) {
            let Ok(name_rva) = self.u32(names + i * 4) else {
                break;
            };
            let Ok(ord) = self.u16(ords + i * 2) else {
                break;
            };
            let Ok(func) = self.u32(funcs + ord as u64 * 4) else {
                break;
            };
            out.push((self.cstr_at_rva(name_rva).unwrap_or_default(), func));
        }
        out
    }

    /// The export nearest below an RVA, as `name+0xoffset`. A crash in a DLL that only
    /// exports names gets a readable location this way.
    pub fn nearest_export(&self, rva: u32) -> Option<String> {
        self.exports()
            .into_iter()
            .filter(|(_, at)| *at <= rva)
            .max_by_key(|(_, at)| *at)
            .map(|(name, at)| format!("{name}+{:#x}", rva - at))
    }

    /// `machine`, `image_base`, etc. plus richer local views.
    pub fn summary(&self) -> Value {
        json!({
            "machine": self.machine_name(),
            "image_base": format!("{:#x}", self.image_base),
            "entry_rva": format!("{:#x}", self.entry_rva),
            "timestamp": self.timestamp,
            "dll": self.is_dll(),
            "dotnet": self.is_dotnet(),
            "pe64": self.plus,
            "subsystem": self.subsystem_name(),
            "overlay_size": self.overlay_size(),
            "has_resources": self.has_resources(),
            "sections": self.sections.iter().map(|s| json!({
                "name": s.name,
                "rva": format!("{:#x}", s.rva),
                "vsize": format!("{:#x}", s.virtual_size),
                "raw_size": s.raw_size,
                "flags": s.flags(),
            })).collect::<Vec<_>>(),
        })
    }

    pub fn is_pe64(&self) -> bool {
        self.plus
    }

    pub fn image_len(&self) -> u64 {
        self.len
    }

    pub fn subsystem_name(&self) -> String {
        let name = match self.subsystem {
            1 => "native",
            2 => "windows_gui",
            3 => "windows_cui",
            5 => "os2_cui",
            7 => "posix_cui",
            9 => "windows_ce_gui",
            10 => "efi_application",
            11 => "efi_boot_service_driver",
            12 => "efi_runtime_driver",
            13 => "efi_rom",
            14 => "xbox",
            16 => "windows_boot_application",
            _ => "unknown",
        };
        format!("{name} ({})", self.subsystem)
    }

    /// Directory `(rva, size)` by index when present and non-empty.
    pub fn directory(&self, index: usize) -> Option<(u32, u32)> {
        self.dirs
            .get(index)
            .copied()
            .filter(|(rva, size)| *rva != 0 && *size != 0)
    }

    /// Bytes at a file offset.
    pub fn read_at_offset(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        if offset + len as u64 > self.len {
            return None;
        }
        self.bytes(offset, len).ok()
    }

    /// Bytes at an RVA through the section table.
    pub fn read_at_rva(&self, rva: impl Into<u64>, len: usize) -> Option<Vec<u8>> {
        let off = self.rva_to_offset(rva)?;
        self.read_at_offset(off, len)
    }

    pub fn overlay_size(&self) -> u64 {
        let end = self
            .sections
            .iter()
            .map(|s| s.raw_offset + s.raw_size)
            .max()
            .unwrap_or(0);
        self.len.saturating_sub(end)
    }

    pub fn has_resources(&self) -> bool {
        self.directory(2).is_some()
    }

    /// File offset to RVA when the offset lies in a section.
    pub fn offset_to_rva(&self, offset: u64) -> Option<u32> {
        for s in &self.sections {
            if offset >= s.raw_offset && offset < s.raw_offset + s.raw_size {
                return Some((s.rva + offset - s.raw_offset) as u32);
            }
        }
        None
    }

    /// All exports, including ordinal-only and forwarded entries. Forwarded exports
    /// point inside the export directory and carry the forwarder string.
    pub fn export_details(&self) -> Vec<ExportInfo> {
        let Some((dir_rva, dir_size)) = self.directory(0) else {
            return Vec::new();
        };
        let Some(buf) = self.read_at_rva(dir_rva, dir_size.min(4 * 1024 * 1024) as usize) else {
            return Vec::new();
        };
        if buf.len() < 40 {
            return Vec::new();
        }
        let r32 = |at: usize| -> Option<u32> {
            buf.get(at..at + 4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        };
        let Some(num_functions) = r32(20) else {
            return Vec::new();
        };
        // The number of the first entry. Imports by number, and `#N` here, count from it.
        let first = r32(16).unwrap_or(0);
        let Some(num_names) = r32(24) else {
            return Vec::new();
        };
        let (Some(funcs_rva), Some(names_rva), Some(ords_rva)) = (r32(28), r32(32), r32(36)) else {
            return Vec::new();
        };
        let num_functions = num_functions.min(LIST_CAP as u32) as usize;
        let num_names = num_names.min(LIST_CAP as u32) as usize;
        let mut names: Vec<(u32, String)> = Vec::new();
        for i in 0..num_names {
            let Some(name_rva) = self
                .read_at_rva(names_rva.wrapping_add((i * 4) as u32), 4)
                .and_then(|b| Some(u32::from_le_bytes(b.try_into().ok()?)))
            else {
                break;
            };
            let Some(ord) = self
                .read_at_rva(ords_rva.wrapping_add((i * 2) as u32), 2)
                .and_then(|b| Some(u16::from_le_bytes(b.try_into().ok()?) as u32))
            else {
                break;
            };
            if let Some(name) = self.cstr_at_rva(name_rva) {
                names.push((ord, name));
            }
        }
        let mut out = Vec::new();
        let max_name_ordinal = names.iter().map(|(ord, _)| *ord).max().unwrap_or(0);
        let total = num_functions
            .max((max_name_ordinal as usize) + 1)
            .min(LIST_CAP);
        for ordinal in 0..total {
            let Some(func_rva) = self
                .read_at_rva(funcs_rva.wrapping_add((ordinal * 4) as u32), 4)
                .and_then(|b| Some(u32::from_le_bytes(b.try_into().ok()?)))
            else {
                continue;
            };
            if func_rva == 0 {
                continue;
            }
            let name = names
                .iter()
                .find(|(ord, _)| *ord as usize == ordinal)
                .map(|(_, n)| n.clone())
                .unwrap_or_else(|| format!("#{}", first.wrapping_add(ordinal as u32)));
            let forwarder = if func_rva >= dir_rva && func_rva < dir_rva.saturating_add(dir_size) {
                self.cstr_at_rva(func_rva)
            } else {
                None
            };
            out.push(ExportInfo {
                name,
                ordinal: first.wrapping_add(ordinal as u32),
                rva: func_rva,
                forwarder,
            });
        }
        out
    }

    /// Imports from the delay-load directory. The fields are RVAs when the lowest attribute bit
    /// is set, and addresses in descriptors from old linkers. Either way the entries of the name
    /// table are as wide as a pointer.
    pub fn delayed_imports(&self) -> Vec<(String, Vec<String>)> {
        let Some((rva, _)) = self.directory(13) else {
            return Vec::new();
        };
        let Some(mut at) = self.rva_to_offset(rva) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for _ in 0..1024 {
            let Ok(attrs) = self.u32(at) else { break };
            let Ok(name_rva) = self.u32(at + 4) else {
                break;
            };
            let Ok(iat) = self.u32(at + 12) else {
                break;
            };
            let Ok(int) = self.u32(at + 16) else {
                break;
            };
            if name_rva == 0 && iat == 0 && int == 0 {
                break;
            }
            let base = if attrs & 1 == 0 {
                self.image_base as u32
            } else {
                0
            };
            let rva = |field: u32| {
                if field == 0 {
                    0
                } else {
                    field.wrapping_sub(base)
                }
            };
            let (name_rva, iat, int) = (rva(name_rva), rva(iat), rva(int));
            let dll = self.cstr_at_rva(name_rva).unwrap_or_else(|| "?".into());
            let thunks = if int != 0 { int } else { iat };
            let mut names = Vec::new();
            if let Some(mut t) = self.rva_to_offset(thunks) {
                let width = if self.plus { 8 } else { 4 };
                for _ in 0..LIST_CAP {
                    let entry = if width == 8 {
                        self.u64(t).unwrap_or(0)
                    } else {
                        self.u32(t).unwrap_or(0) as u64
                    };
                    if entry == 0 {
                        break;
                    }
                    let ordinal_flag = if width == 8 { 1u64 << 63 } else { 1u64 << 31 };
                    if entry & ordinal_flag != 0 {
                        names.push(format!("#{}", entry & 0xffff));
                    } else {
                        names.push(
                            self.cstr_at_rva(rva(entry as u32).wrapping_add(2))
                                .unwrap_or_else(|| "?".into()),
                        );
                    }
                    t += width as u64;
                }
            }
            out.push((dll, names));
            at += 32;
        }
        out
    }

    /// PE load configuration: TLS callbacks, CFG flags/table, security cookie, SafeSEH.
    pub fn load_config(&self) -> Value {
        let mut out = serde_json::Map::new();
        let va_to_rva = |va: u64| -> Option<u64> {
            if va >= self.image_base && va - self.image_base < self.len.max(0x1_0000_0000) {
                Some(va - self.image_base)
            } else {
                None
            }
        };
        if let Some((tls_rva, _)) = self.directory(9) {
            let callbacks_at = if self.plus { 24 } else { 12 };
            if let Some(raw) =
                self.read_at_rva(tls_rva, callbacks_at + if self.plus { 8 } else { 4 })
            {
                let callbacks_va = if self.plus {
                    u64::from_le_bytes(raw[callbacks_at..callbacks_at + 8].try_into().unwrap())
                } else {
                    u32::from_le_bytes(raw[callbacks_at..callbacks_at + 4].try_into().unwrap())
                        as u64
                };
                if let Some(cb_rva) = va_to_rva(callbacks_va) {
                    let width = if self.plus { 8 } else { 4 };
                    let mut callbacks = Vec::new();
                    if let Some(mut off) = self.rva_to_offset(cb_rva as u32) {
                        for _ in 0..64 {
                            let value = if self.plus {
                                match self.u64(off) {
                                    Ok(v) => v,
                                    Err(_) => break,
                                }
                            } else {
                                match self.u32(off) {
                                    Ok(v) => v as u64,
                                    Err(_) => break,
                                }
                            };
                            if value == 0 {
                                break;
                            }
                            if let Some(rva) = va_to_rva(value) {
                                callbacks.push(format!("{rva:#x}"));
                            }
                            off += width as u64;
                        }
                    }
                    out.insert(
                        "tls_callbacks".into(),
                        json!({"address_of_callbacks": format!("{callbacks_va:#x}"), "rvas": callbacks}),
                    );
                }
            }
        }
        if let Some((rva, size)) = self.directory(10) {
            let want = if self.plus { 152 } else { 92 };
            if let Some(raw) = self.read_at_rva(rva, want.min(size as usize).max(64)) {
                let u32_at = |at: usize| -> Option<u32> {
                    raw.get(at..at + 4)
                        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                };
                let u64_at = |at: usize| -> Option<u64> {
                    raw.get(at..at + 8)
                        .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
                };
                let va = if self.plus {
                    u64_at(if self.plus { 88 } else { 60 }).unwrap_or(0)
                } else {
                    u32_at(60).unwrap_or(0) as u64
                };
                let seh_table_va = if self.plus {
                    u64_at(96).unwrap_or(0)
                } else {
                    u32_at(64).unwrap_or(0) as u64
                };
                let seh_count = if self.plus {
                    u64_at(104).unwrap_or(0)
                } else {
                    u32_at(68).unwrap_or(0) as u64
                };
                let guard_flags = if self.plus {
                    u32_at(144).unwrap_or(0)
                } else {
                    u32_at(88).unwrap_or(0)
                };
                let guard_table_va = if self.plus {
                    u64_at(128).unwrap_or(0)
                } else {
                    u32_at(80).unwrap_or(0) as u64
                };
                let guard_count = if self.plus {
                    u64_at(136).unwrap_or(0)
                } else {
                    u32_at(84).unwrap_or(0) as u64
                };
                let mut cfg = serde_json::Map::new();
                cfg.insert("size".into(), json!(u32_at(0).unwrap_or(0)));
                cfg.insert("global_flags_clear".into(), json!(u32_at(12).unwrap_or(0)));
                cfg.insert("global_flags_set".into(), json!(u32_at(16).unwrap_or(0)));
                cfg.insert(
                    "security_cookie".into(),
                    json!(va_to_rva(va).map(|r| format!("{r:#x}"))),
                );
                cfg.insert(
                    "seh_table".into(),
                    json!(va_to_rva(seh_table_va).map(|r| format!("{r:#x}"))),
                );
                cfg.insert("seh_count".into(), json!(seh_count));
                cfg.insert("guard_flags".into(), json!(format!("{guard_flags:#x}")));
                cfg.insert(
                    "guard_cf_function_table".into(),
                    json!(va_to_rva(guard_table_va).map(|r| format!("{r:#x}"))),
                );
                cfg.insert("guard_cf_function_count".into(), json!(guard_count));
                let present = guard_flags & 0x400 != 0 && guard_table_va != 0;
                cfg.insert("guard_cf_table_present".into(), json!(present));
                if present {
                    let mut sample = Vec::new();
                    if let Some(rva) = va_to_rva(guard_table_va)
                        && let Some(mut off) = self.rva_to_offset(rva as u32)
                    {
                        for _ in 0..guard_count.min(64) {
                            let Ok(entry) = self.u32(off) else { break };
                            sample.push(format!("{entry:#x}"));
                            off += 4;
                        }
                    }
                    cfg.insert("guard_cf_table_sample".into(), json!(sample));
                }
                out.insert("load_config".into(), Value::Object(cfg));
            }
        }
        if out.is_empty() {
            json!({})
        } else {
            Value::Object(out)
        }
    }

    /// Resource tree: type, name, language, RVA/size, and a short content digest.
    pub fn resources(&self) -> Vec<ResourceInfo> {
        let Some((dir_rva, dir_size)) = self.directory(2) else {
            return Vec::new();
        };
        let Some(buf) = self.read_at_rva(dir_rva, dir_size.min(16 * 1024 * 1024) as usize) else {
            return Vec::new();
        };
        #[allow(clippy::too_many_arguments)]
        fn walk(
            buf: &[u8],
            dir_off: usize,
            kind: &str,
            name: &str,
            lang: Option<u32>,
            depth: usize,
            pe: &PeFile,
            out: &mut Vec<ResourceInfo>,
        ) {
            let r16 = |at: usize| -> Option<u16> {
                buf.get(at..at + 2)
                    .map(|b| u16::from_le_bytes(b.try_into().unwrap()))
            };
            let r32 = |at: usize| -> Option<u32> {
                buf.get(at..at + 4)
                    .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            };
            let Some(named) = r16(dir_off + 12) else {
                return;
            };
            let Some(ids) = r16(dir_off + 14) else {
                return;
            };
            let total = (named as usize + ids as usize).min(4096);
            for i in 0..total {
                if out.len() >= 512 {
                    break;
                }
                let entry = dir_off + 16 + i * 8;
                let (Some(name_or_id), Some(offset)) = (r32(entry), r32(entry + 4)) else {
                    break;
                };
                let label = if name_or_id & 0x8000_0000 != 0 {
                    let off = (name_or_id & 0x7fff_ffff) as usize;
                    r16(off).map_or_else(
                        || name_or_id.to_string(),
                        |len| {
                            (0..len as usize)
                                .filter_map(|j| r16(off + 2 + j * 2))
                                .filter_map(|c| char::from_u32(c as u32))
                                .collect()
                        },
                    )
                } else {
                    match (depth, name_or_id) {
                        (0, id) => resource_type_name(id).to_string(),
                        _ => name_or_id.to_string(),
                    }
                };
                if offset & 0x8000_0000 != 0 {
                    walk(
                        buf,
                        (offset & 0x7fff_ffff) as usize,
                        if depth == 0 { &label } else { kind },
                        if depth == 1 { &label } else { name },
                        if depth == 2 { Some(name_or_id) } else { lang },
                        depth + 1,
                        pe,
                        out,
                    );
                } else {
                    let data_off = offset as usize;
                    let Some(size) = r32(data_off + 4) else {
                        continue;
                    };
                    let Some(raw_off) = r32(data_off) else {
                        continue;
                    };
                    let (rva, file_off) = if raw_off & 0x8000_0000 != 0 {
                        let fo = (raw_off & 0x7fff_ffff) as u64;
                        (pe.offset_to_rva(fo), fo)
                    } else {
                        (
                            Some(raw_off),
                            pe.rva_to_offset(raw_off).unwrap_or(raw_off as u64),
                        )
                    };
                    let digest =
                        pe.read_at_offset(file_off, size.min(65536) as usize)
                            .map(|bytes| {
                                let h = Sha256::digest(&bytes);
                                h.iter()
                                    .take(8)
                                    .map(|b| format!("{b:02x}"))
                                    .collect::<String>()
                            });
                    let (type_name, res_name, language) = if depth == 0 {
                        (label.clone(), String::new(), 0)
                    } else if depth == 1 {
                        (kind.to_string(), label.clone(), 0)
                    } else if depth == 2 {
                        (kind.to_string(), name.to_string(), name_or_id)
                    } else {
                        (kind.to_string(), name.to_string(), lang.unwrap_or(0))
                    };
                    out.push(ResourceInfo {
                        type_name,
                        name: res_name,
                        language,
                        rva,
                        file_offset: rva.is_none().then_some(file_off),
                        size,
                        digest,
                    });
                }
            }
        }
        let mut out = Vec::new();
        walk(&buf, 0, "", "", None, 0, self, &mut out);
        out
    }

    /// File and per-section Shannon entropy, with high/low entropy runs.
    pub fn entropy(&self) -> Value {
        let Some(all) = self.read_at_offset(0, self.len as usize) else {
            return json!({"error": "could not read the file"});
        };
        let file_entropy = shannon(&all);
        let sections: Vec<Value> = self
            .sections
            .iter()
            .map(|s| {
                let bytes = self
                    .read_at_offset(s.raw_offset, s.raw_size as usize)
                    .unwrap_or_default();
                json!({
                    "name": s.name,
                    "rva": format!("{:#x}", s.rva),
                    "raw_size": s.raw_size,
                    "entropy": round3(shannon(&bytes)),
                })
            })
            .collect();
        let high = entropy_runs(&all, 512, 7.2, true);
        let low = entropy_runs(&all, 512, 2.0, false);
        json!({
            "file": {"bytes": all.len(), "entropy": round3(file_entropy)},
            "sections": sections,
            "high_runs": high,
            "low_runs": low,
        })
    }
}

/// One export entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExportInfo {
    pub name: String,
    pub ordinal: u32,
    pub rva: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forwarder: Option<String>,
}

/// One resource leaf.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResourceInfo {
    pub type_name: String,
    pub name: String,
    pub language: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rva: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_offset: Option<u64>,
    pub size: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

fn resource_type_name(id: u32) -> &'static str {
    match id {
        1 => "cursor",
        2 => "bitmap",
        3 => "icon",
        4 => "menu",
        5 => "dialog",
        6 => "string",
        7 => "fontdir",
        8 => "font",
        9 => "accelerator",
        10 => "rcdata",
        11 => "message_table",
        12 => "group_cursor",
        14 => "group_icon",
        16 => "version",
        17 => "dlginclude",
        19 => "plugplay",
        20 => "vxd",
        21 => "animated_cursor",
        22 => "animated_icon",
        23 => "html",
        24 => "manifest",
        _ => "resource",
    }
}

fn shannon(bytes: &[u8]) -> f64 {
    if bytes.is_empty() {
        return 0.0;
    }
    let mut counts = [0u64; 256];
    for &b in bytes {
        counts[b as usize] += 1;
    }
    let len = bytes.len() as f64;
    let mut h = 0.0;
    for c in counts {
        if c > 0 {
            let p = c as f64 / len;
            h -= p * p.log2();
        }
    }
    h
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// Contiguous chunks whose entropy is above (or below) `threshold`.
fn entropy_runs(bytes: &[u8], chunk: usize, threshold: f64, high: bool) -> Vec<Value> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut i = 0;
    while i + chunk <= bytes.len() {
        let h = shannon(&bytes[i..i + chunk]);
        let hit = if high { h >= threshold } else { h <= threshold };
        if hit {
            start.get_or_insert(i);
        } else if let Some(s) = start.take() {
            out.push(json!({"offset": format!("{s:#x}"), "len": i - s, "entropy": round3(shannon(&bytes[s..i]))}));
            if out.len() >= 16 {
                return out;
            }
        }
        i += chunk;
    }
    if let Some(s) = start
        && out.len() < 16
    {
        out.push(json!({"offset": format!("{s:#x}"), "len": bytes.len() - s, "entropy": round3(shannon(&bytes[s..]))}));
    }
    out
}

/// The inspection report for `static inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectReport {
    pub path: String,
    pub sha256: String,
    pub size: u64,
    pub machine: u16,
    pub arch: String,
    pub is_dll: bool,
    pub timestamp: u32,
    pub image_base: u64,
    pub size_of_image: u64,
    pub entry_rva: u64,
    pub sections: Vec<PeSection>,
    pub imports: Vec<ImportDll>,
    pub exports: Vec<Export>,
}

/// Reads a PE file and returns its facts and SHA-256.
pub fn inspect(path: &Path) -> WbResult<InspectReport> {
    let size = std::fs::metadata(path)
        .map_err(|e| {
            TypedFailure::new(
                "FileReadFailed",
                format!("could not read {}: {e}", path.display()),
                "check the binary path and permissions",
            )
        })?
        .len();
    let pe = PeFile::open(path).map_err(|e| {
        TypedFailure::new(
            "InvalidPe",
            format!("not a readable PE image: {e}"),
            "pass a Windows .exe or .dll",
        )
    })?;
    let imports = pe
        .imports()
        .into_iter()
        .map(|(dll, functions)| ImportDll { dll, functions })
        .collect();
    let exports = pe
        .export_details()
        .into_iter()
        .filter(|e| !e.name.starts_with('#'))
        .map(|e| Export {
            name: e.name,
            ordinal: e.ordinal,
            rva: e.rva as u64,
        })
        .collect();
    let sha256 = BinaryId::of_file(path)
        .map_err(|e| {
            TypedFailure::new(
                "HashFailed",
                format!("could not hash {}: {e}", path.display()),
                "check file permissions",
            )
        })?
        .0;
    Ok(InspectReport {
        path: path.to_string_lossy().into_owned(),
        sha256,
        size,
        machine: pe.machine,
        arch: pe.arch.clone(),
        is_dll: pe.is_dll(),
        timestamp: pe.timestamp,
        image_base: pe.image_base,
        size_of_image: pe.size_of_image,
        entry_rva: pe.entry_rva as u64,
        sections: pe.sections.clone(),
        imports,
        exports,
    })
}
