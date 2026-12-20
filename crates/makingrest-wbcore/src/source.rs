//! Provenance for every fact and discovery.

use serde::{Deserialize, Serialize};

/// How a fact was learned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    #[default]
    RuntimeRead,
    StaticTool,
    Reflection,
    Derived,
    Human,
}

/// Where a fact came from: the tool, version, command, run, and session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub tool: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub provenance: Provenance,
    pub at: u64,
}

impl Source {
    pub fn new(
        tool: impl Into<String>,
        version: impl Into<String>,
        provenance: Provenance,
    ) -> Self {
        Self {
            tool: tool.into(),
            version: version.into(),
            command: None,
            run_id: std::env::var("MAKINGREST_RUN_ID").ok(),
            session_id: None,
            provenance,
            at: crate::error::now_ms(),
        }
    }

    pub fn with_command(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
    }

    pub fn with_run(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = Some(run_id.into());
        self
    }

    pub fn with_session(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// The helper's own source record (used by `makingrest-wb`).
    pub fn helper(command: Option<String>) -> Self {
        let mut s = Self::new(
            "makingrest-wb",
            env!("CARGO_PKG_VERSION"),
            Provenance::RuntimeRead,
        );
        s.command = command;
        s
    }
}
