//! Shared helpers for the workbench CLI.

use crate::remote_target::{LocalCopy, local_copy, remote_path};
use makingrest_access::ModuleInfo;
use makingrest_access::roots::{MemoryAccess, open_staged};
use makingrest_bindb::{BinaryDb, FactRecord, FactWrite};
use makingrest_dma::MemProcFsRoot;
use makingrest_dma::memprocfs::MemProcFsConfig;
use makingrest_payload::{Payload, PayloadError};
use makingrest_static::same_file;
pub use makingrest_static::{signature_scan, stored_path};
use makingrest_target::PinnedProcess;
use makingrest_wbcore::address::AddressRef;
use makingrest_wbcore::provider::{AttemptStage, BRIDGE_ENV};
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{
    BinaryId, BinaryInfo, BridgeConfig, Confidence, FactStatus, Mode, ProcessInfo, ProviderAttempt,
    ProviderId, Source, TypedFailure, WbResult, WorkbenchSession,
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

/// The bridge settings `backend configure` saved for this run.
pub fn bridge_path() -> PathBuf {
    workbench_dir().join("bridge.json")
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
        // Every local root reads through the provider selected for the target, so the bridge
        // is used once `backend select configured_bridge` chose it, and never in its place.
        "configured_bridge" | "bridge" => Ok("auto"),
        "dma" => Ok("dma"),
        other => Err(TypedFailure::invalid_argument(
            format!("unknown read root `{other}`"),
            "use --root auto, process, configured_bridge, or dma",
        )),
    }
}

/// Opens a read root for `pid`: DMA when asked for, otherwise the local provider selected for
/// the target. A provider that fails is never replaced by another one.
pub fn open_root(kind: &str, pid: u32, dma_root: Option<&Path>) -> WbResult<Box<dyn MemoryAccess>> {
    let kind = root_kind(kind)?;
    match kind {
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
            // A mount that lists processes but not this one is fine: the pid is what is wrong.
            let processes = root.join("pid");
            if processes.is_dir() && !processes.join(pid.to_string()).is_dir() {
                return Err(TypedFailure::new(
                    "ProcessNotFound",
                    format!("the DMA target has no process with pid {pid}"),
                    "start the game if it is not running, find its pid on the DMA target, then run `makingrest-wb session attach --pid <pid>`",
                ));
            }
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

/// The run's bridge settings: those `backend configure` saved for this run, or else those
/// the harness passes in the environment.
pub fn configured_bridge() -> WbResult<Option<BridgeConfig>> {
    let path = bridge_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            return serde_json::from_str(&text).map(Some).map_err(|e| {
                bridge_invalid(
                    format!(
                        "the bridge settings in {} are not valid: {e}",
                        path.display()
                    ),
                    "run `makingrest-wb backend configure --executable <path>` again",
                )
            });
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(bridge_invalid(
                format!(
                    "could not read the bridge settings in {}: {e}",
                    path.display()
                ),
                "check that the workbench folder is readable, or run `makingrest-wb backend configure` again",
            ));
        }
    }
    let Some(text) = std::env::var_os(BRIDGE_ENV).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    serde_json::from_str(&text.to_string_lossy())
        .map(Some)
        .map_err(|e| {
            bridge_invalid(
                format!("the bridge settings in {BRIDGE_ENV} are not valid: {e}"),
                "correct [workbench.bridge] in the config and start the run again, or run `makingrest-wb backend configure --executable <path>`",
            )
        })
}

fn bridge_invalid(message: String, fix: &str) -> TypedFailure {
    let error = TypedFailure::new("BridgeConfigInvalid", message, fix);
    let attempt = ProviderAttempt::new(
        ProviderId::ConfiguredBridge,
        AttemptStage::Configure,
        Some(error.clone()),
    );
    error.with_attempts(vec![attempt])
}

/// Saves bridge settings for this run, through a temporary file so a reader never sees half
/// of them. They take the place of any the harness passed in the environment.
pub fn save_bridge(config: &BridgeConfig) -> WbResult<PathBuf> {
    let path = bridge_path();
    let failed = |message: String| {
        TypedFailure::new(
            "BridgeConfigWriteFailed",
            message,
            "check that the workbench folder is writable",
        )
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| failed(format!("could not create {}: {e}", parent.display())))?;
    }
    let text = serde_json::to_string_pretty(config)
        .map_err(|e| failed(format!("could not encode the bridge settings: {e}")))?;
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    std::fs::write(&tmp, text + "\n")
        .map_err(|e| failed(format!("could not write {}: {e}", tmp.display())))?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(failed(format!("could not replace {}: {e}", path.display())));
    }
    Ok(path)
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

/// The binary ID of a file on this machine.
pub fn file_id(path: &Path) -> WbResult<String> {
    BinaryId::of_file(path).map(|id| id.0).map_err(|e| {
        TypedFailure::new(
            "HashFailed",
            format!("could not hash {}: {e}", path.display()),
            "check file permissions",
        )
    })
}

