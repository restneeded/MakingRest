//! MemProcFS mounted-volume read root. The harness reads virtual files under the mount
//! (`[dma] memprocfs_root`, e.g. `M:\`); the agent never reads memory.
//!
//! MemProcFS 5.19 serves these files under `<root>\pid\<pid>\`:
//! * `memory.vmem`: virtual memory, where the file offset is the address. Pages it cannot read
//!   come back as zeros, so a read of an unmapped address succeeds;
//! * `memmap\pte.txt`: the mapped pages and their protection;
//! * `memmap\vad.txt`: what each address range holds;
//! * `modules\modules.txt` and `modules\<name>\fullname.txt`: the loaded modules;
//! * `minidump\minidump.dmp`: a full-memory minidump, built as it is read.
//!
//! A flat layout stands in for a mount in tests: `memory.pmem`, `maps.txt` (`base size
//! protection kind` lines) and `modules.txt` (`name base size path` lines). It is used only when
//! there is no `memory.vmem`, and the two layouts are never mixed.

use makingrest_access::roots::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The most bytes of a minidump held in memory while it is copied.
const COPY_CHUNK: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemProcFsConfig {
    /// The mounted MemProcFS root, for example `M:\`.
    pub root: PathBuf,
    /// The target pid inside the mount.
    pub pid: u32,
    /// Whether writes are allowed (a read-only mount reports false).
    pub writable: bool,
    /// `harness` or `paired` — which side is reading this mount.
    pub side: String,
    /// Optional card label for typed failures.
    pub card: String,
}

impl Default for MemProcFsConfig {
    fn default() -> Self {
        Self {
            root: PathBuf::from("M:\\"),
            pid: 0,
            writable: true,
            side: "harness".into(),
            card: "dma".into(),
        }
    }
}

/// Which files a process folder has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// What MemProcFS serves.
    MemProcFs,
    /// The stand-in used by tests.
    Flat,
}

/// A read/write root over a MemProcFS mount.
pub struct MemProcFsRoot {
    config: MemProcFsConfig,
    pid_dir: PathBuf,
    layout: Layout,
}

impl std::fmt::Debug for MemProcFsRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemProcFsRoot")
            .field("config", &self.config)
            .field("pid_dir", &self.pid_dir)
            .field("layout", &self.layout)
            .finish()
    }
}

impl MemProcFsRoot {
    /// Opens `<root>/pid/<pid>`. A missing folder or memory file is typed.
    pub fn open(config: MemProcFsConfig) -> WbResult<Self> {
        let pid_dir = config.root.join("pid").join(config.pid.to_string());
        if !pid_dir.is_dir() {
            return Err(TypedFailure::new(
                "MountUnavailable",
                format!(
                    "MemProcFS mount {} has no pid folder for pid {} ({})",
                    config.root.display(),
                    config.pid,
                    config.side
                ),
                format!(
                    "mount MemProcFS (`memprocfs.exe -mount M -device fpga`) or set [dma] memprocfs_root for the {} side",
                    config.side
                ),
            ));
        }
        let layout = if pid_dir.join("memory.vmem").exists() {
            Layout::MemProcFs
        } else if pid_dir.join("memory.pmem").exists() {
            Layout::Flat
        } else {
            return Err(TypedFailure::new(
                "MountUnavailable",
                format!(
                    "MemProcFS pid folder {} has no memory.vmem",
                    pid_dir.display()
                ),
                "check the MemProcFS version and that the card is connected; or use vmm.dll API mode",
            ));
        };
        Ok(Self {
            config,
            pid_dir,
            layout,
        })
    }

    pub fn config(&self) -> &MemProcFsConfig {
        &self.config
    }

    fn memory_path(&self) -> PathBuf {
        self.pid_dir.join(match self.layout {
            Layout::MemProcFs => "memory.vmem",
            Layout::Flat => "memory.pmem",
        })
    }

