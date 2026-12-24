//! Driver root: acquires the CE fork's DBK service (or a configured read/write driver)
//! and reads/writes through its device handle. The harness authors no kernel driver of
//! its own beyond the CE fork's renamed service.

pub mod acquirer;
pub mod ioctl;
pub mod service;

use super::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};

/// How the driver should be acquired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverConfig {
    /// The renamed CE DBK service (for example `MakingRestDbk`).
    pub service: String,
    /// The device name, for example `\\.\MakingRestDbk`.
    pub device: String,
    /// Try starting an installed service when it is stopped.
    pub start: bool,
    /// A configured existing service is used before the bundled one.
    pub prefer_existing: bool,
}

impl Default for DriverConfig {
    fn default() -> Self {
        Self {
            service: "MakingRestDbk".into(),
            device: r"\\.\MakingRestDbk".into(),
            start: true,
            prefer_existing: true,
        }
    }
}

/// The byte-level transport under `DriverRoot`. Tests use a mock IOCTL layer.
pub trait DriverIo: Send {
    fn read(&self, addr: u64, len: usize) -> Result<Vec<u8>, String>;
    fn write(&self, addr: u64, bytes: &[u8]) -> Result<(), String>;
    fn writable(&self) -> bool {
        true
    }
    fn detail(&self) -> String {
        "driver device".into()
    }
}

/// A memory root backed by a read/write driver device.
pub struct DriverRoot {
    io: Box<dyn DriverIo>,
    pid: u32,
}

impl DriverRoot {
    pub fn with_io(io: Box<dyn DriverIo>, pid: u32) -> Self {
        Self { io, pid }
    }

    /// Opens the configured device, optionally starting the service. Windows only.
    pub fn open(pid: u32, config: &DriverConfig) -> WbResult<Self> {
        let io = acquire_device(config, pid)?;
        Ok(Self { io, pid })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }
}

#[cfg(windows)]
fn acquire_device(config: &DriverConfig, pid: u32) -> WbResult<Box<dyn DriverIo>> {
    if config.start {
        service::ensure_running(&config.service)?;
    }
    let device = ioctl::DeviceIo::open(&config.device, config.service.clone(), pid)?;
    Ok(Box::new(device))
}

#[cfg(not(windows))]
fn acquire_device(_config: &DriverConfig, _pid: u32) -> WbResult<Box<dyn DriverIo>> {
    Err(TypedFailure::unsupported(
        "the driver root is built for Windows",
        "use --root process or --root ce on this platform",
    ))
}

impl MemoryAccess for DriverRoot {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: "driver".into(),
            pid: Some(self.pid),
            writable: self.io.writable(),
            detail: Some(self.io.detail()),
        }
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        Err(TypedFailure::unsupported(
            "the driver root exposes reading and writing, not maps",
            "use --root process or --root ce for regions",
        ))
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        Err(TypedFailure::unsupported(
            "the driver root exposes reading and writing, not module lists",
            "use --root process or --root ce for modules",
        ))
    }

    fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
        let bytes = self
            .io
            .read(addr, len)
            .map_err(|e| TypedFailure::read_failed(addr, len, e))?;
        if bytes.is_empty() && len > 0 {
            return Err(TypedFailure::read_failed(
                addr,
                len,
                "driver returned no bytes",
            ));
        }
        Ok(bytes)
    }

    fn write(&self, addr: u64, bytes: &[u8]) -> WbResult<()> {
        if !self.io.writable() {
            return Err(TypedFailure::new(
                "DriverWriteUnsupported",
                format!("driver at {addr:#x} is read-only"),
                "use a read/write driver or revert through an input action",
            ));
        }
        self.io
            .write(addr, bytes)
            .map_err(|e| TypedFailure::write_failed(addr, e))
    }
}
