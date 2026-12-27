//! Locating and staging scaffold templates from the payload.

use std::path::{Path, PathBuf};

pub fn template_dir(payload_dir: Option<&Path>, mode: &str) -> Option<PathBuf> {
    let name = mode;
    let dir = payload_dir?.join("templates").join(name);
    dir.is_dir().then_some(dir)
}

fn overlay_dir(payload_dir: Option<&Path>) -> Option<PathBuf> {
    Some(payload_dir?.join("templates").join("overlay-d3d11"))
}

fn imgui_dir(payload_dir: Option<&Path>) -> Option<PathBuf> {
    Some(payload_dir?.join("lib").join("imgui"))
}

/// Include folders for an overlay build: ImGui, its backends, and the overlay host.
pub fn overlay_includes(payload_dir: Option<&Path>) -> Vec<PathBuf> {
    let imgui = imgui_dir(payload_dir);
    [
        imgui.clone(),
        imgui.map(|dir| dir.join("backends")),
        overlay_dir(payload_dir),
    ]
    .into_iter()
    .flatten()
    .filter(|dir| dir.is_dir())
    .collect()
}

/// Sources compiled into an overlay build: ImGui, its Win32 and DX11 backends, and the
/// host that owns the window and frame loop.
pub fn overlay_sources(payload_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(imgui) = imgui_dir(payload_dir) {
        out.extend(
            [
                "imgui.cpp",
                "imgui_draw.cpp",
                "imgui_tables.cpp",
                "imgui_widgets.cpp",
            ]
            .map(|file| imgui.join(file)),
        );
        out.extend(
            ["imgui_impl_win32.cpp", "imgui_impl_dx11.cpp"]
                .map(|file| imgui.join("backends").join(file)),
        );
    }
    if let Some(overlay) = overlay_dir(payload_dir) {
        out.push(overlay.join("overlay_host.cpp"));
    }
    out.retain(|source| source.is_file());
    out
}

/// The overlay's self-test program. It has its own `main`, so it is not in `overlay_sources`.
pub fn overlay_self_test(payload_dir: Option<&Path>) -> Option<PathBuf> {
    let source = overlay_dir(payload_dir)?.join("self_test.cpp");
    source.is_file().then_some(source)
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