    /// Reads a text file of the process folder. MemProcFS cuts long names at a byte count, which
    /// can split a character.
    fn listing(&self, name: &str) -> std::io::Result<String> {
        let bytes = std::fs::read(self.pid_dir.join(name))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The full path of a loaded module, or `None` when MemProcFS does not give one.
    fn module_path(&self, name: &str) -> Option<String> {
        // The name comes from the target's memory, so it must not lead out of the folder.
        if name.contains(['\\', '/', ':']) || name == ".." {
            return None;
        }
        let path = self.listing(&format!("modules/{name}/fullname.txt")).ok()?;
        let path = path.trim_matches(['\0', ' ', '\r', '\n']);
        (!path.is_empty()).then(|| path.to_string())
    }

    /// Copies the process's full-memory minidump to the local file `dest` and returns its size.
    ///
    /// `dest` is replaced only by a complete copy. The target keeps running meanwhile, so the
    /// dump is not a snapshot of one moment, and pages MemProcFS could not read are zeros in it.
    pub fn copy_minidump(&self, dest: &Path) -> WbResult<u64> {
        let path = self.pid_dir.join("minidump").join("minidump.dmp");
        let source = File::open(&path).map_err(|e| {
            if e.kind() == ErrorKind::NotFound {
                TypedFailure::new(
                    "MinidumpMissing",
                    format!("MemProcFS has no minidump at {}", path.display()),
                    "check the game is still running; MemProcFS makes no minidump for a process with too many memory regions",
                )
            } else {
                copy_failed(format!("could not open {}: {e}", path.display()))
            }
        })?;
        let size = source
            .metadata()
            .map_err(|e| copy_failed(format!("could not get the size of {}: {e}", path.display())))?
            .len();
        save_minidump(source, size, dest, free_space(folder_of(dest)))
    }
}

impl MemoryAccess for MemProcFsRoot {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: "dma".into(),
            pid: Some(self.config.pid),
            writable: self.config.writable,
            detail: Some(format!(
                "MemProcFS {} ({})",
                self.config.root.display(),
                self.config.side
            )),
        }
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        let name = match self.layout {
            Layout::MemProcFs => "memmap/pte.txt",
            Layout::Flat => "maps.txt",
        };
        let text = self.listing(name).map_err(|e| {
            TypedFailure::new(
                "RegionsUnavailable",
                format!("could not read {name} in {}: {e}", self.pid_dir.display()),
                "check the target process is still running and [dma] memprocfs_root is the MemProcFS mount",
            )
        })?;
        let regions = match self.layout {
            // Without the address ranges the regions are still right, but not what they hold.
            Layout::MemProcFs => {
                let ranges = self.listing("memmap/vad.txt").unwrap_or_default();
                mapped_regions(&text, &ranges)
            }
            Layout::Flat => flat_regions(&text),
        };
        if regions.is_empty() {
            return Err(TypedFailure::new(
                "RegionsUnavailable",
                format!("{name} in {} had no regions", self.pid_dir.display()),
                "regenerate the MemProcFS mount or check the file layout",
            ));
        }
        Ok(regions)
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        let name = match self.layout {
            Layout::MemProcFs => "modules/modules.txt",
            Layout::Flat => "modules.txt",
        };
        let text = self.listing(name).map_err(|e| {
            TypedFailure::new(
                "ModulesUnavailable",
                format!("could not read {name} in {}: {e}", self.pid_dir.display()),
                "check the target process is still running and [dma] memprocfs_root is the MemProcFS mount",
            )
        })?;
        if self.layout == Layout::Flat {
            return Ok(flat_modules(&text));
        }
        let modules: Vec<ModuleInfo> = text
            .lines()
            .filter_map(|line| {
                let (base, end, rest) = address_range(line)?;
                // A column for 32-bit modules comes before the name, which can have spaces.
                let name = rest.strip_prefix(" 32 ").unwrap_or(rest).trim();
                (!name.is_empty()).then(|| ModuleInfo {
                    name: name.to_string(),
                    base,
                    size: end - base,
                    path: self.module_path(name).unwrap_or_else(|| name.to_string()),
                })
            })
            .collect();
        if modules.is_empty() {
            return Err(TypedFailure::new(
                "ModulesUnavailable",
                format!("{name} in {} had no modules", self.pid_dir.display()),
                "check the target process is still running and the MemProcFS version",
            ));
        }
        Ok(modules)
    }

    fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
        let mut file = File::open(self.memory_path()).map_err(|e| {
            TypedFailure::new(
                "DmaReadFailed",
                format!("could not open {}: {e}", self.memory_path().display()),
                "check the MemProcFS mount is still connected",
            )
        })?;
        file.seek(SeekFrom::Start(addr)).map_err(|e| {
            TypedFailure::new(
                "DmaReadFailed",
                format!(
                    "could not seek to 0x{addr:x} in {}: {e}",
                    self.memory_path().display()
                ),
                "check the address is inside the target's virtual memory",
            )
        })?;
        let mut buf = vec![0u8; len];
        let got = file.read(&mut buf).map_err(|e| {
            TypedFailure::new(
                "DmaReadFailed",
                format!("could not read {len} bytes at 0x{addr:x}: {e}"),
                "check the card connection and the target process",
            )
        })?;
        if got == 0 && len > 0 {
            return Err(TypedFailure::new(
                "DmaReadFailed",
                format!(
                    "read past the end of {} at 0x{addr:x}",
                    self.memory_path().display()
                ),
                "check the address is mapped in the target",
            ));
        }
        buf.truncate(got);
        if got < len {
            return Err(TypedFailure::new(
                "DmaReadFailed",
                format!("short read at 0x{addr:x}: wanted {len}, got {got}"),
                "the address may cross an unmapped page; read fewer bytes",
            ));
        }
        Ok(buf)
    }

    fn write(&self, addr: u64, bytes: &[u8]) -> WbResult<()> {
        if !self.config.writable {
            return Err(TypedFailure::new(
                "DmaReadOnly",
                format!("DMA card `{}` is read-only", self.config.card),
                "use a writable card, or revert through a configured input action",
            ));
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(self.memory_path())
            .map_err(|e| {
                TypedFailure::new(
                    "DmaReadOnly",
                    format!("could not open {} for writing: {e}", self.memory_path().display()),
                    "the MemProcFS mount is read-only; remount read/write or revert through an input action",
                )
            })?;
        file.seek(SeekFrom::Start(addr))
            .map_err(|e| TypedFailure::write_failed(addr, e.to_string()))?;
        file.write_all(bytes)
            .map_err(|e| TypedFailure::write_failed(addr, e.to_string()))
    }
}

