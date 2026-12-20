//! The per-run workbench session file: what binary and process this run targets, the
//! selected module, and the engine/anti-cheat/admin facts. Rewritten atomically.

use crate::error::{TypedFailure, now_ms};
use crate::ids::BinaryId;
use crate::mode::Mode;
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

    pub fn set_process(&mut self, process: ProcessInfo) {
        self.process = Some(process);
        self.touch();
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