/// Resolves a binary argument: a 64-char hash, a file path, or the session binary. A path
/// that is no file here names one of the game a DMA run declared. A file path also relocates
/// signatures from the file's earlier version.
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
                let id = file_id(path)?;
                relocate_signatures(&LocalCopy::local(path), &id);
                return Ok(Some(id));
            }
            if is_id_prefix(t) {
                let mut known: Vec<String> = session
                    .and_then(|s| s.binary.as_ref().map(|b| b.sha256.to_ascii_lowercase()))
                    .into_iter()
                    .collect();
                known.extend(
                    open_db()?
                        .binaries()?
                        .into_iter()
                        .map(|b| b.binary_id.to_ascii_lowercase()),
                );
                if let Some(id) = match_id_prefix(t, known)? {
                    return Ok(Some(id));
                }
            } else {
                let source = local_copy(path)?;
                if source.is_copy() {
                    let id = file_id(&source.file)?;
                    relocate_signatures(&source, &id);
                    return Ok(Some(id));
                }
            }
            Err(TypedFailure::invalid_argument(
                format!(
                    "`{t}` is neither a 64-char SHA-256, a prefix of a known binary ID, nor an existing file"
                ),
                "pass the binary path, its full SHA-256 hash, or a unique prefix of the session's or a DB binary's ID",
            ))
        }
        None => Ok(session.and_then(|s| s.binary.as_ref().map(|b| b.sha256.clone()))),
    }
}

/// The fewest hex digits taken as a binary ID prefix, so that a short word is never one.
const MIN_ID_PREFIX: usize = 6;

fn is_id_prefix(text: &str) -> bool {
    (MIN_ID_PREFIX..64).contains(&text.len()) && text.chars().all(|c| c.is_ascii_hexdigit())
}

/// The one known binary ID that starts with `prefix`, `None` when none does, and an error
/// when several do.
fn match_id_prefix(prefix: &str, known: Vec<String>) -> WbResult<Option<String>> {
    let prefix = prefix.to_ascii_lowercase();
    let mut matches: Vec<String> = known
        .into_iter()
        .filter(|id| id.starts_with(&prefix))
        .collect();
    matches.sort();
    matches.dedup();
    match matches.len() {
        0 => Ok(None),
        1 => Ok(matches.pop()),
        n => Err(TypedFailure::invalid_argument(
            format!(
                "the binary ID prefix `{prefix}` matches {n} binaries: {}",
                matches.join(", ")
            ),
            "pass more of the binary ID, the full SHA-256, or the binary path",
        )),
    }
}

/// Whether pids belong to the DMA target, which can be another machine. The session says so,
/// or the run when there is no session yet.
pub fn is_dma_run() -> WbResult<bool> {
    let mode = match load_session()? {
        Some(session) => Some(session.mode),
        None => std::env::var("MAKINGREST_MODE")
            .ok()
            .and_then(|mode| mode.parse().ok()),
    };
    Ok(mode == Some(Mode::Dma))
}

/// Opens the process a command is for, and returns its pid too.
pub fn open_target(
    pid: Option<u32>,
    use_session: bool,
    kind: &str,
    dma_root: Option<&Path>,
) -> WbResult<(u32, Box<dyn MemoryAccess>)> {
    let (pid, kind) = resolve_target(pid, use_session, kind)?;
    Ok((pid, open_root(kind, pid, dma_root)?))
}

