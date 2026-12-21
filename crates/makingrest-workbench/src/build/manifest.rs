//! Build manifest written next to built artifacts.

use serde::{Deserialize, Serialize};

pub const BUILD_MANIFEST: &str = "build-manifest.json";
pub const BUILD_SCHEMA: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    /// `main`, `dll`, or `loader`.
    pub role: String,
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildCommand {
    pub program: String,
    pub args: Vec<String>,
    pub exit: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainInfo {
    pub clang: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lld_link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sysroot: Option<String>,
}

/// The menu template compiled into the overlay, with both hashes so a build can be tied
/// back to the exact template the person picked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuArtifact {
    pub template_id: String,
    pub template_name: String,
    pub template_path: String,
    pub template_sha256: String,
    pub header_path: String,
    pub header_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildManifest {
    pub schema: u32,
    pub mode: String,
    pub spec: String,
    pub toolchain: ToolchainInfo,
    pub artifacts: Vec<Artifact>,
    pub commands: Vec<BuildCommand>,
    pub built_at: u64,
    /// Set when a menu template was compiled into the overlay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu: Option<MenuArtifact>,
}

impl BuildManifest {
    pub fn path_in(dir: &std::path::Path) -> std::path::PathBuf {
        dir.join(BUILD_MANIFEST)
    }

    pub fn load(path: &std::path::Path) -> Result<Self, makingrest_wbcore::TypedFailure> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            makingrest_wbcore::TypedFailure::new(
                "BuildManifestMissing",
                format!("could not read {}: {e}", path.display()),
                "run `makingrest-wb build --spec <cheat.toml>` first",
            )
        })?;
        serde_json::from_str(&text).map_err(|e| {
            makingrest_wbcore::TypedFailure::new(
                "BuildManifestInvalid",
                format!("{} is not a valid build manifest: {e}", path.display()),
                "rebuild with `makingrest-wb build --spec <cheat.toml>`",
            )
        })
    }

    /// The artifact to launch: the loader for internal mode, otherwise the main EXE.
    pub fn launch_artifact(&self) -> Option<&Artifact> {
        self.artifacts
            .iter()
            .find(|a| a.role == "loader")
            .or_else(|| self.artifacts.iter().find(|a| a.role == "main"))
            .or_else(|| self.artifacts.first())
    }
}
