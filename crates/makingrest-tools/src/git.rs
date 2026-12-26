//! Git tools: `git_status`, `git_diff`, `git_log`, `git_show`, `git_branch`,
//! `git_commit`, and, when pushing is allowed, `git_push`.
//!
//! Each runs `git` straight, with no shell in between, in the run's working directory,
//! so a message or a path is never read as shell syntax. Git never prompts: a push that
//! needs a password it does not already have fails instead of waiting. Refs and paths are
//! checked first, so neither can be taken for an option, and paths must stay inside the
//! working directory. The model gets the same output a person would, cut to the tool
//! output limit.

use crate::failure::ToolFailure;
use crate::guard::in_workdir;
use crate::paths::rewrite_note;
use crate::{Tool, ToolContext, ToolResult, object_schema, run_program};
use makingrest_models::ToolSpec;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// Most commits `git_log` lists.
const MAX_LOG: u64 = 200;
const DEFAULT_LOG: u64 = 20;
/// Longest a push may take.
const PUSH_TIMEOUT: Duration = Duration::from_secs(180);

/// Settings that keep git from prompting or paging, and keep its output plain.
const QUIET_ENV: &[(&str, &str)] = &[
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GCM_INTERACTIVE", "never"),
    ("GIT_PAGER", "cat"),
    ("PAGER", "cat"),
    ("LC_ALL", "C"),
    // Commands that only read take no lock, so stopping one cannot leave it behind.
    ("GIT_OPTIONAL_LOCKS", "0"),
];

/// Runs git in the working directory. A non zero exit is an error with git's own words.
pub(crate) fn git(ctx: &ToolContext, args: &[&str]) -> Result<String, ToolFailure> {
    git_with(ctx, args, ctx.shell_timeout)
}

fn git_with(ctx: &ToolContext, args: &[&str], timeout: Duration) -> Result<String, ToolFailure> {
    let command = args.first().copied().unwrap_or("");
    let mut all = vec!["-c", "color.ui=never", "-c", "core.quotepath=false"];
    all.extend_from_slice(args);
    let started = std::time::SystemTime::now();
    let out = run_program(
        "git",
        &all,
        QUIET_ENV,
        &ctx.workdir,
        timeout,
        ctx.output_cap,
        ctx.cancel.as_ref(),
    )
    .map_err(|e| {
        ToolFailure::new(
            "LaunchFailed",
            format!("could not run git: {e}"),
            "check that the working directory exists and that git is installed and on PATH",
        )
    })?;
    if (out.cancelled || out.timed_out) && ["add", "commit", "switch"].contains(&command) {
        remove_stopped_lock(ctx, started);
    }
    if out.cancelled {
        return Err(ToolFailure::new(
            "Cancelled",
            "stopped: the run is stopping",
            "make no more calls; if the run goes on, look at git_status before running it again",
        ));
    }
    if out.timed_out {
        // Part of a commit or a switch may have been done. The rest can simply run again.
        let repeats = !["commit", "switch"].contains(&command);
        return Err(ToolFailure::new(
            "Timeout",
            format!("git {} took too long and was stopped", args.join(" ")),
            if repeats {
                "try again, and ask for less if the call can be narrowed"
            } else {
                "look at git_status and git_log to see what was done before running it again"
            },
        )
        .retryable(repeats));
    }
    let text = |s: &str| s.trim_end().to_string();
    match out.exit_code {
        Some(0) => {
            let stdout = text(&out.stdout);
            let stderr = text(&out.stderr);
            // Some commands (push, switch) report on stderr even when they work.
            Ok(match (stdout.is_empty(), stderr.is_empty()) {
                (_, true) => stdout,
                (true, false) => stderr,
                (false, false) => format!("{stdout}\n{stderr}"),
            })
        }
        code => {
            let said = [text(&out.stderr), text(&out.stdout)]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            let (kind, fix, retryable) = diagnose(&said);
            let message = format!(
                "git {command} failed{}: {}",
                code.map(|c| format!(" (exit {c})")).unwrap_or_default(),
                if said.is_empty() {
                    "no output".into()
                } else {
                    said
                }
            );
            Err(ToolFailure::new(kind, message, fix).retryable(retryable))
        }
    }
}