/// Finds the `start-end` column of a MemProcFS table row. Gives the start, the address after the
/// end, and the text that follows. Headers have no such column. The columns before it can run
/// together when a pid is long, so they are not counted.
fn address_range(line: &str) -> Option<(u64, u64, &str)> {
    let address = |text: &str| {
        matches!(text.len(), 8 | 16)
            .then(|| u64::from_str_radix(text, 16).ok())
            .flatten()
    };
    line.split_whitespace().find_map(|column| {
        let (start, last) = column.split_once('-')?;
        let (start, end) = (address(start)?, address(last)?.checked_add(1)?);
        let after = column.as_ptr() as usize - line.as_ptr() as usize + column.len();
        (start < end).then(|| (start, end, &line[after..]))
    })
}

/// The user-mode regions in `pte.txt`. One row can cover several ranges of `vad.txt`, so it is
/// split where what the memory holds changes. Memory in no range has an empty kind.
fn mapped_regions(pages: &str, ranges: &str) -> Vec<Region> {
    let mut ranges: Vec<(u64, u64, &str)> = ranges
        .lines()
        .filter_map(|line| {
            let (start, end, rest) = address_range(line)?;
            // The type is blank for plain memory, and then the protection comes first.
            let kind = match rest.split_whitespace().next() {
                Some("Image") => "image",
                Some("File" | "Pf") => "mapped",
                _ => "private",
            };
            Some((start, end, kind))
        })
        .collect();
    ranges.sort_unstable();
    let mut out = Vec::new();
    for line in pages.lines() {
        let Some((start, end, rest)) = address_range(line) else {
            continue;
        };
        // `srwx`, with `-` for what does not apply. `s` pages are for the kernel only.
        let Some(protection) = rest
            .split_whitespace()
            .next()
            .and_then(|flags| flags.strip_prefix('-'))
        else {
            continue;
        };
        let protection = protection.replace('-', "");
        let mut push = |base: u64, end: u64, kind: &str| {
            if base < end {
                out.push(Region {
                    base,
                    size: end - base,
                    protection: protection.clone(),
                    state: "commit".into(),
                    kind: kind.into(),
                });
            }
        };
        let mut at = start;
        let first = ranges.partition_point(|range| range.1 <= start);
        for &(from, to, kind) in ranges[first..].iter().take_while(|range| range.0 < end) {
            let from = from.max(at);
            push(at, from, "");
            push(from, to.min(end), kind);
            at = at.max(to.min(end));
        }
        push(at, end, "");
    }
    out
}

