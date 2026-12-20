//! `payload/pins.toml`: the one table that says what ships, where it comes from, and how
//! it is staged. `scripts/build-payload.ps1` stages it and `makingrest-wb payload
//! manifest` turns the staged tree into `manifest.json`.

use crate::manifest::{EntryKind, EntrySource};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pins {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default)]
    pub payload_revision: Option<u32>,
    #[serde(default)]
    pub entries: BTreeMap<String, PinEntry>,
}

fn default_schema() -> u32 {
    1
}

/// One row of `pins.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinEntry {
    pub version: Option<String>,
    pub protocol: Option<u32>,
    pub kind: EntryKind,
    /// Where the staged entry lives relative to `payload/`.
    pub path: String,
    /// The launcher or directory inside `path` that consumers resolve.
    #[serde(default)]
    pub entry: String,
    #[serde(default)]
    pub source: Option<EntrySource>,
    /// Download URL for tree/file rows staged by `build-payload.ps1`.
    pub url: Option<String>,
    /// Download archive file name kept in the payload cache.
    pub archive: Option<String>,
    /// Number of leading folders to strip when extracting a zip/tar.
    #[serde(default)]
    pub strip: Option<u32>,
    /// SHA-256 of the downloaded archive.
    pub sha256: Option<String>,
    /// Download size in bytes.
    pub size: Option<u64>,
    /// A bundled alternative when a fetch fails.
    pub substitute: Option<String>,
    /// Built by the workspace rather than downloaded.
    #[serde(default)]
    pub built: bool,
    #[serde(default)]
    pub runtime: Vec<String>,
    #[serde(default)]
    pub run: Vec<String>,
}

impl Pins {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        let pins: Pins = toml::from_str(&text)
            .map_err(|e| format!("{} is not valid pins TOML: {e}", path.display()))?;
        if pins.schema != 1 {
            return Err(format!("unsupported pins schema {}", pins.schema));
        }
        for (id, pin) in &pins.entries {
            if pin.path.is_empty() {
                return Err(format!("pin {id} has no path"));
            }
            if pin.kind == EntryKind::Tree && pin.entry.is_empty() {
                return Err(format!("tree pin {id} needs an entry inside the tree"));
            }
        }
        Ok(pins)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tree_pin_needs_its_entry() {
        let text = r#"
schema = 1
[entries.x]
kind = "tree"
path = "tools/x"
"#;
        let pins: Pins = toml::from_str(text).unwrap();
        assert!(pins.entries["x"].entry.is_empty());
    }
}