/// Removes the index lock of a git command that was stopped, when git did not get to do it
/// itself: Windows ends a process without letting it clean up, and elsewhere git can be
/// stopped just as it makes the file. A lock last written before the command `started` is
/// another command's and stays.
fn remove_stopped_lock(ctx: &ToolContext, started: std::time::SystemTime) {
    let Ok(found) = run_program(
        "git",
        &["rev-parse", "--git-path", "index"],
        QUIET_ENV,
        &ctx.workdir,
        Duration::from_secs(5),
        4096,
        None,
    ) else {
        return;
    };
    if found.exit_code != Some(0) {
        return;
    }
    let lock = ctx.workdir.join(format!("{}.lock", found.stdout.trim()));
    // File times come from a clock that can be a tick behind.
    let since = started - Duration::from_millis(20);
    // The stopped process can hold the file for a moment after it ends.
    for _ in 0..50 {
        let ours = std::fs::metadata(&lock)
            .and_then(|m| m.modified())
            .is_ok_and(|written| written >= since);
        if !ours || std::fs::remove_file(&lock).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What git's own words, which `QUIET_ENV` keeps in English, say about a failure: its
/// code, what to do, and whether it may pass by itself.
fn diagnose(said: &str) -> (&'static str, &'static str, bool) {
    let said = said.to_ascii_lowercase();
    let has = |marks: &[&str]| marks.iter().any(|mark| said.contains(mark));
    if has(&["index.lock", "another git process"]) {
        (
            "GitFailed",
            "wait for the other git command to finish, then try again",
            true,
        )
    } else if has(&[
        "could not resolve host",
        "failed to connect",
        "connection timed out",
        "connection was reset",
        "connection reset",
    ]) {
        (
            "GitFailed",
            "check the network connection, then try again",
            true,
        )
    } else if has(&["not a git repository"]) {
        (
            "NotARepository",
            "work without the git tools, or run `git init` with shell if the task calls for a repository",
            false,
        )
    } else if has(&[
        "unknown revision",
        "bad revision",
        "invalid object name",
        "invalid reference",
    ]) {
        (
            "RefNotFound",
            "pick a commit from git_log or a branch from git_branch",
            false,
        )
    } else {
        (
            "GitFailed",
            "read what git said, correct the call or the repository, then run it again",
            false,
        )
    }
}

/// A ref, range, or branch name the model gave. It may not look like an option or hold
/// spaces or control characters, which no real ref does.
pub(crate) fn check_ref(value: &str) -> Result<&str, ToolFailure> {
    let bad = |message: String| {
        ToolFailure::invalid_argument(
            message,
            "give a branch, tag, or commit, such as main or HEAD~1",
        )
    };
    let value = value.trim();
    if value.is_empty() {
        return Err(bad("the ref is empty".into()));
    }
    if value.starts_with('-') || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad(format!("`{value}` is not a ref git would accept here")));
    }
    Ok(value)
}

/// Paths from the model, made relative to the working directory, refusing any outside it.
/// The text says which were rewritten from the main working tree, one per line.
fn check_paths(ctx: &ToolContext, args: &Value) -> Result<(Vec<String>, String), ToolFailure> {
    let bad = |message: &str| {
        ToolFailure::invalid_argument(message, "set `paths` to a list such as [\"src/main.rs\"]")
    };
    let wanted: Vec<String> = match args.get("paths").or_else(|| args.get("path")) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(one)) => vec![one.clone()],
        Some(Value::Array(many)) => many
            .iter()
            .map(|v| {
                v.as_str()
                    .map(String::from)
                    .ok_or_else(|| bad("each path must be a string"))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(bad("`paths` must be a list of strings")),
    };
    let mut notes = String::new();
    let mut paths = Vec::new();
    for p in &wanted {
        let full = in_workdir(ctx, p)?;
        notes.extend(rewrite_note(&ctx.workdir, p, &full));
        paths.push(relative(&ctx.workdir, &full));
    }
    Ok((paths, notes))
}

