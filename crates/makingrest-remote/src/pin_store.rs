//! Pairing records on disk. The harness keeps `%LOCALAPPDATA%\MakingRest\remote\<device>.json`
//! (plus `current.txt` pointing at the active device). The agent keeps
//! `%LOCALAPPDATA%\MakingRest\Agent\pairing.json`.

use crate::crypto::TlsIdentity;
use base64::Engine;
use makingrest_wbcore::TypedFailure;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn unb64(text: &str) -> Result<Vec<u8>, TypedFailure> {
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|e| {
            TypedFailure::new(
                "PairingFileInvalid",
                format!("pairing file has invalid base64: {e}"),
                "delete the pairing file and pair again",
            )
        })
}

/// The harness's record of one paired agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessPairing {
    pub device_id: String,
    pub endpoint: String,
    pub server_cert_der: String,
    pub server_fingerprint: String,
    pub client_cert_der: String,
    pub client_key_der: String,
    pub client_fingerprint: String,
    pub agent_version: String,
    pub protocol: u32,
    pub paired_at: u64,
}

impl HarnessPairing {
    pub fn client_identity(&self) -> Result<TlsIdentity, TypedFailure> {
        Ok(TlsIdentity::from_parts(
            unb64(&self.client_cert_der)?,
            unb64(&self.client_key_der)?,
        ))
    }

    pub fn server_cert(&self) -> Result<Vec<u8>, TypedFailure> {
        unb64(&self.server_cert_der)
    }
}

/// The agent's pairing state, including its own certificate/key so it survives restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPairing {
    pub device_id: String,
    pub client_fingerprint: String,
    pub client_cert_der: String,
    pub server_cert_der: String,
    pub server_key_der: String,
    pub server_fingerprint: String,
    pub agent_version: String,
    pub protocol: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    pub paired_at: u64,
}

impl AgentPairing {
    pub fn identity(&self) -> Result<TlsIdentity, TypedFailure> {
        Ok(TlsIdentity::from_parts(
            unb64(&self.server_cert_der)?,
            unb64(&self.server_key_der)?,
        ))
    }

    pub fn client_cert(&self) -> Result<Vec<u8>, TypedFailure> {
        unb64(&self.client_cert_der)
    }
}

pub fn encode_der(bytes: &[u8]) -> String {
    b64(bytes)
}

/// Harness pairing directory.
pub fn harness_pairing_dir() -> PathBuf {
    makingrest_wbcore::state_dir().join("remote")
}

/// The agent install folder (`%LOCALAPPDATA%\MakingRest\Agent`).
pub fn agent_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(local).join("MakingRest").join("Agent");
    }
    makingrest_wbcore::state_dir().join("Agent")
}

pub fn default_agent_pairing_path() -> PathBuf {
    agent_dir().join("pairing.json")
}

pub fn save_json<T: Serialize>(path: &Path, value: &T) -> Result<(), TypedFailure> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            TypedFailure::new(
                "PairingWriteFailed",
                format!("could not create {}: {e}", parent.display()),
                "check that the folder is writable",
            )
        })?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|e| {
        TypedFailure::new("PairingWriteFailed", e.to_string(), "report this as a bug")
    })?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text + "\n").map_err(|e| {
        TypedFailure::new(
            "PairingWriteFailed",
            format!("could not write {}: {e}", tmp.display()),
            "check that the folder is writable",
        )
    })?;
    std::fs::rename(&tmp, path).map_err(|e| {
        TypedFailure::new(
            "PairingWriteFailed",
            format!("could not replace {}: {e}", path.display()),
            "close anything holding the pairing file",
        )
    })
}

pub fn save_harness_pairing(pairing: &HarnessPairing) -> Result<PathBuf, TypedFailure> {
    let dir = harness_pairing_dir();
    let path = dir.join(format!("{}.json", pairing.device_id));
    save_json(&path, pairing)?;
    std::fs::write(dir.join("current.txt"), &pairing.device_id).map_err(|e| {
        TypedFailure::new(
            "PairingWriteFailed",
            format!("could not record the active device: {e}"),
            "check that the folder is writable",
        )
    })?;
    Ok(path)
}

/// Loads the active pairing (or the one for a given device id).
pub fn load_harness_pairing(
    device_id: Option<&str>,
) -> Result<Option<HarnessPairing>, TypedFailure> {
    let dir = harness_pairing_dir();
    let id = match device_id {
        Some(id) => id.to_string(),
        None => match std::fs::read_to_string(dir.join("current.txt")) {
            Ok(text) => text.trim().to_string(),
            Err(_) => return Ok(None),
        },
    };
    if id.is_empty() {
        return Ok(None);
    }
    let path = dir.join(format!("{id}.json"));
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(TypedFailure::new(
                "PairingReadFailed",
                format!("could not read {}: {e}", path.display()),
                "delete the pairing file and pair again",
            ));
        }
    };
    serde_json::from_str(&text).map(Some).map_err(|e| {
        TypedFailure::new(
            "PairingFileInvalid",
            format!("{} is not a valid pairing file: {e}", path.display()),
            "delete the pairing file and pair again",
        )
    })
}

/// Loads a pairing whose endpoint matches `endpoint`, or the active pairing when no
/// endpoint is given.
pub fn load_pairing_for(endpoint: Option<&str>) -> Result<Option<HarnessPairing>, TypedFailure> {
    match endpoint {
        None => load_harness_pairing(None),
        Some(want) => {
            let dir = harness_pairing_dir();
            let want = crate::client::normalize_endpoint(want);
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().is_some_and(|e| e == "json")
                        && let Ok(text) = std::fs::read_to_string(&path)
                        && let Ok(p) = serde_json::from_str::<HarnessPairing>(&text)
                        && (p.endpoint == want || p.endpoint == endpoint.unwrap_or_default())
                    {
                        return Ok(Some(p));
                    }
                }
            }
            // Fall back to the active pairing: the caller may be overriding the endpoint
            // (for example after a DHCP change) with the same agent.
            load_harness_pairing(None)
        }
    }
}

pub fn save_agent_pairing(path: &Path, pairing: &AgentPairing) -> Result<(), TypedFailure> {
    save_json(path, pairing)
}

/// Removes the harness-side pairing file and clears the active pointer if it named it.
pub fn remove_harness_pairing(device_id: &str) -> Result<(), TypedFailure> {
    let dir = harness_pairing_dir();
    let path = dir.join(format!("{device_id}.json"));
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(TypedFailure::new(
                "PairingRemoveFailed",
                format!("could not remove {}: {e}", path.display()),
                "delete the pairing file manually",
            ));
        }
    }
    let current = dir.join("current.txt");
    if let Ok(text) = std::fs::read_to_string(&current)
        && text.trim() == device_id
    {
        let _ = std::fs::remove_file(&current);
    }
    Ok(())
}

pub fn load_agent_pairing(path: &Path) -> Result<Option<AgentPairing>, TypedFailure> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(TypedFailure::new(
                "PairingReadFailed",
                format!("could not read {}: {e}", path.display()),
                "check the agent folder permissions",
            ));
        }
    };
    serde_json::from_str(&text).map(Some).map_err(|e| {
        TypedFailure::new(
            "PairingFileInvalid",
            format!("{} is not valid pairing JSON: {e}", path.display()),
            "delete pairing.json and pair again",
        )
    })
}
