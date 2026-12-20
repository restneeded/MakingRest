//! Minimal PE parser: headers, sections, imports, exports, and image metadata. Pure Rust,
//! no LIEF dependency in the helper itself.

use makingrest_wbcore::ids::BinaryId;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::path::Path;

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeFile {
    pub machine: u16,
    pub arch: String,
    pub is_dll: bool,
    pub timestamp: u32,
    pub image_base: u64,
    pub size_of_image: u64,
    pub entry_rva: u64,
    pub sections: Vec<PeSection>,
    pub exports: Vec<Export>,
    pub imports: Vec<ImportDll>,
    #[serde(skip)]
    bytes: Vec<u8>,
}

impl PeFile {
    pub fn parse(bytes: Vec<u8>) -> WbResult<Self> {
        let bad = |msg: &str| {
            TypedFailure::new(
                "InvalidPe",
                format!("not a readable PE image: {msg}"),
                "pass a Windows .exe or .dll",
            )
        };
        if bytes.len() < 64 || &bytes[..2] != b"MZ" {
            return Err(bad("missing MZ header"));
        }
        let e_lfanew = read_u32(&bytes, 0x3c).ok_or_else(|| bad("no e_lfanew"))? as usize;
        if e_lfanew + 24 > bytes.len() || &bytes[e_lfanew..e_lfanew + 4] != b"PE\0\0" {
            return Err(bad("missing PE signature"));
        }
        let coff = e_lfanew + 4;
        let machine = read_u16(&bytes, coff).ok_or_else(|| bad("machine"))?;
        let num_sections = read_u16(&bytes, coff + 2).ok_or_else(|| bad("sections"))? as usize;
        let timestamp = read_u32(&bytes, coff + 4).ok_or_else(|| bad("timestamp"))?;
        let opt_size = read_u16(&bytes, coff + 16).ok_or_else(|| bad("optional size"))? as usize;
        let characteristics = read_u16(&bytes, coff + 18).ok_or_else(|| bad("characteristics"))?;
        let opt = coff + 20;
        if opt + opt_size > bytes.len() || opt_size < 32 {
            return Err(bad("truncated optional header"));
        }
        let magic = read_u16(&bytes, opt).unwrap_or(0);
        let is_pe64 = magic == 0x20b;
        let entry_rva = read_u32(&bytes, opt + 16).ok_or_else(|| bad("entry point"))? as u64;
        let image_base = if is_pe64 {
            read_u64(&bytes, opt + 24).ok_or_else(|| bad("image base"))?
        } else {
            read_u32(&bytes, opt + 28).ok_or_else(|| bad("image base"))? as u64
        };
        let size_of_image = read_u32(&bytes, opt + 56).ok_or_else(|| bad("image size"))? as u64;
        let num_dirs = read_u32(&bytes, opt + if is_pe64 { 108 } else { 92 }).unwrap_or(0) as usize;
        let dirs_base = opt + if is_pe64 { 112 } else { 96 };
        let dir = |index: usize| -> Option<(u32, u32)> {
            if index >= num_dirs {
                return None;
            }
            let off = dirs_base + index * 8;
            Some((read_u32(&bytes, off)?, read_u32(&bytes, off + 4)?))
        };

        let sec_base = opt + opt_size;
        let mut sections = Vec::new();
        for i in 0..num_sections {
            let off = sec_base + i * 40;
            let raw_name = bytes
                .get(off..off + 8)
                .ok_or_else(|| bad("section header"))?;
            let len = raw_name.iter().position(|b| *b == 0).unwrap_or(8);
            let name = String::from_utf8_lossy(&raw_name[..len]).to_string();
            let virtual_size = read_u32(&bytes, off + 8).unwrap_or(0) as u64;
            let rva = read_u32(&bytes, off + 12).unwrap_or(0) as u64;
            let raw_size = read_u32(&bytes, off + 16).unwrap_or(0) as u64;
            let raw_offset = read_u32(&bytes, off + 20).unwrap_or(0) as u64;
            let chars = read_u32(&bytes, off + 36).unwrap_or(0);
            sections.push(PeSection {
                name,
                rva,
                virtual_size,
                raw_offset,
                raw_size,
                characteristics: chars,
                executable: chars & 0x2000_0000 != 0,
                readable: chars & 0x4000_0000 != 0,
                writable: chars & 0x8000_0000 != 0,
            });
        }
        let export_dir = dir(0);
        let import_dir = dir(1);
        let mut pe = Self {
            machine,
            arch: match machine {
                0x8664 => "x64".into(),
                0x14c => "x86".into(),
                0xaa64 => "arm64".into(),
                _ => "unknown".into(),
            },
            is_dll: characteristics & 0x2000 != 0,
            timestamp,
            image_base,
            size_of_image,
            entry_rva,
            sections,
            exports: Vec::new(),
            imports: Vec::new(),
            bytes,
        };
        if let Some((rva, size)) = export_dir {
            pe.exports = pe.parse_exports(rva as u64, size as u64);
        }
        if let Some((rva, size)) = import_dir {
            pe.imports = pe.parse_imports(rva as u64, size as u64, is_pe64);
        }
        Ok(pe)
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// File offset for an RVA inside a raw-backed section (or the headers).
    pub fn rva_to_offset(&self, rva: u64) -> Option<u64> {
        for s in &self.sections {
            if rva >= s.rva && rva < s.rva + s.virtual_size.max(s.raw_size) {
                let delta = rva - s.rva;
                if delta < s.raw_size {
                    let off = s.raw_offset + delta;
                    if off < self.bytes.len() as u64 {
                        return Some(off);
                    }
                }
            }
        }
        if rva < (self.sections.first().map(|s| s.raw_offset).unwrap_or(0)).max(0x400) {
            return Some(rva);
        }
        None
    }

    /// Little-endian bytes at an RVA in the file image.
    pub fn bytes_at_rva(&self, rva: u64, len: usize) -> Option<&[u8]> {
        let off = self.rva_to_offset(rva)? as usize;
        self.bytes.get(off..off + len)
    }

    pub fn section_by_name(&self, name: &str) -> Option<&PeSection> {
        self.sections.iter().find(|s| s.name == name)
    }

    pub fn buffer_at_rva(&self, rva: u64) -> Option<&[u8]> {
        let off = self.rva_to_offset(rva)? as usize;
        Some(&self.bytes[off..])
    }

    fn read_cstr(&self, rva: u64) -> Option<String> {
        let buf = self.buffer_at_rva(rva)?;
        let end = buf.iter().position(|b| *b == 0)?;
        Some(String::from_utf8_lossy(&buf[..end]).to_string())
    }

    fn parse_exports(&self, dir_rva: u64, _dir_size: u64) -> Vec<Export> {
        let Some(buf) = self.buffer_at_rva(dir_rva) else {
            return Vec::new();
        };
        if buf.len() < 40 {
            return Vec::new();
        }
        let num_functions = u32::from_le_bytes(buf[20..24].try_into().unwrap());
        let num_names = u32::from_le_bytes(buf[24..28].try_into().unwrap());
        let addr_functions = u32::from_le_bytes(buf[28..32].try_into().unwrap()) as u64;
        let addr_names = u32::from_le_bytes(buf[32..36].try_into().unwrap()) as u64;
        let addr_ordinals = u32::from_le_bytes(buf[36..40].try_into().unwrap()) as u64;
        let mut out = Vec::new();
        for i in 0..num_names.min(65536) {
            let Some(name_rva) = self
                .bytes_at_rva(addr_names + i as u64 * 4, 4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as u64)
            else {
                break;
            };
            let Some(ordinal) = self
                .bytes_at_rva(addr_ordinals + i as u64 * 2, 2)
                .map(|b| u16::from_le_bytes(b.try_into().unwrap()) as u32)
            else {
                break;
            };
            if ordinal >= num_functions {
                continue;
            }
            let Some(func_rva) = self
                .bytes_at_rva(addr_functions + ordinal as u64 * 4, 4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as u64)
            else {
                continue;
            };
            let Some(name) = self.read_cstr(name_rva) else {
                continue;
            };
            out.push(Export {
                name,
                ordinal,
                rva: func_rva,
            });
        }
        out
    }

    fn parse_imports(&self, dir_rva: u64, _dir_size: u64, is_pe64: bool) -> Vec<ImportDll> {
        let Some(buf) = self.buffer_at_rva(dir_rva) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut i = 0usize;
        while (i + 1) * 20 <= buf.len() {
            let off = i * 20;
            let orig_thunk = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as u64;
            let name_rva = u32::from_le_bytes(buf[off + 12..off + 16].try_into().unwrap()) as u64;
            let first_thunk =
                u32::from_le_bytes(buf[off + 16..off + 20].try_into().unwrap()) as u64;
            if orig_thunk == 0 && name_rva == 0 && first_thunk == 0 {
                break;
            }
            let Some(dll) = self.read_cstr(name_rva) else {
                i += 1;
                continue;
            };
            let thunk_rva = if orig_thunk != 0 {
                orig_thunk
            } else {
                first_thunk
            };
            let mut functions = Vec::new();
            let step = if is_pe64 { 8 } else { 4 };
            for j in 0..4096u64 {
                let Some(raw) = self.bytes_at_rva(thunk_rva + j * step, step as usize) else {
                    break;
                };
                let value = if is_pe64 {
                    u64::from_le_bytes(raw.try_into().unwrap())
                } else {
                    u32::from_le_bytes(raw.try_into().unwrap()) as u64
                };
                if value == 0 {
                    break;
                }
                let is_ordinal = if is_pe64 {
                    value & (1u64 << 63) != 0
                } else {
                    value & (1u64 << 31) != 0
                };
                if is_ordinal {
                    functions.push(format!("#{}", value & 0xffff));
                } else if let Some(name) = self.read_cstr(value + 2) {
                    functions.push(name);
                }
            }
            out.push(ImportDll { dll, functions });
            i += 1;
        }
        out
    }
}

fn read_u16(bytes: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(off..off + 2)?.try_into().ok()?,
    ))
}

fn read_u32(bytes: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(off..off + 4)?.try_into().ok()?,
    ))
}

fn read_u64(bytes: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(off..off + 8)?.try_into().ok()?,
    ))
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
    let bytes = std::fs::read(path).map_err(|e| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", path.display()),
            "check the binary path and permissions",
        )
    })?;
    let size = bytes.len() as u64;
    let pe = PeFile::parse(bytes)?;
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
        arch: pe.arch,
        is_dll: pe.is_dll,
        timestamp: pe.timestamp,
        image_base: pe.image_base,
        size_of_image: pe.size_of_image,
        entry_rva: pe.entry_rva,
        sections: pe.sections,
        imports: pe.imports,
        exports: pe.exports,
    })
}