fn relative(workdir: &Path, full: &Path) -> String {
    let rel = full
        .strip_prefix(crate::normalize_path(workdir))
        .unwrap_or(full)
        .to_string_lossy()
        .replace('\\', "/");
    if rel.is_empty() { ".".into() } else { rel }
}

fn number(args: &Value, key: &str, default: u64, max: u64) -> u64 {
    args.get(key)
        .and_then(Value::as_u64)
        .unwrap_or(default)
        .clamp(1, max)
}

fn flag(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn text_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The branch a create or a switch is about.
fn branch_name(args: &Value) -> Result<&str, ToolFailure> {
    let name = text_arg(args, "name").ok_or_else(|| {
        ToolFailure::invalid_argument(
            "`name` is needed",
            "set `name` to the branch to create or switch to",
        )
    })?;
    check_ref(name)
}

fn or_none(text: String, none: &str) -> String {
    if text.trim().is_empty() {
        none.to_string()
    } else {
        text
    }
}

/// The branch checked out now, or None on a detached HEAD.
pub fn current_branch(ctx: &ToolContext) -> Option<String> {
    git(ctx, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty())
}

// ----- the tools -----

pub struct GitStatus;

impl Tool for GitStatus {
    fn name(&self) -> &'static str {
        "git_status"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Show the branch, how far it is ahead of or behind its upstream, and the files that are changed, staged, or new.".into(),
            parameters: object_schema(json!({}), &[]),
        }
    }

    fn call(&self, ctx: &ToolContext, _args: &Value) -> ToolResult {
        ToolResult::from_result(
            git(
                ctx,
                &["status", "--short", "--branch", "--untracked-files=all"],
            )
            .map(|t| or_none(t, "nothing to report")),
        )
    }
}

pub struct GitDiff;

impl Tool for GitDiff {
    fn name(&self) -> &'static str {
        "git_diff"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Show changes as a diff. With nothing set, the changes not yet staged. `staged` shows what the next commit holds; `base` compares with a ref or a range such as main...HEAD; `paths` narrows it; `stat` lists files and line counts only, a good first look at a large change.".into(),
            parameters: object_schema(
                json!({
                    "staged": { "type": "boolean", "description": "Show staged changes." },
                    "base": { "type": "string", "description": "A ref or range to compare with, such as HEAD~3, main, or main...HEAD." },
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Only these files or folders." },
                    "stat": { "type": "boolean", "description": "Files and line counts only." }
                }),
                &[],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        let run = || -> Result<String, ToolFailure> {
            let mut cmd: Vec<String> = vec!["diff".into()];
            if flag(args, "staged") {
                cmd.push("--cached".into());
            }
            if flag(args, "stat") {
                cmd.push("--stat".into());
            }
            if let Some(base) = text_arg(args, "base") {
                cmd.push(check_ref(base)?.into());
            }
            cmd.push("--".into());
            let (paths, notes) = check_paths(ctx, args)?;
            cmd.extend(paths);
            let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
            git(ctx, &refs).map(|t| notes + &or_none(t, "no changes"))
        };
        ToolResult::from_result(run())
    }
}

pub struct GitLog;

