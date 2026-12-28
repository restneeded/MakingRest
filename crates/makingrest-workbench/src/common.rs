//! Shared helpers for the workbench CLI.

use makingrest_access::roots::{MemoryAccess, open_staged};
use makingrest_access::{CeClient, CeRoot, DriverConfig, DriverRoot};
use makingrest_bindb::{
    BinaryDb, BinaryRow, CarryReport, FactRecord, FactWrite, carry_missing_signatures,
};
use makingrest_dma::MemProcFsRoot;
use makingrest_dma::memprocfs::MemProcFsConfig;
use makingrest_payload::{Payload, PayloadError};
use makingrest_static::PeFile;
use makingrest_static::signature::find_all;
use makingrest_target::PinnedProcess;
use makingrest_wbcore::address::AddressRef;
use makingrest_wbcore::provider::{AttemptStage, BRIDGE_ENV};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{
    BinaryId, BridgeConfig, Confidence, FactStatus, ProcessInfo, ProviderAttempt, ProviderId,
    Source, TypedFailure, WbResult, WorkbenchSession,
};
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub fn workbench_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("MAKINGREST_WORKBENCH_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    makingrest_wbcore::workbench_dir()
}

pub fn session_path() -> PathBuf {
    workbench_dir().join("session.json")
}

pub fn snapshot_path(tag: &str) -> WbResult<PathBuf> {
    if !makingrest_wbcore::menu::valid_slug(tag) {
        return Err(TypedFailure::invalid_argument(
            format!("snapshot tag `{tag}` is not a safe slug"),
            "use lowercase letters, digits, '-' or '_', starting with a letter or digit",
        ));
    }
    Ok(workbench_dir().join("snaps").join(format!("{tag}.json")))
}

pub fn db_path() -> PathBuf {
    if let Some(p) = std::env::var_os("MAKINGREST_DB").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    makingrest_wbcore::binary_db_path()
}

pub fn open_db() -> WbResult<BinaryDb> {
    BinaryDb::open(&db_path())
}

pub fn load_session() -> WbResult<Option<WorkbenchSession>> {
    WorkbenchSession::load(&session_path())
}

pub fn require_session() -> WbResult<WorkbenchSession> {
    load_session()?.ok_or_else(|| {
        TypedFailure::new(
            "SessionMissing",
            format!("no session at {}", session_path().display()),
            "run `makingrest-wb session init --pid <pid>` (or --binary <path>) first",
        )
    })
}

pub fn save_session(session: &mut WorkbenchSession) -> WbResult<()> {
    session.save(&session_path())
}

pub fn payload() -> WbResult<Payload> {
    Payload::discover().map_err(payload_error)
}

pub fn payload_error(e: PayloadError) -> TypedFailure {
    let fix = e.fix().to_string();
    TypedFailure::new(e.code(), e.to_string(), fix)
}

pub fn root_kind(text: &str) -> WbResult<&'static str> {
    match text.trim().to_ascii_lowercase().as_str() {
        "auto" | "" => Ok("auto"),
        "process" | "handle" => Ok("process"),
        "ce" | "cheat-engine" => Ok("ce"),
        "driver" => Ok("driver"),
        "dma" => Ok("dma"),
        other => Err(TypedFailure::invalid_argument(
            format!("unknown read root `{other}`"),
            "use --root auto, process, ce, driver, or dma",
        )),
    }
}

/// Opens a read root for `pid`: the named one for DMA, CE, or the driver, otherwise the local
/// provider selected for the target. A provider that fails is never replaced by another one.
pub fn open_root(kind: &str, pid: u32, dma_root: Option<&Path>) -> WbResult<Box<dyn MemoryAccess>> {
    let kind = root_kind(kind)?;
    match kind {
        "ce" => {
            let client = CeClient::from_env();
            Ok(Box::new(CeRoot::attach(pid, client)?))
        }
        "driver" => Ok(Box::new(DriverRoot::open(pid, &DriverConfig::default())?)),
        "dma" => {
            let root = dma_root
                .map(Path::to_path_buf)
                .or_else(|| std::env::var_os("MAKINGREST_DMA_ROOT").map(PathBuf::from))
                .ok_or_else(|| {
                    TypedFailure::new(
                        "DmaUnavailable",
                        "no MemProcFS mount was given for the DMA root",
                        "pass --dma-root <mount> (for example M:\\) or set [dma] memprocfs_root",
                    )
                })?;
            let config = MemProcFsConfig {
                root,
                pid,
                writable: true,
                side: "harness".into(),
                card: "dma".into(),
            };
            Ok(Box::new(MemProcFsRoot::open(config)?))
        }
        _ => Ok(open_selected(pid)?.root),
    }
}

