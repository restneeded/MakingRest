//! Local target probing, with no REA round trip.
//!
//! `probe` says what a target is (PE, .NET, ELF, Mach-O, Android package, Electron or
//! Unity app, JavaScript, minidump), its architecture and SHA-256, and which REA tool
//! families it needs. For PE files it also reads sections, imports, and exports
//! directly, which answers most first questions about a Windows binary in one call.

use crate::catalog::Family;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Most imports listed per DLL, and exports in all, before the rest is only counted.
pub const LIST_CAP: usize = 4096;
/// Bytes scanned for strings.
const STRINGS_SCAN: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Pe,
    DotnetAssembly,
    Elf,
    MachO,
    Minidump,
    AndroidPackage,
    Asar,
    JavaScript,
    Wasm,
    Web,
    Archive,
    Directory,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct Probe {
    pub path: PathBuf,
    pub kind: TargetKind,
    pub size: u64,
    /// SHA-256 of the file, or for a folder of its main program (or of its listing).
    pub sha256: String,
    pub arch: Option<String>,
    /// Facts found on the way, such as "Unity (Mono)" or "Electron".
    pub notes: Vec<String>,
    pub families: BTreeSet<Family>,
    /// The program inside a folder that was hashed and should be analysed.
    pub main_binary: Option<PathBuf>,
}

impl Probe {
    /// The short hash shown to the model; the full one is stored.
    pub fn short_hash(&self) -> &str {
        &self.sha256[..self.sha256.len().min(16)]
    }
}

pub fn probe(path: &Path) -> Result<Probe, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.is_dir() {
        return probe_dir(path);
    }
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut head = [0u8; 4096];
    let n = read_up_to(&mut file, &mut head);
    let head = &head[..n];
    let mut probe = Probe {
        path: path.to_path_buf(),
        kind: TargetKind::Unknown,
        size: meta.len(),
        sha256: hash_file(path)?,
        arch: None,
        notes: Vec::new(),
        families: BTreeSet::new(),
        main_binary: None,
    };
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if head.starts_with(b"MZ") {
        match Pe::open(path) {
            Ok(pe) => {
                probe.arch = Some(pe.machine_name().into());
                if pe.is_dotnet() {
                    probe.kind = TargetKind::DotnetAssembly;
                    probe.families.insert(Family::Dotnet);
                    probe
                        .notes
                        .push(".NET assembly (CLR header present)".into());
                } else {
                    probe.kind = TargetKind::Pe;
                }
                probe.families.insert(Family::Native);
                if pe.is_dll() {
                    probe.notes.push("DLL".into());
                }
            }
            Err(e) => {
                probe.kind = TargetKind::Pe;
                probe.families.insert(Family::Native);
                probe.notes.push(format!("PE headers unreadable: {e}"));
            }
        }
        sibling_hints(path, &mut probe);
    } else if head.starts_with(b"\x7fELF") {
        probe.kind = TargetKind::Elf;
        probe.families.insert(Family::Native);
        if head.len() > 19 {
            let little = head[5] == 1;
            let machine = if little {
                u16::from_le_bytes([head[18], head[19]])
            } else {
                u16::from_be_bytes([head[18], head[19]])
            };
            probe.arch = Some(
                match machine {
                    0x03 => "x86",
                    0x3e => "x86_64",
                    0x28 => "arm",
                    0xb7 => "arm64",
                    0xf3 => "riscv",
                    _ => "other",
                }
                .into(),
            );
        }
    } else if is_macho(head) {
        probe.kind = TargetKind::MachO;
        probe.families.insert(Family::Native);
        probe.arch = Some(macho_arch(head));
    } else if head.starts_with(b"MDMP") {
        probe.kind = TargetKind::Minidump;
        probe.notes.push("crash dump: use re_crash_analyze".into());
    } else if head.starts_with(b"\0asm") {
        probe.kind = TargetKind::Wasm;
        probe.families.insert(Family::Native);
        probe.families.insert(Family::Web);
    } else if head.starts_with(b"PK\x03\x04") {
        if ext == "apk" || ext == "aab" || zip_has(path, "AndroidManifest.xml") {
            probe.kind = TargetKind::AndroidPackage;
            probe.families.insert(Family::Android);
        } else {
            probe.kind = TargetKind::Archive;
        }
    } else if ext == "asar" {
        probe.kind = TargetKind::Asar;
        probe.families.insert(Family::Javascript);
    } else if matches!(ext.as_str(), "js" | "mjs" | "cjs" | "jsx" | "ts" | "map") {
        probe.kind = TargetKind::JavaScript;
        probe.families.insert(Family::Javascript);
    } else if matches!(ext.as_str(), "html" | "htm" | "har") {
        probe.kind = TargetKind::Web;
        probe.families.insert(Family::Web);
    }
    Ok(probe)
}

