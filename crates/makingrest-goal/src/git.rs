//! Optional git checkpoints in the working directory.
//!
//! When a run is started with git checkpoints turned on and its working directory is
//! inside a git repository, the runtime commits the working tree each time a check passes.
//! The stuck ladder can then roll back to that commit. Commits use the repository's own
//! identity and hooks. Rolling back runs `git reset --hard` and `git clean -fd`, which
//! throws away uncommitted changes and untracked files (ignored files stay), so this is
//! off by default.

use std::fmt;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitError(pub String);

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "git: {}", self.0)
    }
}

impl std::error::Error for GitError {}

fn git(dir: &Path, args: &[&str]) -> Result<String, GitError> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| GitError(format!("could not run git: {e}")))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(GitError(format!(
            "`git {}` failed: {}",
            args.join(" "),
            stderr.trim()
        )))
    }
}

pub fn is_git_repo(dir: &Path) -> bool {
    git(dir, &["rev-parse", "--is-inside-work-tree"]).is_ok_and(|out| out == "true")
}

/// The working tree's changes against the last commit, one file per line, as
/// `git status --short` prints them.
pub fn changed_files(dir: &Path) -> Result<String, GitError> {
    git(dir, &["status", "--short", "--untracked-files=all"])
}

/// Commits everything in the working tree and returns the commit id. When there is
/// nothing to commit it returns the current commit instead of making an empty one.
pub fn commit_checkpoint(dir: &Path, message: &str) -> Result<String, GitError> {
    git(dir, &["add", "-A"])?;
    let nothing_staged = Command::new("git")
        .args(["diff", "--cached", "--quiet"])
        .current_dir(dir)
        .status()
        .map_err(|e| GitError(format!("could not run git: {e}")))?
        .success();
    if !nothing_staged {
        git(dir, &["commit", "-q", "-m", message])?;
    }
    git(dir, &["rev-parse", "HEAD"])
}

/// Puts the working tree back to `commit`, dropping later changes and untracked files.
pub fn rollback_to(dir: &Path, commit: &str) -> Result<(), GitError> {
    git(dir, &["reset", "-q", "--hard", commit])?;
    git(dir, &["clean", "-q", "-fd"])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn repo() -> Option<tempfile::TempDir> {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]).ok()?;
        git(dir.path(), &["config", "user.name", "Checkpoint Test"]).ok()?;
        git(
            dir.path(),
            &["config", "user.email", "test@example.invalid"],
        )
        .ok()?;
        git(dir.path(), &["config", "commit.gpgsign", "false"]).ok()?;
        Some(dir)
    }

    #[test]
    fn checkpoint_then_roll_back() {
        let Some(dir) = repo() else {
            eprintln!("git is not available, skipping");
            return;
        };
        let path = dir.path();
        assert!(is_git_repo(path));
        fs::write(path.join("a.txt"), "first").unwrap();
        let first = commit_checkpoint(path, "checkpoint one").unwrap();
        assert_eq!(commit_checkpoint(path, "nothing new").unwrap(), first);
        fs::write(path.join("a.txt"), "broken").unwrap();
        fs::write(path.join("junk.txt"), "junk").unwrap();
        rollback_to(path, &first).unwrap();
        assert_eq!(fs::read_to_string(path.join("a.txt")).unwrap(), "first");
        assert!(!path.join("junk.txt").exists());
    }

    #[test]
    fn a_plain_folder_is_not_a_repo() {
        let dir = tempfile::tempdir().unwrap();
        // A temp folder could sit inside a repository on some machines. Only assert when
        // git agrees there is no repository above it.
        if git(dir.path(), &["rev-parse", "--show-toplevel"]).is_err() {
            assert!(!is_git_repo(dir.path()));
        }
    }
}