impl Tool for GitLog {
    fn name(&self) -> &'static str {
        "git_log"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "List recent commits, newest first: short hash, date, author, and subject. `ref` picks a branch or range, `path` only commits touching it, `grep` only commits whose message matches.".into(),
            parameters: object_schema(
                json!({
                    "n": { "type": "integer", "minimum": 1, "maximum": MAX_LOG, "description": "How many commits. Default 20." },
                    "ref": { "type": "string", "description": "A branch, tag, or range such as main..HEAD." },
                    "path": { "type": "string", "description": "Only commits that touched this file or folder." },
                    "grep": { "type": "string", "description": "Only commits whose message contains this." }
                }),
                &[],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        let run = || -> Result<String, ToolFailure> {
            let mut cmd: Vec<String> = vec![
                "log".into(),
                format!("-n{}", number(args, "n", DEFAULT_LOG, MAX_LOG)),
                "--date=short".into(),
                "--format=%h %ad %an: %s".into(),
            ];
            if let Some(grep) = text_arg(args, "grep") {
                cmd.push(format!("--grep={grep}"));
                cmd.push("--fixed-strings".into());
                cmd.push("--regexp-ignore-case".into());
            }
            if let Some(r) = text_arg(args, "ref") {
                cmd.push(check_ref(r)?.into());
            }
            cmd.push("--".into());
            let (paths, notes) = check_paths(ctx, args)?;
            cmd.extend(paths);
            let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
            git(ctx, &refs).map(|t| notes + &or_none(t, "no commits"))
        };
        ToolResult::from_result(run())
    }
}

pub struct GitShow;

impl Tool for GitShow {
    fn name(&self) -> &'static str {
        "git_show"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Show one commit: its message and its diff, or with `stat` just the files it changed. With `path`, show that file as it was at the commit instead.".into(),
            parameters: object_schema(
                json!({
                    "ref": { "type": "string", "description": "A commit, branch, or tag, such as HEAD~1 or a short hash." },
                    "path": { "type": "string", "description": "Show this file's content at the commit." },
                    "stat": { "type": "boolean", "description": "Files and line counts only." }
                }),
                &["ref"],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        let run = || -> Result<String, ToolFailure> {
            let r = check_ref(text_arg(args, "ref").unwrap_or("HEAD"))?;
            if let Some(path) = text_arg(args, "path") {
                let full = in_workdir(ctx, path)?;
                // A path in `ref:path` is from the repository's top, not the work folder.
                let prefix = git(ctx, &["rev-parse", "--show-prefix"]).unwrap_or_default();
                let rel = format!("{}{}", prefix.trim(), relative(&ctx.workdir, &full));
                let note = rewrite_note(&ctx.workdir, path, &full).unwrap_or_default();
                return git(ctx, &["show", &format!("{r}:{rel}")]).map(|t| note + &t);
            }
            let mut cmd = vec![
                "show",
                "--format=commit %H%nAuthor: %an <%ae>%nDate: %ad%n%n%B",
            ];
            if flag(args, "stat") {
                cmd.push("--stat");
            }
            cmd.push(r);
            git(ctx, &cmd)
        };
        ToolResult::from_result(run())
    }
}

pub struct GitBranch {
    /// Creating and switching branches is left out for an executor working in a copy of
    /// the project that is merged back as a diff.
    pub can_switch: bool,
}

