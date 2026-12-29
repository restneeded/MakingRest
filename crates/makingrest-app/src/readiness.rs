//! "Ready to use" checks for Settings. Each probe is independent and returns the same
//! item shape, so one missing tool never hides the state of the rest.

use crate::backend;
use makingrest_core::paths;
use makingrest_payload::{EntryKind, Payload, PayloadError, Resolved};
use makingrest_wbcore::provider::{AttemptStage, BridgeConfig, ProviderId, ProviderStatus};
use makingrest_wbcore::{TypedFailure, WorkbenchSession};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessState {
    Ready,
    Missing,
    Stale,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessItem {
    pub id: String,
    pub title: String,
    pub state: ReadinessState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Optional checks (the DMA card, the paired agent, and the memory provider) are
    /// reported but do not hold back the overall "everything is installed" result.
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessReport {
    pub ready: bool,
    pub summary: String,
    pub checked_at_ms: u64,
    pub items: Vec<ReadinessItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProbeOutcome {
    state: ReadinessState,
    version: Option<String>,
    detail: String,
    fix: Option<String>,
    action: Option<String>,
}

impl ProbeOutcome {
    fn ready(detail: impl Into<String>, version: Option<String>) -> Self {
        Self {
            state: ReadinessState::Ready,
            version,
            detail: detail.into(),
            fix: None,
            action: None,
        }
    }

    fn missing(detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            state: ReadinessState::Missing,
            version: None,
            detail: detail.into(),
            fix: Some(fix.into()),
            action: Some("recheck".into()),
        }
    }

    fn stale(detail: impl Into<String>, fix: impl Into<String>, version: Option<String>) -> Self {
        Self {
            state: ReadinessState::Stale,
            version,
            detail: detail.into(),
            fix: Some(fix.into()),
            action: Some("recheck".into()),
        }
    }

    fn unavailable(detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            state: ReadinessState::Unavailable,
            version: None,
            detail: detail.into(),
            fix: Some(fix.into()),
            action: Some("recheck".into()),
        }
    }

    fn with_action(mut self, action: &str) -> Self {
        self.action = Some(action.into());
        self
    }
}

trait ProbeRunner: Sync {
    fn cli(&self) -> ProbeOutcome;
    fn payload(&self) -> ProbeOutcome;
    fn workbench(&self) -> ProbeOutcome;
    fn analysis(&self) -> ProbeOutcome;
    fn dma(&self) -> ProbeOutcome;
    fn target(&self) -> ProbeOutcome;
    fn agent(&self) -> ProbeOutcome;
    fn menu_templates(&self) -> ProbeOutcome;
    fn memory_provider(&self) -> ProbeOutcome;
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn compose(runner: &dyn ProbeRunner) -> ReadinessReport {
    // The hardware and helper probes are independent subprocess/network calls. Run them
    // together, while retaining the stable display order below.
    let (cli, payload, workbench, analysis, dma, target, agent, menu_templates, memory_provider) =
        std::thread::scope(|scope| {
            let cli = scope.spawn(|| runner.cli());
            let payload = scope.spawn(|| runner.payload());
            let workbench = scope.spawn(|| runner.workbench());
            let analysis = scope.spawn(|| runner.analysis());
            let dma = scope.spawn(|| runner.dma());
            let target = scope.spawn(|| runner.target());
            let agent = scope.spawn(|| runner.agent());
            let menu_templates = scope.spawn(|| runner.menu_templates());
            let memory_provider = scope.spawn(|| runner.memory_provider());
            (
                cli.join().unwrap(),
                payload.join().unwrap(),
                workbench.join().unwrap(),
                analysis.join().unwrap(),
                dma.join().unwrap(),
                target.join().unwrap(),
                agent.join().unwrap(),
                menu_templates.join().unwrap(),
                memory_provider.join().unwrap(),
            )
        });
    let checks: [(&str, &str, bool, ProbeOutcome); 9] = [
        ("cli", "MakingRest CLI", true, cli),
        ("payload", "Bundled tools", true, payload),
        ("workbench", "Workbench helper", true, workbench),
        ("analysis", "Binary analysis", true, analysis),
        ("dma_card", "DMA card", false, dma),
        ("target", "Screen, capture and admin probes", true, target),
        ("agent", "DMA helper pairing", false, agent),
        ("menu_templates", "Menu templates", true, menu_templates),
        (
            "memory_provider",
            "Live memory provider",
            false,
            memory_provider,
        ),
    ];
    let items: Vec<ReadinessItem> = checks
        .into_iter()
        .map(|(id, title, required, outcome)| ReadinessItem {
            id: id.into(),
            title: title.into(),
            state: outcome.state,
            version: outcome.version,
            detail: outcome.detail,
            fix: if outcome.state == ReadinessState::Ready {
                None
            } else {
                Some(outcome.fix.unwrap_or_else(|| "Check again.".into()))
            },
            action: if outcome.state == ReadinessState::Ready {
                None
            } else {
                Some(outcome.action.unwrap_or_else(|| "recheck".into()))
            },
            required,
        })
        .collect();
    let ready_count = items
        .iter()
        .filter(|item| item.state == ReadinessState::Ready)
        .count();
    let blocking: Vec<&ReadinessItem> = items
        .iter()
        .filter(|item| item.required && item.state != ReadinessState::Ready)
        .collect();
    let ready = blocking.is_empty();
    let summary = if ready {
        format!("{ready_count} of {} checks ready", items.len())
    } else {
        format!(
            "{} check{} {} attention \u{00b7} {ready_count} of {} ready",
            blocking.len(),
            if blocking.len() == 1 { "" } else { "s" },
            if blocking.len() == 1 { "needs" } else { "need" },
            items.len()
        )
    };
    ReadinessReport {
        ready,
        summary,
        checked_at_ms: now_ms(),
        items,
    }
}

/// Runs every probe against the live install and state folder.
pub fn report(state_dir: &Path) -> ReadinessReport {
    compose(&SystemProbes {
        state_dir: state_dir.to_path_buf(),
        payload: OnceLock::new(),
    })
}

/// Runs one short workbench helper command and returns the JSON it prints. A command that
/// fails with a report of its own still returns that report.
pub fn run_helper(state_dir: &Path, args: &[&str]) -> Result<Value, String> {
    SystemProbes {
        state_dir: state_dir.to_path_buf(),
        payload: OnceLock::new(),
    }
    .run_helper(args)
}

/// How long one helper command may take before its check gives up on it.
const HELPER_TIMEOUT: Duration = Duration::from_secs(10);

/// Runs a command to its end, or ends it after `limit`. Both pipes are read while it runs:
/// a command that prints more than a pipe holds stops until somebody reads it.
fn output_within(mut command: Command, limit: Duration) -> Result<Output, String> {
    let deadline = Instant::now() + limit;
    let late = || format!("did not answer within {} seconds", limit.as_secs_f32());
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start: {e}"))?;
    let stdout = read_in_background(child.stdout.take());
    let stderr = read_in_background(child.stderr.take());
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            waited => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match waited {
                    Err(e) => format!("could not be waited for: {e}"),
                    Ok(_) => late(),
                });
            }
        }
    };
    // A process the command left behind can hold its pipes open, so this is limited too.
    // One second at least, for a command that ended just in time.
    let rest = |pipe: mpsc::Receiver<std::io::Result<Vec<u8>>>| {
        let left = deadline.saturating_duration_since(Instant::now());
        pipe.recv_timeout(left.max(Duration::from_secs(1)))
            .map_err(|_| late())?
            .map_err(|e| format!("gave output that could not be read: {e}"))
    };
    Ok(Output {
        status,
        stdout: rest(stdout)?,
        stderr: rest(stderr)?,
    })
}

