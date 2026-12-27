//! `makingrest-wb agent status|probe|pair|unpair|copy|approve`

use crate::common;
use crate::envelope::ErrorEnvelope;
use clap::Subcommand;
use makingrest_remote::client::AgentState;
use makingrest_remote::{RemoteDesktop, client};
use makingrest_wbcore::TypedFailure;
use serde_json::json;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

#[derive(Subcommand)]
pub enum AgentCmd {
    /// Show local pairing state and try the agent.
    Status {
        #[arg(long)]
        endpoint: Option<String>,
        /// Accepted for compatibility; the status is always JSON.
        #[arg(long)]
        json: bool,
    },
    /// Handshake with the paired agent and report versions.
    Probe {
        #[arg(long)]
        endpoint: Option<String>,
    },
    /// Pair with the agent: shows the six-digit code, confirms, and saves the pairing.
    Pair {
        #[arg(long)]
        endpoint: String,
        /// Confirm immediately without prompting (the agent must also confirm).
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        timeout: Option<String>,
    },
    /// Remove the pairing on the agent and locally.
    Unpair {
        #[arg(long)]
        endpoint: Option<String>,
    },
    /// Copy the bundled agent executable for the game machine.
    Copy {
        #[arg(long, alias = "to")]
        dest: PathBuf,
    },
    /// Approve a window on the agent for input, focus, close, and launch.
    Approve {
        #[arg(long)]
        window: u64,
        #[arg(long)]
        endpoint: Option<String>,
    },
}

pub fn run(cmd: AgentCmd) -> Result<ExitCode, TypedFailure> {
    match cmd {
        AgentCmd::Status { endpoint, json: _ } => {
            let local = match client::agent_state(endpoint.as_deref())? {
                AgentState::Paired(p, _) | AgentState::Unreachable(p, _) => p,
                AgentState::AwaitingPairing(agent) => {
                    common::print_json(&json!({
                        "ok": true,
                        "installed": true,
                        "paired": false,
                        "reachable": true,
                        "awaiting_pairing": true,
                        "endpoint": agent.endpoint,
                        "agent_version": agent.agent_version,
                        "identity_changed": agent.identity_changed,
                        "failure": ErrorEnvelope::from(TypedFailure::new(
                            "AgentUnpaired",
                            format!("the agent at {} is running and waiting to be paired", agent.endpoint),
                            format!("run `makingrest-wb agent pair --endpoint {}` to get the pair code", agent.endpoint),
                        )),
                    }))?;
                    return Ok(ExitCode::SUCCESS);
                }
                AgentState::NotPaired(failure) => {
                    common::print_json(&json!({
                        "ok": true,
                        "installed": false,
                        "paired": false,
                        "failure": ErrorEnvelope::from(failure.unwrap_or_else(|| TypedFailure::new(
                            "AgentUnpaired",
                            "no paired agent is stored on this harness",
                            "install the agent on the game PC, then run `makingrest-wb agent pair --endpoint <host:port>`",
                        ))),
                    }))?;
                    return Ok(ExitCode::SUCCESS);
                }
            };
            let probe = makingrest_target::probe_agent(endpoint.as_deref());
            match probe {
                Ok(status) => {
                    common::print_json(&json!({
                        "ok": true,
                        "installed": true,
                        "paired": true,
                        "reachable": true,
                        "endpoint": local.endpoint,
                        "device_id": local.device_id,
                        "status": status,
                    }))?;
                }
                Err(e) => {
                    common::print_json(&json!({
                        "ok": true,
                        "installed": true,
                        "paired": true,
                        "reachable": false,
                        "endpoint": local.endpoint,
                        "device_id": local.device_id,
                        "failure": ErrorEnvelope::from(e.into_typed()),
                    }))?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        AgentCmd::Probe { endpoint } => {
            let status =
                makingrest_target::probe_agent(endpoint.as_deref()).map_err(|e| e.into_typed())?;
            common::print_json(&status)?;
            Ok(ExitCode::SUCCESS)
        }
        AgentCmd::Pair {
            endpoint,
            yes,
            timeout,
        } => {
            let timeout = match timeout {
                Some(t) => common::parse_duration(&t).map_err(|e| {
                    TypedFailure::invalid_argument(e, "use a duration like 30s or 2m")
                })?,
                None => Duration::from_secs(120),
            };
            let attempt = client::pair_begin(&endpoint)?;
            eprintln!("pair code {}", attempt.code);
            if !yes {
                if std::io::stdin().is_terminal() {
                    eprintln!(
                        "Compare the six digits on the game PC, then confirm here. Press Enter to confirm, Ctrl+C to cancel:"
                    );
                    let mut line = String::new();
                    let _ = std::io::stdin().read_line(&mut line);
                    let t = line.trim().to_ascii_lowercase();
                    if !t.is_empty() && t != "y" && t != "yes" {
                        return Err(TypedFailure::new(
                            "PairCancelled",
                            "pairing was cancelled before confirming",
                            "run `makingrest-wb agent pair --endpoint <host:port>` again",
                        ));
                    }
                } else {
                    eprintln!(
                        "(non-interactive: confirming automatically; use --yes to silence this)"
                    );
                }
            }
            attempt.wait_until_paired(timeout)?;
            let pairing = attempt.save()?;
            common::print_json(&json!({
                "ok": true,
                "device_id": pairing.device_id,
                "endpoint": pairing.endpoint,
                "code": attempt.code,
                "agent_version": pairing.agent_version,
                "protocol": pairing.protocol,
                "server_fingerprint": pairing.server_fingerprint,
                "client_fingerprint": pairing.client_fingerprint,
            }))?;
            Ok(ExitCode::SUCCESS)
        }
        AgentCmd::Unpair { endpoint } => {
            client::unpair(endpoint.as_deref())?;
            common::print_json(&json!({"ok": true, "unpaired": true}))?;
            Ok(ExitCode::SUCCESS)
        }
        AgentCmd::Copy { dest } => {
            let payload = common::payload()?;
            let resolved = payload
                .resolve("makingrest-agent")
                .map_err(common::payload_error)?;
            let to = if dest.is_dir()
                || dest.to_string_lossy().ends_with('\\')
                || dest.to_string_lossy().ends_with('/')
            {
                dest.join(makingrest_remote::AGENT_EXE)
            } else {
                dest
            };
            if let Some(parent) = to.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent).map_err(|e| {
                    TypedFailure::new(
                        "CopyFailed",
                        format!("could not create {}: {e}", parent.display()),
                        "choose a writable folder or removable drive",
                    )
                })?;
            }
            std::fs::copy(&resolved.path, &to).map_err(|e| {
                TypedFailure::new(
                    "CopyFailed",
                    format!(
                        "could not copy {} to {}: {e}",
                        resolved.path.display(),
                        to.display()
                    ),
                    "check the destination is writable and the agent is not running there",
                )
            })?;
            let sha = makingrest_wbcore::BinaryId::of_file(&to)
                .map_err(|e| TypedFailure::new("HashFailed", e.to_string(), "check the copy"))?
                .0;
            common::print_json(&json!({
                "ok": true,
                "path": to,
                "source": resolved.path,
                "version": resolved.version,
                "protocol": resolved.protocol,
                "sha256": sha,
                "bytes": std::fs::metadata(&to).map(|m| m.len()).unwrap_or(0),
            }))?;
            Ok(ExitCode::SUCCESS)
        }
        AgentCmd::Approve { window, endpoint } => {
            let desktop = RemoteDesktop::connect_stored(endpoint.as_deref())?;
            let result = desktop.approve_window(window)?;
            common::print_json(&json!({"ok": true, "approved": result}))?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