impl Tool for GitBranch {
    fn name(&self) -> &'static str {
        "git_branch"
    }

    fn spec(&self) -> ToolSpec {
        let actions = if self.can_switch {
            json!(["list", "create", "switch"])
        } else {
            json!(["list"])
        };
        ToolSpec {
            name: self.name().into(),
            description: if self.can_switch {
                "List branches, create a branch and switch to it, or switch to an existing one. Switching keeps uncommitted changes, and git refuses when they would be lost."
            } else {
                "List branches. This run works in a copy of the project that is merged back when it ends, so it stays on its branch."
            }
            .into(),
            parameters: object_schema(
                json!({
                    "action": { "type": "string", "enum": actions },
                    "name": { "type": "string", "description": "The branch to create or switch to." },
                    "from": { "type": "string", "description": "What a new branch starts from. Default: where you are now." }
                }),
                &["action"],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        let run = || -> Result<String, ToolFailure> {
            match text_arg(args, "action").unwrap_or("list") {
                "list" => git(ctx, &["branch", "--all", "-vv", "--no-color"]),
                "create" | "switch" if !self.can_switch => Err(ToolFailure::new(
                    "BranchLocked",
                    "this run works in a copy of the project that is merged back as a diff, so it cannot change branch",
                    "stay on this branch; your changes are merged when you finish",
                )),
                "create" => {
                    let name = branch_name(args)?;
                    let mut cmd = vec!["switch", "-c", name];
                    if let Some(from) = text_arg(args, "from") {
                        cmd.push(check_ref(from)?);
                    }
                    git(ctx, &cmd).map(|t| or_none(t, &format!("on new branch {name}")))
                }
                "switch" => {
                    let name = branch_name(args)?;
                    git(ctx, &["switch", name]).map(|t| or_none(t, &format!("on branch {name}")))
                }
                other => Err(ToolFailure::invalid_argument(
                    format!("unknown action `{other}`"),
                    "use list, create, or switch",
                )),
            }
        };
        ToolResult::from_result(run())
    }
}

pub struct GitCommit;

impl Tool for GitCommit {
    fn name(&self) -> &'static str {
        "git_commit"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Commit. `paths` stages those files first, `all` stages every change including new and deleted files; with neither, what is already staged is committed. The commit uses the git identity set on this computer, and the repository's hooks run.".into(),
            parameters: object_schema(
                json!({
                    "message": { "type": "string", "description": "The commit message: a subject line, then a blank line and more detail if useful." },
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Files or folders to stage first." },
                    "all": { "type": "boolean", "description": "Stage every change first." }
                }),
                &["message"],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        let run = || -> Result<String, ToolFailure> {
            let message = text_arg(args, "message").ok_or_else(|| {
                ToolFailure::invalid_argument(
                    "a commit needs a `message`",
                    "set `message` to a subject line saying what changed",
                )
            })?;
            let (paths, notes) = check_paths(ctx, args)?;
            if flag(args, "all") {
                git(ctx, &["add", "--all"])?;
            } else if !paths.is_empty() {
                let mut cmd = vec!["add", "--"];
                cmd.extend(paths.iter().map(String::as_str));
                git(ctx, &cmd)?;
            }
            let staged = git(ctx, &["diff", "--cached", "--name-only"])?;
            if staged.trim().is_empty() {
                return Err(ToolFailure::new(
                    "NothingStaged",
                    "nothing is staged, so there is nothing to commit",
                    "pass `paths`, or `all`, to stage changes first",
                ));
            }
            git(
                ctx,
                &["commit", "--quiet", "--cleanup=strip", "-m", message],
            )?;
            git(
                ctx,
                &["log", "-n1", "--stat", "--format=committed %h on %D: %s"],
            )
            .map(|t| notes + &t)
            .map_err(|e| {
                e.retryable(false).with_fix(
                    "the commit was made; look at it with git_log, and do not commit again",
                )
            })
        };
        ToolResult::from_result(run())
    }
}

pub struct GitPush;

impl Tool for GitPush {
    fn name(&self) -> &'static str {
        "git_push"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "Push a branch to its remote, with the credentials git already has on this computer, and set it as the branch's upstream. Push your own branch and open a pull request for it: pushing straight to the default branch (main or master) and force pushes are refused.".into(),
            parameters: object_schema(
                json!({
                    "branch": { "type": "string", "description": "The branch to push. Default: the one checked out." },
                    "remote": { "type": "string", "description": "Default: origin." }
                }),
                &[],
            ),
        }
    }

    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult {
        let run = || -> Result<String, ToolFailure> {
            let branch = match text_arg(args, "branch") {
                Some(b) => check_ref(b)?.to_string(),
                None => current_branch(ctx).ok_or_else(|| {
                    ToolFailure::new(
                        "DetachedHead",
                        "HEAD is not on a branch",
                        "create one with git_branch first, or name the `branch` to push",
                    )
                })?,
            };
            let remote = check_ref(text_arg(args, "remote").unwrap_or("origin"))?;
            if branch.starts_with('+') || branch.contains(':') {
                return Err(ToolFailure::new(
                    "PushRefused",
                    "push a plain branch name; force pushes and refspecs are refused",
                    "set `branch` to the branch's name alone, without + or :",
                ));
            }
            let default = default_branch(ctx, remote);
            if ["main", "master"].contains(&branch.as_str()) || default.as_deref() == Some(&branch)
            {
                return Err(ToolFailure::new(
                    "PushRefused",
                    format!("`{branch}` is the default branch, which is not pushed to directly"),
                    "create a branch with git_branch, push that, and open a pull request",
                ));
            }
            git_with(
                ctx,
                &["push", "--porcelain", "--set-upstream", remote, &branch],
                PUSH_TIMEOUT,
            )
        };
        ToolResult::from_result(run())
    }
}