fn read_in_background(
    pipe: Option<impl Read + Send + 'static>,
) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = pipe.map_or(Ok(0), |mut pipe| pipe.read_to_end(&mut bytes));
        let _ = send.send(read.map(|_| bytes));
    });
    receive
}

/// Names a zword MCP executable to use instead of the payload's. The analysis tools in
/// `makingrest-re`, which the app does not link, read the same variable.
const ZWORD_MCP_ENV: &str = "MAKINGREST_ZWORD_MCP";

/// How the analysis check describes zword: the override when it names an existing file,
/// otherwise the payload's copy.
fn zword_label(
    named: Option<PathBuf>,
    bundled: Result<Resolved, PayloadError>,
) -> Result<String, PayloadError> {
    if let Some(path) = named.filter(|path| path.is_file()) {
        return Ok(format!("zword from {}", path.display()));
    }
    bundled.map(|resolved| format!("{} {}", resolved.id, resolved.version))
}

/// The session saved most recently by any run, executor runs included, because it is the
/// executor that checks a provider.
fn latest_session(state_dir: &Path) -> Result<Option<WorkbenchSession>, TypedFailure> {
    let newest = std::fs::read_dir(paths::runs_dir(state_dir))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|run| run.path().join("workbench").join("session.json"))
        .filter_map(|path| Some((path.metadata().ok()?.modified().ok()?, path)))
        .max();
    newest.map_or(Ok(None), |(_, path)| WorkbenchSession::load(&path))
}

/// What the settings and the last saved attempt say about one provider.
struct ProviderReport {
    status: ProviderStatus,
    detail: String,
    fix: Option<String>,
}

