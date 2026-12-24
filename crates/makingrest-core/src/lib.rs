//! Core of MakingRest: the append only event log, where run data lives on disk, the
//! Phase 1 agent loop, and the Phase 2 supervisor that drives a model toward a goal
//! contract with memory, checkpoints, stuck detection, and compaction.

pub mod accept;
pub mod agent;
pub mod audit;
pub mod checkmemo;
pub mod checkturn;
pub mod delegate;
pub mod desktop;
pub mod desktop_args;
pub mod draft;
pub mod eventlog;
pub mod finish_audit;
pub mod inbox;
pub mod judge;
mod memory_glue;
pub mod parallel;
pub mod paths;
pub mod quirks;
pub mod re_profile;
pub mod replay;
pub mod stuck;
pub mod supervisor;
pub mod tokens;
pub mod usage;
pub mod worktree;

pub use accept::accept_run;
pub use agent::{Budget, GoalImage, RunEnd, RunReport, RunSettings, run};
pub use eventlog::{Event, EventKind, EventLog, EventLogError, InMemoryEventLog, JsonlEventLog};
pub use memory_glue::{MemoryBudgets, MemoryCapture, bare_task, rescan_project};
pub use supervisor::{
    ExecutorOf, Outcome, Services, SupervisedReport, SupervisorError, SupervisorSettings,
    resume_run, start_run, supervised_system_prompt,
};
