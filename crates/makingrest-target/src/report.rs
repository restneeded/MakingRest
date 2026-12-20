//! The aggregate environment report. Unknown is a normal field state; a failed probe is
//! recorded beside the ones that succeeded and never aborts the report.

use crate::probes::{
    admin::probe_admin,
    anticheat::probe_anti_cheat,
    arch::probe_arch,
    capture::probe_capture,
    cheat_engine::probe_cheat_engine,
    process::{find_target, probe_process},
};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeState {
    Ok,
    Skipped,
    Unavailable,
    Failed,
}

/// One probe's outcome.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProbeField<T> {
    pub state: ProbeState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<TypedFailure>,
}

impl<T> ProbeField<T> {
    pub fn ok(value: T) -> Self {
        Self {
            state: ProbeState::Ok,
            value: Some(value),
            failure: None,
        }
    }

    pub fn skipped(reason: &str) -> Self {
        Self {
            state: ProbeState::Skipped,
            value: None,
            failure: Some(TypedFailure::new(
                "Skipped",
                reason,
                "resolve the earlier probe first",
            )),
        }
    }

    pub fn failed(failure: TypedFailure) -> Self {
        let state = if failure.code.contains("Unavailable")
            || failure.code.contains("Unsupported")
            || failure.code.contains("Unpaired")
            || failure.code.contains("NotInstalled")
            || failure.code.contains("NotRunning")
            || failure.code.contains("NotFound")
            || failure.code.contains("CeNotRunning")
            || failure.code == "CeBridgeUnreachable"
        {
            ProbeState::Unavailable
        } else {
            ProbeState::Failed
        };
        Self {
            state,
            value: None,
            failure: Some(failure),
        }
    }

    pub fn from_result(result: Result<T, TypedFailure>) -> Self {
        match result {
            Ok(value) => Self::ok(value),
            Err(e) => Self::failed(e),
        }
    }
}

/// Complete target report, designed for `makingrest-wb target probe --json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnvironmentReport {
    pub target: ProbeField<crate::probes::process::ProcessTarget>,
    pub arch: ProbeField<crate::probes::arch::Arch>,
    pub anti_cheat: ProbeField<crate::probes::anticheat::AntiCheatObservation>,
    pub admin: ProbeField<crate::probes::admin::AdminObservation>,
    pub capture: ProbeField<Vec<crate::probes::capture::CaptureDevice>>,
    pub cheat_engine: ProbeField<crate::probes::cheat_engine::CheatEngineStatus>,
    pub agent: ProbeField<crate::probes::agent::AgentStatus>,
    pub fullscreen_exclusive_likely: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Runs every probe for a pid or image name. A missing target is recorded as a typed
/// failure and the rest of the probes still run, so the caller always gets exit 0.
pub fn probe_environment(pid: Option<u32>, name: Option<&str>) -> EnvironmentReport {
    let target: WbResult<crate::probes::process::ProcessTarget> = match (pid, name) {
        (Some(pid), _) => probe_process(pid),
        (None, Some(name)) => find_target(name),
        (None, None) => Err(TypedFailure::new(
            "ProcessNotRunning",
            "no target was given",
            "pass --pid <pid> or --name <exe name>",
        )),
    };
    let arch = match &target {
        Ok(t) => ProbeField::from_result(probe_arch(t.pid)),
        Err(_) => ProbeField::skipped("no target process"),
    };
    let anti_cheat = match &target {
        Ok(t) => ProbeField::from_result(probe_anti_cheat(t.pid)),
        Err(_) => ProbeField::skipped("no target process"),
    };
    let admin = ProbeField::from_result(probe_admin());
    let capture = ProbeField::from_result(probe_capture());
    let cheat_engine = ProbeField::from_result(probe_cheat_engine());
    let agent = ProbeField::from_result(
        crate::probes::agent::probe_agent(None).map_err(|e| e.into_typed()),
    );
    let mut notes = Vec::new();
    let fullscreen_exclusive_likely = fullscreen_likely(&mut notes);
    EnvironmentReport {
        target: ProbeField::from_result(target),
        arch,
        anti_cheat,
        admin,
        capture,
        cheat_engine,
        agent,
        fullscreen_exclusive_likely,
        notes,
    }
}

/// Best-effort note when an exclusive full-screen window covers a monitor. The agent's
/// DXGI capture can return black in that mode; a capture card is unaffected.
fn fullscreen_likely(notes: &mut Vec<String>) -> bool {
    let Ok(mut desktop) = makingrest_control::native_desktop() else {
        return false;
    };
    let (Ok(monitors), Ok(windows)) = (desktop.monitors(), desktop.windows()) else {
        return false;
    };
    for w in windows.iter().filter(|w| w.foreground && !w.minimized) {
        for m in &monitors {
            if w.bounds.x <= m.bounds.x
                && w.bounds.y <= m.bounds.y
                && w.bounds.right() >= m.bounds.right()
                && w.bounds.bottom() >= m.bounds.bottom()
            {
                notes.push(format!(
                    "foreground window `{}` covers monitor {}; exclusive fullscreen may break overlays and DXGI capture (use borderless or a capture card)",
                    w.title, m.index
                ));
                return true;
            }
        }
    }
    false
}
