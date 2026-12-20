//! Agent presence and version probe. The agent never touches memory; this probe only asks
//! the paired LAN agent for its Hello.

use makingrest_remote::PROTOCOL;
use makingrest_wbcore::TypedFailure;
use serde::{Deserialize, Serialize};
use std::fmt;

/// What the harness knows about the paired agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub paired: bool,
    pub reachable: bool,
    pub device_id: String,
    pub agent_version: String,
    pub protocol: u32,
    pub stale: bool,
}

/// Typed agent probe failures. Every variant names its repair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code")]
pub enum AgentProbeError {
    AgentNotInstalled {
        fix: String,
    },
    AgentUnpaired {
        fix: String,
    },
    AgentUnreachable {
        endpoint: String,
        fix: String,
    },
    AgentStale {
        found: String,
        required: String,
        fix: String,
    },
    AgentProtocolMismatch {
        found: u32,
        supported: Vec<u32>,
        fix: String,
    },
    AgentTlsPinMismatch {
        fix: String,
    },
    AgentRefused {
        message: String,
        fix: String,
    },
}

impl AgentProbeError {
    pub fn code(&self) -> &'static str {
        match self {
            AgentProbeError::AgentNotInstalled { .. } => "AgentNotInstalled",
            AgentProbeError::AgentUnpaired { .. } => "AgentUnpaired",
            AgentProbeError::AgentUnreachable { .. } => "AgentUnreachable",
            AgentProbeError::AgentStale { .. } => "AgentStale",
            AgentProbeError::AgentProtocolMismatch { .. } => "AgentProtocolMismatch",
            AgentProbeError::AgentTlsPinMismatch { .. } => "AgentTlsPinMismatch",
            AgentProbeError::AgentRefused { .. } => "AgentRefused",
        }
    }

    pub fn fix(&self) -> &str {
        match self {
            AgentProbeError::AgentNotInstalled { fix }
            | AgentProbeError::AgentUnpaired { fix }
            | AgentProbeError::AgentUnreachable { fix, .. }
            | AgentProbeError::AgentStale { fix, .. }
            | AgentProbeError::AgentProtocolMismatch { fix, .. }
            | AgentProbeError::AgentTlsPinMismatch { fix }
            | AgentProbeError::AgentRefused { fix, .. } => fix,
        }
    }

    pub fn into_typed(self) -> TypedFailure {
        match self {
            AgentProbeError::AgentNotInstalled { fix } => TypedFailure::new(
                "AgentNotInstalled",
                "the agent is not installed on the game PC",
                fix,
            ),
            AgentProbeError::AgentUnpaired { fix } => TypedFailure::new(
                "AgentUnpaired",
                "the agent is not paired with this harness",
                fix,
            ),
            AgentProbeError::AgentUnreachable { endpoint, fix } => TypedFailure::new(
                "AgentUnreachable",
                format!("could not reach the agent: {endpoint}"),
                fix,
            ),
            AgentProbeError::AgentStale {
                found,
                required,
                fix,
            } => TypedFailure::new(
                "AgentStale",
                format!("agent version {found} is not the required version {required}"),
                fix,
            ),
            AgentProbeError::AgentProtocolMismatch {
                found,
                supported,
                fix,
            } => TypedFailure::new(
                "AgentProtocolMismatch",
                format!("agent protocol {found} is not supported (supported: {supported:?})"),
                fix,
            ),
            AgentProbeError::AgentTlsPinMismatch { fix } => TypedFailure::new(
                "AgentTlsPinMismatch",
                "the agent certificate does not match the pairing",
                fix,
            ),
            AgentProbeError::AgentRefused { message, fix } => {
                TypedFailure::new("AgentRefused", message, fix)
            }
        }
    }

    pub fn from_typed(e: TypedFailure) -> Self {
        match e.code.as_str() {
            "AgentNotInstalled" => AgentProbeError::AgentNotInstalled { fix: e.fix },
            "AgentUnpaired" => AgentProbeError::AgentUnpaired { fix: e.fix },
            "AgentUnreachable" => AgentProbeError::AgentUnreachable {
                endpoint: e.message,
                fix: e.fix,
            },
            "AgentTlsPinMismatch" => AgentProbeError::AgentTlsPinMismatch { fix: e.fix },
            _ => AgentProbeError::AgentRefused {
                message: e.message,
                fix: e.fix,
            },
        }
    }
}

impl fmt::Display for AgentProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (fix: {})", self.code(), self.fix())
    }
}

impl std::error::Error for AgentProbeError {}

/// Probe the paired agent, optionally overriding the endpoint (for example the
/// `host:port` typed in the DMA panel). Returns `AgentUnpaired`/`AgentNotInstalled` when
/// no pairing exists, `AgentUnreachable` when the LAN endpoint does not answer, and
/// `AgentStale` when the agent's version differs from this harness's payload version.
pub fn probe_agent(endpoint: Option<&str>) -> Result<AgentStatus, AgentProbeError> {
    let hello =
        makingrest_remote::client::probe_paired(endpoint).map_err(AgentProbeError::from_typed)?;
    if hello.protocol != PROTOCOL {
        return Err(AgentProbeError::AgentProtocolMismatch {
            found: hello.protocol,
            supported: vec![PROTOCOL],
            fix: format!(
                "Copy payload\\bin\\makingrest-agent.exe from MakingRest {} on the harness PC to the game PC and run it; if the protocol changed, pair again.",
                env!("CARGO_PKG_VERSION")
            ),
        });
    }
    let required = env!("CARGO_PKG_VERSION").to_string();
    if hello.version != required {
        return Err(AgentProbeError::AgentStale {
            found: hello.version.clone(),
            required: required.clone(),
            fix: format!(
                "Copy payload\\bin\\makingrest-agent.exe from MakingRest {required} on the harness PC to the game PC and run it; pairing is kept when the protocol is unchanged."
            ),
        });
    }
    Ok(AgentStatus {
        paired: true,
        reachable: true,
        device_id: hello.device_id.unwrap_or_default(),
        agent_version: hello.version,
        protocol: hello.protocol,
        stale: false,
    })
}

/// Reads only the local pairing file (no network) for status display.
pub fn probe_agent_from_file(endpoint: Option<&str>) -> Result<AgentStatus, AgentProbeError> {
    let pairing =
        makingrest_remote::client::load_pairing(endpoint).map_err(AgentProbeError::from_typed)?;
    Ok(AgentStatus {
        paired: pairing.is_some(),
        reachable: false,
        device_id: pairing
            .as_ref()
            .map(|p| p.device_id.clone())
            .unwrap_or_default(),
        agent_version: pairing
            .as_ref()
            .map(|p| p.agent_version.clone())
            .unwrap_or_default(),
        protocol: pairing.as_ref().map(|p| p.protocol).unwrap_or(0),
        stale: pairing
            .as_ref()
            .is_some_and(|p| p.agent_version != env!("CARGO_PKG_VERSION")),
    })
}
