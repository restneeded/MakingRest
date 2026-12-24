//! Target probes. Every probe returns a typed value or a typed failure with a concrete
//! `fix`; unknown engine and unknown anti-cheat are normal values. Detection at run time
//! is about the target only, never about whether a bundled tool exists.

pub mod probes;
pub mod report;

pub use probes::admin::{AdminObservation, probe_admin};
pub use probes::agent::{AgentProbeError, AgentStatus, probe_agent, probe_agent_from_file};
pub use probes::anticheat::{
    AntiCheatObservation, AntiCheatRule, classify_anti_cheat, probe_anti_cheat, rules_from_toml,
};
pub use probes::arch::{Arch, probe_arch};
pub use probes::capture::{CaptureDevice, probe_capture};
pub use probes::cheat_engine::{CheatEngineStatus, probe_cheat_engine};
pub use probes::process::{PinnedProcess, ProcessTarget, find_target, probe_process};
pub use report::{EnvironmentReport, ProbeField, ProbeState, probe_environment};