/// An open root with what a snapshot records about it.
pub struct SnapshotRoot {
    pub root: Box<dyn MemoryAccess>,
    pub provider: &'static str,
    /// When the process being read started, or `None` when that is not known.
    pub start_time: Option<u64>,
}

/// `open_root` for a snapshot, which records the provider and process it read.
pub fn open_snapshot_root(kind: &str, pid: u32, dma_root: Option<&Path>) -> WbResult<SnapshotRoot> {
    let kind = root_kind(kind)?;
    // These still name a process on this machine, held while the root opens.
    if matches!(kind, "ce" | "driver") {
        let process = PinnedProcess::open(pid).ok();
        return Ok(SnapshotRoot {
            root: open_root(kind, pid, dma_root)?,
            provider: kind,
            start_time: process.and_then(|p| p.start_time()),
        });
    }
    // A DMA pid is on the other machine, where this one cannot look up its start time.
    if kind == "dma" {
        return Ok(SnapshotRoot {
            root: open_root(kind, pid, dma_root)?,
            provider: kind,
            start_time: None,
        });
    }
    open_selected(pid)
}

/// Opens `pid` through the local provider selected for it.
fn open_selected(pid: u32) -> WbResult<SnapshotRoot> {
    let (provider, seen) = selected_provider(pid)?;
    let (name, bridge) = match provider {
        ProviderId::ConfiguredBridge => ("configured_bridge", configured_bridge()?),
        ProviderId::Process => ("process", None),
    };
    let (root, attempts) = open_staged(provider, pid, bridge.as_ref());
    let root = root.map_err(|e| e.with_attempts(attempts))?;
    // A bridge cannot tell, so it gets the start time the selection was checked against.
    let start_time = root.start_time().or(seen);
    Ok(SnapshotRoot {
        root,
        provider: name,
        start_time,
    })
}

/// The provider the session selected for `pid`, or process when it selected none. With a
/// selection comes the start time `pid` has now, if Windows gives it.
fn selected_provider(pid: u32) -> WbResult<(ProviderId, Option<u64>)> {
    let none = (ProviderId::default(), None);
    let Some(session) = load_session()? else {
        return Ok(none);
    };
    let (Some(saved), Some(selected)) = (&session.process, session.selected_provider()) else {
        return Ok(none);
    };
    if saved.pid != pid {
        return Ok(none);
    }
    // A choice does not pass to another process that now has the same pid.
    let now = PinnedProcess::open(pid).ok().and_then(|p| p.start_time());
    if now.is_some() && saved.start_time.is_some() && now != saved.start_time {
        return Ok(none);
    }
    Ok((selected, now))
}

/// The run's bridge settings, which the harness passes in the environment.
pub fn configured_bridge() -> WbResult<Option<BridgeConfig>> {
    let Some(text) = std::env::var_os(BRIDGE_ENV).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    serde_json::from_str(&text.to_string_lossy())
        .map(Some)
        .map_err(|e| {
            let error = TypedFailure::new(
                "BridgeConfigInvalid",
                format!("the bridge settings in {BRIDGE_ENV} are not valid: {e}"),
                "correct [workbench.bridge] in the config and start the run again",
            );
            let attempt = ProviderAttempt::new(
                ProviderId::ConfiguredBridge,
                AttemptStage::Configure,
                Some(error.clone()),
            );
            error.with_attempts(vec![attempt])
        })
}

pub fn source(command: &str) -> Source {
    Source::helper(Some(command.to_string()))
}

