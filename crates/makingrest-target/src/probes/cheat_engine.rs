//! Cheat Engine visibility probe: process name, hidden windows, bridge pipe, driver.

use makingrest_access::roots::ce::CeClient;
use makingrest_access::roots::process::list_processes;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheatEngineStatus {
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    pub bridge_pipe: bool,
    pub driver_loaded: bool,
    /// `low` when hidden and the driver is unloaded, `medium` while the driver is
    /// loaded, `high` when a stock-looking name is visible.
    pub risk: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Checks the stealth CE process and its bridge. A missing process is `CeNotRunning`;
/// a running process whose bridge does not answer is `CeBridgeUnreachable`.
pub fn probe_cheat_engine() -> WbResult<CheatEngineStatus> {
    let processes = list_processes()?;
    let found = processes
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case("makingrest-ce.exe"))
        .map(|p| p.name.clone());
    let stock = processes.iter().any(|p| {
        p.name.eq_ignore_ascii_case("cheatengine-x86_64.exe")
            || p.name.eq_ignore_ascii_case("cheatengine.exe")
    });
    let Some(name) = found else {
        return Err(TypedFailure::new(
            "CeNotRunning",
            "the stealth makingrest-ce.exe bridge is not running",
            "start `payload\\tools\\cheat-engine\\makingrest-ce.exe --bridge` (or let the helper start it)",
        ));
    };
    let client = CeClient::from_env();
    let version = client
        .ping()
        .map(|reply| {
            reply
                .get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string()
        })
        .map_err(|e| {
            TypedFailure::new(
                "CeBridgeUnreachable",
                format!(
                    "makingrest-ce.exe is running but the bridge pipe did not answer: {}",
                    e.message
                ),
                "restart makingrest-ce.exe --bridge, or check MAKINGREST_CE_PIPE",
            )
        })?;
    let driver = makingrest_access::driver::service::query("MakingRestDbk")
        .map(|s| s.installed && s.running)
        .unwrap_or(false);
    let risk = if stock {
        "high".into()
    } else if driver {
        "medium".into()
    } else {
        "low".into()
    };
    Ok(CheatEngineStatus {
        running: true,
        process: Some(name),
        bridge_pipe: true,
        driver_loaded: driver,
        risk,
        version: Some(version),
    })
}
