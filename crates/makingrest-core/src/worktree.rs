//! A cheap fingerprint of the working directory, used to notice when nothing is changing.
//!
//! It hashes relative paths, sizes, and contents of files up to 1 MiB (larger files by
//! size and modification time), in sorted order. Build output and tool folders are
//! skipped: `.git`, `target`, `node_modules`, `__pycache__`, `.venv`, `dist`, and `build`.
//! It stops after 20,000 files and says so in the hash input, so a huge tree still gets a
//! stable answer.

use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

const SKIP_DIRS: [&str; 7] = [
    ".git",
    "target",
    "node_modules",
    "__pycache__",
    ".venv",
    "dist",
    "build",
];
const MAX_FILES: usize = 20_000;
const MAX_CONTENT_BYTES: u64 = 1024 * 1024;

/// A 16 hex digit hash of the tree under `root`.
pub fn tree_hash(root: &Path) -> String {
    let mut hasher = Sha256::new();
    let mut count = 0usize;
    walk(root, root, &mut hasher, &mut count);
    hasher
        .finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Hash of one file's bytes, or None when it cannot be read. Used to tell whether an edit
/// changed anything.
pub fn file_hash(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(
        Sha256::digest(&bytes)
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

fn walk(root: &Path, dir: &Path, hasher: &mut Sha256, count: &mut usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if *count >= MAX_FILES {
            hasher.update(b"[truncated]");
            return;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if kind.is_dir() {
            if SKIP_DIRS.contains(&entry.file_name().to_string_lossy().as_ref()) {
                continue;
            }
            walk(root, &path, hasher, count);
        } else if kind.is_file() {
            *count += 1;
            hasher.update(rel.as_bytes());
            hasher.update([0]);
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            hasher.update(meta.len().to_le_bytes());
            if meta.len() <= MAX_CONTENT_BYTES {
                if let Ok(bytes) = fs::read(&path) {
                    hasher.update(&bytes);
                }
            } else if let Ok(modified) = meta.modified() {
                let secs = modified
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                hasher.update(secs.to_le_bytes());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_changes_with_content_but_not_with_build_output() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "one").unwrap();
        let first = tree_hash(dir.path());
        assert_eq!(first, tree_hash(dir.path()));
        fs::create_dir(dir.path().join("target")).unwrap();
        fs::write(dir.path().join("target").join("out.bin"), "x").unwrap();
        assert_eq!(first, tree_hash(dir.path()));
        fs::write(dir.path().join("a.txt"), "two").unwrap();
        assert_ne!(first, tree_hash(dir.path()));
        assert!(file_hash(&dir.path().join("a.txt")).is_some());
        assert!(file_hash(&dir.path().join("missing.txt")).is_none());
    }
}
