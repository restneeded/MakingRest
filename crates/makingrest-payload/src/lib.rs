//! The bundled payload: one manifest at the install root, resolved by id, verified lazily.
//!
//! Nothing else asks whether a tool exists or searches `PATH`. `Payload::resolve(id)` is
//! the single place an id becomes a path. The manifest is parsed once (it is small); a
//! tool's file or tree is hashed only on its first use in a process, then remembered.

pub mod fetch;
pub mod manifest;
pub mod pins;
pub mod root;
pub mod verify;

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub use manifest::{Entry, EntryKind, EntrySource, Manifest};
pub use pins::{PinEntry, Pins};
pub use verify::{sha256_file, sha256_tree};

/// The manifest schema this build understands.
pub const MANIFEST_SCHEMA: u32 = 1;
/// The only tree digest this build writes and accepts.
pub const TREE_DIGEST: &str = "sha256-tree-v1";

/// A typed payload failure. Every variant carries a concrete repair in `fix`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PayloadError {
    NotInstalled {
        root: PathBuf,
        fix: String,
    },
    ManifestInvalid {
        path: PathBuf,
        reason: String,
    },
    UnsupportedSchema {
        found: u32,
        supported: u32,
    },
    UnknownTool {
        tool: String,
        fix: String,
    },
    MissingFile {
        tool: String,
        path: PathBuf,
        fix: String,
    },
    HashMismatch {
        tool: String,
        expected: String,
        actual: String,
        fix: String,
    },
    Io {
        tool: String,
        path: PathBuf,
        reason: String,
    },
    FetchFailed {
        tool: String,
        url: String,
        reason: String,
        substitute: Option<String>,
    },
}

impl PayloadError {
    /// The stable machine code for this failure.
    pub fn code(&self) -> &'static str {
        match self {
            PayloadError::NotInstalled { .. } => "PayloadNotInstalled",
            PayloadError::ManifestInvalid { .. } => "ManifestInvalid",
            PayloadError::UnsupportedSchema { .. } => "ManifestSchemaUnsupported",
            PayloadError::UnknownTool { .. } => "UnknownTool",
            PayloadError::MissingFile { .. } => "PayloadMissingFile",
            PayloadError::HashMismatch { .. } => "PayloadHashMismatch",
            PayloadError::Io { .. } => "PayloadIoFailed",
            PayloadError::FetchFailed { .. } => "PayloadFetchFailed",
        }
    }

    /// The repair text.
    pub fn fix(&self) -> &str {
        match self {
            PayloadError::NotInstalled { fix, .. }
            | PayloadError::UnknownTool { fix, .. }
            | PayloadError::MissingFile { fix, .. }
            | PayloadError::HashMismatch { fix, .. } => fix,
            PayloadError::FetchFailed { .. } => "repair or reinstall the MakingRest payload",
            _ => "reinstall MakingRest so the bundled payload matches its manifest",
        }
    }
}

impl std::fmt::Display for PayloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PayloadError::NotInstalled { root, fix } => {
                write!(
                    f,
                    "no payload manifest under {} (fix: {fix})",
                    root.display()
                )
            }
            PayloadError::ManifestInvalid { path, reason } => {
                write!(f, "invalid payload manifest {}: {reason}", path.display())
            }
            PayloadError::UnsupportedSchema { found, supported } => write!(
                f,
                "payload manifest schema {found} is newer than supported schema {supported}"
            ),
            PayloadError::UnknownTool { tool, fix } => {
                write!(f, "no payload entry named {tool} (fix: {fix})")
            }
            PayloadError::MissingFile { tool, path, fix } => {
                write!(
                    f,
                    "payload entry {tool} is missing {} (fix: {fix})",
                    path.display()
                )
            }
            PayloadError::HashMismatch {
                tool,
                expected,
                actual,
                fix,
            } => write!(
                f,
                "payload entry {tool} does not match the manifest: expected {expected}, got {actual} (fix: {fix})"
            ),
            PayloadError::Io { tool, path, reason } => {
                write!(
                    f,
                    "could not read payload entry {tool} at {}: {reason}",
                    path.display()
                )
            }
            PayloadError::FetchFailed {
                tool,
                url,
                reason,
                substitute,
            } => {
                let sub = substitute
                    .as_deref()
                    .map(|s| format!(" or use bundled substitute {s}"))
                    .unwrap_or_default();
                write!(
                    f,
                    "could not fetch payload entry {tool} from {url}: {reason}{sub}"
                )
            }
        }
    }
}

