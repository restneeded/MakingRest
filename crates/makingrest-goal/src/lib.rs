//! Goals for a run: the goal contract and its checks, command verifiers, the SQLite task
//! store that tracks where a run stands, and optional git checkpoints.
//!
//! A run is done when every check in its contract has passed, never because the model
//! says so. Command checks run here. Visual checks are part of the contract too, but they
//! need a screen capture or a judge model, so the supervisor in `makingrest-core` runs
//! them. Manual checks are part of the format and refused until a later phase builds them.

mod contract;
mod git;
mod store;
mod verify;

pub use contract::{ContractError, Criterion, GoalContract, Verifier};
pub use git::{GitError, changed_files, commit_checkpoint, is_git_repo, rollback_to};
pub use store::{Checkpoint, Claim, RunRecord, RunStatus, StoreError, Task, TaskStatus, TaskStore};
pub use verify::{Verdict, VerifyError, run_verifier};
