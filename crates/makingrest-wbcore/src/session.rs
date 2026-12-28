//! The per-run workbench session file: what binary and process this run targets, the
//! selected module, and the engine/anti-cheat/admin facts. Rewritten atomically.

use crate::error::{TypedFailure, WbResult, now_ms};
use crate::ids::BinaryId;
use crate::mode::Mode;
use crate::provider::{AttemptStage, BridgeConfig, ProviderAttempt, ProviderId};
use crate::taxonomy::{AdminStatus, AntiCheatClass, EngineFamily, Fact};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Session schema understood by this build.
pub const SESSION_SCHEMA: u32 = 1;

/// Identity of the target binary the run is keyed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryInfo {
    pub path: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_base: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pe_timestamp: Option<u32>,
}

impl BinaryInfo {
    pub fn binary_id(&self) -> BinaryId {
        BinaryId::new(&self.sha256)
    }
}

/// The running target process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub pid: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
}

/// The memory provider chosen for one target process in one run, and its last attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetProvider {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub pid: u32,
    /// Tells the process apart from a later owner of its pid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_time: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_id: Option<String>,
    /// `None` means nothing was chosen, so the process provider is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<ProviderId>,
    /// The last attempt with any provider, not only the selected one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt: Option<ProviderAttempt>,
    /// The fingerprint of the bridge settings the last attempt used, if it used any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_bridge: Option<String>,
}

/// State saved under `<workbench_dir>/session.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkbenchSession {
    pub schema: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<BinaryInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<ProcessInfo>,
    /// Provider choices by target. Read them through the methods, which match the target.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<TargetProvider>,
    #[serde(default)]
    pub root_kind: String,
    #[serde(default)]
    pub engine: Fact<EngineFamily>,
    #[serde(default)]
    pub anti_cheat: Fact<AntiCheatClass>,
    #[serde(default)]
    pub admin: Fact<AdminStatus>,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub updated_at: u64,
}

impl WorkbenchSession {
    pub fn new(mode: Mode) -> Self {
        Self {
            schema: SESSION_SCHEMA,
            run_id: std::env::var("MAKINGREST_RUN_ID").ok(),
            mode,
            binary: None,
            process: None,
            providers: Vec::new(),
            root_kind: String::new(),
            engine: Fact::inferred(EngineFamily::Unknown),
            anti_cheat: Fact::inferred(AntiCheatClass::Unknown),
            admin: Fact::inferred(AdminStatus::Unknown),
            revision: 0,
            updated_at: now_ms(),
        }
    }

    pub fn touch(&mut self) {
        self.revision = self.revision.saturating_add(1);
        self.updated_at = now_ms();
    }

    pub fn set_binary(&mut self, binary: BinaryInfo) {
        self.binary = Some(binary);
        self.touch();
    }

    /// Binds the session to a process. Provider choices for an earlier owner of its pid are
    /// dropped, as are those for the pid when either start time is unknown.
    pub fn set_process(&mut self, process: ProcessInfo) {
        self.providers.retain(|p| {
            p.pid != process.pid || (p.start_time.is_some() && p.start_time == process.start_time)
        });
        self.process = Some(process);
        self.touch();
    }

    /// The provider chosen for the current target. `None` means process.
    pub fn selected_provider(&self) -> Option<ProviderId> {
        self.target_provider()?.selected
    }

    /// The last provider attempt on the current target.
    pub fn last_attempt(&self) -> Option<&ProviderAttempt> {
        self.target_provider()?.last_attempt.as_ref()
    }

    /// The last attempt when it still tells something about `provider`. An attempt with other
    /// bridge settings does not, nor does one that stopped at the settings, since the caller
    /// has checked them again.
    pub fn attempt_with(
        &self,
        provider: ProviderId,
        bridge: Option<&BridgeConfig>,
    ) -> Option<&ProviderAttempt> {
        let entry = self.target_provider()?;
        let attempt = entry.last_attempt.as_ref()?;
        let same_settings = match provider {
            ProviderId::Process => true,
            ProviderId::ConfiguredBridge => bridge
                .and_then(BridgeConfig::fingerprint)
                .is_some_and(|now| entry.last_bridge.as_ref() == Some(&now)),
        };
        (attempt.provider == provider && attempt.stage != AttemptStage::Configure && same_settings)
            .then_some(attempt)
    }

