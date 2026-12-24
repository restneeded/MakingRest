//! MemProcFS mounted-volume read root. The harness reads virtual files under the mount
//! (`[dma] memprocfs_root`, e.g. `M:\`); the agent never reads memory.
//!
//! Expected layout under `<root>\pid\<pid>\`:
//! * `memory.pmem` — byte-addressed virtual memory (file offset = virtual address);
//! * `maps.txt` — `base size protection kind` lines (hex or decimal);
//! * `modules.txt` — `name base size path` lines.
//!
//! Real MemProcFS exposes these files (and more) in its VFS; the fixture layout lets CI
//! exercise the same code path with no card.

use makingrest_access::roots::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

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

/// A read/write root over a MemProcFS mount.
pub struct MemProcFsRoot {
    config: MemProcFsConfig,
    pid_dir: PathBuf,
}

impl std::fmt::Debug for MemProcFsRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemProcFsRoot")
            .field("config", &self.config)
            .field("pid_dir", &self.pid_dir)
            .finish()
    }
}

impl MemProcFsRoot {
    /// Opens `<root>/pid/<pid>`. Missing directories or `memory.pmem` are typed.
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
        if !pid_dir.join("memory.pmem").is_file() && !pid_dir.join("memory.pmem").exists() {
            return Err(TypedFailure::new(
                "MountUnavailable",
                format!(
                    "MemProcFS pid folder {} has no memory.pmem",
                    pid_dir.display()
                ),
                "check the MemProcFS version and that the card is connected; or use vmm.dll API mode",
            ));
        }
        Ok(Self { config, pid_dir })
    }

    pub fn config(&self) -> &MemProcFsConfig {
        &self.config
    }

    fn memory_path(&self) -> PathBuf {
        self.pid_dir.join("memory.pmem")
    }

    /// Reads a text listing file (`maps.txt` / `modules.txt`) if present.
    fn listing(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.pid_dir.join(name)).ok()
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
        let Some(text) = self.listing("maps.txt") else {
            return Err(TypedFailure::new(
                "RegionsUnavailable",
                format!("no maps.txt in {}", self.pid_dir.display()),
                "point [dma] memprocfs_root at the MemProcFS mount; the helper parses maps.txt when present",
            ));
        };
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
            let Some(base) = parse_num(parts[0]) else {
                continue;
            };
            let Some(size) = parse_num(parts[1]) else {
                continue;
            };
            let protection = parts[2].to_string();
            let kind = parts.get(3).copied().unwrap_or("private").to_string();
            out.push(Region {
                base,
                size,
                protection,
                state: "commit".into(),
                kind,
            });
        }
        if out.is_empty() {
            return Err(TypedFailure::new(
                "RegionsUnavailable",
                format!("maps.txt in {} had no regions", self.pid_dir.display()),
                "regenerate the MemProcFS mount or check the file layout",
            ));
        }
        Ok(out)
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        let Some(text) = self.listing("modules.txt") else {
            return Err(TypedFailure::new(
                "ModulesUnavailable",
                format!("no modules.txt in {}", self.pid_dir.display()),
                "point [dma] memprocfs_root at the MemProcFS mount; modules.txt lists loaded modules",
            ));
        };
        let mut out = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            // `name base size path with spaces...`; MemProcFS may align columns with
            // repeated spaces or tabs, so whitespace between fields is not significant.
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
        Ok(out)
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
                format!("could not seek to 0x{addr:x} in memory.pmem: {e}"),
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
                format!("read past the end of memory.pmem at 0x{addr:x}"),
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
    root.config().writable && root.pid_dir.join("memory.pmem").is_file()
}