/// Follows the same rules as `makingrest-wb backend status`: only a read of known bytes
/// validates a provider, and being configured or installed leaves it unprobed.
fn provider_report(
    session: Option<&WorkbenchSession>,
    bridge: &Result<Option<BridgeConfig>, TypedFailure>,
    provider: ProviderId,
) -> ProviderReport {
    let (name, settings) = match provider {
        ProviderId::Process => ("process access", Ok(None)),
        ProviderId::ConfiguredBridge => (
            "memory bridge",
            bridge.clone().and_then(|config| {
                config.as_ref().map_or(Ok(()), BridgeConfig::validate)?;
                Ok(config)
            }),
        ),
    };
    let (status, stage, failure) = match settings {
        Err(e) => (ProviderStatus::Failed, AttemptStage::Configure, Some(e)),
        Ok(None) if provider == ProviderId::ConfiguredBridge => {
            (ProviderStatus::NotConfigured, AttemptStage::Configure, None)
        }
        Ok(config) => session
            .and_then(|s| s.attempt_with(provider, config.as_ref()))
            .map_or(
                (ProviderStatus::Unprobed, AttemptStage::Configure, None),
                |a| (a.status(), a.stage, a.error.clone()),
            ),
    };
    let target = session
        .and_then(|s| s.process.as_ref())
        .map(|p| p.name.as_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("the game");
    let step = match stage {
        AttemptStage::Configure => "reading its settings",
        AttemptStage::Open => "opening",
        AttemptStage::Handshake => "the handshake",
        AttemptStage::Read => "reading memory",
    };
    let mut detail = match status {
        ProviderStatus::Validated => {
            format!("{name} validated: the last check read known bytes from {target}")
        }
        ProviderStatus::Unprobed if stage != AttemptStage::Configure => {
            format!("{name} unprobed: it opened, but no known bytes were read")
        }
        ProviderStatus::Unprobed if provider == ProviderId::ConfiguredBridge => {
            format!("{name} configured, but unprobed")
        }
        ProviderStatus::Unprobed => format!("{name} unprobed"),
        ProviderStatus::Failed => format!("{name} failed at {step}"),
        ProviderStatus::Unsupported => format!("{name} unsupported at {step}"),
        ProviderStatus::NotConfigured => format!("{name} not configured"),
    };
    if let Some(e) = &failure {
        detail.push_str(&format!(": {} ({})", e.message, e.code));
    }
    ProviderReport {
        status,
        detail,
        fix: failure.map(|e| e.fix),
    }
}

/// The state of the selected provider, with the other one named after it.
fn provider_outcome(
    session: Option<&WorkbenchSession>,
    bridge: &Result<Option<BridgeConfig>, TypedFailure>,
) -> ProbeOutcome {
    let selected = session
        .and_then(WorkbenchSession::selected_provider)
        .unwrap_or_default();
    let other = match selected {
        ProviderId::Process => ProviderId::ConfiguredBridge,
        ProviderId::ConfiguredBridge => ProviderId::Process,
    };
    let report = provider_report(session, bridge, selected);
    let other = provider_report(session, bridge, other);
    let mut detail = format!("{} \u{00b7} {}", report.detail, other.detail);
    if let Some(fix) = other.fix {
        detail.push_str(&format!(". Fix: {fix}"));
    }
    if report.status.is_available() {
        return ProbeOutcome::ready(detail, None);
    }
    if report.status == ProviderStatus::NotConfigured {
        return ProbeOutcome::missing(
            detail,
            "set [workbench.bridge] in config.toml, or let the run use process access",
        );
    }
    let fix = report.fix.unwrap_or_else(|| {
        "start a run while the game is open; its executor checks the provider with `makingrest-wb backend start`".into()
    });
    ProbeOutcome::unavailable(detail, fix)
}

struct SystemProbes {
    state_dir: PathBuf,
    /// One parsed manifest and one existence check per tool for the whole report.
    payload: OnceLock<Result<Payload, PayloadError>>,
}

impl SystemProbes {
    fn payload(&self) -> Result<&Payload, &PayloadError> {
        self.payload.get_or_init(Payload::discover).as_ref()
    }

    /// Resolves only the paths declared by the manifest. Full file/tree hashing is
    /// deliberately left to the payload's explicit verify command.
    fn resolve(&self, id: &str) -> Result<Resolved, PayloadError> {
        let payload = self.payload().map_err(Clone::clone)?;
        let entry = payload.entry(id)?;
        let path = payload.entry_path(id, &entry)?;
        let root = if entry.kind == EntryKind::Tree {
            payload.entry_root(&entry)
        } else {
            path.parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| path.clone())
        };
        Ok(Resolved {
            id: id.to_string(),
            version: entry.version.clone(),
            protocol: entry.protocol,
            path,
            root,
            run: entry.run.clone(),
            runtime: entry.runtime.clone(),
        })
    }

    fn helper(&self) -> Option<(PathBuf, String)> {
        if let Ok(resolved) = self.resolve("makingrest-wb") {
            return Some((resolved.path, resolved.version));
        }
        let name = format!("makingrest-wb{}", std::env::consts::EXE_SUFFIX);
        let mut candidates = Vec::new();
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            candidates.push(dir.join(&name));
            candidates.push(dir.join("bin").join(&name));
        }
        if let Some(cli) = backend::find_cli()
            && let Some(dir) = cli.parent()
        {
            candidates.push(dir.join(&name));
        }
        candidates
            .into_iter()
            .find(|candidate| candidate.is_file())
            .map(|path| (path, env!("CARGO_PKG_VERSION").to_string()))
    }

    fn run_helper(&self, args: &[&str]) -> Result<Value, String> {
        let (helper, _) = self.helper().ok_or_else(|| {
            "makingrest-wb was not found in the payload or beside the CLI".to_string()
        })?;
        let mut command = backend::cli_command(&helper);
        command.args(args).env(paths::HOME_ENV, &self.state_dir);
        let output = output_within(command, HELPER_TIMEOUT)
            .map_err(|e| format!("{} {e}", helper.display()))?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if stdout.trim_start().starts_with('{') {
            return serde_json::from_str(&stdout)
                .map_err(|e| format!("could not read helper output: {e}"));
        }
        if output.status.success() {
            return serde_json::from_str(&stdout)
                .map_err(|e| format!("could not read helper output: {e}"));
        }
        let message = if stderr.trim().is_empty() {
            stdout
        } else {
            stderr
        };
        Err(message.trim().to_string())
    }

    fn helper_failure(&self, what: &str, error: &str) -> ProbeOutcome {
        ProbeOutcome::missing(
            format!("{what} could not run: {error}"),
            "reinstall MakingRest so the payload and makingrest-wb are present",
        )
    }
}

