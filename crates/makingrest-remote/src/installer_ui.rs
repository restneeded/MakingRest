//! The first-run installer flow: install files, listen for pairing, show the code, wait
//! for both confirms, then add the firewall rule (if accepted) and start the hidden agent.

use crate::crypto::TlsIdentity;
use crate::install::{self, InstallOptions, InstallRecord, VERSION};
use crate::pin_store::{self, AgentPairing};
use crate::protocol::{DEFAULT_PORT, PROTOCOL};
use crate::server::{AgentServer, AgentServerConfig, BindMode};
use makingrest_control::{Desktop, FakeDesktop, FakeWindow, Rect, native_desktop};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopChoice {
    Native,
    Fake,
}

#[derive(Debug, Clone)]
pub struct FlowOptions {
    pub bind: BindMode,
    pub port: u16,
    pub desktop: DesktopChoice,
    pub auto_confirm: bool,
    pub pair_timeout: Duration,
    pub endpoint_file: Option<PathBuf>,
    pub no_elevate: bool,
    pub no_firewall: bool,
}

impl Default for FlowOptions {
    fn default() -> Self {
        Self {
            bind: BindMode::Lan,
            port: DEFAULT_PORT,
            desktop: DesktopChoice::Native,
            auto_confirm: false,
            pair_timeout: Duration::from_secs(120),
            endpoint_file: None,
            no_elevate: false,
            no_firewall: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowReport {
    pub endpoint: String,
    pub device_id: String,
    pub code: String,
    pub installer: InstallRecord,
    pub firewall_rule: bool,
    pub background_pid: Option<u32>,
}

pub fn make_desktop(choice: DesktopChoice) -> WbResult<Box<dyn Desktop>> {
    match choice {
        DesktopChoice::Fake => Ok(Box::new(FakeDesktop::new(vec![
            FakeWindow::new(10, "Fixture Game", Rect::new(0, 0, 800, 600)),
            FakeWindow::new(11, "Fixture Overlay", Rect::new(40, 40, 320, 180)),
        ]))),
        DesktopChoice::Native => native_desktop().map_err(|e| {
            TypedFailure::new(
                "DesktopUnavailable",
                format!("could not start the desktop backend: {e}"),
                "run the agent in an interactive desktop session",
            )
        }),
    }
}

fn identity_for(pairing_path: &std::path::Path) -> WbResult<TlsIdentity> {
    if let Some(saved) = pin_store::load_agent_pairing(pairing_path)?
        && saved.protocol == PROTOCOL
    {
        return saved.identity();
    }
    TlsIdentity::generate("makingrest-agent")
}

fn spawn_background(
    exe: &std::path::Path,
    install_opts: &InstallOptions,
    flow: &FlowOptions,
) -> Option<u32> {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--serve")
        .arg("--localappdata")
        .arg(&install_opts.local_app_data)
        .arg("--startup")
        .arg(&install_opts.startup_dir)
        .arg("--pairing")
        .arg(install_opts.pairing_path())
        .arg("--desktop")
        .arg(match flow.desktop {
            DesktopChoice::Native => "native",
            DesktopChoice::Fake => "fake",
        })
        .arg("--bind")
        .arg(match flow.bind {
            BindMode::Lan => "lan",
            BindMode::Loopback => "loopback",
        })
        .arg("--port")
        .arg(flow.port.to_string())
        .arg("--yes")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if let Some(menu) = &install_opts.start_menu_dir {
        cmd.arg("--start-menu").arg(menu);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: the background agent has no console.
        cmd.creation_flags(0x0800_0000);
    }
    cmd.spawn().ok().map(|c| c.id())
}

/// Runs the first-run installer: no firewall change is made until pairing succeeds, so a
/// cancelled install leaves no rule behind.
pub fn run_install_flow(install_opts: &InstallOptions, flow: &FlowOptions) -> WbResult<FlowReport> {
    let want_firewall = install_opts.firewall && !flow.no_firewall;
    let mut stage_opts = install_opts.clone();
    stage_opts.firewall = want_firewall;
    stage_opts.no_elevate = true; // add the rule only after pairing succeeds
    let mut record = install::install(&stage_opts)?;

    let pairing_path = install_opts.pairing_path();
    let identity = identity_for(&pairing_path)?;
    let desktop = make_desktop(flow.desktop)?;
    let config = AgentServerConfig {
        bind: flow.bind,
        port: flow.port,
        auto_confirm: flow.auto_confirm,
        staging_root: install_opts.staging_root(),
        pairing_path: pairing_path.clone(),
        log_path: install_opts.log_path(),
        agent_version: VERSION.to_string(),
        identity,
        pair_timeout_ms: 120_000,
    };
    let (mut server, _addr) = AgentServer::bind(config, desktop)?;
    let endpoint = server.endpoint();
    println!("endpoint {endpoint}");
    if let Some(file) = &flow.endpoint_file {
        let _ = std::fs::write(file, format!("{endpoint}\n"));
    }
    use std::io::Write;
    let _ = std::io::stdout().flush();

    let deadline = Instant::now() + flow.pair_timeout;
    let mut shown_code: Option<String> = None;
    while !server.is_paired() && Instant::now() < deadline {
        match server.poll_once() {
            Err(e) if e.code == "AcceptFailed" => return Err(e),
            // One bad connection (a port check, a dropped handshake) must not end the install.
            _ => {}
        }
        // The harness gets a new code each time it starts pairing, so show and confirm each.
        if let Some(code) = server.pairing_code()
            && shown_code.as_deref() != Some(code.as_str())
        {
            println!("pair-code {code}");
            let _ = std::io::stdout().flush();
            shown_code = Some(code);
            if !flow.auto_confirm {
                server.confirm_agent()?;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if !server.is_paired() {
        return Err(TypedFailure::new(
            "PairTimedOut",
            "the harness did not finish pairing within the timeout",
            "run the installer again and pair from the harness DMA panel (`makingrest-wb agent pair --endpoint <host:port>`)",
        ));
    }
    let paired = server
        .pairing_state()
        .paired_info()
        .cloned()
        .ok_or_else(|| {
            TypedFailure::new(
                "PairingLost",
                "pairing completed but no record was found",
                "run the installer again",
            )
        })?;
    let device_id = paired.device_id.clone();
    let code = shown_code.unwrap_or_default();

    if want_firewall && !install_opts.no_elevate {
        record = install::mark_firewall_added(&stage_opts, true)?;
    } else if want_firewall {
        // Record the offer without touching the firewall.
        record.firewall_offered = true;
    }

    let background_pid = spawn_background(
        std::path::Path::new(&record.installed_exe),
        install_opts,
        flow,
    );
    Ok(FlowReport {
        endpoint,
        device_id,
        code,
        firewall_rule: record.firewall_rule,
        installer: record,
        background_pid,
    })
}

/// Shows the pairing code on the console of an agent that is serving while unpaired. Such
/// an agent may start unattended at sign-in, so it never confirms by itself: a person here
/// has to press Enter for the code on screen.
#[derive(Debug, Default)]
pub struct PairingPrompt {
    shown: Option<String>,
}

impl PairingPrompt {
    /// Returns the lines to print now. `confirmed` is whether Enter was pressed since the
    /// last call; it only counts for a code that was already on screen.
    pub fn tick(&mut self, server: &mut AgentServer, confirmed: bool) -> Vec<String> {
        let code = server.pairing_code();
        if code != self.shown {
            self.shown = code;
            return match &self.shown {
                Some(code) => vec![
                    format!("pair-code {code}"),
                    "Compare the six digits with the MakingRest app, then press Enter here to confirm."
                        .into(),
                ],
                None if server.is_paired() => vec!["paired".into()],
                None => vec!["pairing ended; start it again from the MakingRest app".into()],
            };
        }
        if !confirmed || self.shown.is_none() {
            return Vec::new();
        }
        match server.confirm_agent() {
            Ok(status) if status.paired => Vec::new(), // the next tick says so
            Ok(_) => vec!["confirmed here; now press Confirm in the MakingRest app".into()],
            Err(e) => vec![e.to_string()],
        }
    }
}

/// Whether a harness still has to pair with this install.
pub fn needs_pairing(pairing_path: &std::path::Path) -> bool {
    matches!(pin_store::load_agent_pairing(pairing_path), Ok(None))
}

/// Reads an existing install record (used by a plain `makingrest-agent.exe` run).
pub fn has_install_record(opts: &InstallOptions) -> bool {
    InstallRecord::load(&opts.agent_dir()).is_some()
}

/// Convenience for a headless paired serve: loads the pairing identity if present.
pub fn serve_identity(pairing_path: &std::path::Path) -> WbResult<TlsIdentity> {
    identity_for(pairing_path)
}

/// Saves nothing here: the server persists `pairing.json` when pairing completes. This is
/// kept public so tests can inspect the expected shape.
pub fn pairing_record_shape(saved: &AgentPairing) -> (String, String, u32) {
    (
        saved.device_id.clone(),
        saved.server_fingerprint.clone(),
        saved.protocol,
    )
}
