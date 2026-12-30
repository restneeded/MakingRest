//! Core of MakingRest: the append only event log, where run data lives on disk, the
//! Phase 1 agent loop, and the Phase 2 supervisor that drives a model toward a goal
//! contract with memory, checkpoints, stuck detection, and compaction.
//!
//! Disable default features to use the run/event readers without linking the agent and
//! supervisor. Existing users keep the default `agent` feature and all of its reexports.

#[cfg(feature = "agent")]
pub mod accept;
#[cfg(feature = "agent")]
pub mod agent;
pub mod audit;
#[cfg(feature = "agent")]
pub mod checkmemo;
#[cfg(feature = "agent")]
pub mod checkturn;
#[cfg(feature = "agent")]
pub mod delegate;
#[cfg(feature = "agent")]
pub mod desktop;
#[cfg(feature = "agent")]
pub mod desktop_args;
pub mod draft;
pub mod eventlog;
#[cfg(feature = "agent")]
pub mod finish_audit;
pub mod inbox;
#[cfg(feature = "agent")]
pub mod judge;
#[cfg_attr(not(feature = "agent"), allow(dead_code))]
mod memory_glue;
#[cfg(feature = "agent")]
pub mod parallel;
pub mod paths;
#[cfg(feature = "agent")]
mod prompt_memo;
pub mod quirks;
pub mod re_profile;
#[cfg(feature = "agent")]
pub mod replay;
#[cfg(feature = "agent")]
pub mod scrub;
pub mod stuck;
#[cfg(feature = "agent")]
pub mod supervisor;
pub mod tokens;
pub mod usage;
#[cfg(feature = "agent")]
pub mod worktree;

#[cfg(feature = "agent")]
pub use accept::accept_run;
#[cfg(feature = "agent")]
pub use agent::{Budget, GoalImage, RunEnd, RunReport, RunSettings, run};
pub use eventlog::{Event, EventKind, EventLog, EventLogError, InMemoryEventLog, JsonlEventLog};
pub use memory_glue::{MemoryBudgets, MemoryCapture, bare_task, rescan_project};
#[cfg(feature = "agent")]
pub use supervisor::{
    ExecutorAreas, ExecutorOf, Outcome, Services, SupervisedReport, SupervisorError,
    SupervisorSettings, resume_run, start_run, supervised_system_prompt,
};