    /// Chooses the provider for the current target. This does not claim that it works.
    pub fn select_provider(&mut self, provider: ProviderId) -> WbResult<()> {
        self.target_provider_mut()?.selected = Some(provider);
        self.touch();
        Ok(())
    }

    /// Records an attempt on the current target, and the bridge settings it used, without
    /// changing the selection.
    pub fn record_attempt(
        &mut self,
        attempt: ProviderAttempt,
        bridge: Option<&BridgeConfig>,
    ) -> WbResult<()> {
        let entry = self.target_provider_mut()?;
        entry.last_attempt = Some(attempt);
        entry.last_bridge = bridge.and_then(BridgeConfig::fingerprint);
        self.touch();
        Ok(())
    }

    /// Whether `entry` belongs to this run and exactly the current target.
    fn is_current(&self, entry: &TargetProvider) -> bool {
        self.process.as_ref().is_some_and(|process| {
            entry.run_id == self.run_id
                && entry.pid == process.pid
                && entry.start_time == process.start_time
                && entry.binary_id.as_ref() == self.binary.as_ref().map(|b| &b.sha256)
        })
    }

    fn target_provider(&self) -> Option<&TargetProvider> {
        self.providers.iter().find(|p| self.is_current(p))
    }

    /// The current target's entry, added when it has none.
    fn target_provider_mut(&mut self) -> WbResult<&mut TargetProvider> {
        let Some(process) = &self.process else {
            return Err(TypedFailure::new(
                "SessionNoProcess",
                "the session has no target process",
                "run `makingrest-wb session attach --pid <pid>` first",
            ));
        };
        let index = match self.providers.iter().position(|p| self.is_current(p)) {
            Some(index) => index,
            None => {
                self.providers.push(TargetProvider {
                    run_id: self.run_id.clone(),
                    pid: process.pid,
                    start_time: process.start_time,
                    binary_id: self.binary.as_ref().map(|b| b.sha256.clone()),
                    selected: None,
                    last_attempt: None,
                    last_bridge: None,
                });
                self.providers.len() - 1
            }
        };
        Ok(&mut self.providers[index])
    }