/// Unity and Electron leave tell-tale files next to the program.
fn sibling_hints(exe: &Path, probe: &mut Probe) {
    let Some(dir) = exe.parent() else { return };
    let stem = exe.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let data = dir.join(format!("{stem}_Data"));
    if data.join("Managed").join("Assembly-CSharp.dll").is_file() {
        probe.notes.push(format!(
            "Unity (Mono): game code is in {}",
            data.join("Managed").join("Assembly-CSharp.dll").display()
        ));
        probe.families.insert(Family::Dotnet);
    } else if dir.join("GameAssembly.dll").is_file() {
        probe.notes.push(
            "Unity (IL2CPP): game code is native in GameAssembly.dll; metadata in *_Data/il2cpp_data"
                .into(),
        );
    }
    if dir.join("UnityPlayer.dll").is_file() && !probe.notes.iter().any(|n| n.contains("Unity")) {
        probe.notes.push("Unity player".into());
    }
    if dir.join("resources").join("app.asar").is_file()
        || dir.join("resources").join("app").is_dir()
    {
        probe
            .notes
            .push("Electron: app code is in resources/app.asar".into());
        probe.families.insert(Family::Javascript);
    }
}

fn probe_dir(dir: &Path) -> Result<Probe, String> {
    let mut entries: Vec<(String, u64)> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                e.metadata().map(|m| m.len()).unwrap_or(0),
            )
        })
        .collect();
    entries.sort();
    let exes: Vec<&(String, u64)> = entries
        .iter()
        .filter(|(n, _)| {
            let l = n.to_ascii_lowercase();
            l.ends_with(".exe")
                && !l.contains("unins")
                && !l.contains("crash")
                && !l.contains("setup")
        })
        .collect();
    // The biggest program is usually the app itself.
    let main = exes
        .iter()
        .max_by_key(|(_, size)| *size)
        .map(|(n, _)| dir.join(n));
    let mut probe = match &main {
        Some(exe) => {
            let mut p = probe(exe)?;
            p.main_binary = Some(exe.clone());
            p
        }
        None => {
            let mut hasher = Sha256::new();
            for (name, size) in &entries {
                hasher.update(format!("{name}\0{size}\n"));
            }
            Probe {
                path: dir.to_path_buf(),
                kind: TargetKind::Directory,
                size: entries.iter().map(|(_, s)| s).sum(),
                sha256: hex(&hasher.finalize()),
                arch: None,
                notes: Vec::new(),
                families: BTreeSet::new(),
                main_binary: None,
            }
        }
    };
    probe.path = dir.to_path_buf();
    if dir.join("package.json").is_file() {
        probe.families.insert(Family::Javascript);
        probe.notes.push("package.json present".into());
    }
    if entries.iter().any(|(n, _)| n.ends_with(".apk")) {
        probe.families.insert(Family::Android);
    }
    Ok(probe)
}

fn is_macho(head: &[u8]) -> bool {
    if head.len() < 8 {
        return false;
    }
    let magic = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    match magic {
        0xfeedface | 0xfeedfacf | 0xcefaedfe | 0xcffaedfe => true,
        // Fat binaries share their magic with Java class files; a fat header has few archs.
        0xcafebabe => u32::from_be_bytes([head[4], head[5], head[6], head[7]]) < 20,
        _ => false,
    }
}