/// The pid a command is for and the root to open it with. In a DMA run `auto` is DMA, and the
/// session's pid is never looked up among the processes of this machine.
pub fn resolve_target(
    pid: Option<u32>,
    use_session: bool,
    kind: &str,
) -> WbResult<(u32, &'static str)> {
    let asked = kind;
    let mut kind = root_kind(kind)?;
    // A bridge is a local provider too, so asking for it is not leaving the choice open.
    let open_choice = matches!(asked.trim().to_ascii_lowercase().as_str(), "auto" | "");
    if let Some(pid) = pid {
        if open_choice && is_dma_run()? {
            kind = "dma";
        }
        return Ok((pid, kind));
    }
    if use_session {
        let session = require_session()?;
        if let Some(process) = session.process {
            if session.mode != Mode::Dma {
                return Ok((verify_session_process(&process)?, kind));
            }
            if kind != "dma" && !open_choice {
                return Err(TypedFailure::invalid_argument(
                    format!(
                        "the session's process (pid {}) is on the DMA target, so no local provider can open it",
                        process.pid
                    ),
                    "leave the root or provider out, or use --root dma",
                ));
            }
            return Ok((process.pid, "dma"));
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
                && let Some(current) = session_file_id(binary, &info)
                && !current.eq_ignore_ascii_case(&binary.sha256)
            {
                return Err(TypedFailure::binary_changed(&binary.sha256, &current));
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

/// The ID of the file `module` is loaded from now, when that is the session's binary. `None`
/// for any other module, or when the file cannot be read.
fn session_file_id(binary: &BinaryInfo, module: &ModuleInfo) -> Option<String> {
    let path = Path::new(&module.path);
    let Some(remote) = remote_path(path) else {
        return same_file(&binary.path, &module.path)
            .then(|| file_id(path).ok())
            .flatten();
    };
    if !same_file(&binary.path, &remote.ok()?.to_string_lossy()) {
        return None;
    }
    local_copy(path)
        .and_then(|source| file_id(&source.file))
        .inspect_err(|e| {
            eprintln!(
                "warning: could not check whether {} changed: {}",
                binary.path, e.message
            );
        })
        .ok()
}

/// The session's binary, when it is a file here with the name of `module`. It stands in for a
/// module whose own file is on another machine.
pub fn session_stand_in(binary: &BinaryInfo, module: &ModuleInfo) -> Option<PathBuf> {
    let file = PathBuf::from(&binary.path);
    let same_name = file
        .file_name()
        .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(&module.name));
    (same_name && file.is_file()).then_some(file)
}

/// The binary that a finding in `module` belongs to: the module's own file, on this machine or
/// the paired one. Without a module, or when no file is known for it, that is the session's
/// binary. A file on the paired machine that cannot be copied gives `None`, unless it is the
/// session's binary: another module's findings must not be stored as the session's.
pub fn module_binary_id(
    module: Option<&ModuleInfo>,
    session: Option<&BinaryInfo>,
) -> Option<String> {
    let session_id = || session.map(|b| b.sha256.clone());
    let Some(module) = module else {
        return session_id();
    };
    let path = Path::new(&module.path);
    let Some(remote) = remote_path(path) else {
        if path.is_file()
            && let Ok(id) = file_id(path)
        {
            relocate_signatures(&LocalCopy::local(path), &id);
            return Some(id);
        }
        return session_id();
    };
    if session.is_some_and(|b| session_stand_in(b, module).is_some()) {
        return session_id();
    }
    let copied = local_copy(path).and_then(|source| Ok((file_id(&source.file)?, source)));
    match copied {
        Ok((id, source)) => {
            relocate_signatures(&source, &id);
            Some(id)
        }
        Err(e) => {
            eprintln!(
                "warning: the file of module {} could not be identified: {}",
                module.name, e.message
            );
            let remote = remote.ok()?;
            session
                .filter(|b| same_file(&b.path, &remote.to_string_lossy()))
                .map(|b| b.sha256.clone())
        }
    }
}

/// Brings the signatures of the file that was at the origin of `source` before an update to
/// `binary_id`, the file there now. Call it before reading facts of a binary ID computed from
/// a file. A failure only leaves the signatures where they were, so it is a warning.
pub fn relocate_signatures(source: &LocalCopy, binary_id: &str) {
    let relocated = open_db().and_then(|mut db| {
        makingrest_static::relocate_signatures_from_copy(
            &mut db,
            &source.origin,
            &source.file,
            binary_id,
            &[],
            &carry_source(),
        )
    });
    if let Err(e) = relocated {
        eprintln!(
            "warning: signatures were not relocated to {}: {}",
            source.origin.display(),
            e.message
        );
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

    #[test]
    fn a_bridge_root_reads_through_the_selected_provider() {
        for root in [
            "configured_bridge",
            "bridge",
            "Configured_Bridge",
            "auto",
            "",
        ] {
            assert_eq!(root_kind(root).unwrap(), "auto", "{root}");
        }
        assert_eq!(root_kind("process").unwrap(), "process");
        assert_eq!(root_kind("dma").unwrap(), "dma");
        let error = root_kind("kernel").unwrap_err();
        assert!(error.fix.contains("configured_bridge"), "{}", error.fix);
    }

    #[test]
    fn binary_id_prefixes_resolve_only_when_unique() {
        let a = format!("abcdef01{}", "0".repeat(56));
        let b = format!("abcdef02{}", "0".repeat(56));
        let known = || vec![a.clone(), b.clone(), a.clone()];
        assert_eq!(
            match_id_prefix("ABCDEF01", known()).unwrap(),
            Some(a.clone())
        );
        assert_eq!(
            match_id_prefix("abcdef02", known()).unwrap(),
            Some(b.clone())
        );
        assert_eq!(match_id_prefix("123456", known()).unwrap(), None);
        let ambiguous = match_id_prefix("abcdef", known()).unwrap_err();
        assert_eq!(ambiguous.code, "InvalidArgument");
        assert!(
            ambiguous.message.contains("matches 2 binaries"),
            "{}",
            ambiguous.message
        );
        // The session binary and the same row in the DB are one binary.
        assert_eq!(
            match_id_prefix("abcdef", vec![a.clone(), a.clone()]).unwrap(),
            Some(a)
        );

        assert!(is_id_prefix("abcdef"));
        assert!(is_id_prefix(&b[..63]));
        for text in ["abcde", "abcdefg", "client.dll", &b] {
            assert!(!is_id_prefix(text), "{text}");
        }
    }
}