/// `base size protection kind` lines.
fn flat_regions(text: &str) -> Vec<Region> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let (Some(base), Some(size)) = (parse_num(parts[0]), parse_num(parts[1])) else {
            continue;
        };
        out.push(Region {
            base,
            size,
            protection: parts[2].to_string(),
            state: "commit".into(),
            kind: parts.get(3).copied().unwrap_or("private").to_string(),
        });
    }
    out
}

/// `name base size path with spaces...` lines, with any whitespace between the fields.
fn flat_modules(text: &str) -> Vec<ModuleInfo> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(name), Some(base), Some(size)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let path_start = size.as_ptr() as usize - line.as_ptr() as usize + size.len();
        let (Some(base), Some(size)) = (parse_num(base), parse_num(size)) else {
            continue;
        };
        let path = line[path_start..].trim();
        let path = if path.is_empty() { name } else { path }.to_string();
        out.push(ModuleInfo {
            name: name.to_string(),
            base,
            size,
            path,
        });
    }
    out
}

fn copy_failed(message: String) -> TypedFailure {
    TypedFailure::new(
        "MinidumpCopyFailed",
        message,
        "check the card connection, that the game is still running, and that the destination is writable, then try again",
    )
}

fn folder_of(file: &Path) -> &Path {
    match file.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    }
}

/// The bytes this user can still write in `folder`, or `None` when that is not known.
#[cfg(windows)]
fn free_space(folder: &Path) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows::core::HSTRING;
    let mut free = 0;
    // SAFETY: the path is a null-terminated string and `free` outlives the call.
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(folder), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

#[cfg(not(windows))]
fn free_space(_folder: &Path) -> Option<u64> {
    None
}

/// Copies the `size` bytes of `source` to `dest` through a `.partial` file next to it, which does
/// not outlive the call.
fn save_minidump(
    mut source: impl Read,
    size: u64,
    dest: &Path,
    free: Option<u64>,
) -> WbResult<u64> {
    let Some(name) = dest.file_name() else {
        return Err(TypedFailure::invalid_argument(
            format!("{} is not a file path", dest.display()),
            "give the file to copy the minidump to",
        ));
    };
    let mut signature = [0; 4];
    match source.read_exact(&mut signature) {
        Ok(()) if signature == *b"MDMP" => {}
        Err(e) if e.kind() != ErrorKind::UnexpectedEof => {
            return Err(copy_failed(format!("could not read the minidump: {e}")));
        }
        _ => {
            return Err(TypedFailure::new(
                "MinidumpInvalid",
                "the MemProcFS minidump does not start with the MDMP signature",
                "check the MemProcFS version and the card connection, then try again",
            ));
        }
    }
    if let Some(free) = free.filter(|free| *free < size) {
        return Err(TypedFailure::new(
            "MinidumpNoSpace",
            format!(
                "the minidump is {size} bytes, but {} has {free} bytes free",
                folder_of(dest).display()
            ),
            "free some disk space, or copy the minidump to another drive",
        ));
    }

    let mut partial = name.to_os_string();
    partial.push(".partial");
    let partial = dest.with_file_name(partial);
    let mut file = File::create(&partial)
        .map_err(|e| copy_failed(format!("could not create {}: {e}", partial.display())))?;
    let copied = copy_chunks(signature.chain(source), size, &mut file);
    drop(file);
    let saved = copied.and_then(|()| {
        std::fs::rename(&partial, dest)
            .map_err(|e| copy_failed(format!("could not save {}: {e}", dest.display())))
    });
    if let Err(mut failure) = saved {
        if let Err(e) = std::fs::remove_file(&partial) {
            failure.message += &format!("; could not delete {}: {e}", partial.display());
        }
        return Err(failure);
    }
    Ok(size)
}

