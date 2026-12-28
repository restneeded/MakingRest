//! Memory access roots and the shared trait above them.

pub mod bridge;
pub mod ce;
pub mod process;

use bridge::{BridgeConfig, BridgeRoot};
use makingrest_wbcore::ids::ValueType;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use serde_json::json;

pub use crate::value::DecodedValue;
use crate::value::{decode, encode};

/// A decoded value, the bytes it came from, and where they live.
pub type ValueRead = (DecodedValue, Vec<u8>, Option<Region>, Option<ModuleInfo>);

/// The failure code when the bridge is asked for but none is set up.
const BRIDGE_NOT_CONFIGURED: &str = "BridgeNotConfigured";

/// Where a root's bytes come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootInfo {
    /// `process`, `ce`, `driver`, or `dma`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub writable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// A local memory provider. DMA is a separate mode, not a local provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderId {
    /// A handle to the target process.
    #[default]
    Process,
    /// The bridge command the user configured.
    ConfiguredBridge,
}

/// What is known about a provider. Being installed or configured is still `Unprobed`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStatus {
    /// No read of the target has settled it either way.
    #[default]
    Unprobed,
    /// A read of the target succeeded.
    Validated,
    Failed,
    Unsupported,
    NotConfigured,
}

impl ProviderStatus {
    /// Whether live memory can be claimed. Only a validated read counts.
    pub fn is_available(self) -> bool {
        self == Self::Validated
    }
}

/// How far an attempt to use a provider got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStage {
    /// Finding the provider and its configuration.
    Configure,
    /// Opening the process or starting the bridge.
    Open,
    /// Agreeing on a protocol with the bridge.
    Handshake,
    /// Reading the target's memory.
    Read,
}

/// How an attempt's stage ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptOutcome {
    Succeeded,
    Failed,
    Unsupported,
    NotConfigured,
}

/// One attempt to use a provider: the stage it reached and how that ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAttempt {
    pub provider: ProviderId,
    pub stage: AttemptStage,
    pub outcome: AttemptOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<TypedFailure>,
}

impl ProviderAttempt {
    /// A stage that succeeded, or failed with `error`.
    fn new(provider: ProviderId, stage: AttemptStage, error: Option<TypedFailure>) -> Self {
        let outcome = match error.as_ref().map(|e| e.code.as_str()) {
            None => AttemptOutcome::Succeeded,
            Some("Unsupported") => AttemptOutcome::Unsupported,
            Some(BRIDGE_NOT_CONFIGURED) => AttemptOutcome::NotConfigured,
            Some(_) => AttemptOutcome::Failed,
        };
        Self {
            provider,
            stage,
            outcome,
            error,
        }
    }

    /// The status this attempt supports. Success before `Read` proves nothing yet.
    pub fn status(&self) -> ProviderStatus {
        match (self.outcome, self.stage) {
            (AttemptOutcome::Succeeded, AttemptStage::Read) => ProviderStatus::Validated,
            (AttemptOutcome::Succeeded, _) => ProviderStatus::Unprobed,
            (AttemptOutcome::Failed, _) => ProviderStatus::Failed,
            (AttemptOutcome::Unsupported, _) => ProviderStatus::Unsupported,
            (AttemptOutcome::NotConfigured, _) => ProviderStatus::NotConfigured,
        }
    }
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

/// A read root. `ProcessRoot`, `CeRoot`, `DriverRoot`, and `MemProcFsRoot` implement it.
pub trait MemoryAccess: Send {
    fn info(&self) -> RootInfo;
    fn regions(&self) -> WbResult<Vec<Region>>;
    fn modules(&self) -> WbResult<Vec<ModuleInfo>>;
    fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>>;
    fn write(&self, addr: u64, bytes: &[u8]) -> WbResult<()>;

    /// Reads `len` bytes and fails with `PartialRead` if fewer arrive.
    fn read_exact(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
        let bytes = self.read(addr, len)?;
        if bytes.len() != len {
            return Err(TypedFailure::partial_read(len, bytes.len(), addr));
        }
        Ok(bytes)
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

/// Opens the default root: the stealth CE bridge when it answers, otherwise a process
/// handle. Selecting `external` never needs a driver for a basic read.
pub fn open_auto(pid: u32) -> WbResult<Box<dyn MemoryAccess>> {
    let client = ce::CeClient::from_env();
    if client.ping().is_ok()
        && let Ok(root) = ce::CeRoot::attach(pid, client)
    {
        return Ok(Box::new(root));
    }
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
fn open_staged(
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
