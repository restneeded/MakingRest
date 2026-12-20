//! Finding the install root and the manifest from the environment or exe location.

use std::path::{Path, PathBuf};

/// `MAKINGREST_ROOT` when set and not empty.
pub fn env_root() -> Option<PathBuf> {
    std::env::var_os("MAKINGREST_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The manifest path under an install root or a payload directory.
pub fn manifest_path(root: &Path) -> Option<PathBuf> {
    let direct = root.join("payload").join("manifest.json");
    if direct.is_file() {
        return Some(direct);
    }
    let inside = root.join("manifest.json");
    if inside.is_file() {
        return Some(inside);
    }
    None
}

/// The default per-user install root, without touching the filesystem.
pub fn default_install_root() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join("MakingRest");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("makingrest");
    }
    PathBuf::from(".")
}

/// Walks up from the running executable looking for `payload/manifest.json`.
pub fn exe_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent()?;
    for _ in 0..4 {
        if manifest_path(dir).is_some() {
            return Some(dir.to_path_buf());
        }
        dir = dir.parent()?;
    }
    None
}