impl ProbeRunner for SystemProbes {
    fn cli(&self) -> ProbeOutcome {
        match backend::find_cli() {
            Some(path) => ProbeOutcome::ready(
                path.display().to_string(),
                Some(env!("CARGO_PKG_VERSION").into()),
            ),
            None => ProbeOutcome::missing(
                "the makingrest command line program was not found",
                "install MakingRest, or set MAKINGREST_CLI to the makingrest executable",
            ),
        }
    }

    fn payload(&self) -> ProbeOutcome {
        let payload = match self.payload() {
            Ok(payload) => payload,
            Err(e) => {
                let fix = e.fix();
                let outcome = if e.code().contains("Schema") {
                    ProbeOutcome::stale(e.to_string(), fix, None)
                } else {
                    ProbeOutcome::missing(e.to_string(), fix)
                };
                return outcome.with_action("recheck");
            }
        };
        let version = payload.manifest().payload_version.clone();
        let mut failures = Vec::new();
        for (id, entry) in &payload.manifest().entries {
            if let Err(e) = payload.entry_path(id, entry) {
                failures.push((id.clone(), e.to_string(), e.fix().to_string()));
            }
        }
        let total = payload.manifest().entries.len();
        if failures.is_empty() {
            return ProbeOutcome::ready(format!("{total} bundled tools present"), Some(version));
        }
        let detail = format!(
            "{} of {total} bundled tools are missing: {}",
            failures.len(),
            failures
                .iter()
                .take(3)
                .map(|(id, error, _)| format!("{id}: {error}"))
                .collect::<Vec<_>>()
                .join("; ")
        );
        ProbeOutcome::missing(detail, failures[0].2.clone())
    }

    fn workbench(&self) -> ProbeOutcome {
        match self.helper() {
            Some((path, version)) => ProbeOutcome::ready(path.display().to_string(), Some(version)),
            None => ProbeOutcome::missing(
                "makingrest-wb was not found in the payload or beside the CLI",
                "reinstall MakingRest so payload\\bin\\makingrest-wb.exe is present",
            ),
        }
    }

    fn analysis(&self) -> ProbeOutcome {
        if let Err(e) = self.payload() {
            return ProbeOutcome::missing(e.to_string(), e.fix());
        }
        let named = std::env::var_os(ZWORD_MCP_ENV).map(PathBuf::from);
        let zword = match zword_label(named, self.resolve("zword")) {
            Ok(label) => label,
            Err(e) => {
                return ProbeOutcome::missing(
                    format!("zword is not available: {e}"),
                    "reinstall MakingRest so the payload includes zword",
                );
            }
        };
        // The PE and crash readers are built in. Any other bundled tool that is missing is
        // named by the payload check.
        let mut parts = vec!["local PE and crash tools ready".to_string(), zword];
        parts.extend(["dnspyex", "detect-it-easy"].iter().filter_map(|id| {
            self.resolve(id)
                .ok()
                .map(|resolved| format!("{} {}", resolved.id, resolved.version))
        }));
        ProbeOutcome::ready(parts.join(" \u{00b7} "), None)
    }

    fn dma(&self) -> ProbeOutcome {
        let value = match self.run_helper(&["dma", "probe", "--json"]) {
            Ok(value) => value,
            Err(e) => return self.helper_failure("DMA card probe", &e),
        };
        if value["state"].as_str() == Some("ok") {
            let card = &value["card"];
            let label = card["model"]
                .as_str()
                .or_else(|| card["id"].as_str())
                .unwrap_or("DMA card");
            return ProbeOutcome::ready(format!("DMA card detected: {label}"), None);
        }
        let failure = &value["failure"];
        let detail = failure["message"]
            .as_str()
            .unwrap_or("no DMA card was detected");
        let fix = failure["fix"]
            .as_str()
            .unwrap_or("connect the DMA card and its FPGA, then check again");
        ProbeOutcome::unavailable(detail, fix)
    }

    fn target(&self) -> ProbeOutcome {
        let value = match self.run_helper(&["target", "probe", "--json"]) {
            Ok(value) => value,
            Err(e) => return self.helper_failure("target probe", &e),
        };
        let state = |key: &str| {
            value[key]["state"]
                .as_str()
                .unwrap_or("unavailable")
                .to_string()
        };
        let capture_state = state("capture");
        let admin_state = state("admin");
        if capture_state == "ok" && admin_state == "ok" {
            let devices = value["capture"]["value"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0);
            let elevated = value["admin"]["value"]["elevated"]
                .as_bool()
                .unwrap_or(false);
            return ProbeOutcome::ready(
                format!(
                    "{devices} capture device{} \u{00b7} {} \u{00b7} OCR ready",
                    if devices == 1 { "" } else { "s" },
                    if elevated {
                        "elevated"
                    } else {
                        "standard user"
                    }
                ),
                None,
            );
        }
        let failing = if capture_state != "ok" {
            &value["capture"]["failure"]
        } else {
            &value["admin"]["failure"]
        };
        let detail = failing["message"]
            .as_str()
            .unwrap_or("screen capture or admin probes are unavailable");
        let fix = failing["fix"]
            .as_str()
            .unwrap_or("run the app in an interactive desktop session and check again");
        ProbeOutcome::unavailable(detail, fix)
    }