impl std::error::Error for PayloadError {}

/// A resolved entry: the executable or directory path, its version and metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolved {
    pub id: String,
    pub version: String,
    pub protocol: Option<u32>,
    /// The entry file (a file entry's path, or a tree's declared entry inside it).
    pub path: PathBuf,
    /// A tree entry's root folder, or the file itself for a file entry.
    pub root: PathBuf,
    pub run: Vec<String>,
    pub runtime: Vec<String>,
}

/// The payload at an install root. Holds the parsed manifest and the per-process verified
/// set; no tool tree is touched until `resolve` names it.
#[derive(Debug)]
pub struct Payload {
    install_root: PathBuf,
    payload_dir: PathBuf,
    manifest: Manifest,
    verified: Mutex<HashSet<String>>,
    cache_root: Option<PathBuf>,
}

impl Payload {
    /// Opens the payload under `root`, which may be the install root (holding `payload/`)
    /// or the `payload` directory itself.
    pub fn open(root: &Path) -> Result<Self, PayloadError> {
        let manifest_path =
            root::manifest_path(root).ok_or_else(|| PayloadError::NotInstalled {
                root: root.to_path_buf(),
                fix: "install MakingRest or set MAKINGREST_ROOT to the install root".into(),
            })?;
        let text = std::fs::read_to_string(&manifest_path).map_err(|e| PayloadError::Io {
            tool: "manifest".into(),
            path: manifest_path.clone(),
            reason: e.to_string(),
        })?;
        let manifest = Manifest::parse(&text).map_err(|reason| PayloadError::ManifestInvalid {
            path: manifest_path.clone(),
            reason,
        })?;
        if manifest.schema > MANIFEST_SCHEMA {
            return Err(PayloadError::UnsupportedSchema {
                found: manifest.schema,
                supported: MANIFEST_SCHEMA,
            });
        }
        let payload_dir = manifest_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| root.to_path_buf());
        let install_root = if payload_dir.file_name().is_some_and(|n| n == "payload") {
            payload_dir
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| payload_dir.clone())
        } else {
            root.to_path_buf()
        };
        Ok(Self {
            install_root,
            payload_dir,
            manifest,
            verified: Mutex::new(HashSet::new()),
            cache_root: None,
        })
    }

    /// Opens the payload discovered from `MAKINGREST_ROOT` or the running executable.
    pub fn discover() -> Result<Self, PayloadError> {
        if let Some(root) = root::env_root() {
            return Self::open(&root);
        }
        if let Some(root) = root::exe_root() {
            return Self::open(&root);
        }
        Err(PayloadError::NotInstalled {
            root: root::default_install_root(),
            fix: "install MakingRest or set MAKINGREST_ROOT to the install root".into(),
        })
    }

    pub fn install_root(&self) -> &Path {
        &self.install_root
    }

    pub fn payload_dir(&self) -> &Path {
        &self.payload_dir
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Overrides the cache folder for fetched entries and verification stamps.
    pub fn with_cache_root(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cache_root = Some(dir.into());
        self
    }

    pub fn cache_root(&self) -> PathBuf {
        self.cache_root
            .clone()
            .unwrap_or_else(fetch::default_cache_root)
    }

    /// Turns an id into its verified path. The first call for an id hashes the file or
    /// tree; later calls in the same process reuse the result.
    pub fn resolve(&self, id: &str) -> Result<Resolved, PayloadError> {
        let entry = self.entry(id)?;
        let already = self
            .verified
            .lock()
            .map(|set| set.contains(id))
            .unwrap_or(false);
        if entry.source == EntrySource::Fetch && !already {
            // Fetched entries live in the cache and are verified there.
            let path = fetch::ensure_fetched(self, id, &entry)?;
            self.mark_verified(id);
            return Ok(self.resolved_from(id, &entry, path.clone(), path));
        }
        let path = self.entry_path(id, &entry)?;
        if !already {
            verify::verify_entry(id, &entry, &self.payload_dir)?;
            self.mark_verified(id);
        }
        let root = if entry.kind == EntryKind::Tree {
            self.payload_dir.join(&entry.path)
        } else {
            path.parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| path.clone())
        };
        let entry_path = self.entry_path(id, &entry)?;
        Ok(Resolved {
            id: id.to_string(),
            version: entry.version.clone(),
            protocol: entry.protocol,
            path: entry_path,
            root,
            run: entry.run.clone(),
            runtime: entry.runtime.clone(),
        })
    }

    /// Verifies an entry now, even if it was resolved before in this process.
    pub fn verify(&self, id: &str) -> Result<Resolved, PayloadError> {
        if let Ok(mut set) = self.verified.lock() {
            set.remove(id);
        }
        self.resolve(id)
    }

    /// Verifies every entry without running any of them.
    pub fn verify_all(&self) -> Vec<(String, Result<Resolved, PayloadError>)> {
        self.manifest
            .entries
            .keys()
            .map(|id| (id.clone(), self.verify(id)))
            .collect()
    }

    pub fn entry(&self, id: &str) -> Result<Entry, PayloadError> {
        self.manifest
            .entries
            .get(id)
            .cloned()
            .ok_or_else(|| PayloadError::UnknownTool {
                tool: id.to_string(),
                fix: "use `makingrest-wb payload list` to see the bundled ids".into(),
            })
    }

    /// The declared entry path for an id, without hashing anything.
    pub fn entry_path(&self, id: &str, entry: &Entry) -> Result<PathBuf, PayloadError> {
        let path = self.payload_dir.join(&entry.path);
        if !path.exists() {
            return Err(PayloadError::MissingFile {
                tool: id.to_string(),
                path,
                fix: "reinstall MakingRest or run `makingrest-wb payload verify`".into(),
            });
        }
        let entry_rel = if entry.entry.is_empty() {
            &entry.path
        } else {
            &entry.entry
        };
        let entry_path = self.payload_dir.join(entry_rel);
        if !entry_path.exists() {
            return Err(PayloadError::MissingFile {
                tool: id.to_string(),
                path: entry_path,
                fix: "reinstall MakingRest or run `makingrest-wb payload verify`".into(),
            });
        }
        Ok(entry_path)
    }

    pub fn entry_root(&self, entry: &Entry) -> PathBuf {
        self.payload_dir.join(&entry.path)
    }

    fn mark_verified(&self, id: &str) {
        if let Ok(mut set) = self.verified.lock() {
            set.insert(id.to_string());
        }
    }

    fn resolved_from(&self, id: &str, entry: &Entry, path: PathBuf, root: PathBuf) -> Resolved {
        Resolved {
            id: id.to_string(),
            version: entry.version.clone(),
            protocol: entry.protocol,
            path,
            root,
            run: entry.run.clone(),
            runtime: entry.runtime.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_digest_changes_when_a_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("a.txt"), b"one").unwrap();
        std::fs::write(dir.path().join("sub/b.txt"), b"two").unwrap();
        let (digest, bytes) = sha256_tree(dir.path()).unwrap();
        assert_eq!(bytes, 6);
        assert_eq!(digest.len(), 64);
        std::fs::write(dir.path().join("a.txt"), b"changed").unwrap();
        let (changed, _) = sha256_tree(dir.path()).unwrap();
        assert_ne!(digest, changed);
    }

    #[test]
    fn runtime_logs_and_stamps_are_not_part_of_the_tree_digest() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tool.exe"), b"tool").unwrap();
        let (before, _) = sha256_tree(dir.path()).unwrap();
        std::fs::write(dir.path().join("tool.log"), b"log").unwrap();
        std::fs::write(dir.path().join(".makingrest-stamp"), b"x").unwrap();
        let (after, _) = sha256_tree(dir.path()).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn sha256_of_known_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"abc").unwrap();
        let (hash, len) = sha256_file(&path).unwrap();
        assert_eq!(len, 3);
        assert_eq!(
            hash,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