fn macho_arch(head: &[u8]) -> String {
    let magic = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    if magic == 0xcafebabe {
        return "universal".into();
    }
    let cpu = if matches!(magic, 0xcefaedfe | 0xcffaedfe) {
        u32::from_le_bytes([head[4], head[5], head[6], head[7]])
    } else {
        u32::from_be_bytes([head[4], head[5], head[6], head[7]])
    };
    match cpu {
        7 => "x86",
        0x0100_0007 => "x86_64",
        12 => "arm",
        0x0100_000c => "arm64",
        _ => "other",
    }
    .into()
}

/// Whether a zip's central directory names `entry`. Only the tail of the file is read.
fn zip_has(path: &Path, entry: &str) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let tail = len.min(4 * 1024 * 1024);
    if file.seek(SeekFrom::Start(len - tail)).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    if file.take(tail).read_to_end(&mut buf).is_err() {
        return false;
    }
    buf.windows(entry.len()).any(|w| w == entry.as_bytes())
}

pub fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn read_up_to(file: &mut File, buf: &mut [u8]) -> usize {
    let mut total = 0;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => total += n,
        }
    }
    total
}

/// A PE file read in place, so a large game binary is never loaded whole.
pub struct Pe {
    file: std::cell::RefCell<File>,
    len: u64,
    machine: u16,
    characteristics: u16,
    plus: bool,
    pub image_base: u64,
    pub entry_rva: u32,
    pub timestamp: u32,
    dirs: Vec<(u32, u32)>,
    pub sections: Vec<Section>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Section {
    pub name: String,
    pub rva: u32,
    pub virtual_size: u32,
    pub raw_offset: u32,
    pub raw_size: u32,
    pub characteristics: u32,
}

impl Section {
    pub fn flags(&self) -> String {
        let c = self.characteristics;
        let mut f = String::new();
        f.push(if c & 0x4000_0000 != 0 { 'r' } else { '-' });
        f.push(if c & 0x8000_0000 != 0 { 'w' } else { '-' });
        f.push(if c & 0x2000_0000 != 0 { 'x' } else { '-' });
        f
    }

