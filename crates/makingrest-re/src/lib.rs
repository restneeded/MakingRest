//! The MakingRest reverse engineering toolpack.
//!
//! Ten small tools stand in for REA's hundreds. `re_probe`, `re_inspect` and string
//! search answer from the file itself with no server at all. The rest go through a thin
//! stdio MCP client to a locally installed `rea-agents`, started on first use, whose
//! tool list is cached on disk and filtered to the families the probed target needs.
//! Results over a byte cap are written to the session's scratch folder and the model
//! gets an outline with a handle, so REA's large evidence graphs and full crash stack
//! walks never fill the context. The tool definitions themselves never change with the
//! target, so the provider's prompt cache stays warm.

pub mod backends;
pub mod catalog;
pub mod components;
pub mod crash;
pub mod crashlogs;
pub mod mcp;
#[doc(hidden)]
pub mod mock;
pub mod probe;
mod router;
pub mod setup;
pub mod spill;

pub use backends::{Backends, Overrides};
pub use catalog::{Catalog, Family, ToolInfo};
pub use mcp::{McpClient, McpError, ServerCommand};
pub use router::{ReOutput, ReSpec, ReStats, ReToolkit, TOOL_NAMES, specs};

use std::path::PathBuf;
use std::time::Duration;

/// The `rea-agents` version the managed install pins.
pub const REA_VERSION: &str = "7.1.0";
/// The npm package.
pub const REA_PACKAGE: &str = "rea-agents";

/// How the toolpack runs.
#[derive(Debug, Clone)]
pub struct ReConfig {
    /// The managed install: `%LOCALAPPDATA%\MakingRest\tools\rea` by default.
    pub install_dir: PathBuf,
    /// Where large results are written. One folder per run.
    pub scratch_dir: PathBuf,
    /// A server command to use instead of the managed install, such as a mock in tests
    /// or a REA checkout.
    pub server: Option<ServerCommand>,
    pub overrides: Overrides,
    /// Most bytes of one result sent to the model.
    pub max_output_bytes: usize,
    /// Longest one REA call may take, other than opening and decompiling.
    pub call_timeout: Duration,
    /// Longest decompiling or analyzing one function may take. A large or tangled one
    /// keeps the decompiler busy far longer than any other call but opening.
    pub decompile_timeout: Duration,
    /// Longest opening a binary may take. REA analyzes the whole program then, which for
    /// a large one takes far longer than any other call.
    pub open_timeout: Duration,
    /// Longest the server may take to start and answer `initialize`.
    pub start_timeout: Duration,
    /// Also tell REA which tool families to load (`REA_MCP_TOOL_FAMILIES`). The
    /// toolpack filters on its own side either way.
    pub server_side_families: bool,
    /// The run, recorded with each piece of evidence.
    pub run_id: Option<String>,
    /// The memory database that holds the evidence index, shared by a planner and its
    /// executors.
    pub memory_db: Option<PathBuf>,
    /// Folders where the app under study writes its own logs.
    pub log_dirs: Vec<PathBuf>,
}

impl ReConfig {
    pub fn new(scratch_dir: impl Into<PathBuf>) -> Self {
        Self {
            install_dir: default_install_dir(),
            scratch_dir: scratch_dir.into(),
            server: None,
            overrides: Overrides::default(),
            max_output_bytes: spill::DEFAULT_CAP_BYTES,
            call_timeout: Duration::from_secs(600),
            decompile_timeout: Duration::from_secs(1800),
            open_timeout: Duration::from_secs(1200),
            start_timeout: Duration::from_secs(90),
            server_side_families: false,
            run_id: None,
            memory_db: None,
            log_dirs: Vec::new(),
        }
    }

    /// The REA entry script inside the managed install.
    pub fn rea_script(&self) -> PathBuf {
        self.install_dir
            .join("node_modules")
            .join(REA_PACKAGE)
            .join("scripts")
            .join("rea.mjs")
    }

    /// Where the tool list cache lives.
    pub fn cache_dir(&self) -> PathBuf {
        self.install_dir.join("cache")
    }

    /// The installed `rea-agents` version, from its package.json.
    pub fn installed_version(&self) -> Option<String> {
        setup::installed_version(&self.install_dir)
    }

    /// What this machine has, looking for managed tools beside this install folder.
    pub fn detect_backends(&self) -> backends::Backends {
        let mut overrides = self.overrides.clone();
        if let Ok(payload) = makingrest_payload::Payload::discover() {
            overrides
                .tools
                .get_or_insert_with(|| payload.payload_dir().join("tools"));
        }
        overrides
            .tools
            .get_or_insert_with(|| components::tools_dir(&self.install_dir));
        backends::detect(&overrides)
    }
}

/// `%LOCALAPPDATA%\MakingRest\tools\rea` on Windows, `~/.local/share/makingrest/tools/rea`
/// elsewhere.
pub fn default_install_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local)
            .join("MakingRest")
            .join("tools")
            .join("rea");
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join(".local")
        .join("share")
        .join("makingrest")
        .join("tools")
        .join("rea")
}

/// `text` cut to `max` characters, with an ellipsis when cut.
pub fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}