fn copy_chunks(mut source: impl Read, size: u64, file: &mut File) -> WbResult<()> {
    let mut buffer = vec![0; COPY_CHUNK];
    let mut done = 0;
    while done < size {
        let want = (size - done).min(COPY_CHUNK as u64) as usize;
        let got = match source.read(&mut buffer[..want]) {
            Ok(0) => {
                return Err(copy_failed(format!(
                    "the minidump ended after {done} of {size} bytes"
                )));
            }
            Ok(got) => got,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(copy_failed(format!(
                    "could not read the minidump at byte {done} of {size}: {e}"
                )));
            }
        };
        file.write_all(&buffer[..got])
            .map_err(|e| copy_failed(format!("could not write the minidump: {e}")))?;
        done += got as u64;
    }
    Ok(())
}

fn parse_num(text: &str) -> Option<u64> {
    let t = text.trim().trim_end_matches(',');
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        t.parse().ok()
    }
}

/// Opens the configured root and checks that it is readable. `side` is included in
/// failures so the user knows which machine's mount is wrong.
pub fn open_configured(config: &MemProcFsConfig) -> WbResult<MemProcFsRoot> {
    let root = MemProcFsRoot::open(config.clone())?;
    // A small read verifies the mount is live rather than a stale directory.
    let _ = root.regions()?;
    Ok(root)
}

/// Best-effort writability probe for a card config.
pub fn root_write_supported(root: &MemProcFsRoot) -> bool {
    root.config().writable && root.memory_path().is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives `data`, then fails if `broken` or ends.
    struct Source<'a> {
        data: &'a [u8],
        broken: bool,
        largest: usize,
    }

    impl Read for &mut Source<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.largest = self.largest.max(buffer.len());
            if self.data.is_empty() && self.broken {
                return Err(std::io::Error::other("card unplugged"));
            }
            self.data.read(buffer)
        }
    }

    #[test]
    fn a_failed_minidump_copy_leaves_only_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("game.dmp");
        std::fs::write(&dest, "old").unwrap();
        let mut data = vec![7; 2 * COPY_CHUNK];
        data[..4].copy_from_slice(b"MDMP");
        let size = data.len() as u64 + 1;
        let save = |broken, free| {
            let mut source = Source {
                data: &data,
                broken,
                largest: 0,
            };
            let failure = save_minidump(&mut source, size, &dest, free).unwrap_err();
            assert!(source.largest <= COPY_CHUNK);
            assert_eq!(std::fs::read(&dest).unwrap(), b"old");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
            failure
        };
        let failure = save(true, None);
        assert_eq!(failure.code, "MinidumpCopyFailed");
        assert!(failure.message.contains("card unplugged"), "{failure:?}");
        let failure = save(false, Some(size));
        assert_eq!(failure.code, "MinidumpCopyFailed");
        assert!(failure.message.contains("ended after"), "{failure:?}");
        assert_eq!(save(false, Some(size - 1)).code, "MinidumpNoSpace");
    }
}
