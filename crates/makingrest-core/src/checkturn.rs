//! Executors working side by side take turns running their checks.
//!
//! Each executor of a `delegate_parallel` call is a process of its own working in a
//! worktree of its own, so when two reach a check at once, two builds and two test runs
//! go at once: for a compiled project that is two compilers, each wanting gigabytes. The
//! models keep thinking side by side, which is where the time goes; only the checks wait
//! for each other. The turn is a lock on a file in the planner's run folder, which every
//! run of the family can find, and which the system lets go of when a process ends, so
//! an executor that is killed mid check never holds it.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The lock file's name in the planner's run folder.
pub const LOCK_FILE: &str = "checks.lock";

/// How often a waiting executor tries the lock again.
const RETRY: Duration = Duration::from_millis(200);

/// The lock file for a run: its planner's folder for an executor, its own otherwise.
pub fn lock_path(run_dir: &Path, planner_run: Option<&str>) -> PathBuf {
    match (planner_run, run_dir.parent()) {
        (Some(planner), Some(runs)) => runs.join(planner).join(LOCK_FILE),
        _ => run_dir.join(LOCK_FILE),
    }
}

/// A turn at running checks, held until it is dropped.
pub struct CheckTurn {
    _file: Option<File>,
    /// How long it waited for the turn.
    pub waited: Duration,
}

/// Waits for the turn at `path`, at most `patience`. A turn that cannot be had in that
/// time, or a lock file that cannot be opened, lets the checks run anyway: waiting is to
/// save memory, never a reason for a check not to run.
pub fn take(path: &Path, patience: Duration) -> CheckTurn {
    let start = Instant::now();
    let opened = path
        .parent()
        .map(std::fs::create_dir_all)
        .unwrap_or(Ok(()))
        .and_then(|()| {
            OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path)
        });
    let Ok(file) = opened else {
        return CheckTurn {
            _file: None,
            waited: Duration::ZERO,
        };
    };
    loop {
        match file.try_lock() {
            Ok(()) => {
                return CheckTurn {
                    _file: Some(file),
                    waited: start.elapsed(),
                };
            }
            Err(TryLockError::WouldBlock) if start.elapsed() < patience => {
                std::thread::sleep(RETRY);
            }
            Err(_) => {
                return CheckTurn {
                    _file: None,
                    waited: start.elapsed(),
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_executor_finds_its_planners_lock() {
        let runs = Path::new("state").join("runs");
        assert_eq!(
            lock_path(&runs.join("r1-x2"), Some("r1")),
            runs.join("r1").join(LOCK_FILE)
        );
        assert_eq!(
            lock_path(&runs.join("r1"), None),
            runs.join("r1").join(LOCK_FILE)
        );
    }

    #[test]
    fn checks_take_turns_and_a_long_wait_gives_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r1").join(LOCK_FILE);
        let first = take(&path, Duration::from_secs(5));
        assert!(first._file.is_some());

        // A second taker waits for the first to let go.
        let other = path.clone();
        let waiter = std::thread::spawn(move || {
            let turn = take(&other, Duration::from_secs(30));
            (turn._file.is_some(), turn.waited)
        });
        std::thread::sleep(Duration::from_millis(600));
        drop(first);
        let (got, waited) = waiter.join().unwrap();
        assert!(got);
        assert!(waited >= Duration::from_millis(400), "{waited:?}");

        // One that runs out of patience goes ahead without the turn.
        let held = take(&path, Duration::from_secs(5));
        let impatient = take(&path, Duration::from_millis(300));
        assert!(impatient._file.is_none());
        assert!(impatient.waited >= Duration::from_millis(300));
        drop(held);
    }
}
