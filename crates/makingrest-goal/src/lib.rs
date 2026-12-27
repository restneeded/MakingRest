//! Goals for a run: the goal contract and its checks, command verifiers, the SQLite task
//! store that tracks where a run stands, and optional git checkpoints.
//!
//! A run is done when every check in its contract has passed, never because the model
//! says so. Command checks run here. Visual checks are part of the contract too, but they
//! need a screen capture or a judge model, so the supervisor in `makingrest-core` runs
//! them. Manual checks are part of the format and refused until a later phase builds them.

mod contract;
mod git;
mod replay;
mod requirements;
mod store;
mod title;
#[cfg(feature = "verifier")]
mod verify;

pub use contract::{ContractError, Criterion, GoalContract, Verifier};
pub use git::{
    GitError, add_worktree, apply_patch, changed_files, commit_checkpoint, diff, diff_commits,
    init_repo, is_git_repo, patch_is_applied, remove_worktree, repo_root, rollback_to, snapshot,
};
pub use requirements::{
    LedgerItem, Proof, Requirement, RequirementKind, RequirementStatus, derive_requirements,
};
pub use store::{
    CheckUpdate, Checkpoint, Claim, RunRecord, RunStatus, StoreError, Task, TaskStatus, TaskStore,
};
pub use title::{TITLE_FILE, TITLE_MAX, clean_title, read_title, write_title};
#[cfg(feature = "verifier")]
pub use verify::{Verdict, VerifyError, run_verifier, syntax_problem};