    /// Loads a session, or `None` when the file does not exist yet. A newer schema is a
    /// typed failure rather than a guess.
    pub fn load(path: &Path) -> Result<Option<Self>, TypedFailure> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(TypedFailure::new(
                    "SessionReadFailed",
                    format!("could not read session {}: {e}", path.display()),
                    "check the workbench folder permissions",
                ));
            }
        };
        let session: Self = serde_json::from_str(&text).map_err(|e| {
            TypedFailure::new(
                "SessionInvalid",
                format!("session {} is not valid JSON: {e}", path.display()),
                "delete session.json and run `makingrest-wb session init` again",
            )
        })?;
        if session.schema > SESSION_SCHEMA {
            return Err(TypedFailure::new(
                "SessionSchemaTooNew",
                format!(
                    "session schema {} is newer than supported {}",
                    session.schema, SESSION_SCHEMA
                ),
                "update MakingRest or delete session.json and re-init",
            ));
        }
        Ok(Some(session))
    }

    /// Writes via a temp file and rename so a crash never leaves half a session.
    pub fn save(&mut self, path: &Path) -> Result<(), TypedFailure> {
        self.touch();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                TypedFailure::new(
                    "SessionWriteFailed",
                    format!("could not create {}: {e}", parent.display()),
                    "check that the workbench folder is writable",
                )
            })?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| {
            TypedFailure::new(
                "SessionWriteFailed",
                format!("could not encode session: {e}"),
                "report this as a bug",
            )
        })?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text + "\n").map_err(|e| {
            TypedFailure::new(
                "SessionWriteFailed",
                format!("could not write {}: {e}", tmp.display()),
                "check that the workbench folder is writable",
            )
        })?;
        std::fs::rename(&tmp, path).map_err(|e| {
            TypedFailure::new(
                "SessionWriteFailed",
                format!("could not replace {}: {e}", path.display()),
                "close anything holding session.json and try again",
            )
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{AttemptOutcome, AttemptStage, ProviderStatus};

    const BRIDGE: ProviderId = ProviderId::ConfiguredBridge;

    fn bridge(args: &[&str]) -> BridgeConfig {
        let config = serde_json::json!({"executable": "C:\\bridge.exe", "args": args});
        serde_json::from_value(config).unwrap()
    }

    fn process(pid: u32, start_time: Option<u64>) -> ProcessInfo {
        ProcessInfo {
            pid,
            name: "game.exe".into(),
            start_time,
            arch: None,
        }
    }

    fn binary(byte: &str) -> BinaryInfo {
        BinaryInfo {
            path: "game.exe".into(),
            sha256: byte.repeat(32),
            size: 10,
            arch: None,
            image_base: None,
            pe_timestamp: None,
        }
    }

    /// A session in `run-a` on pid 42 with the bridge selected and one attempt recorded.
    fn bridged(start_time: Option<u64>) -> WorkbenchSession {
        let mut session = WorkbenchSession::new(Mode::External);
        session.run_id = Some("run-a".into());
        session.set_process(process(42, start_time));
        session.set_binary(binary("ab"));
        session.select_provider(BRIDGE).unwrap();
        session
            .record_attempt(
                ProviderAttempt::new(BRIDGE, AttemptStage::Read, None),
                Some(&bridge(&[])),
            )
            .unwrap();
        assert_eq!(session.selected_provider(), Some(BRIDGE));
        session
    }

    fn reload(session: &mut WorkbenchSession) -> WorkbenchSession {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        session.save(&path).unwrap();
        WorkbenchSession::load(&path).unwrap().unwrap()
    }

    fn assert_nothing_chosen(session: &WorkbenchSession) {
        assert_eq!(session.selected_provider(), None);
        assert_eq!(session.last_attempt(), None);
    }

    #[test]
    fn a_provider_choice_stays_with_its_run_and_target() {
        let mut session = reload(&mut bridged(Some(100)));
        assert_eq!(session.selected_provider(), Some(BRIDGE));
        assert_eq!(
            session.last_attempt().unwrap().status(),
            ProviderStatus::Validated
        );

        let mut other_run = session.clone();
        other_run.run_id = Some("run-b".into());
        assert_nothing_chosen(&other_run);
        other_run.run_id = None;
        assert_nothing_chosen(&other_run);

        let mut other_binary = session.clone();
        other_binary.set_binary(binary("cd"));
        assert_nothing_chosen(&other_binary);

        // Another target has its own choice, and the first keeps the bridge.
        session.set_process(process(43, Some(100)));
        assert_nothing_chosen(&session);
        session.select_provider(ProviderId::Process).unwrap();
        let mut session = reload(&mut session);
        assert_eq!(session.selected_provider(), Some(ProviderId::Process));
        session.set_process(process(42, Some(100)));
        assert_eq!(session.selected_provider(), Some(BRIDGE));

        session.process = None;
        assert_nothing_chosen(&session);
        let err = session.select_provider(BRIDGE).unwrap_err();
        assert_eq!(err.code, "SessionNoProcess");
    }

    #[test]
    fn a_reused_pid_never_inherits_a_provider_choice() {
        for (before, after) in [
            (Some(100), Some(200)),
            (Some(100), None),
            (None, Some(200)),
            (None, None),
        ] {
            let mut session = reload(&mut bridged(before));
            // The saved choice holds until the session is bound to a process again.
            assert_eq!(session.selected_provider(), Some(BRIDGE));
            session.set_process(process(42, after));
            assert_nothing_chosen(&session);
            assert!(session.providers.is_empty(), "{before:?} to {after:?}");
        }

        // The start time alone keeps them apart, even if the process is set directly.
        let mut session = bridged(Some(100));
        session.process = Some(process(42, Some(200)));
        assert_nothing_chosen(&session);

        // Attaching to the same process again keeps the choice.
        let mut session = bridged(Some(100));
        session.set_process(process(42, Some(100)));
        assert_eq!(session.selected_provider(), Some(BRIDGE));
    }

    #[test]
    fn a_session_without_providers_loads_with_nothing_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let legacy = r#"{"schema":1,"mode":"external","process":{"pid":42,"start_time":100}}"#;
        std::fs::write(&path, legacy).unwrap();
        let mut session = WorkbenchSession::load(&path).unwrap().unwrap();
        assert_nothing_chosen(&session);
        assert_eq!(
            session.selected_provider().unwrap_or_default(),
            ProviderId::Process
        );
        session.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("providers"), "{text}");
    }

    #[test]
    fn attempts_keep_their_status_and_leave_the_selection_alone() {
        let failure = |code: &str| Some(TypedFailure::new(code, "message", "fix"));
        for (stage, error, status) in [
            (AttemptStage::Read, None, ProviderStatus::Validated),
            (AttemptStage::Handshake, None, ProviderStatus::Unprobed),
            (
                AttemptStage::Read,
                failure("ReadFailed"),
                ProviderStatus::Failed,
            ),
            (
                AttemptStage::Open,
                failure("Unsupported"),
                ProviderStatus::Unsupported,
            ),
            (
                AttemptStage::Configure,
                failure("BridgeNotConfigured"),
                ProviderStatus::NotConfigured,
            ),
        ] {
            let mut session = bridged(Some(100));
            let attempt = ProviderAttempt::new(BRIDGE, stage, error);
            session.record_attempt(attempt.clone(), None).unwrap();
            let loaded = reload(&mut session);
            assert_eq!(loaded.last_attempt(), Some(&attempt));
            assert_eq!(loaded.last_attempt().unwrap().status(), status);
            assert_eq!(loaded.selected_provider(), Some(BRIDGE));
        }

        // An attempt alone selects nothing.
        let mut session = WorkbenchSession::new(Mode::External);
        session.set_process(process(42, Some(100)));
        let attempt = ProviderAttempt::new(BRIDGE, AttemptStage::Read, None);
        assert_eq!(attempt.outcome, AttemptOutcome::Succeeded);
        session.record_attempt(attempt, None).unwrap();
        assert_eq!(session.selected_provider(), None);
        assert!(session.last_attempt().is_some());
    }

    #[test]
    fn an_attempt_counts_only_for_the_bridge_settings_it_used() {
        let session = reload(&mut bridged(Some(100)));
        let with = |config: Option<&BridgeConfig>| session.attempt_with(BRIDGE, config);
        assert_eq!(with(Some(&bridge(&[]))), session.last_attempt());
        assert_eq!(with(Some(&bridge(&["other"]))), None);
        assert_eq!(with(None), None);
        assert_eq!(session.attempt_with(ProviderId::Process, None), None);

        // A session saved before settings were recorded cannot tell which ones it used.
        let mut old = session.clone();
        old.providers[0].last_bridge = None;
        assert_eq!(old.attempt_with(BRIDGE, Some(&bridge(&[]))), None);

        // Process access has no settings, so the bridge ones do not matter to it.
        let attempt = ProviderAttempt::new(ProviderId::Process, AttemptStage::Read, None);
        old.record_attempt(attempt, None).unwrap();
        assert!(old.attempt_with(ProviderId::Process, None).is_some());
    }

    #[test]
    fn session_round_trips_and_rejects_a_newer_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        assert!(WorkbenchSession::load(&path).unwrap().is_none());
        let mut session = WorkbenchSession::new(Mode::External);
        session.set_binary(BinaryInfo {
            path: "game.exe".into(),
            sha256: "ab".repeat(32),
            size: 10,
            arch: Some("x64".into()),
            image_base: Some(0x140000000),
            pe_timestamp: None,
        });
        session.save(&path).unwrap();
        let loaded = WorkbenchSession::load(&path).unwrap().unwrap();
        assert_eq!(loaded.binary.unwrap().sha256, "ab".repeat(32));
        assert_eq!(loaded.revision, session.revision);

        let mut text: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        text["schema"] = 99.into();
        std::fs::write(&path, text.to_string()).unwrap();
        let err = WorkbenchSession::load(&path).unwrap_err();
        assert_eq!(err.code, "SessionSchemaTooNew");
    }
}
