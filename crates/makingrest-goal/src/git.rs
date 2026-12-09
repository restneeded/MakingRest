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
    git_with(dir, args, &[], None)
}

/// `git` with extra environment variables and, when given, text on standard input.
fn git_with(
    dir: &Path,
    args: &[&str],
    env: &[(&str, &std::ffi::OsStr)],
    input: Option<&str>,
) -> Result<String, GitError> {
    use std::io::Write;
    use std::process::Stdio;
    let mut command = Command::new("git");
    command.args(args).current_dir(dir);
    for (name, value) in env {
        command.env(name, value);
    }
    let out = match input {
        None => command.output(),
        Some(text) => {
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = command
                .spawn()
                .map_err(|e| GitError(format!("could not run git: {e}")))?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(text.as_bytes())
                    .map_err(|e| GitError(format!("could not write to git: {e}")))?;
            }
            child.wait_with_output()
        }
    }
    .map_err(|e| GitError(format!("could not run git: {e}")))?;
    if out.status.success() {
        // Only the end: `git status --short` lines start with a space that is part of
        // the status code.
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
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

/// What changed in tracked files since the last commit, as `git diff HEAD` prints it.
/// New files are not in it: `changed_files` lists them.
pub fn diff(dir: &Path) -> Result<String, GitError> {
    git(dir, &["diff", "HEAD", "--no-color", "--no-ext-diff"])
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

/// The repository's top folder, and where `dir` sits inside it (empty at the top, else
/// ending in `/`).
pub fn repo_root(dir: &Path) -> Result<(std::path::PathBuf, String), GitError> {
    let top = git(dir, &["rev-parse", "--show-toplevel"])?;
    let prefix = git(dir, &["rev-parse", "--show-prefix"])?;
    Ok((std::path::PathBuf::from(top), prefix))
}

/// Records the whole working tree, new files included and ignored files left out, as a
/// commit whose parent is HEAD, and returns its id. Line endings are kept as they are,
/// here and in `add_worktree` and `apply_patch`, so files come back byte for byte. It goes through a temporary index,
/// so the person's index, HEAD, and branches are not touched, and it signs as MakingRest
/// so it works in a repository with no identity set.
pub fn snapshot(dir: &Path, message: &str) -> Result<String, GitError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let index = std::env::temp_dir().join(format!(
        "makingrest-index-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let who = std::ffi::OsStr::new("MakingRest");
    let mail = std::ffi::OsStr::new("makingrest@localhost");
    let env = [
        ("GIT_INDEX_FILE", index.as_os_str()),
        ("GIT_AUTHOR_NAME", who),
        ("GIT_AUTHOR_EMAIL", mail),
        ("GIT_COMMITTER_NAME", who),
        ("GIT_COMMITTER_EMAIL", mail),
    ];
    let result = (|| {
        let (top, _) = repo_root(dir)?;
        git_with(
            &top,
            &["-c", "core.autocrlf=false", "add", "-A"],
            &env,
            None,
        )?;
        let tree = git_with(&top, &["write-tree"], &env, None)?;
        let parent = git(&top, &["rev-parse", "--verify", "-q", "HEAD"]).ok();
        let mut args = vec!["commit-tree", tree.as_str(), "-m", message];
        if let Some(parent) = parent.as_deref() {
            args.extend(["-p", parent]);
        }
        git_with(&top, &args, &env, None)
    })();
    let _ = std::fs::remove_file(&index);
    result
}

/// Checks `commit` out into a new folder at `path`, detached, as a worktree of the
/// repository that `repo` is in.
pub fn add_worktree(repo: &Path, path: &Path, commit: &str) -> Result<(), GitError> {
    let path = path.to_string_lossy();
    git(
        repo,
        &[
            "-c",
            "core.autocrlf=false",
            "worktree",
            "add",
            "-q",
            "--detach",
            &path,
            commit,
        ],
    )
    .map(|_| ())
}

/// Removes a worktree made by `add_worktree`, with whatever is in it.
pub fn remove_worktree(repo: &Path, path: &Path) -> Result<(), GitError> {
    let shown = path.to_string_lossy();
    git(repo, &["worktree", "remove", "--force", &shown])?;
    let _ = git(repo, &["worktree", "prune"]);
    Ok(())
}

/// Caches that tools write as they run, such as Python's bytecode. Two executors that run
/// the same tests write the same cache files, and those would make their changes clash,
/// so `diff_commits` leaves them out.
const CACHE_PATHS: [&str; 6] = [
    ":(glob,exclude)**/__pycache__/**",
    ":(glob,exclude)**/*.pyc",
    ":(glob,exclude)**/.pytest_cache/**",
    ":(glob,exclude)**/.mypy_cache/**",
    ":(glob,exclude)**/.ruff_cache/**",
    ":(glob,exclude)**/node_modules/**",
];

/// The changes from commit `from` to commit `to`, as a patch `apply_patch` can take,
/// without tool caches (see `CACHE_PATHS`).
pub fn diff_commits(dir: &Path, from: &str, to: &str) -> Result<String, GitError> {
    let mut args = vec![
        "diff",
        "--binary",
        "--no-color",
        "--no-ext-diff",
        from,
        to,
        "--",
        ":/",
    ];
    args.extend(CACHE_PATHS);
    let patch = git(dir, &args)?;
    // The helper trims the end, and a patch must end with a line break.
    Ok(if patch.is_empty() {
        patch
    } else {
        patch + "\n"
    })
}

/// Applies a patch to the working tree under the repository's top folder, and only the
/// working tree: the index is left alone. Nothing changes when any part fails to apply.
pub fn apply_patch(dir: &Path, patch: &str) -> Result<(), GitError> {
    if patch.trim().is_empty() {
        return Ok(());
    }
    let (top, _) = repo_root(dir)?;
    git_with(
        &top,
        &[
            "-c",
            "core.autocrlf=false",
            "apply",
            "--whitespace=nowarn",
            "-",
        ],
        &[],
        Some(patch),
    )
    .map(|_| ())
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
    fn a_worktree_from_a_snapshot_merges_back_without_touching_the_index() {
        let Some(dir) = repo() else {
            eprintln!("git is not available, skipping");
            return;
        };
        let main = dir.path();
        fs::write(main.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        fs::write(main.join("keep.txt"), "kept\n").unwrap();
        commit_checkpoint(main, "start").unwrap();
        let head = git(main, &["rev-parse", "HEAD"]).unwrap();
        // Work in progress: a changed file and a new one, neither committed nor staged.
        fs::write(main.join("keep.txt"), "kept, changed\n").unwrap();
        fs::write(main.join("new.txt"), "new\n").unwrap();

        let base = snapshot(main, "base").unwrap();
        assert_eq!(git(main, &["rev-parse", "HEAD"]).unwrap(), head);
        assert_eq!(git(main, &["diff", "--cached", "--name-only"]).unwrap(), "");

        let copies = tempfile::tempdir().unwrap();
        let tree = copies.path().join("x1");
        add_worktree(main, &tree, &base).unwrap();
        // The worktree has the work in progress, new files included.
        assert_eq!(
            fs::read_to_string(tree.join("new.txt")).unwrap().trim(),
            "new"
        );
        fs::write(tree.join("a.txt"), "one\nTWO\nthree\n").unwrap();
        fs::write(tree.join("made.txt"), "made\n").unwrap();
        fs::create_dir_all(tree.join("pkg/__pycache__")).unwrap();
        fs::write(tree.join("pkg/__pycache__/m.cpython-312.pyc"), [0u8, 1, 2]).unwrap();
        let done = snapshot(&tree, "done").unwrap();
        let patch = diff_commits(main, &base, &done).unwrap();
        assert!(patch.contains("made.txt"));
        assert!(!patch.contains("__pycache__"), "caches stay out");
        assert!(!patch.contains("keep.txt"));

        apply_patch(main, &patch).unwrap();
        assert!(
            fs::read_to_string(main.join("a.txt"))
                .unwrap()
                .contains("TWO")
        );
        assert!(main.join("made.txt").exists());
        assert!(
            fs::read_to_string(main.join("keep.txt"))
                .unwrap()
                .contains("changed")
        );
        assert_eq!(git(main, &["rev-parse", "HEAD"]).unwrap(), head);
        assert_eq!(git(main, &["diff", "--cached", "--name-only"]).unwrap(), "");

        remove_worktree(main, &tree).unwrap();
        assert!(!tree.exists());
    }

    #[test]
    fn a_patch_that_does_not_fit_changes_nothing() {
        let Some(dir) = repo() else {
            eprintln!("git is not available, skipping");
            return;
        };
        let main = dir.path();
        fs::write(main.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        fs::write(main.join("b.txt"), "b\n").unwrap();
        commit_checkpoint(main, "start").unwrap();
        let base = snapshot(main, "base").unwrap();
        let copies = tempfile::tempdir().unwrap();
        let tree = copies.path().join("x1");
        add_worktree(main, &tree, &base).unwrap();
        fs::write(tree.join("a.txt"), "one\nTWO\nthree\n").unwrap();
        fs::write(tree.join("b.txt"), "B\n").unwrap();
        let done = snapshot(&tree, "done").unwrap();
        // Meanwhile the same line changed in the main tree.
        fs::write(main.join("a.txt"), "one\n2\nthree\n").unwrap();
        let patch = diff_commits(main, &base, &done).unwrap();
        assert!(apply_patch(main, &patch).is_err());
        // All or nothing: b.txt is untouched too.
        assert_eq!(fs::read_to_string(main.join("b.txt")).unwrap(), "b\n");
        remove_worktree(main, &tree).unwrap();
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
