//! `makingrest-wb backend status|probe|configure|select|start`

use crate::common;
use crate::envelope::ErrorEnvelope;
use crate::remote_target::local_copy;
use clap::{Subcommand, ValueEnum};
use makingrest_access::roots::{KnownBytes, MemoryAccess, find_module, open_staged, probe_local};
use makingrest_wbcore::provider::{AttemptStage, ProviderStatus};
use makingrest_wbcore::{
    BinaryId, BinaryInfo, BridgeConfig, Mode, ProviderAttempt, ProviderId, TypedFailure, WbResult,
    WorkbenchSession,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The PE signature and COFF header. They hold the link timestamp, and loading an image
/// changes nothing in them.
const PE_HEADER_LEN: usize = 24;

#[derive(Subcommand)]
pub enum BackendCmd {
    /// Show the selected memory provider and what the last attempt found.
    ///
    /// Reads saved state only: it opens no process, starts no bridge, and loads no DMA library.
    Status,
    /// Check that a local memory provider can read the session's process.
    ///
    /// Compares the header of the game's executable in memory with the file on disk, records
    /// the attempt, and leaves the selection alone. `unprobed` with a `failure` means the
    /// provider opened but there were no known bytes to compare. DMA has its own `dma probe`.
    Probe {
        /// The provider to check. Defaults to the selected one, or process.
        #[arg(value_enum, value_name = "PROVIDER", conflicts_with = "provider")]
        named: Option<ProviderArg>,
        /// The provider to check, given as an option instead.
        #[arg(long, value_enum)]
        provider: Option<ProviderArg>,
    },
    /// Save how to run the bridge for this run, in place of any the run was given.
    ///
    /// Checks the settings without starting the bridge. Arguments are passed to it as
    /// written, never through a shell. Run `backend select configured_bridge` next.
    Configure {
        /// The absolute path to the bridge program.
        #[arg(long)]
        executable: PathBuf,
        /// One argument for the bridge; repeat for more.
        #[arg(long = "arg", value_name = "ARG", allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Choose the local memory provider for the session's process.
    ///
    /// Only saves the choice: it opens nothing and does not check that the provider works.
    /// Run `backend start` next.
    Select {
        #[arg(value_enum)]
        provider: ProviderArg,
    },
    /// Open the selected provider, or process when none is, and check that it works.
    ///
    /// Makes the same check as `probe`, but fails unless the known bytes were read. A failure
    /// is recorded and the selection stays. The bridge is started with the configured command
    /// only and ends with this one; each later memory command starts it again.
    Start,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum ProviderArg {
    Process,
    #[value(alias = "bridge")]
    ConfiguredBridge,
}

impl From<ProviderArg> for ProviderId {
    fn from(arg: ProviderArg) -> Self {
        match arg {
            ProviderArg::Process => Self::Process,
            ProviderArg::ConfiguredBridge => Self::ConfiguredBridge,
        }
    }
}

pub fn run(cmd: BackendCmd) -> WbResult<ExitCode> {
    match cmd {
        BackendCmd::Status => status(),
        BackendCmd::Probe { named, provider } => probe(named.or(provider).map(Into::into)),
        BackendCmd::Configure { executable, args } => configure(executable, args),
        BackendCmd::Select { provider } => select(provider.into()),
        BackendCmd::Start => start(),
    }
}

fn status() -> WbResult<ExitCode> {
    let session = common::require_session()?;
    let providers = [ProviderId::Process, ProviderId::ConfiguredBridge]
        .map(|provider| provider_report(&session, provider));
    let last_attempt = session.last_attempt().map(|a| {
        json!({
            "provider": a.provider,
            "stage": a.stage,
            "outcome": a.outcome,
        })
    });
    common::print_json(&json!({
        "ok": true,
        "process": session.process,
        "selected": session.selected_provider(),
        "active": session.selected_provider().unwrap_or_default(),
        "providers": providers,
        "last_attempt": last_attempt,
        "dma": dma_report(&session),
    }))?;
    Ok(ExitCode::SUCCESS)
}

/// What the saved state says about one provider.
fn provider_report(session: &WorkbenchSession, provider: ProviderId) -> Value {
    let bridge = match provider {
        ProviderId::Process => Ok(None),
        ProviderId::ConfiguredBridge => common::configured_bridge().and_then(|config| {
            config.as_ref().map_or(Ok(()), BridgeConfig::validate)?;
            Ok(config)
        }),
    };
    let (status, failure) = match bridge {
        Err(e) => (ProviderStatus::Failed, Some(e)),
        Ok(None) if provider == ProviderId::ConfiguredBridge => {
            (ProviderStatus::NotConfigured, None)
        }
        Ok(bridge) => session
            .attempt_with(provider, bridge.as_ref())
            .map_or((ProviderStatus::Unprobed, None), |a| {
                (a.status(), a.error.clone())
            }),
    };
    let mut report = json!({"provider": provider, "status": status});
    if let Some(failure) = failure {
        report["failure"] = json!(ErrorEnvelope::from(failure));
    }
    report
}

/// DMA is a mode and not a local provider, so nothing here says whether it works.
fn dma_report(session: &WorkbenchSession) -> Value {
    let root = std::env::var("MAKINGREST_DMA_ROOT").ok();
    json!({
        "mode": session.mode == Mode::Dma,
        "root": root.filter(|root| !root.is_empty()),
        "status": ProviderStatus::Unprobed,
        "probe": "makingrest-wb dma probe",
    })
}

fn probe(provider: Option<ProviderId>) -> WbResult<ExitCode> {
    let session = common::require_session()?;
    let provider = provider.or(session.selected_provider()).unwrap_or_default();
    let checked = check_and_record(&session, provider)?;
    common::print_json(&checked_report(&session, provider, checked))?;
    Ok(ExitCode::SUCCESS)
}

fn configure(executable: PathBuf, args: Vec<String>) -> WbResult<ExitCode> {
    let session = common::require_session()?;
    // Left out, the limits take the defaults any settings without them get.
    let config: BridgeConfig =
        serde_json::from_value(json!({"executable": executable, "args": args})).map_err(|e| {
            TypedFailure::new(
                "BridgeConfigInvalid",
                format!("the bridge settings are not valid: {e}"),
                "give the full path to the bridge program",
            )
        })?;
    config.validate()?;
    let path = common::save_bridge(&config)?;
    let mut report = provider_report(&session, ProviderId::ConfiguredBridge);
    report["ok"] = json!(true);
    report["path"] = json!(path);
    report["executable"] = json!(config.executable);
    // Only the count: arguments may hold secrets.
    report["args"] = json!(config.args.len());
    report["selected"] = json!(session.selected_provider());
    report["next"] = json!("makingrest-wb backend select configured_bridge");
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

fn select(provider: ProviderId) -> WbResult<ExitCode> {
    let mut session = common::require_session()?;
    session.select_provider(provider)?;
    common::save_session(&mut session)?;
    let mut report = provider_report(&session, provider);
    report["ok"] = json!(true);
    report["selected"] = json!(session.selected_provider());
    report["next"] = json!("makingrest-wb backend start");
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

fn start() -> WbResult<ExitCode> {
    let session = common::require_session()?;
    let provider = session.selected_provider().unwrap_or_default();
    let checked = check_and_record(&session, provider)?;
    // Opening alone does not make a provider ready.
    if let Err(e) = checked.known {
        return Err(e.with_attempts(checked.attempts));
    }
    let ready = checked.status.is_available();
    let mut report = checked_report(&session, provider, checked);
    report["ready"] = json!(ready);
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

/// Checks the session's provider as `backend start` does, and fails unless it is validated.
/// A DMA session has its DMA root checked instead, and no local provider is opened.
pub(crate) fn require_ready() -> WbResult<()> {
    let session = common::require_session()?;
    if session.mode == Mode::Dma {
        let pid = dma_pid(&session)?;
        return check_dma(pid, session.binary.as_ref()).map_err(|e| {
            TypedFailure::new(
                "ProviderUnvalidated",
                format!("the DMA root is not validated: {}: {}", e.code, e.message),
                e.fix,
            )
        });
    }
    let provider = session.selected_provider().unwrap_or_default();
    let checked = check_and_record(&session, provider)?;
    if let Err(e) = checked.known {
        return Err(e.with_attempts(checked.attempts));
    }
    if !checked.status.is_available() {
        return Err(TypedFailure::new(
            "ProviderUnvalidated",
            "no read of the target has validated the memory provider",
            "run `makingrest-wb backend start` and fix what it reports",
        )
        .with_attempts(checked.attempts));
    }
    Ok(())
}

/// The saved pid of a DMA session. It belongs to the DMA target, which can be another machine,
/// so it is not looked up among the local processes.
pub(crate) fn dma_pid(session: &WorkbenchSession) -> WbResult<u32> {
    session.process.as_ref().map(|p| p.pid).ok_or_else(|| {
        TypedFailure::new(
            "SessionNoProcess",
            "the session has no target process",
            "pass --pid <pid> or run `makingrest-wb session attach --pid <pid>`",
        )
    })
}

/// Compares the known bytes with what the DMA root reads at their address.
fn check_dma(pid: u32, binary: Option<&BinaryInfo>) -> WbResult<()> {
    let root = common::open_root("dma", pid, None)?;
    let known = known_bytes(root.as_ref(), binary)?;
    if root.read_exact(known.address, known.bytes.len())? != known.bytes {
        return Err(TypedFailure::new(
            "KnownBytesMismatch",
            format!(
                "the bytes at 0x{:x} are not those of the session's executable",
                known.address
            ),
            "check that the DMA mount is of the machine and process of the session",
        ));
    }
    Ok(())
}

/// Checks the provider against the session's process and saves the last attempt. Fails when
/// the provider did; without known bytes the reason is in `known`.
fn check_and_record(session: &WorkbenchSession, provider: ProviderId) -> WbResult<Checked> {
    let pid = common::resolve_pid(None, true)?;
    let checked = check(provider, pid, session.binary.as_ref());
    let last = checked.attempts.last().cloned();
    if let Some(last) = &last {
        record(session, last.clone())?;
    }
    match last.and_then(|a| a.error) {
        Some(error) => Err(error.with_attempts(checked.attempts)),
        None => Ok(checked),
    }
}

fn checked_report(session: &WorkbenchSession, provider: ProviderId, checked: Checked) -> Value {
    let mut report = json!({
        "ok": true,
        "provider": provider,
        "status": checked.status,
        "selected": session.selected_provider(),
        "attempts": checked.attempts,
        "dma": dma_report(session),
    });
    match checked.known {
        Ok(known) => {
            report["known_bytes"] = json!({
                "address": format!("0x{:x}", known.address),
                "len": known.bytes.len(),
                "source": session.binary.as_ref().map(|b| &b.path),
            });
        }
        Err(e) => report["failure"] = json!(ErrorEnvelope::from(e)),
    }
    report
}

/// Saves the attempt unless the session moved to another target during the probe. Loads the
/// session again so a selection made meanwhile is kept.
fn record(probed: &WorkbenchSession, attempt: ProviderAttempt) -> WbResult<()> {
    let mut session = common::require_session()?;
    if session.process == probed.process && session.binary == probed.binary {
        let bridge = match attempt.provider {
            ProviderId::Process => None,
            // Settings that cannot be read are the failure being recorded.
            ProviderId::ConfiguredBridge => common::configured_bridge().ok().flatten(),
        };
        session.record_attempt(attempt, bridge.as_ref())?;
        common::save_session(&mut session)?;
    }
    Ok(())
}

struct Checked {
    status: ProviderStatus,
    attempts: Vec<ProviderAttempt>,
    /// The bytes compared, or why there were none.
    known: WbResult<KnownBytes>,
}

impl Checked {
    /// Nothing was compared, so the attempts alone give the status.
    fn without_bytes(attempts: Vec<ProviderAttempt>, reason: TypedFailure) -> Self {
        Self {
            status: attempts
                .last()
                .map_or(ProviderStatus::Unprobed, ProviderAttempt::status),
            attempts,
            known: Err(reason),
        }
    }
}

fn check(provider: ProviderId, pid: u32, binary: Option<&BinaryInfo>) -> Checked {
    let bridge = match provider {
        ProviderId::Process => Ok(None),
        ProviderId::ConfiguredBridge => common::configured_bridge(),
    };
    let bridge = match bridge {
        Ok(bridge) => bridge,
        Err(mut e) => {
            e.attempts.clear();
            let attempt = ProviderAttempt::new(provider, AttemptStage::Configure, Some(e.clone()));
            return Checked::without_bytes(vec![attempt], e);
        }
    };
    // Only the provider itself is asked where the executable is. Opening the process here to
    // find out would touch the target in a way the user did not choose.
    let (root, attempts) = open_staged(provider, pid, bridge.as_ref());
    let known = root.and_then(|root| known_bytes(root.as_ref(), binary));
    match known {
        Ok(known) => {
            let (status, attempts) = probe_local(provider, pid, bridge.as_ref(), Some(&known));
            Checked {
                status,
                attempts,
                known: Ok(known),
            }
        }
        Err(e) => Checked::without_bytes(attempts, e),
    }
}

/// The session executable's PE header, read from its file, at the address it is loaded at.
fn known_bytes(root: &dyn MemoryAccess, binary: Option<&BinaryInfo>) -> WbResult<KnownBytes> {
    let binary = binary.ok_or_else(|| {
        unknown(
            "the session has no executable to compare with",
            "run `makingrest-wb session init --pid <pid>`, then probe again",
        )
    })?;
    let source = local_copy(Path::new(&binary.path))?;
    let file = std::fs::read(&source.file).map_err(|e| {
        unknown(
            format!("could not read {}: {e}", binary.path),
            "check that the executable exists and is readable",
        )
    })?;
    let current = BinaryId::of_bytes(&file).0;
    if !current.eq_ignore_ascii_case(&binary.sha256) {
        return Err(TypedFailure::binary_changed(&binary.sha256, &current));
    }
    let (offset, bytes) = pe_header(&file).ok_or_else(|| {
        unknown(
            format!("{} is not a PE executable", binary.path),
            "run `makingrest-wb session init --pid <pid>` for the game's process",
        )
    })?;
    let name = Path::new(&binary.path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let module = find_module(&root.modules()?, &name)?;
    let address = module.base.checked_add(offset).ok_or_else(|| {
        unknown(
            format!("the module {name} has a bad address"),
            "check the provider's module list",
        )
    })?;
    Ok(KnownBytes { address, bytes })
}

/// The PE header and its offset, which is the same in the file and in memory.
fn pe_header(file: &[u8]) -> Option<(u64, Vec<u8>)> {
    if !file.starts_with(b"MZ") {
        return None;
    }
    let offset = u32::from_le_bytes(file.get(60..64)?.try_into().ok()?);
    let header = file.get(offset as usize..)?.get(..PE_HEADER_LEN)?;
    header
        .starts_with(b"PE\0\0")
        .then(|| (u64::from(offset), header.to_vec()))
}

fn unknown(message: impl Into<String>, fix: &str) -> TypedFailure {
    TypedFailure::new("KnownBytesUnavailable", message, fix)
}
