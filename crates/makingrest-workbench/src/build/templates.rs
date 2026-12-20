//! Locating and staging scaffold templates from the payload.

use std::path::{Path, PathBuf};

pub fn template_dir(payload_dir: Option<&Path>, mode: &str) -> Option<PathBuf> {
    let name = mode;
    let dir = payload_dir?.join("templates").join(name);
    dir.is_dir().then_some(dir)
}

pub fn overlay_include(payload_dir: Option<&Path>) -> Option<PathBuf> {
    let dir = payload_dir?.join("templates").join("overlay-d3d11");
    dir.is_dir().then_some(dir)
}

pub fn imgui_include(payload_dir: Option<&Path>) -> Option<PathBuf> {
    let dir = payload_dir?.join("lib").join("imgui");
    dir.is_dir().then_some(dir)
}

pub fn dma_include(payload_dir: Option<&Path>) -> Option<PathBuf> {
    let dir = payload_dir?.join("lib").join("dmalibrary");
    dir.is_dir().then_some(dir)
}

/// Copies a template source into `out_dir` if a spec leaves its source list empty.
pub fn stage_template_source(
    template: Option<&Path>,
    file_name: &str,
    out_dir: &Path,
) -> Option<PathBuf> {
    let from = template?.join(file_name);
    if !from.is_file() {
        return None;
    }
    std::fs::create_dir_all(out_dir).ok()?;
    let to = out_dir.join(format!("generated-{file_name}"));
    std::fs::copy(&from, &to).ok()?;
    Some(to)
}
