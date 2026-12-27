//! Check verdicts kept for reuse, so a check is run once for each state of the working
//! folder instead of again and again on the same one.
//!
//! A run asks for the same checks several times in a row with nothing done in between: a
//! handoff is tested for checks that cannot run and for checks that already pass, the
//! executor then takes its own baseline, and a planner that finishes right after an
//! executor verified its work asks again. Each of those used to run the command, which for
//! a build or a test suite is many seconds every time.
//!
//! A verdict is reused only while nothing could have changed what the check sees: the
//! working folder's fingerprint is the same, and no tool that changes anything (an edit,
//! a command that is not read only, a desktop action, a commit) has run in this process
//! since. Those tools move a counter on, and every verdict taken before it is out of date.
//! The fingerprint skips build output such as `target`, which the counter covers: a
//! command that builds moves it on. Verdicts that timed out are never kept, and none is
//! reused after `MAX_AGE`: a check can depend on something outside the folder, such as a
//! server still starting, and the repeats this is for come within moments of each other.

use crate::worktree::tree_hash;
use makingrest_goal::Verdict;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The longest a kept verdict is reused.
pub const MAX_AGE: Duration = Duration::from_secs(120);

static GENERATION: AtomicU64 = AtomicU64::new(0);
static KEPT: Mutex<Option<HashMap<(PathBuf, String), Kept>>> = Mutex::new(None);

struct Kept {
    generation: u64,
    tree: String,
    at: Instant,
    verdict: Verdict,
}

/// Tools that only look, so they leave every kept verdict good.
const READ_ONLY_TOOLS: [&str; 25] = [
    "read_file",
    "grep",
    "list_dir",
    "diff_since",
    "list_files",
    "search_files",
    "git_status",
    "git_log",
    "git_diff",
    "git_show",
    "memory_search",
    "verify",
    "update_check",
    "update_plan",
    "mark_step",
    "ask_planner",
    "screenshot",
    "record_screen",
    "ui_tree",
    "wait_for_screen",
    "web_search",
    "web_fetch",
    "research",
    "re_probe",
    "finish",
];

/// Whether a call to `tool` may change what a check sees. A shell command counts unless
/// `reads_only` says it only reads.
pub fn changes_state(tool: &str, reads_only: bool) -> bool {
    if tool == "shell" {
        return !reads_only;
    }
    !READ_ONLY_TOOLS.contains(&tool)
}

/// Marks every verdict kept so far as out of date.
pub fn something_changed() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// The kept verdict of `command` in `workdir`, if nothing has changed since it was taken.
/// `tree` is the working folder's fingerprint now.
pub fn reuse(workdir: &Path, command: &str, tree: &str) -> Option<Verdict> {
    let generation = GENERATION.load(Ordering::SeqCst);
    let kept = KEPT.lock().ok()?;
    let found = kept
        .as_ref()?
        .get(&(workdir.to_path_buf(), command.to_string()))?;
    (found.generation == generation && found.tree == tree && found.at.elapsed() < MAX_AGE)
        .then(|| found.verdict.clone())
}

/// Keeps `verdict`, taken on the folder whose fingerprint is `tree` before the check ran.
/// The counter is read before the check ran too (`generation`), so a change made while it
/// ran leaves the verdict out of date.
pub fn keep(workdir: &Path, command: &str, tree: String, generation: u64, verdict: &Verdict) {
    if verdict.timed_out {
        return;
    }
    if let Ok(mut kept) = KEPT.lock() {
        kept.get_or_insert_with(HashMap::new).insert(
            (workdir.to_path_buf(), command.to_string()),
            Kept {
                generation,
                tree,
                at: Instant::now(),
                verdict: verdict.clone(),
            },
        );
    }
}

/// The counter now, to pass to `keep` for a check about to run.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::SeqCst)
}

/// The working folder's fingerprint, as verdicts are kept under.
pub fn fingerprint(workdir: &Path) -> String {
    tree_hash(workdir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn verdict(passed: bool) -> Verdict {
        Verdict {
            passed,
            exit_code: Some(if passed { 0 } else { 1 }),
            timed_out: false,
            output: String::new(),
            elapsed: Duration::from_millis(5),
        }
    }

    #[test]
    fn a_verdict_is_reused_until_the_folder_or_the_state_changes() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path();
        std::fs::write(work.join("a.txt"), "1").unwrap();
        let tree = fingerprint(work);
        keep(work, "check", tree.clone(), generation(), &verdict(false));
        assert_eq!(reuse(work, "check", &tree), Some(verdict(false)));
        assert_eq!(reuse(work, "other", &tree), None);
        // A file changed: the fingerprint differs.
        std::fs::write(work.join("a.txt"), "22").unwrap();
        assert_eq!(reuse(work, "check", &fingerprint(work)), None);
        // Something that changes state ran: every kept verdict is out of date.
        let tree = fingerprint(work);
        keep(work, "check", tree.clone(), generation(), &verdict(true));
        something_changed();
        assert_eq!(reuse(work, "check", &tree), None);
        // A verdict taken while something changed is out of date at once.
        let before = generation();
        something_changed();
        keep(work, "check", tree.clone(), before, &verdict(true));
        assert_eq!(reuse(work, "check", &tree), None);
        // A timed out verdict is never kept.
        let mut slow = verdict(false);
        slow.timed_out = true;
        keep(work, "slow", tree.clone(), generation(), &slow);
        assert_eq!(reuse(work, "slow", &tree), None);
    }

    #[test]
    fn only_tools_that_look_leave_verdicts_good() {
        for tool in ["read_file", "grep", "list_dir", "diff_since"] {
            assert!(!changes_state(tool, false), "{tool}");
        }
        assert!(!changes_state("verify", false));
        assert!(!changes_state("shell", true));
        assert!(changes_state("shell", false));
        assert!(changes_state("write_file", false));
        assert!(changes_state("git_commit", false));
        assert!(changes_state("click", false));
    }
}