    fn agent(&self) -> ProbeOutcome {
        let value = match self.run_helper(&["agent", "status", "--json"]) {
            Ok(value) => value,
            Err(e) => return self.helper_failure("DMA helper status", &e),
        };
        let paired = value["paired"].as_bool().unwrap_or(false);
        let reachable = value["reachable"].as_bool().unwrap_or(false);
        if paired && reachable {
            let status = &value["status"];
            let version = status["agent_version"]
                .as_str()
                .or_else(|| value["agent_version"].as_str())
                .map(str::to_string);
            let endpoint = value["endpoint"].as_str().unwrap_or("?");
            let device = value["device_id"].as_str().unwrap_or("?");
            return ProbeOutcome::ready(
                format!("DMA helper {endpoint} reachable \u{00b7} device {device}"),
                version,
            );
        }
        let failure = &value["failure"];
        let detail = failure["message"].as_str().unwrap_or(if paired {
            "the paired DMA helper is unreachable"
        } else {
            "no DMA helper is paired yet"
        });
        let fix = failure["fix"]
            .as_str()
            .unwrap_or("copy the helper to the game PC, run it, then pair in the DMA helper card");
        let mut outcome = if failure["code"].as_str() == Some("AgentStale") {
            ProbeOutcome::stale(detail, fix, None)
        } else {
            ProbeOutcome::unavailable(detail, fix)
        };
        if !paired {
            outcome = outcome.with_action("pair");
        }
        outcome
    }

    fn menu_templates(&self) -> ProbeOutcome {
        match makingrest_wbcore::menu::list_templates(&self.state_dir) {
            Ok(list) => {
                let count = list.templates.len();
                let mut detail = format!(
                    "{count} saved menu template{} \u{00b7} folder writable",
                    if count == 1 { "" } else { "s" }
                );
                // The other menus still work, so a broken file is named, not a failed check.
                for broken in &list.broken {
                    detail.push_str(&format!(" \u{00b7} could not read {}", broken.path));
                }
                ProbeOutcome::ready(detail, None)
            }
            Err(e) => ProbeOutcome::missing(format!("menu template store: {}", e.message), e.fix),
        }
    }

    /// Reads saved state and settings only. It opens no process and starts no bridge.
    fn memory_provider(&self) -> ProbeOutcome {
        let bridge = backend::load_config(&self.state_dir)
            .map(|config| config.workbench.bridge)
            .map_err(|e| TypedFailure::new("ConfigInvalid", e, "correct config.toml"));
        match latest_session(&self.state_dir) {
            Ok(session) => provider_outcome(session.as_ref(), &bridge),
            Err(e) => ProbeOutcome::unavailable(e.message, e.fix),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use makingrest_wbcore::{Mode, ProcessInfo, ProviderAttempt};

    struct FakeProbes {
        overrides: std::collections::HashMap<&'static str, ProbeOutcome>,
    }

    impl FakeProbes {
        fn all_ready() -> Self {
            Self {
                overrides: std::collections::HashMap::new(),
            }
        }

        fn with(mut self, id: &'static str, outcome: ProbeOutcome) -> Self {
            self.overrides.insert(id, outcome);
            self
        }

        fn get(&self, id: &'static str) -> ProbeOutcome {
            self.overrides
                .get(id)
                .cloned()
                .unwrap_or_else(|| ProbeOutcome::ready("working", Some("1.1.0".into())))
        }
    }

    impl ProbeRunner for FakeProbes {
        fn cli(&self) -> ProbeOutcome {
            self.get("cli")
        }
        fn payload(&self) -> ProbeOutcome {
            self.get("payload")
        }
        fn workbench(&self) -> ProbeOutcome {
            self.get("workbench")
        }
        fn analysis(&self) -> ProbeOutcome {
            self.get("analysis")
        }
        fn dma(&self) -> ProbeOutcome {
            self.get("dma_card")
        }
        fn target(&self) -> ProbeOutcome {
            self.get("target")
        }
        fn agent(&self) -> ProbeOutcome {
            self.get("agent")
        }
        fn menu_templates(&self) -> ProbeOutcome {
            self.get("menu_templates")
        }
        fn memory_provider(&self) -> ProbeOutcome {
            self.get("memory_provider")
        }
    }

    const CHILD_ENV: &str = "MAKINGREST_TEST_HELPER_CHILD";
    const FLOOD: usize = 1024 * 1024;

    /// Not a test by itself: the process the two tests below start.
    #[test]
    fn helper_child() {
        use std::io::Write;
        match std::env::var(CHILD_ENV).as_deref() {
            Ok("flood") => {
                // One pipe after the other, so reading only one of them is not enough.
                std::io::stderr().write_all(&vec![b'e'; FLOOD]).unwrap();
                std::io::stdout().write_all(&vec![b'o'; FLOOD]).unwrap();
            }
            Ok("hang") => std::thread::sleep(Duration::from_secs(60)),
            _ => {}
        }
    }

    fn child(what: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "readiness::tests::helper_child", "--nocapture"])
            .env(CHILD_ENV, what);
        command
    }

