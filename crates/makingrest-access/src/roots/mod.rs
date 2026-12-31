//! Memory access roots and the shared trait above them.

pub mod bridge;
pub mod process;

use bridge::{BridgeConfig, BridgeRoot};
use makingrest_wbcore::ids::ValueType;
use makingrest_wbcore::provider::BRIDGE_NOT_CONFIGURED;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub use crate::value::DecodedValue;
use crate::value::{decode, encode};
pub use makingrest_wbcore::provider::{
    AttemptOutcome, AttemptStage, ProviderAttempt, ProviderId, ProviderStatus,
};

/// A decoded value, the bytes it came from, and where they live.
pub type ValueRead = (DecodedValue, Vec<u8>, Option<Region>, Option<ModuleInfo>);

/// Where a root's bytes come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootInfo {
    /// `process` or `dma`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub writable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// One virtual memory region.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    pub base: u64,
    pub size: u64,
    pub protection: String,
    pub state: String,
    /// `image`, `mapped`, or `private`.
    #[serde(default)]
    pub kind: String,
}

impl Region {
    pub fn contains(&self, addr: u64) -> bool {
        addr >= self.base && addr < self.base.saturating_add(self.size)
    }

    pub fn readable(&self) -> bool {
        let p = self.protection.to_ascii_lowercase();
        self.state.eq_ignore_ascii_case("commit")
            && (p.contains('r') || p.contains("read") || p.contains("rw"))
    }

    pub fn writable(&self) -> bool {
        self.protection.to_ascii_lowercase().contains('w')
    }
}

/// One loaded module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleInfo {
    pub name: String,
    pub base: u64,
    pub size: u64,
    pub path: String,
}

/// A read root. `ProcessRoot` and `MemProcFsRoot` implement it.
pub trait MemoryAccess: Send {
    fn info(&self) -> RootInfo;
    fn regions(&self) -> WbResult<Vec<Region>>;
    fn modules(&self) -> WbResult<Vec<ModuleInfo>>;
    fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>>;
    fn write(&self, addr: u64, bytes: &[u8]) -> WbResult<()>;

    /// The most bytes one `read` can return.
    fn max_read(&self) -> usize {
        usize::MAX
    }

    /// When the process being read started, if the root itself can tell.
    fn start_time(&self) -> Option<u64> {
        None
    }

    /// Reads `len` bytes and fails with `PartialRead` if fewer arrive.
    fn read_exact(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
        let bytes = self.read(addr, len)?;
        if bytes.len() != len {
            return Err(TypedFailure::partial_read(len, bytes.len(), addr));
        }
        Ok(bytes)
    }

    /// Reads unrelated addresses in one provider round trip when supported. The default keeps
    /// the exact per-address behavior for process, DMA, and simpler external bridges.
    fn read_batch(&self, reads: &[(u64, usize)]) -> WbResult<Vec<Vec<u8>>> {
        reads
            .iter()
            .map(|&(addr, len)| self.read_exact(addr, len))
            .collect()
    }
}

/// The module containing `addr`.
pub fn module_at(modules: &[ModuleInfo], addr: u64) -> Option<&ModuleInfo> {
    modules
        .iter()
        .filter(|m| addr >= m.base && addr < m.base.saturating_add(m.size))
        .max_by_key(|m| m.base)
}

/// Finds a module by name (exact or case-insensitive filename match, or path suffix).
pub fn find_module(modules: &[ModuleInfo], name: &str) -> WbResult<ModuleInfo> {
    let needle = name.trim();
    if let Some(m) = modules.iter().find(|m| {
        m.name.eq_ignore_ascii_case(needle)
            || m.path.eq_ignore_ascii_case(needle)
            || m.path
                .rsplit(['\\', '/'])
                .next()
                .is_some_and(|base| base.eq_ignore_ascii_case(needle))
    }) {
        return Ok(m.clone());
    }
    // A bare stem such as "game" matches "game.exe".
    if !needle.contains('.')
        && let Some(m) = modules.iter().find(|m| {
            m.name
                .split('.')
                .next()
                .is_some_and(|stem| stem.eq_ignore_ascii_case(needle))
        })
    {
        return Ok(m.clone());
    }
    Err(TypedFailure::module_not_found(needle))
}