pub fn workbench_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[allow(clippy::too_many_arguments)]
pub fn record_fact(
    db: &mut BinaryDb,
    binary_id: &str,
    kind: &str,
    key: &str,
    value: Value,
    status: FactStatus,
    confidence: Confidence,
    evidence: Option<String>,
) -> WbResult<FactRecord> {
    db.record_fact(&FactWrite {
        binary_id: binary_id.to_string(),
        kind: kind.to_string(),
        key: key.to_string(),
        value,
        status,
        confidence,
        source: source(&command_line()),
        evidence,
        carried_from: None,
    })
}

/// Resolves a binary argument: a 64-char hash, a file path, or the session binary. A file
/// path also relocates signatures from the file's earlier version.
pub fn binary_arg(
    arg: Option<&str>,
    session: Option<&WorkbenchSession>,
) -> WbResult<Option<String>> {
    match arg {
        Some(text) => {
            let t = text.trim();
            if t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit()) {
                return Ok(Some(t.to_ascii_lowercase()));
            }
            let path = Path::new(t);
            if path.is_file() {
                let id = BinaryId::of_file(path)
                    .map_err(|e| {
                        TypedFailure::new(
                            "HashFailed",
                            format!("could not hash {}: {e}", path.display()),
                            "check file permissions",
                        )
                    })?
                    .0;
                relocate_signatures(path, &id);
                return Ok(Some(id));
            }
            Err(TypedFailure::invalid_argument(
                format!("`{t}` is neither a 64-char SHA-256 nor an existing file"),
                "pass the binary path or its full SHA-256 hash",
            ))
        }
        None => Ok(session.and_then(|s| s.binary.as_ref().map(|b| b.sha256.clone()))),
    }
}

pub fn resolve_pid(pid: Option<u32>, use_session: bool) -> WbResult<u32> {
    if let Some(pid) = pid {
        return Ok(pid);
    }
    if use_session {
        let session = require_session()?;
        if let Some(process) = session.process {
            return verify_session_process(&process);
        }
        return Err(TypedFailure::new(
            "SessionNoProcess",
            "the session has no target process",
            "pass --pid <pid> or run `makingrest-wb session attach --pid <pid>`",
        ));
    }
    Err(TypedFailure::invalid_argument(
        "no target pid was given",
        "pass --pid <pid> (or --session after `session init`)",
    ))
}

/// Returns the saved pid only while it still belongs to the process the session recorded.
/// The process stays held until the helper exits, so the pid cannot pass to another one
/// between this check and the command's reads and writes.
pub fn verify_session_process(saved: &ProcessInfo) -> WbResult<u32> {
    let pid = saved.pid;
    let label = if saved.name.is_empty() {
        format!("pid {pid}")
    } else {
        format!("{} (pid {pid})", saved.name)
    };
    let find = if saved.name.is_empty() {
        "find the game's pid".to_string()
    } else {
        format!(
            "run `makingrest-wb target probe --name \"{}\"` to find the running game's pid",
            saved.name
        )
    };
    let fix = format!(
        "start the game if it is not running, {find}, then run `makingrest-wb session attach --pid <pid>`"
    );
    let pinned = PinnedProcess::open(pid).map_err(|e| {
        let message = if e.code == "ProcessNotFound" {
            format!("the session's process {label} is no longer running")
        } else {
            format!(
                "could not verify the session's process {label}: {}",
                e.message
            )
        };
        TypedFailure::new(e.code, message, fix.clone())
    })?;
    let (Some(expected), Some(actual)) = (saved.start_time, pinned.start_time()) else {
        return Err(TypedFailure::new(
            "SessionProcessUnverified",
            format!("the start time of the session's process {label} is unknown"),
            fix,
        ));
    };
    if expected != actual {
        return Err(TypedFailure::new(
            "SessionProcessChanged",
            format!("{label} now belongs to a different process than the session recorded"),
            fix,
        ));
    }
    // Deliberately never closed: the handle is what reserves the pid.
    // Only Windows holds a handle here.
    #[cfg_attr(not(windows), allow(clippy::forget_non_drop))]
    std::mem::forget(pinned);
    Ok(pid)
}