    #[test]
    fn a_helper_that_prints_more_than_a_pipe_holds_is_read_to_its_end() {
        let output = output_within(child("flood"), Duration::from_secs(30)).unwrap();
        assert!(output.status.success());
        let count = |bytes: &[u8], byte| bytes.iter().filter(|b| **b == byte).count();
        assert!(count(&output.stdout, b'o') >= FLOOD);
        assert!(count(&output.stderr, b'e') >= FLOOD);
    }

    #[test]
    fn a_helper_that_hangs_is_ended_at_the_limit() {
        let started = Instant::now();
        let error = output_within(child("hang"), Duration::from_millis(500)).unwrap_err();
        assert!(
            error.contains("did not answer within 0.5 seconds"),
            "{error}"
        );
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn readiness_reports_ready_when_every_probe_succeeds() {
        let report = compose(&FakeProbes::all_ready());
        assert!(report.ready, "{}", report.summary);
        assert_eq!(report.items.len(), 9);
        assert!(
            report
                .items
                .iter()
                .all(|i| i.state == ReadinessState::Ready)
        );
        assert!(report.items.iter().all(|i| i.fix.is_none()));
        assert!(report.summary.contains("9 of 9"), "{}", report.summary);
        let ids: Vec<&str> = report.items.iter().map(|i| i.id.as_str()).collect();
        for expected in [
            "cli",
            "payload",
            "workbench",
            "analysis",
            "dma_card",
            "target",
            "agent",
            "menu_templates",
            "memory_provider",
        ] {
            assert!(ids.contains(&expected), "missing {expected} in {ids:?}");
        }
        assert!(!ids.contains(&"rea"), "old REA check is gone: {ids:?}");
        let analysis = report.items.iter().find(|i| i.id == "analysis").unwrap();
        assert_eq!(analysis.title, "Binary analysis");
        assert!(analysis.required);
        assert!(
            !report.items.iter().any(|i| i.title.contains("REA")),
            "no REA wording remains"
        );
    }

    /// A payload whose manifest lists `ids`, each with its file in place.
    fn probes_with_payload(dir: &Path, ids: &[&str]) -> SystemProbes {
        let payload_dir = dir.join("payload");
        std::fs::create_dir_all(&payload_dir).unwrap();
        let mut entries = serde_json::Map::new();
        for id in ids {
            let file = format!("{id}.exe");
            std::fs::write(payload_dir.join(&file), "").unwrap();
            entries.insert(
                id.to_string(),
                serde_json::json!({
                    "version": "1.2.3",
                    "kind": "file",
                    "path": file,
                    "bytes": 0,
                    "sha256": "",
                    "source": "bundle",
                }),
            );
        }
        std::fs::write(
            payload_dir.join("manifest.json"),
            serde_json::json!({
                "schema": 1,
                "payload_version": "1.0.0",
                "target": "test",
                "generated_at": "",
                "entries": entries,
            })
            .to_string(),
        )
        .unwrap();
        let probes = SystemProbes {
            state_dir: dir.to_path_buf(),
            payload: OnceLock::new(),
        };
        probes.payload.set(Payload::open(dir)).unwrap();
        probes
    }

    #[test]
    fn analysis_needs_zword_from_the_payload_or_the_override() {
        let dir = tempfile::tempdir().unwrap();
        let without = probes_with_payload(&dir.path().join("without"), &["dnspyex"]);
        let with = probes_with_payload(
            &dir.path().join("with"),
            &["zword", "dnspyex", "detect-it-easy"],
        );

        assert_eq!(
            zword_label(None, with.resolve("zword")).unwrap(),
            "zword 1.2.3"
        );
        assert!(zword_label(None, without.resolve("zword")).is_err());
        let named = dir.path().join("zword-mcp.exe");
        assert!(zword_label(Some(named.clone()), without.resolve("zword")).is_err());
        std::fs::write(&named, "").unwrap();
        let label = zword_label(Some(named.clone()), without.resolve("zword")).unwrap();
        assert!(label.contains(&named.display().to_string()), "{label}");

        // A developer's override would answer for the payload here.
        if std::env::var_os(ZWORD_MCP_ENV).is_none() {
            let missing = without.analysis();
            assert_eq!(missing.state, ReadinessState::Missing);
            assert!(missing.detail.contains("zword"), "{}", missing.detail);
            assert!(missing.fix.unwrap().contains("zword"));

            let ready = with.analysis();
            assert_eq!(ready.state, ReadinessState::Ready);
            for tool in ["zword 1.2.3", "dnspyex 1.2.3", "detect-it-easy 1.2.3"] {
                assert!(ready.detail.contains(tool), "{tool}: {}", ready.detail);
            }
        }
    }

    #[test]
    fn analysis_missing_reports_a_fix_without_an_install_action() {
        let report = compose(&FakeProbes::all_ready().with(
            "analysis",
            ProbeOutcome::missing(
                "the bundled tools were not found",
                "run `makingrest-wb payload verify-all`, or reinstall MakingRest",
            ),
        ));
        let item = report.items.iter().find(|i| i.id == "analysis").unwrap();
        assert_eq!(item.state, ReadinessState::Missing);
        assert_eq!(item.action.as_deref(), Some("recheck"));
        assert!(item.fix.as_deref().unwrap().contains("payload verify"));
        assert!(!report.ready);
    }

    #[test]
    fn readiness_lists_each_check_and_marks_missing_with_a_fix() {
        let report = compose(&FakeProbes::all_ready().with(
            "workbench",
            ProbeOutcome::missing(
                "makingrest-wb was not found",
                "reinstall MakingRest so the payload is complete",
            ),
        ));
        assert!(!report.ready);
        assert!(
            report.summary.contains("1 check needs attention"),
            "{}",
            report.summary
        );
        let workbench = report
            .items
            .iter()
            .find(|item| item.id == "workbench")
            .unwrap();
        assert_eq!(workbench.state, ReadinessState::Missing);
        assert_eq!(
            workbench.fix.as_deref(),
            Some("reinstall MakingRest so the payload is complete")
        );
        assert_eq!(workbench.action.as_deref(), Some("recheck"));
        let others: Vec<&ReadinessItem> = report
            .items
            .iter()
            .filter(|item| item.id != "workbench")
            .collect();
        assert_eq!(others.len(), 8);
        assert!(
            others
                .iter()
                .all(|item| item.state == ReadinessState::Ready)
        );
    }

    #[test]
    fn optional_hardware_checks_do_not_hold_back_the_overall_result() {
        let report = compose(
            &FakeProbes::all_ready()
                .with(
                    "dma_card",
                    ProbeOutcome::unavailable(
                        "no DMA card was detected",
                        "connect the DMA card and check again",
                    ),
                )
                .with(
                    "agent",
                    ProbeOutcome::unavailable(
                        "no DMA helper is paired yet",
                        "pair in the DMA helper card",
                    )
                    .with_action("pair"),
                ),
        );
        assert!(report.ready, "{}", report.summary);
        let card = report.items.iter().find(|i| i.id == "dma_card").unwrap();
        assert_eq!(card.state, ReadinessState::Unavailable);
        assert!(!card.required);
        assert_eq!(
            card.fix.as_deref(),
            Some("connect the DMA card and check again")
        );
        let agent = report.items.iter().find(|i| i.id == "agent").unwrap();
        assert_eq!(agent.action.as_deref(), Some("pair"));
    }

    const BRIDGE: ProviderId = ProviderId::ConfiguredBridge;
    type BridgeSetting = Result<Option<BridgeConfig>, TypedFailure>;

    fn bridge_at(executable: &Path) -> BridgeSetting {
        let config = serde_json::json!({ "executable": executable });
        Ok(Some(serde_json::from_value(config).unwrap()))
    }

    fn some_bridge() -> BridgeSetting {
        bridge_at(&std::env::temp_dir().join("bridge.exe"))
    }

    /// A session on game.exe with `selected` chosen and `attempt` as its last attempt, made
    /// with `some_bridge` when it is one of the bridge.
    fn session(selected: ProviderId, attempt: Option<ProviderAttempt>) -> WorkbenchSession {
        let mut session = WorkbenchSession::new(Mode::External);
        session.set_process(ProcessInfo {
            pid: 42,
            name: "game.exe".into(),
            start_time: Some(100),
            arch: None,
        });
        session.select_provider(selected).unwrap();
        if let Some(attempt) = attempt {
            let bridge = some_bridge()
                .unwrap()
                .filter(|_| attempt.provider == BRIDGE);
            session.record_attempt(attempt, bridge.as_ref()).unwrap();
        }
        session
    }

    fn passed(provider: ProviderId, stage: AttemptStage) -> Option<ProviderAttempt> {
        Some(ProviderAttempt::new(provider, stage, None))
    }

    fn failed(provider: ProviderId, stage: AttemptStage, code: &str) -> Option<ProviderAttempt> {
        let error = TypedFailure::new(code, "it was refused", "do the repair");
        Some(ProviderAttempt::new(provider, stage, Some(error)))
    }

    #[test]
    fn a_provider_nothing_has_checked_is_unprobed() {
        let none = provider_outcome(None, &Ok(None));
        assert_eq!(none.state, ReadinessState::Unavailable);
        assert_eq!(
            none.detail,
            "process access unprobed \u{00b7} memory bridge not configured"
        );
        assert!(none.fix.unwrap().contains("backend start"));

        let configured = provider_outcome(None, &some_bridge());
        assert_eq!(configured.state, ReadinessState::Unavailable);
        assert!(
            configured
                .detail
                .contains("bridge configured, but unprobed"),
            "{}",
            configured.detail
        );
    }

    #[test]
    fn an_installed_bridge_is_not_ready_until_it_reads_known_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("bridge.exe");
        std::fs::write(&program, "installed").unwrap();
        let bridge = bridge_at(&program);

        for attempt in [
            None,
            passed(BRIDGE, AttemptStage::Open),
            passed(BRIDGE, AttemptStage::Handshake),
            // Another provider's success says nothing about the bridge.
            passed(ProviderId::Process, AttemptStage::Read),
        ] {
            let mut session = session(BRIDGE, None);
            if let Some(attempt) = attempt {
                let used = bridge.as_ref().unwrap().as_ref();
                session.record_attempt(attempt, used).unwrap();
            }
            let outcome = provider_outcome(Some(&session), &bridge);
            assert_eq!(outcome.state, ReadinessState::Unavailable);
            assert!(outcome.detail.contains("unprobed"), "{}", outcome.detail);
        }
    }