/// The virtual address of module+RVA.
pub fn module_rva(modules: &[ModuleInfo], module: &str, rva: u64) -> WbResult<u64> {
    let m = find_module(modules, module)?;
    m.base.checked_add(rva).ok_or_else(|| {
        TypedFailure::invalid_argument(
            format!("rva 0x{rva:x} overflows module {}", m.name),
            "check the RVA",
        )
    })
}

/// Resolves any address form to a virtual address.
pub fn resolve_address(
    root: &dyn MemoryAccess,
    address: &makingrest_wbcore::AddressRef,
) -> WbResult<u64> {
    match address {
        makingrest_wbcore::AddressRef::ModuleRva { module, rva } => {
            module_rva(&root.modules()?, module, *rva)
        }
        makingrest_wbcore::AddressRef::Absolute { address } => Ok(*address),
    }
}

/// Follows a pointer path to the virtual address it ends at. Without offsets that is the base
/// itself. Otherwise the base holds a pointer, and so does every offset but the last one.
pub fn resolve_pointer_path(
    root: &dyn MemoryAccess,
    path: &makingrest_wbcore::PointerPath,
) -> WbResult<u64> {
    let base = resolve_address(root, &path.base)?;
    let Some((last, hops)) = path.offsets.split_last() else {
        return Ok(base);
    };
    let add = |step: usize, pointer: u64, offset: u64| {
        pointer
            .checked_add(offset)
            .ok_or_else(|| TypedFailure::pointer_unreadable(step, pointer, "offset overflowed"))
    };
    let mut pointer = read_pointer(root, base).map_err(|e| {
        TypedFailure::new(
            "PointerUnreadable",
            format!("pointer at 0x{base:x} could not be read: {}", e.message),
            "re-check the base address; a null or unmapped base stops the chain",
        )
    })?;
    if pointer == 0 {
        return Err(TypedFailure::pointer_unreadable(0, base, "null pointer"));
    }
    for (i, offset) in hops.iter().enumerate() {
        let step = i + 1;
        let addr = add(step, pointer, *offset)?;
        pointer = read_pointer(root, addr).map_err(|e| {
            TypedFailure::new(
                "PointerUnreadable",
                format!(
                    "pointer step {step} at 0x{addr:x} could not be read: {}",
                    e.message
                ),
                "re-check the offsets; a null or stale pointer stops the chain",
            )
        })?;
        if pointer == 0 {
            return Err(TypedFailure::pointer_unreadable(step, addr, "null pointer"));
        }
    }
    add(path.offsets.len(), pointer, *last)
}

fn read_pointer(root: &dyn MemoryAccess, addr: u64) -> WbResult<u64> {
    let bytes = root.read_exact(addr, 8)?;
    Ok(u64::from_le_bytes(bytes.try_into().unwrap()))
}

/// Reads a typed value at `addr`.
pub fn read_value_at(
    root: &dyn MemoryAccess,
    addr: u64,
    ty: ValueType,
    max_len: usize,
) -> WbResult<ValueRead> {
    let len = ty.fixed_size().unwrap_or(max_len.max(1));
    let regions = root.regions().ok();
    let modules = root.modules().ok();
    let raw = root.read(addr, len)?;
    let decoded = decode(ty, &raw)?;
    let used = &raw[..decoded.bytes_read.max(if ty.fixed_size().is_some() {
        len
    } else {
        decoded.bytes_read
    })];
    let region = regions
        .as_ref()
        .and_then(|rs| rs.iter().find(|r| r.contains(addr)).cloned());
    let module = modules.as_ref().and_then(|ms| module_at(ms, addr).cloned());
    Ok((decoded, used.to_vec(), region, module))
}

/// Reads `max_len` bytes at `addr` and decodes them as a string.
pub fn read_string(
    root: &dyn MemoryAccess,
    addr: u64,
    wide: bool,
    max_len: usize,
) -> WbResult<String> {
    let ty = if wide {
        ValueType::WStr
    } else {
        ValueType::CStr
    };
    let raw = root.read(addr, max_len)?;
    let decoded = decode(ty, &raw)?;
    Ok(decoded.value.as_str().unwrap_or_default().to_string())
}

