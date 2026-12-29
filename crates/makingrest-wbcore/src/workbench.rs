//! Workbench configuration and well-known state paths.

use crate::mode::Mode;
use crate::profile::ToolProfile;
use crate::provider::BridgeConfig;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The variables that carry the declared game on the paired machine, and the agent's
/// address, to the workbench helper. They are set only for a run through the paired agent.
pub const REMOTE_TARGET_EXE_ENV: &str = "MAKINGREST_REMOTE_TARGET_EXE";
pub const REMOTE_GAME_DIR_ENV: &str = "MAKINGREST_REMOTE_GAME_DIR";
pub const REMOTE_ENDPOINT_ENV: &str = "MAKINGREST_REMOTE_ENDPOINT";

/// Settings saved with a run and read when building the system prompt. Old runs without
/// this field deserialize as `None` and see no extra guidance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkbenchSettings {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub mode: Mode,
    #[serde(default = "default_verify_timeout_ms")]
    pub verify_timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_process: Option<String>,
    /// Trusted overlay provider selected for an External run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_provider: Option<String>,
    /// Runtime memory driver selected for the generated External cheat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_driver: Option<String>,
    /// The memory bridge the user configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<BridgeConfig>,
    /// The install root holding `payload\manifest.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<PathBuf>,
    /// Where this run's workbench files live, normally `<run_dir>\workbench`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workbench_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dma_root: Option<PathBuf>,
    /// `paired` (default) or `host`.
    #[serde(default = "default_dma_launch")]
    pub dma_launch: String,
    #[serde(default = "default_dma_transport")]
    pub dma_transport: String,
    /// The game's installed program on the paired machine, as that machine names it
    /// (`C:\Games\Game\game.exe`). A paired run's `open_app` may start it in place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_target_exe: Option<String>,
    /// The folder the game is installed in on the paired machine. A paired run's
    /// `open_app` may start programs inside it in place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_game_dir: Option<String>,
    /// The menu template pinned for this run, by id. Its immutable snapshot is
    /// `<workbench_dir>/menu.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_template: Option<String>,
    /// SHA-256 of the pinned `menu.json` bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_template_hash: Option<String>,
    /// Resolved tools and guidance for this run. Old runs without it resolve from mode
    /// and menu settings when needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ToolProfile>,
}

fn default_enabled() -> bool {
    true
}

fn default_verify_timeout_ms() -> u64 {
    5_000
}

fn default_dma_launch() -> String {
    "paired".into()
}

fn default_dma_transport() -> String {
    "agent".into()
}

impl Default for WorkbenchSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: Mode::External,
            verify_timeout_ms: 5_000,
            overlay_process: None,
            overlay_provider: None,
            runtime_driver: None,
            bridge: None,
            root: None,
            workbench_dir: None,
            remote_endpoint: None,
            dma_root: None,
            dma_launch: default_dma_launch(),
            dma_transport: "agent".into(),
            remote_target_exe: None,
            remote_game_dir: None,
            menu_template: None,
            menu_template_hash: None,
            profile: None,
        }
    }
}

impl WorkbenchSettings {
    /// Whether this run drives its target through the paired DMA agent, so the game, and
    /// the screen the run sees, are on the paired machine.
    pub fn uses_paired_agent(&self) -> bool {
        self.enabled
            && self.mode == Mode::Dma
            && self.dma_transport.eq_ignore_ascii_case("agent")
            && self.dma_launch.eq_ignore_ascii_case("paired")
    }
}

/// The state folder: `MAKINGREST_HOME`, else `%LOCALAPPDATA%\MakingRest`.
pub fn state_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("MAKINGREST_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home);
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(local).join("MakingRest");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("makingrest");
    }
    PathBuf::from(".makingrest")
}

/// This run's workbench folder: `MAKINGREST_WORKBENCH_DIR`, else `<state>/workbench`.
pub fn workbench_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("MAKINGREST_WORKBENCH_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    state_dir().join("workbench")
}

pub fn session_path() -> PathBuf {
    workbench_dir().join("session.json")
}

pub fn binary_db_path() -> PathBuf {
    state_dir().join("binary.db")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_external_and_enabled() {
        let s = WorkbenchSettings::default();
        assert!(s.enabled);
        assert_eq!(s.mode, Mode::External);
        assert_eq!(s.verify_timeout_ms, 5000);
        assert_eq!(s.dma_launch, "paired");
        let parsed: WorkbenchSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, s);
        assert!(parsed.profile.is_none());
        assert!(parsed.bridge.is_none());
    }

    #[test]
    fn old_settings_json_without_profile_loads_with_none() {
        let old = r#"{"enabled":true,"mode":"dma","verify_timeout_ms":9000}"#;
        let parsed: WorkbenchSettings = serde_json::from_str(old).unwrap();
        assert_eq!(parsed.mode, Mode::Dma);
        assert_eq!(parsed.verify_timeout_ms, 9000);
        assert!(parsed.profile.is_none());
        let encoded = serde_json::to_string(&WorkbenchSettings::default()).unwrap();
        assert!(!encoded.contains("profile"));
    }

    #[test]
    fn remote_target_fields_are_optional_and_round_trip() {
        let encoded = serde_json::to_string(&WorkbenchSettings::default()).unwrap();
        assert!(!encoded.contains("remote_target_exe"));
        assert!(!encoded.contains("remote_game_dir"));
        let s = WorkbenchSettings {
            remote_target_exe: Some(r"C:\Games\Game\game.exe".into()),
            remote_game_dir: Some(r"C:\Games\Game".into()),
            ..WorkbenchSettings::default()
        };
        let back: WorkbenchSettings =
            serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn the_bridge_is_optional_and_round_trips() {
        let encoded = serde_json::to_string(&WorkbenchSettings::default()).unwrap();
        assert!(!encoded.contains("bridge"));
        let bridge: BridgeConfig = serde_json::from_value(serde_json::json!({
            "executable": std::env::temp_dir().join("bridge.exe"),
            "args": ["--device", "a b"],
        }))
        .unwrap();
        bridge.validate().unwrap();
        let s = WorkbenchSettings {
            bridge: Some(bridge),
            ..WorkbenchSettings::default()
        };
        let back: WorkbenchSettings =
            serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        assert_eq!(back.bridge.unwrap().args, ["--device", "a b"]);
    }

    #[test]
    fn only_a_dma_run_through_the_paired_agent_uses_it() {
        let dma = WorkbenchSettings {
            mode: Mode::Dma,
            ..WorkbenchSettings::default()
        };
        assert!(dma.uses_paired_agent());
        assert!(!WorkbenchSettings::default().uses_paired_agent());
        let host = WorkbenchSettings {
            dma_launch: "host".into(),
            ..dma.clone()
        };
        assert!(!host.uses_paired_agent());
        let other_transport = WorkbenchSettings {
            dma_transport: "pcileech".into(),
            ..dma.clone()
        };
        assert!(!other_transport.uses_paired_agent());
        let disabled = WorkbenchSettings {
            enabled: false,
            ..dma
        };
        assert!(!disabled.uses_paired_agent());
    }
}