/// Resolves `--module`+`--rva` or `--addr` to a virtual address and a stable reference.
pub fn resolve_address(
    root: &dyn MemoryAccess,
    module: Option<&str>,
    rva: Option<u64>,
    addr: Option<u64>,
) -> WbResult<(u64, AddressRef)> {
    match (module, rva, addr) {
        (Some(module), Some(rva), None) => {
            let modules = root.modules()?;
            if let Some(session) = load_session().ok().flatten()
                && let Some(binary) = session.binary.as_ref()
                && let Ok(info) = makingrest_access::roots::find_module(&modules, module)
                && same_file(&binary.path, &info.path)
                && let Ok(current) = BinaryId::of_file(Path::new(&info.path))
                && !current.0.eq_ignore_ascii_case(&binary.sha256)
            {
                return Err(TypedFailure::binary_changed(&binary.sha256, &current.0));
            }
            let va = makingrest_access::module_rva(&modules, module, rva)?;
            Ok((va, AddressRef::module_rva(module, rva)))
        }
        (None, None, Some(addr)) => Ok((addr, AddressRef::absolute(addr))),
        _ => Err(TypedFailure::invalid_argument(
            "the address arguments are incomplete or ambiguous",
            "pass --module <name> --rva <hex>, or --addr <hex> without --module",
        )),
    }
}

fn same_file(a: &str, b: &str) -> bool {
    let canonical = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p));
    let a = canonical(a);
    let b = canonical(b);
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

pub fn module_binary_id(module_path: &str) -> Option<String> {
    let path = Path::new(module_path);
    if path.is_file() {
        let id = BinaryId::of_file(path).ok()?.0;
        relocate_signatures(path, &id);
        Some(id)
    } else {
        None
    }
}

/// The path to keep in a binary row, which must mean the same file from any folder.
pub fn stored_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    std::path::absolute(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string())
}

/// Brings the signatures of the file that was at `path` before an update to `binary_id`, the
/// file there now. Call it before reading facts of a binary ID computed from a file. A
/// failure only leaves the signatures where they were, so it is a warning.
pub fn relocate_signatures(path: &Path, binary_id: &str) {
    let relocated = open_db().and_then(|mut db| relocate_signatures_in(&mut db, path, binary_id));
    if let Err(e) = relocated {
        eprintln!(
            "warning: signatures were not relocated to {}: {}",
            path.display(),
            e.message
        );
    }
}

/// Runs once for each new file at a path: the new binary's row then has the path. `None`
/// when there was nothing to relocate.
fn relocate_signatures_in(
    db: &mut BinaryDb,
    path: &Path,
    binary_id: &str,
) -> WbResult<Option<CarryReport>> {
    let current = path.to_string_lossy();
    let mut older = Vec::new();
    // A relative path says nothing about which folder it was in.
    for row in db.binaries()? {
        if Path::new(&row.path).is_absolute() && same_file(&row.path, &current) {
            if row.binary_id == binary_id {
                return Ok(None);
            }
            older.push(row.binary_id);
        }
    }
    // Newest first. It already has what could be carried from the ones before it.
    let mut from = None;
    for id in older {
        if !db.facts_of_kind(&id, "signature")?.is_empty() {
            from = Some(id);
            break;
        }
    }
    let Some(from) = from else {
        return Ok(None);
    };
    let bytes = std::fs::read(path).map_err(|e| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", path.display()),
            "check file permissions",
        )
    })?;
    if BinaryId::of_bytes(&bytes).0 != binary_id {
        // Replaced again since it was hashed: these are not the bytes of `binary_id`.
        return Ok(None);
    }
    let size = bytes.len() as u64;
    let scan = signature_scan(PeFile::parse(bytes)?);
    let report = carry_missing_signatures(db.conn_mut(), &from, binary_id, scan, &carry_source())?;
    db.upsert_binary(&BinaryRow {
        binary_id: binary_id.to_string(),
        path: stored_path(&current),
        size,
        arch: None,
        image_base: None,
        pe_timestamp: None,
        engine: None,
        anti_cheat: None,
        first_seen: 0,
        updated_at: 0,
    })?;
    Ok(Some(report))
}