    #[test]
    fn a_read_of_known_bytes_makes_the_selected_provider_ready() {
        for provider in [ProviderId::Process, BRIDGE] {
            let session = session(provider, passed(provider, AttemptStage::Read));
            let outcome = provider_outcome(Some(&session), &some_bridge());
            assert_eq!(outcome.state, ReadinessState::Ready);
            assert!(
                outcome.detail.contains("known bytes from game.exe"),
                "{}",
                outcome.detail
            );
        }
    }

    #[test]
    fn a_failed_provider_keeps_its_diagnostic() {
        for (code, word) in [("OpenRefused", "failed"), ("Unsupported", "unsupported")] {
            let session = session(BRIDGE, failed(BRIDGE, AttemptStage::Open, code));
            let outcome = provider_outcome(Some(&session), &some_bridge());
            assert_eq!(outcome.state, ReadinessState::Unavailable);
            let expected = format!("memory bridge {word} at opening: it was refused ({code})");
            assert!(outcome.detail.contains(&expected), "{}", outcome.detail);
            assert_eq!(outcome.fix.as_deref(), Some("do the repair"));
        }
    }

    #[test]
    fn bridge_settings_decide_before_an_old_attempt_does() {
        let session = session(BRIDGE, passed(BRIDGE, AttemptStage::Read));
        let removed = provider_outcome(Some(&session), &Ok(None));
        assert_eq!(removed.state, ReadinessState::Missing);
        assert!(removed.detail.contains("bridge not configured"));

        let invalid = provider_outcome(Some(&session), &bridge_at(Path::new("bridge.exe")));
        assert_eq!(invalid.state, ReadinessState::Unavailable);
        assert!(
            invalid.detail.contains("BridgeConfigInvalid"),
            "{}",
            invalid.detail
        );
        assert!(invalid.fix.unwrap().contains("full path"));

        // An unselected bridge with bad settings is still named, with its repair.
        let unused = provider_outcome(None, &bridge_at(Path::new("bridge.exe")));
        assert!(unused.detail.contains("Fix: give the full path"));
    }

