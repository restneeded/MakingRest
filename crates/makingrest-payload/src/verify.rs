//! Hash verification for payload files and trees.

use crate::manifest::{Entry, EntryKind};
use crate::{PayloadError, TREE_DIGEST};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// SHA-256 and byte length of one file.
pub fn sha256_file(path: &Path) -> std::io::Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut len = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        len += n as u64;
    }
    Ok((hex(&hasher.finalize()), len))
}

/// Lowercase hex of a digest.
pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// `sha256-tree-v1`: regular files sorted by relative path (case-insensitive, ordinal
/// tie-break), each line `relpath\0len\0lowercase_file_sha\0` fed into SHA-256. Runtime
/// logs, `cache`/`logs` folders, `.makingrest-*` stamps, and Ghidra's `.sla.lock`
/// language lock files (created inside the Ghidra tree while it analyzes) are excluded.
pub fn sha256_tree(dir: &Path) -> std::io::Result<(String, u64)> {
    let mut files = Vec::new();
    collect_files(dir, dir, &mut files)?;
    files.sort_by(|a, b| {
        let al = a.0.to_ascii_lowercase();
        let bl = b.0.to_ascii_lowercase();
        al.cmp(&bl).then_with(|| a.0.cmp(&b.0))
    });
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    for (rel, path) in files {
        let (file_hash, len) = sha256_file(&path)?;
        hasher.update(rel.as_bytes());
        hasher.update([0]);
        hasher.update(len.to_string().as_bytes());
        hasher.update([0]);
        hasher.update(file_hash.as_bytes());
        hasher.update(b"\n");
        total += len;
    }
    Ok((hex(&hasher.finalize()), total))
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = entry.metadata()?;
        if meta.is_dir() {
            let lower = name.to_ascii_lowercase();
            if lower == "cache" || lower == "logs" {
                continue;
            }
            collect_files(root, &path, out)?;
        } else if meta.is_file() {
            let lower = name.to_ascii_lowercase();
            if name.starts_with(".makingrest-")
                || lower.ends_with(".log")
                || lower.ends_with(".sla.lock")
            {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .map_err(std::io::Error::other)?
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
    Ok(())
}

/// Hashes one entry and compares it to the manifest.
pub fn verify_entry(id: &str, entry: &Entry, payload_dir: &Path) -> Result<(), PayloadError> {
    let path = payload_dir.join(&entry.path);
    let fix = "reinstall MakingRest or run `makingrest-wb payload verify`".to_string();
    let (expected, actual) = match entry.kind {
        EntryKind::File => {
            let expected = entry.sha256.clone().unwrap_or_default();
            let actual = sha256_file(&path).map_err(|e| PayloadError::Io {
                tool: id.to_string(),
                path: path.clone(),
                reason: e.to_string(),
            })?;
            (expected, actual.0)
        }
        EntryKind::Tree => {
            if let Some(alg) = &entry.digest_alg
                && alg != TREE_DIGEST
            {
                return Err(PayloadError::ManifestInvalid {
                    path,
                    reason: format!("tree digest {alg} is not {TREE_DIGEST}"),
                });
            }
            let expected = entry.sha256_tree.clone().unwrap_or_default();
            let actual = sha256_tree(&path).map_err(|e| PayloadError::Io {
                tool: id.to_string(),
                path: path.clone(),
                reason: e.to_string(),
            })?;
            (expected, actual.0)
        }
    };
    if expected != actual {
        return Err(PayloadError::HashMismatch {
            tool: id.to_string(),
            expected,
            actual,
            fix,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ghidra_language_locks_do_not_change_a_tree_digest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tool");
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::write(root.join("data").join("x.sla"), b"sleep").unwrap();
        let clean = sha256_tree(&root).unwrap().0;
        // What Ghidra leaves behind after compiling a language.
        std::fs::write(root.join("data").join("x.sla.lock"), b"").unwrap();
        std::fs::write(root.join("data").join("y.lp64d.sla.lock"), b"").unwrap();
        assert_eq!(sha256_tree(&root).unwrap().0, clean);
        // A real file still changes it.
        std::fs::write(root.join("data").join("z.sla"), b"changed").unwrap();
        assert_ne!(sha256_tree(&root).unwrap().0, clean);
    }
}
