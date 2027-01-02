//! Direct binary analysis tools for MakingRest.
//!
//! The model-facing tools cover probing, local PE views, search, native decompilation with
//! Zword, comparison of two native builds, .NET decompilation with dnSpyEx, evidence persistence, and crash diagnosis. Analysis
//! runs in process or on bundled tools only: no Node.js and no external agent runtime.
//! Large results spill to the run's scratch folder behind `rs_...` handles,
//! which `re_evidence` reads by line and `re_evidence_query` by JSON path.
//! `re_analysis_compose` runs several of these operations in one call. `re_analysis_start` runs
//! them as a job that is saved as it goes, which `re_analysis_collect` resumes.

pub mod analysis;
pub mod backends;
mod bindiff;
pub mod crash;
pub mod crashlogs;
mod diff_all;
pub mod dotnet;
mod failure;
mod managed;
pub mod managed_log;
pub mod probe;
pub mod query;
mod recovered;
mod router;
pub mod spill;
pub mod symbols;
mod zword;

pub use analysis::{Analysis, DecompileRequest, DirectAnalysis, LocalAnalysis, dotnet_target};
pub use backends::AnalysisTools;
pub use bindiff::{BinaryDiffRequest, DiffBuild};
pub use diff_all::{DiffPages, diff_all};
pub use dotnet::{DotnetAnalysis, DotnetIndex};
pub use failure::{Failure, classify};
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
    /// Persistent analysis caches (`dotnet-v1/` and `zword-v0.2.7/`), normally
    /// `<state_dir>/cache`.
    pub cache_dir: PathBuf,
    /// The workbench's dumps, where IL recovered from IL2CPP games is looked for.
    pub dumps_dir: PathBuf,
    /// Most bytes of one result sent to the model.
    pub max_output_bytes: usize,
    /// Longest one non-decompile call (xrefs, index, IL) may take.
    pub call_timeout: Duration,
    /// Longest one Zword call, which may first analyze the binary, or building a dnSpy
    /// project may take.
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
            dumps_dir: makingrest_wbcore::workbench_dir().join("dumps"),
            max_output_bytes: spill::DEFAULT_CAP_BYTES,
            call_timeout: Duration::from_secs(600),
            open_timeout: Duration::from_secs(1200),
            run_id: None,
            memory_db: None,
            log_dirs: Vec::new(),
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
