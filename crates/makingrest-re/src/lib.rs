//! Direct binary analysis tools for MakingRest.
//!
//! Nine model-facing tools cover probing, local PE views, search, decompilation with
//! bundled Ghidra or dnSpyEx, call-graph/path/feature tracing, evidence persistence, and
//! crash diagnosis. Analysis runs on bundled tools only: no Node.js and no external
//! agent runtime. Large results spill to the run's scratch folder behind `rs_...`
//! handles.

pub mod analysis;
pub mod backends;
pub mod crash;
pub mod crashlogs;
pub mod dotnet;
pub mod probe;
mod router;
pub mod spill;

pub use analysis::{
    Analysis, AnalysisTimeouts, DecompileRequest, DirectAnalysis, GhidraAnalysis, LocalAnalysis,
    TraceRequest, dotnet_target,
};
pub use backends::AnalysisTools;
pub use dotnet::{DotnetAnalysis, DotnetIndex};
pub use router::{ReOutput, ReSpec, ReStats, ReToolkit, TOOL_NAMES, specs, specs_for};

use std::path::PathBuf;
use std::time::Duration;

/// Analysis counters for the eval and run debrief.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnalysisCounters {
    pub analysis_runs: u32,
    pub cache_hits: u32,
}

/// How the analysis toolpack runs.
#[derive(Debug, Clone)]
pub struct ReConfig {
    /// Where large results are written. One folder per run.
    pub scratch_dir: PathBuf,
    /// Persistent analysis caches (`ghidra-v2/`, `dotnet-v1/`), normally
    /// `<state_dir>/cache`.
    pub cache_dir: PathBuf,
    /// A `[re] ghidra` install folder overriding the bundled Ghidra.
    pub ghidra: Option<PathBuf>,
    /// Most bytes of one result sent to the model.
    pub max_output_bytes: usize,
    /// Longest one non-decompile call (xrefs, index, IL) may take.
    pub call_timeout: Duration,
    /// Longest decompiling one function may take.
    pub decompile_timeout: Duration,
    /// Longest importing/analyzing one binary or building a dnSpy project may take.
    pub open_timeout: Duration,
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
            scratch_dir: scratch_dir.into(),
            cache_dir: makingrest_wbcore::state_dir().join("cache"),
            ghidra: None,
            max_output_bytes: spill::DEFAULT_CAP_BYTES,
            call_timeout: Duration::from_secs(600),
            decompile_timeout: Duration::from_secs(1800),
            open_timeout: Duration::from_secs(1200),
            run_id: None,
            memory_db: None,
            log_dirs: Vec::new(),
        }
    }

    pub fn timeouts(&self) -> AnalysisTimeouts {
        AnalysisTimeouts {
            open: self.open_timeout,
            call: self.call_timeout,
            decompile: self.decompile_timeout,
        }
    }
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