    pub fn contains_rva(&self, rva: u64) -> bool {
        let size = self.virtual_size.max(self.raw_size) as u64;
        rva >= self.rva as u64 && rva < self.rva as u64 + size
    }
}

impl Pe {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let mut pe = Pe {
            file: std::cell::RefCell::new(file),
            len,
            machine: 0,
            characteristics: 0,
            plus: false,
            image_base: 0,
            entry_rva: 0,
            timestamp: 0,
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
        pe.image_base = if pe.plus {
            pe.u64(opt + 24)?
        } else {
            pe.u32(opt + 28)? as u64
        };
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
            pe.sections.push(Section {
                name,
                virtual_size: pe.u32(at + 8)?,
                rva: pe.u32(at + 12)?,
                raw_size: pe.u32(at + 16)?,
                raw_offset: pe.u32(at + 20)?,
                characteristics: pe.u32(at + 36)?,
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
    pub fn section_of(&self, rva: u64) -> Option<&Section> {
        self.sections.iter().find(|s| s.contains_rva(rva))
    }

    pub fn rva_to_offset(&self, rva: u32) -> Option<u64> {
        let s = self.section_of(rva as u64)?;
        Some((rva - s.rva) as u64 + s.raw_offset as u64)
    }

    fn bytes(&self, at: u64, n: usize) -> Result<Vec<u8>, String> {
        if at + n as u64 > self.len {
            return Err(format!("read past the end at {at:#x}"));
        }
        let mut file = self.file.borrow_mut();
        file.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; n];
        file.read_exact(&mut buf).map_err(|e| e.to_string())?;
        Ok(buf)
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

    pub fn summary(&self) -> Value {
        json!({
            "machine": self.machine_name(),
            "image_base": format!("{:#x}", self.image_base),
            "entry_rva": format!("{:#x}", self.entry_rva),
            "timestamp": self.timestamp,
            "dll": self.is_dll(),
            "dotnet": self.is_dotnet(),
            "sections": self.sections.iter().map(|s| json!({
                "name": s.name,
                "rva": format!("{:#x}", s.rva),
                "vsize": format!("{:#x}", s.virtual_size),
                "flags": s.flags(),
            })).collect::<Vec<_>>(),
        })
    }
}

/// Printable ASCII and UTF-16LE strings of at least `min` characters, with file offsets.
/// With `filter`, only strings containing it (case ignored).
pub fn strings(
    path: &Path,
    min: usize,
    filter: Option<&str>,
    max: usize,
) -> Result<(Vec<(u64, String)>, bool), String> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut buf = Vec::new();
    file.take(STRINGS_SCAN)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    let needle = filter.map(str::to_ascii_lowercase);
    let keep = |s: &str| {
        needle
            .as_deref()
            .is_none_or(|n| s.to_ascii_lowercase().contains(n))
    };
    let printable = |b: u8| (0x20..0x7f).contains(&b) || b == b'\t';
    let mut out = Vec::new();
    let mut more = false;
    let mut start = None;
    for (i, &b) in buf.iter().chain(std::iter::once(&0u8)).enumerate() {
        if printable(b) {
            start.get_or_insert(i);
        } else if let Some(s) = start.take()
            && i - s >= min
        {
            let text = String::from_utf8_lossy(&buf[s..i]).into_owned();
            if keep(&text) {
                if out.len() >= max {
                    more = true;
                    break;
                }
                out.push((s as u64, text));
            }
        }
    }
    // UTF-16LE: printable bytes at even positions followed by zero bytes.
    let mut i = 0;
    while i + 1 < buf.len() && !more {
        let s = i;
        let mut chars = String::new();
        while i + 1 < buf.len() && printable(buf[i]) && buf[i + 1] == 0 {
            chars.push(buf[i] as char);
            i += 2;
        }
        if chars.len() >= min && keep(&chars) {
            if out.len() >= max {
                more = true;
                break;
            }
            out.push((s as u64, chars));
        }
        i = if i == s { i + 1 } else { i };
    }
    out.sort_by_key(|(at, _)| *at);
    Ok((out, more || buf.len() as u64 >= STRINGS_SCAN))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A minimal but valid PE32+ file: one `.text` section, one import from
    /// KERNEL32.dll, and one export.
    pub fn tiny_pe(dotnet: bool) -> Vec<u8> {
        let mut f = vec![0u8; 0x600];
        f[0..2].copy_from_slice(b"MZ");
        f[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        f[0x80..0x84].copy_from_slice(b"PE\0\0");
        let coff = 0x84;
        f[coff..coff + 2].copy_from_slice(&0x8664u16.to_le_bytes());
        f[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes());
        f[coff + 16..coff + 18].copy_from_slice(&240u16.to_le_bytes());
        f[coff + 18..coff + 20].copy_from_slice(&0x0022u16.to_le_bytes());
        let opt = coff + 20;
        f[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        f[opt + 16..opt + 20].copy_from_slice(&0x1000u32.to_le_bytes());
        f[opt + 24..opt + 32].copy_from_slice(&0x1_4000_0000u64.to_le_bytes());
        f[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
        let dir = |f: &mut Vec<u8>, i: usize, rva: u32, size: u32| {
            let at = opt + 112 + i * 8;
            f[at..at + 4].copy_from_slice(&rva.to_le_bytes());
            f[at + 4..at + 8].copy_from_slice(&size.to_le_bytes());
        };
        dir(&mut f, 0, 0x1100, 40); // exports
        dir(&mut f, 1, 0x1200, 40); // imports
        if dotnet {
            dir(&mut f, 14, 0x1300, 72);
        }
        let sec = opt + 240;
        f[sec..sec + 5].copy_from_slice(b".text");
        f[sec + 8..sec + 12].copy_from_slice(&0x400u32.to_le_bytes());
        f[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        f[sec + 16..sec + 20].copy_from_slice(&0x400u32.to_le_bytes());
        f[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes());
        f[sec + 36..sec + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
        // File offset = rva - 0x1000 + 0x200.
        let at = |rva: usize| rva - 0x1000 + 0x200;
        let w32 = |f: &mut Vec<u8>, rva: usize, v: u32| {
            f[at(rva)..at(rva) + 4].copy_from_slice(&v.to_le_bytes())
        };
        // Export directory at 0x1100: one name.
        w32(&mut f, 0x1100 + 24, 1);
        w32(&mut f, 0x1100 + 28, 0x1140);
        w32(&mut f, 0x1100 + 32, 0x1150);
        w32(&mut f, 0x1100 + 36, 0x1160);
        w32(&mut f, 0x1140, 0x1010); // function rva
        w32(&mut f, 0x1150, 0x1170); // name rva
        f[at(0x1170)..at(0x1170) + 10].copy_from_slice(b"UpdateTick");
        // Import descriptor at 0x1200 -> lookup 0x1240, name 0x1280.
        w32(&mut f, 0x1200, 0x1240);
        w32(&mut f, 0x1200 + 12, 0x1280);
        w32(&mut f, 0x1200 + 16, 0x1240);
        f[at(0x1240)..at(0x1240) + 8].copy_from_slice(&0x1290u64.to_le_bytes());
        f[at(0x1280)..at(0x1280) + 12].copy_from_slice(b"KERNEL32.dll");
        f[at(0x1292)..at(0x1292) + 11].copy_from_slice(b"CreateFileW");
        f[at(0x1300 + 0x80)..at(0x1300 + 0x80) + 16].copy_from_slice(b"Hello strings!!!");
        f
    }

    #[test]
    fn a_pe_is_read_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let p = probe(&exe).unwrap();
        assert_eq!(p.kind, TargetKind::Pe);
        assert_eq!(p.arch.as_deref(), Some("x86_64"));
        assert_eq!(p.sha256.len(), 64);
        assert!(p.families.contains(&Family::Native));
        let pe = Pe::open(&exe).unwrap();
        assert_eq!(pe.image_base, 0x1_4000_0000);
        assert_eq!(pe.sections[0].name, ".text");
        assert_eq!(pe.sections[0].flags(), "r-x");
        assert_eq!(
            pe.imports(),
            vec![("KERNEL32.dll".into(), vec!["CreateFileW".into()])]
        );
        assert_eq!(pe.exports(), vec![("UpdateTick".into(), 0x1010)]);
        assert_eq!(
            pe.nearest_export(0x1024).as_deref(),
            Some("UpdateTick+0x14")
        );
        let (found, _) = strings(&exe, 6, Some("hello"), 10).unwrap();
        assert_eq!(found[0].1, "Hello strings!!!");
    }

    #[test]
    fn dotnet_unity_and_electron_are_recognised() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("Game.exe");
        std::fs::write(&exe, tiny_pe(false)).unwrap();
        let managed = dir.path().join("Game_Data").join("Managed");
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(managed.join("Assembly-CSharp.dll"), tiny_pe(true)).unwrap();
        std::fs::create_dir_all(dir.path().join("resources")).unwrap();
        std::fs::write(dir.path().join("resources").join("app.asar"), b"x").unwrap();
        let p = probe(dir.path()).unwrap();
        assert_eq!(p.main_binary.as_deref(), Some(exe.as_path()));
        assert!(p.notes.iter().any(|n| n.starts_with("Unity (Mono)")));
        assert!(p.notes.iter().any(|n| n.starts_with("Electron")));
        assert!(p.families.contains(&Family::Dotnet));
        assert!(p.families.contains(&Family::Javascript));
        let asm = probe(&managed.join("Assembly-CSharp.dll")).unwrap();
        assert_eq!(asm.kind, TargetKind::DotnetAssembly);
    }

    #[test]
    fn other_formats_by_magic() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let p = dir.path().join(name);
            std::fs::write(&p, bytes).unwrap();
            probe(&p).unwrap()
        };
        let mut elf = b"\x7fELF\x02\x01\x01".to_vec();
        elf.resize(20, 0);
        elf[18] = 0x3e;
        assert_eq!(write("a.so", &elf).arch.as_deref(), Some("x86_64"));
        assert_eq!(
            write("crash.dmp", b"MDMP\x93\xa7").kind,
            TargetKind::Minidump
        );
        assert_eq!(
            write("main.js", b"console.log(1)").kind,
            TargetKind::JavaScript
        );
        let macho = [0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 0x01];
        assert_eq!(write("a.out", &macho).arch.as_deref(), Some("arm64"));
        let java = [0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 52];
        assert_eq!(write("A.class", &java).kind, TargetKind::Unknown);
    }
}
