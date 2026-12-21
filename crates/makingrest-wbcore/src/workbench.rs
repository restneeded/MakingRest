//! Workbench configuration and well-known state paths.

use crate::mode::Mode;
use crate::profile::ToolProfile;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// How Cheat Engine runs while the harness uses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CeLifecycle {
    /// Keep the hidden CE bridge running and close it with the session.
    #[default]
    Session,
    /// Start CE for a scan/trace and close it before the game launches. Used when an open
    /// CE process still blocks a protected title.
    ShortLived,
}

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
    /// The install root holding `payload\manifest.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<PathBuf>,
    /// Where this run's workbench files live, normally `<run_dir>\workbench`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workbench_dir: Option<PathBuf>,
    #[serde(default)]
    pub cheat_engine_lifecycle: CeLifecycle,
    #[serde(default)]
    pub cheat_engine_visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dma_root: Option<PathBuf>,
    /// `paired` (default) or `host`.
    #[serde(default = "default_dma_launch")]
    pub dma_launch: String,
    #[serde(default = "default_dma_transport")]
    pub dma_transport: String,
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
            root: None,
            workbench_dir: None,
            cheat_engine_lifecycle: CeLifecycle::Session,
            cheat_engine_visible: false,
            remote_endpoint: None,
            dma_root: None,
            dma_launch: default_dma_launch(),
            dma_transport: "agent".into(),
            menu_template: None,
            menu_template_hash: None,
            profile: None,
        }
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
}