/// The scan a carry uses: the RVA of every match in the executable sections of `pe`.
pub fn signature_scan(pe: PeFile) -> impl Fn(&[u8], &[u8]) -> Vec<u64> {
    move |bytes, mask| {
        let sig = makingrest_static::Signature {
            bytes: bytes.to_vec(),
            mask: mask.to_vec(),
        };
        let mut matches = Vec::new();
        for section in pe.sections.iter().filter(|s| s.executable) {
            if let Some(raw) = pe.bytes_at_rva(section.rva, section.raw_size as usize) {
                for pos in find_all(raw, &sig) {
                    let rva = section.rva + pos as u64;
                    if !matches.contains(&rva) {
                        matches.push(rva);
                    }
                }
            }
        }
        matches.sort_unstable();
        matches
    }
}

pub fn carry_source() -> Source {
    Source::new("makingrest-wb", workbench_version(), Provenance::Derived)
        .with_command(command_line())
}

pub fn print_json<T: Serialize>(value: &T) -> WbResult<()> {
    let text = serde_json::to_string_pretty(value).map_err(|e| {
        TypedFailure::new(
            "EncodeFailed",
            format!("could not encode output: {e}"),
            "report this as a bug",
        )
    })?;
    println!("{text}");
    Ok(())
}

/// Parses `500ms`, `5s`, `2m`, or `1h`.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let t = text.trim();
    let (num, unit) = if let Some(v) = t.strip_suffix("ms") {
        (v, "ms")
    } else if let Some(v) = t.strip_suffix('s') {
        (v, "s")
    } else if let Some(v) = t.strip_suffix('m') {
        (v, "m")
    } else if let Some(v) = t.strip_suffix('h') {
        (v, "h")
    } else {
        (t, "s")
    };
    let value: f64 = num
        .trim()
        .parse()
        .map_err(|_| format!("`{text}` is not a duration, e.g. 500ms, 5s, or 2m"))?;
    if !value.is_finite() {
        return Err(format!("`{text}` is not a finite duration"));
    }
    if value < 0.0 {
        return Err(format!("`{text}` is negative"));
    }
    let secs = match unit {
        "ms" => value / 1000.0,
        "s" => value,
        "m" => value * 60.0,
        "h" => value * 3600.0,
        _ => value,
    };
    Duration::try_from_secs_f64(secs)
        .map_err(|_| format!("`{text}` is not a representable duration"))
}

/// Wraps `std::env::args()` into a readable source command string.
pub fn command_line() -> String {
    std::env::args().collect::<Vec<_>>().join(" ")
}

/// Writes a fact for a successful discovery when the binary is known.
pub fn record_discovery(
    binary_id: Option<&str>,
    kind: &str,
    key: &str,
    value: Value,
    evidence: Option<String>,
) -> WbResult<Option<i64>> {
    let Some(binary_id) = binary_id else {
        return Ok(None);
    };
    let mut db = open_db()?;
    let fact = record_fact(
        &mut db,
        binary_id,
        kind,
        key,
        value,
        FactStatus::Observed,
        Confidence::Medium,
        evidence,
    )?;
    Ok(Some(fact.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_accept_boundaries_and_reject_non_finite_or_overflowing_values() {
        assert_eq!(parse_duration("0s").unwrap(), Duration::ZERO);
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("2m").unwrap(), Duration::from_secs(120));
        for text in ["NaNs", "infs", "-infs", "1e308h", "-1s"] {
            assert!(parse_duration(text).is_err(), "accepted {text}");
        }
    }

    #[test]
    fn snapshot_tags_cannot_escape_the_snapshot_directory() {
        for tag in ["../escape", "..\\escape", "/tmp/escape", "Upper", "", "a/b"] {
            assert!(snapshot_path(tag).is_err(), "accepted {tag}");
        }
        assert!(snapshot_path("before-2_ok").is_ok());
    }
}