/// Reads at an absolute address, returning raw bytes plus metadata used by `mem read`.
pub fn read_at(
    root: &dyn MemoryAccess,
    addr: u64,
    ty: ValueType,
    max_len: usize,
) -> WbResult<serde_json::Value> {
    let (decoded, raw, region, module) = read_value_at(root, addr, ty, max_len)?;
    Ok(json!({
        "address": format!("0x{addr:x}"),
        "value": decoded.value,
        "display": decoded.display,
        "type": decoded.ty.to_string(),
        "raw_hex": decoded.raw_hex,
        "bytes": raw.len(),
        "region": region,
        "module": module,
    }))
}

/// Writes a typed value at `addr` and returns the bytes written.
pub fn write_at(root: &dyn MemoryAccess, addr: u64, ty: ValueType, text: &str) -> WbResult<usize> {
    let bytes = encode(ty, text)?;
    root.write(addr, &bytes)?;
    Ok(bytes.len())
}

/// Opens the default root: a process handle.
pub fn open_auto(pid: u32) -> WbResult<Box<dyn MemoryAccess>> {
    open_local(ProviderId::Process, pid, None).0
}

/// Opens the target through one provider and reports the last stage it reached. A provider
/// that fails is never replaced by another one. Only the bridge uses `bridge`.
pub fn open_local(
    provider: ProviderId,
    pid: u32,
    bridge: Option<&BridgeConfig>,
) -> (WbResult<Box<dyn MemoryAccess>>, ProviderAttempt) {
    let (root, mut attempts) = open_staged(provider, pid, bridge);
    let last = attempts.pop().expect("opening has at least one stage");
    (root, last)
}

/// Bytes the target is known to hold, such as part of its executable's header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownBytes {
    pub address: u64,
    pub bytes: Vec<u8>,
}

/// Opens the target through one provider, checks it with one read, and closes it again.
/// Returns an attempt for every stage reached. The provider is validated only when the
/// read returns the known bytes. Without any it stays unprobed, and all zeros count as
/// none, since a broken driver may return a blank buffer. This never writes to the target.
pub fn probe_local(
    provider: ProviderId,
    pid: u32,
    bridge: Option<&BridgeConfig>,
    known: Option<&KnownBytes>,
) -> (ProviderStatus, Vec<ProviderAttempt>) {
    let (root, mut attempts) = open_staged(provider, pid, bridge);
    let known = known.filter(|known| known.bytes.iter().any(|byte| *byte != 0));
    if let (Ok(root), Some(known)) = (root, known) {
        let result = root
            .read_exact(known.address, known.bytes.len())
            .and_then(|bytes| {
                if bytes == known.bytes {
                    return Ok(());
                }
                Err(TypedFailure::new(
                    "KnownBytesMismatch",
                    format!("the bytes at 0x{:x} are not the known ones", known.address),
                    "check the address and bytes, then the provider",
                ))
            });
        attempts.push(ProviderAttempt::new(
            provider,
            AttemptStage::Read,
            result.err(),
        ));
    }
    let status = attempts
        .last()
        .map_or(ProviderStatus::Unprobed, ProviderAttempt::status);
    (status, attempts)
}

/// Opens the target and returns an attempt for every stage reached. Only the last can fail.
pub fn open_staged(
    provider: ProviderId,
    pid: u32,
    bridge: Option<&BridgeConfig>,
) -> (WbResult<Box<dyn MemoryAccess>>, Vec<ProviderAttempt>) {
    let mut reached = Vec::new();
    let root = match (provider, bridge) {
        (ProviderId::Process, _) => {
            reached.push(AttemptStage::Open);
            process::ProcessRoot::open(pid).map(|root| Box::new(root) as Box<dyn MemoryAccess>)
        }
        (ProviderId::ConfiguredBridge, Some(config)) => {
            BridgeRoot::connect_staged(config.clone(), pid, &mut reached)
                .map(|root| Box::new(root) as Box<dyn MemoryAccess>)
        }
        (ProviderId::ConfiguredBridge, None) => {
            reached.push(AttemptStage::Configure);
            Err(TypedFailure::new(
                BRIDGE_NOT_CONFIGURED,
                "no memory bridge is configured",
                "use the process provider",
            ))
        }
    };
    let last = reached.len().saturating_sub(1);
    let attempts = reached
        .into_iter()
        .enumerate()
        .map(|(i, stage)| {
            let error = root.as_ref().err().filter(|_| i == last).cloned();
            ProviderAttempt::new(provider, stage, error)
        })
        .collect();
    (root, attempts)
}