    #[test]
    fn an_attempt_with_one_bridge_says_nothing_about_another() {
        let mut other_args = some_bridge().unwrap().unwrap();
        other_args.args.push("--other".into());
        let others = [
            bridge_at(&std::env::temp_dir().join("other.exe")),
            Ok(Some(other_args)),
        ];
        for (attempt, before) in [
            (passed(BRIDGE, AttemptStage::Read), ReadinessState::Ready),
            (
                failed(BRIDGE, AttemptStage::Open, "OpenRefused"),
                ReadinessState::Unavailable,
            ),
        ] {
            let session = session(BRIDGE, attempt);
            let used = provider_outcome(Some(&session), &some_bridge());
            assert_eq!(used.state, before);
            assert!(
                !used.detail.contains("unprobed \u{00b7}"),
                "{}",
                used.detail
            );
            for other in &others {
                let outcome = provider_outcome(Some(&session), other);
                assert_eq!(outcome.state, ReadinessState::Unavailable);
                assert!(
                    outcome
                        .detail
                        .starts_with("memory bridge configured, but unprobed"),
                    "{}",
                    outcome.detail
                );
            }
        }
    }

    #[test]
    fn the_most_recently_saved_session_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(latest_session(dir.path()).unwrap(), None);
        let save = |run: &str, age: u64, mut session: WorkbenchSession| {
            let path = paths::run_dir(dir.path(), run)
                .join("workbench")
                .join("session.json");
            session.save(&path).unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age))
                .unwrap();
            path
        };
        save("a", 10, session(BRIDGE, passed(BRIDGE, AttemptStage::Read)));
        save("b", 100, session(ProviderId::Process, None));
        let latest = latest_session(dir.path()).unwrap().unwrap();
        assert_eq!(
            provider_outcome(Some(&latest), &some_bridge()).state,
            ReadinessState::Ready
        );

        let broken = save("c", 0, session(BRIDGE, None));
        std::fs::write(broken, "not json").unwrap();
        let error = latest_session(dir.path()).unwrap_err();
        assert_eq!(error.code, "SessionInvalid");
    }

    #[test]
    fn a_missing_or_failed_provider_does_not_hold_back_the_overall_result() {
        let failure = session(
            ProviderId::Process,
            failed(ProviderId::Process, AttemptStage::Open, "OpenRefused"),
        );
        for outcome in [
            provider_outcome(None, &Ok(None)),
            provider_outcome(Some(&session(BRIDGE, None)), &Ok(None)),
            provider_outcome(Some(&failure), &Ok(None)),
        ] {
            let report = compose(&FakeProbes::all_ready().with("memory_provider", outcome.clone()));
            assert!(report.ready, "{}", report.summary);
            let item = report
                .items
                .iter()
                .find(|i| i.id == "memory_provider")
                .unwrap();
            assert!(!item.required);
            assert_eq!(item.state, outcome.state);
            assert_ne!(item.state, ReadinessState::Ready);
            assert_eq!(item.detail, outcome.detail);
        }
    }
}