/// The remote's default branch, as the last fetch saw it.
fn default_branch(ctx: &ToolContext, remote: &str) -> Option<String> {
    let head = git(
        ctx,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            &format!("refs/remotes/{remote}/HEAD"),
        ],
    )
    .ok()?;
    head.trim()
        .strip_prefix(&format!("{remote}/"))
        .map(String::from)
}

/// The git tools. `can_commit` gives `git_commit` and branch changes; `can_push` adds
/// `git_push`.
pub fn tools(can_commit: bool, can_push: bool) -> Vec<Box<dyn Tool>> {
    let mut tools: Vec<Box<dyn Tool>> = vec![
        Box::new(GitStatus),
        Box::new(GitDiff),
        Box::new(GitLog),
        Box::new(GitShow),
        Box::new(GitBranch {
            can_switch: can_commit,
        }),
    ];
    if can_commit {
        tools.push(Box::new(GitCommit));
    }
    if can_commit && can_push {
        tools.push(Box::new(GitPush));
    }
    tools
}

/// The git tools that only read.
pub const READ_ONLY: &[&str] = &[
    "git_status",
    "git_diff",
    "git_log",
    "git_show",
    "git_branch",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> (tempfile::TempDir, ToolContext) {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.name", "Test"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "commit.gpgsign", "false"],
        ] {
            git(&ctx, &args).unwrap();
        }
        (dir, ctx)
    }

    fn call(tool: &dyn Tool, ctx: &ToolContext, args: Value) -> ToolResult {
        tool.call(ctx, &args)
    }

    #[test]
    fn status_diff_commit_log_and_show_work_together() {
        let (dir, ctx) = repo();
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        let status = call(&GitStatus, &ctx, json!({}));
        assert!(
            status.ok && status.content.contains("?? a.txt"),
            "{}",
            status.content
        );

        let nothing = call(&GitCommit, &ctx, json!({"message": "x"}));
        assert!(!nothing.ok && nothing.content.contains("nothing is staged"));
        let first = call(
            &GitCommit,
            &ctx,
            json!({"message": "Add a", "paths": ["a.txt"]}),
        );
        assert!(first.ok, "{}", first.content);
        assert!(first.content.contains("Add a") && first.content.contains("a.txt"));

        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        let diff = call(&GitDiff, &ctx, json!({}));
        assert!(diff.content.contains("+two"), "{}", diff.content);
        let stat = call(&GitDiff, &ctx, json!({"stat": true}));
        assert!(stat.content.contains("1 insertion"), "{}", stat.content);
        let second = call(&GitCommit, &ctx, json!({"message": "Add two", "all": true}));
        assert!(second.ok, "{}", second.content);

        let log = call(&GitLog, &ctx, json!({"n": 5}));
        let lines: Vec<&str> = log.content.lines().collect();
        assert_eq!(lines.len(), 2, "{}", log.content);
        assert!(lines[0].ends_with("Test: Add two"));
        let found = call(&GitLog, &ctx, json!({"grep": "ADD A"}));
        assert_eq!(found.content.lines().count(), 1);

        let shown = call(&GitShow, &ctx, json!({"ref": "HEAD"}));
        assert!(shown.content.contains("Add two") && shown.content.contains("+two"));
        let old = call(&GitShow, &ctx, json!({"ref": "HEAD~1", "path": "a.txt"}));
        assert_eq!(old.content, "one");
    }

    #[test]
    fn branches_change_only_when_allowed_and_pushes_stay_off_main() {
        let (dir, ctx) = repo();
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        assert!(call(&GitCommit, &ctx, json!({"message": "init", "all": true})).ok);

        let locked = GitBranch { can_switch: false };
        let refused = call(&locked, &ctx, json!({"action": "create", "name": "work"}));
        assert!(!refused.ok && refused.content.contains("cannot change branch"));

        let branch = GitBranch { can_switch: true };
        let made = call(&branch, &ctx, json!({"action": "create", "name": "work"}));
        assert!(made.ok, "{}", made.content);
        assert_eq!(current_branch(&ctx).as_deref(), Some("work"));
        assert!(call(&branch, &ctx, json!({"action": "switch", "name": "main"})).ok);

        let main = call(&GitPush, &ctx, json!({}));
        assert!(
            !main.ok && main.content.contains("default branch"),
            "{}",
            main.content
        );
        let forced = call(&GitPush, &ctx, json!({"branch": "+work"}));
        assert!(!forced.ok);
        // No remote: git's own error comes back.
        let nowhere = call(&GitPush, &ctx, json!({"branch": "work"}));
        assert!(
            !nowhere.ok && nowhere.content.contains("git push failed"),
            "{}",
            nowhere.content
        );
    }

    /// Each commit is stopped in its hook, where `commit --all` is sure to hold the lock.
    #[test]
    fn stopped_git_commands_leave_no_index_lock_and_no_processes() {
        let (dir, ctx) = repo();
        let root = dir.path().to_path_buf();
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        assert!(call(&GitCommit, &ctx, json!({"message": "init", "all": true})).ok);
        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        let hook = root.join(".git/hooks/pre-commit");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        // The hook goes on to leave a mark if it outlives the stop.
        std::fs::write(
            &hook,
            "#!/bin/sh\n: > .git/in-hook\nsleep 3\n: > .git/outlived\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let lock = root.join(".git/index.lock");
        let in_hook = root.join(".git/in-hook");
        for round in 0..5 {
            let _ = std::fs::remove_file(&in_hook);
            let mut stopping = ctx.clone();
            let (held, reached) = (lock.clone(), in_hook.clone());
            stopping.cancel = Some(crate::Cancel::new(move || {
                let reached = reached.exists();
                assert!(!reached || held.exists(), "the commit holds the lock");
                reached
            }));
            let stopped = git(&stopping, &["commit", "--all", "-m", "x"]).unwrap_err();
            assert!(
                stopped.message().contains("the run is stopping"),
                "{stopped:?}"
            );
            assert!(!lock.exists(), "round {round} left a lock");
            // The next command that needs the index works at once.
            git(&ctx, &["add", "--all"]).unwrap();
        }
        // Stopped as it starts, before or after it takes the lock.
        let mut slow = ctx.clone();
        slow.shell_timeout = Duration::ZERO;
        for round in 0..20 {
            let stopped = git(&slow, &["add", "--all"]).unwrap_err();
            assert!(stopped.message().contains("took too long"), "{stopped:?}");
            assert!(!lock.exists(), "round {round} left a lock");
        }
        std::thread::sleep(Duration::from_millis(3500));
        assert!(!lock.exists(), "a stopped command went on");
        assert!(!root.join(".git/outlived").exists(), "a hook went on");

        // A lock that was there first is another command's, and stays.
        let other = std::fs::File::create(&lock).unwrap();
        other
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        drop(other);
        git(&slow, &["add", "--all"]).unwrap_err();
        assert!(lock.exists(), "another command's lock was removed");
    }

    #[test]
    fn refs_and_paths_are_checked_before_git_sees_them() {
        let (_dir, ctx) = repo();
        let option = call(&GitDiff, &ctx, json!({"base": "--output=x"}));
        assert!(!option.ok && option.content.contains("not a ref"));
        let outside = call(&GitDiff, &ctx, json!({"paths": ["../elsewhere"]}));
        assert!(!outside.ok && outside.content.contains("outside the working directory"));
        let names: Vec<&str> = tools(false, true).iter().map(|t| t.name()).collect();
        assert_eq!(names, READ_ONLY);
        assert!(tools(true, true).iter().any(|t| t.name() == "git_push"));
        assert!(!tools(true, false).iter().any(|t| t.name() == "git_push"));
    }
}
