//! Manifest data and pins-driven manifest generation.

use crate::{MANIFEST_SCHEMA, PayloadError, TREE_DIGEST, pins::Pins, sha256_file, sha256_tree};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// How the installed entry is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    #[default]
    File,
    Tree,
}

/// Where the bytes come from. Every v1 row is `bundle`; `fetch` remains for repair or a
/// future tool that cannot ship.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EntrySource {
    #[default]
    Bundle,
    Fetch,
}

/// One payload entry. File entries carry `sha256`; tree entries carry `sha256_tree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<u32>,
    pub kind: EntryKind,
    pub path: String,
    #[serde(default)]
    pub entry: String,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest_alg: Option<String>,
    #[serde(default)]
    pub source: EntrySource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub substitute: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runtime: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run: Vec<String>,
}

/// Schema 1 payload manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema: u32,
    pub payload_version: String,
    pub target: String,
    pub generated_at: String,
    pub entries: BTreeMap<String, Entry>,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        let manifest: Manifest =
            serde_json::from_str(text).map_err(|e| format!("not valid manifest JSON: {e}"))?;
        if manifest.schema == 0 {
            return Err("manifest schema must be at least 1".into());
        }
        for (id, entry) in &manifest.entries {
            if entry.kind == EntryKind::Tree && entry.sha256_tree.is_none() {
                return Err(format!("tree entry {id} has no sha256_tree"));
            }
            if entry.kind == EntryKind::File && entry.sha256.is_none() {
                return Err(format!("file entry {id} has no sha256"));
            }
            if let Some(alg) = &entry.digest_alg
                && entry.kind == EntryKind::Tree
                && alg != TREE_DIGEST
            {
                return Err(format!("tree entry {id} uses unknown digest {alg}"));
            }
        }
        Ok(manifest)
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        Self::parse(&text)
    }

    pub fn write(&self, path: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, text + "\n")
            .map_err(|e| format!("could not write {}: {e}", path.display()))
    }

    /// Builds a manifest from `pins.toml` and the staged payload directory. Every entry
    /// must exist unless `allow_missing` is set.
    pub fn from_pins(
        pins: &Pins,
        stage_dir: &Path,
        package_version: &str,
        allow_missing: bool,
    ) -> Result<Self, PayloadError> {
        let payload_version = format!(
            "{package_version}+payload.{}",
            pins.payload_revision.unwrap_or(1)
        );
        let mut entries = BTreeMap::new();
        for (id, pin) in &pins.entries {
            let path = stage_dir.join(&pin.path);
            if !path.exists() {
                if allow_missing {
                    continue;
                }
                return Err(PayloadError::MissingFile {
                    tool: id.clone(),
                    path,
                    fix: "run scripts/build-payload.ps1 before generating the manifest".into(),
                });
            }
            let entry_rel = if pin.entry.is_empty() {
                pin.path.clone()
            } else {
                pin.entry.clone()
            };
            let entry_abs = stage_dir.join(&entry_rel);
            if !entry_abs.exists() {
                if allow_missing {
                    continue;
                }
                return Err(PayloadError::MissingFile {
                    tool: id.clone(),
                    path: entry_abs,
                    fix: "fix the pins.toml entry path or stage the tool again".into(),
                });
            }
            let (bytes, sha256, sha256_tree, digest_alg) = match pin.kind {
                EntryKind::File => {
                    let (hash, len) = sha256_file(&path).map_err(|e| PayloadError::Io {
                        tool: id.clone(),
                        path: path.clone(),
                        reason: e.to_string(),
                    })?;
                    (len, Some(hash), None, None)
                }
                EntryKind::Tree => {
                    if !path.is_dir() {
                        return Err(PayloadError::ManifestInvalid {
                            path,
                            reason: format!("entry {id} is marked tree but is not a directory"),
                        });
                    }
                    let (hash, len) = sha256_tree(&path).map_err(|e| PayloadError::Io {
                        tool: id.clone(),
                        path: path.clone(),
                        reason: e.to_string(),
                    })?;
                    (len, None, Some(hash), Some(TREE_DIGEST.to_string()))
                }
            };
            entries.insert(
                id.clone(),
                Entry {
                    version: pin
                        .version
                        .clone()
                        .unwrap_or_else(|| package_version.to_string()),
                    protocol: pin.protocol,
                    kind: pin.kind,
                    path: pin.path.clone(),
                    entry: entry_rel,
                    bytes,
                    sha256,
                    sha256_tree,
                    digest_alg,
                    source: pin.source.unwrap_or_default(),
                    url: pin.url.clone(),
                    substitute: pin.substitute.clone(),
                    runtime: pin.runtime.clone(),
                    run: pin.run.clone(),
                },
            );
        }
        Ok(Self {
            schema: MANIFEST_SCHEMA,
            payload_version,
            target: "x86_64-pc-windows-msvc".into(),
            generated_at: rfc3339_now(),
            entries,
        })
    }
}

fn rfc3339_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Civil date from Unix days (Howard Hinnant's algorithm).
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_round_trips() {
        let mut entries = BTreeMap::new();
        entries.insert(
            "wb".into(),
            Entry {
                version: "1.6.0".into(),
                protocol: None,
                kind: EntryKind::File,
                path: "bin/makingrest-wb.exe".into(),
                entry: "bin/makingrest-wb.exe".into(),
                bytes: 3,
                sha256: Some("abc".into()),
                sha256_tree: None,
                digest_alg: None,
                source: EntrySource::Bundle,
                url: None,
                substitute: None,
                runtime: vec![],
                run: vec![],
            },
        );
        let manifest = Manifest {
            schema: 1,
            payload_version: "1.6.0+payload.1".into(),
            target: "x86_64-pc-windows-msvc".into(),
            generated_at: "2026-12-20T00:00:00Z".into(),
            entries,
        };
        let text = serde_json::to_string(&manifest).unwrap();
        let parsed = Manifest::parse(&text).unwrap();
        assert_eq!(parsed, manifest);
    }

    #[test]
    fn a_newer_schema_is_reported_not_guessed() {
        let text =
            r#"{"schema":2,"payload_version":"x","target":"x","generated_at":"x","entries":{}}"#;
        let parsed = Manifest::parse(text).unwrap();
        assert_eq!(parsed.schema, 2);
    }

    #[test]
    fn timestamp_has_the_expected_shape() {
        let t = rfc3339_now();
        assert_eq!(t.len(), 20);
        assert!(t.ends_with('Z'));
        assert_eq!(&t[4..5], "-");
        assert_eq!(&t[10..11], "T");
    }
}
