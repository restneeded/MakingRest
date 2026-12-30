//! Tools the agent can call: `shell`, `job_output` and `job_kill` for its background
//! commands (see `jobs`), `read_file`, `grep`, `list_dir`, `diff_since`,
//! `write_file`, `edit_file`, `finish`,
//! when research is on, `web_search` and `web_fetch`, when git is on, the git tools and
//! `github` (see the `git` and `github` modules), the reverse engineering tools (see the
//! `re` module), and the profile-aware workbench helper tool (see `workbench`).
//!
//! File writes and edits only accept paths inside the run's working directory. In a linked
//! git worktree, an absolute path into the main working tree means the same file in the
//! worktree (see `paths`). That check is lexical: it resolves `.` and `..` but does not
//! follow symbolic links. Reads also accept absolute paths into the selected game's folder,
//! the current run's folder, and MakingRest's payload, and its key-free config file. There
//! links are followed, so one that leads out of those folders is refused.
//!
//! The shell tool is not sandboxed. It runs with the user's own permissions, starting in
//! the working directory, so point runs at a directory you are willing to let it change.
//! No tool changes MakingRest's own state folder: writes there are refused, and so are
//! commands that name it and do more than read (see `state`). The selected game's folder is
//! kept the same way, except that commands may also start its programs and copy files out of
//! it (see `game`, which says what reading a command cannot catch).

mod failure;
mod files;
mod game;
pub mod git;
pub mod github;
mod guard;
pub mod html;
mod jobs;
pub mod killtree;
mod paths;
#[cfg(windows)]
mod pshost;
#[cfg(feature = "re")]
pub mod re;
pub mod research;
mod search;
mod shell;
mod state;
mod steps;
#[cfg(test)]
mod testserver;
mod textdiff;
pub mod workbench;

/// The validator of the workbench's own errors, so tools and helper share one.
#[cfg(test)]
#[path = "../../makingrest-workbench/tests/support/envelope_check.rs"]
mod envelope_check;
#[cfg(test)]
mod envelope_tests;

pub use files::{EditFile, ReadFile, WriteFile};
pub use jobs::{JobKill, JobOutput, Jobs};
pub use research::{ResearchKeys, WebFetch, WebSearch};
pub use search::{Grep, ListDir};
pub use shell::{
    ShellOutput, ShellTool, run_program, run_shell, run_shell_until, shell_name, syntax_error,
    warm as warm_shell,
};
pub use steps::{DiffSince, StepHistory};
pub use workbench::{WorkbenchTool, WorkbenchToolContext};

use failure::ToolFailure;
use makingrest_models::ToolSpec;
use serde_json::{Value, json};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_SHELL_TIMEOUT: Duration = Duration::from_secs(120);
/// Shell output kept per stream. Longer output keeps its start and its end. Everything
/// kept is sent to the model and stays in the conversation, so this is small: a command
/// that prints more is better narrowed with a filter than read whole.
pub const DEFAULT_OUTPUT_CAP: usize = 16 * 1024;
/// Workbench output returned whole. A longer body goes to a file in the run folder.
pub const DEFAULT_WORKBENCH_CAP: usize = 4 * 1024;
const MIN_OUTPUT_CAP: usize = 512;

#[derive(Debug, Clone)]
pub struct ToolContext {
    pub workdir: PathBuf,
    pub shell_timeout: Duration,
    pub output_cap: usize,
    /// Asked while a long tool call runs. When it says yes, the call is cut short, so a
    /// person who stops the run does not wait for a slow command to finish.
    pub cancel: Option<Cancel>,
    /// Files and folders, relative to `workdir`, that other executors working beside
    /// this one own. `write_file` and `edit_file` leave them alone.
    pub keep_out: Vec<String>,
    /// When not empty, the only files and folders, relative to `workdir`, that
    /// `write_file` and `edit_file` change: an executor working beside others owns these.
    pub only_in: Vec<String>,
    /// Helper context for the `workbench` tool when the run has workbench enabled.
    pub workbench: Option<WorkbenchToolContext>,
    /// The selected game's install folder. The file tools read it and never change it, even
    /// when it is kept inside `workdir`, and shell commands that could change it are
    /// refused. The one exception is a project kept inside the game's folder, whose own
    /// files stay writable.
    pub game_dir: Option<PathBuf>,
    /// The current run's data folder, including its pinned workbench menu template.
    pub run_dir: Option<PathBuf>,
    /// MakingRest's state folder, which holds goals.db and every run's data. Tools may read
    /// it and never change it. Without it, the folder is told from `run_dir`.
    pub state_dir: Option<PathBuf>,
    /// The run that facts found through this context are recorded under, when it is not
    /// the one this process was started for: an executor run inside its planner's process.
    pub run_id: Option<String>,
    /// The game this call is scoped to, passed to the workbench helper. None when no game is
    /// active.
    pub game_id: Option<String>,
    /// What each step of the run changed, kept by the toolbox for `diff_since` and for
    /// `read_file` with `since`.
    pub steps: StepHistory,
    /// Shell commands left running in the background. Clones of this context share them,
    /// and they are ended when the last clone is dropped.
    pub jobs: Jobs,
}

impl ToolContext {
    pub fn new(workdir: impl Into<PathBuf>) -> Self {
        Self {
            workdir: workdir.into(),
            shell_timeout: DEFAULT_SHELL_TIMEOUT,
            output_cap: DEFAULT_OUTPUT_CAP,
            cancel: None,
            keep_out: Vec::new(),
            only_in: Vec::new(),
            workbench: None,
            game_dir: None,
            run_dir: None,
            state_dir: None,
            run_id: None,
            game_id: None,
            steps: StepHistory::default(),
            jobs: Jobs::default(),
        }
    }

    /// Refuses a shell command that names MakingRest's state folder and does more than
    /// read, or that could change the selected game's folder. The shell tool asks this
    /// itself; checks, which run without a tool, ask it too.
    pub fn check_command(&self, command: &str) -> Result<(), String> {
        guard::command(self, command).map_err(|failure| failure.message().to_string())
    }

    /// Refuses a change to `path` (resolved) when another executor working beside this
    /// one owns it. Upper and lower case count as the same, as on Windows.
    pub fn check_keep_out(&self, path: &Path, requested: &str) -> Result<(), String> {
        let key = |p: &Path| -> Vec<String> {
            normalize(p)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
                .collect()
        };
        let target = key(path);
        let inside = |area: &String| {
            let owned = key(&self.workdir.join(area.trim_end_matches(['/', '\\'])));
            !owned.is_empty() && target.starts_with(&owned)
        };
        if !self.only_in.is_empty() && !self.only_in.iter().any(inside) {
            return Err(format!(
                "`{requested}` is outside the files you own ({}). Other executors are working on the rest of the project at the same time, and changes outside your files are not merged. Leave it, and if your task needs a change there, say so in your report.",
                self.only_in.join(", ")
            ));
        }
        for area in &self.keep_out {
            let owned = key(&self.workdir.join(area.trim_end_matches(['/', '\\'])));
            if !owned.is_empty() && target.starts_with(&owned) {
                return Err(format!(
                    "`{requested}` belongs to another executor working beside you at the same time ({area}); changing it here would clash with its work. Leave it, and if your task needs a change there, say so in your report."
                ));
            }
        }
        Ok(())
    }
}

/// A check that says whether the work in progress should stop.
#[derive(Clone)]
pub struct Cancel(Arc<dyn Fn() -> bool + Send + Sync>);

impl Cancel {
    pub fn new(check: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(check))
    }

    pub fn is_set(&self) -> bool {
        (self.0)()
    }
}

impl fmt::Debug for Cancel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Cancel")
    }
}

/// What a tool hands back to the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResult {
    pub ok: bool,
    pub content: String,
    /// Set only by `finish`. The agent loop stops when it sees this.
    pub finish_summary: Option<String>,
}

impl ToolResult {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            ok: true,
            content: content.into(),
            finish_summary: None,
        }
    }

    /// A call that failed, with `content` as it is. The tools here answer their own errors
    /// with a `ToolFailure` instead, which has the one shape for them.
    pub fn error(content: impl Into<String>) -> Self {
        Self {
            ok: false,
            content: content.into(),
            finish_summary: None,
        }
    }

    pub fn finish(summary: impl Into<String>) -> Self {
        let summary = summary.into();
        Self {
            ok: true,
            content: format!("finished: {summary}"),
            finish_summary: Some(summary),
        }
    }

    fn from_result(result: Result<String, ToolFailure>) -> Self {
        result.map_or_else(Self::from, Self::ok)
    }
}

/// Tools are shared between threads, so calls that only read can run at the same time.
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn spec(&self) -> ToolSpec;
    fn call(&self, ctx: &ToolContext, args: &Value) -> ToolResult;
}

/// Ends the run with a summary.
pub struct Finish;

impl Tool for Finish {
    fn name(&self) -> &'static str {
        "finish"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().into(),
            description: "End the run. Call this once the goal is met, or when you cannot make further progress, with a short summary of what was done or what blocked you.".into(),
            parameters: object_schema(
                json!({ "summary": { "type": "string", "description": "What was done, or what blocked you." } }),
                &["summary"],
            ),
        }
    }

    fn call(&self, _ctx: &ToolContext, args: &Value) -> ToolResult {
        match args.get("summary").and_then(Value::as_str).map(str::trim) {
            Some(summary) if !summary.is_empty() => ToolResult::finish(summary),
            _ => ToolFailure::invalid_argument(
                "finish needs a non empty `summary` string",
                "set `summary` to what was done, or what blocked you",
            )
            .into(),
        }
    }
}

/// The set of tools offered to the model.
pub struct Toolbox {
    tools: Vec<Box<dyn Tool>>,
}

impl Toolbox {
    /// The Phase 1 set, with the tools that find and compare text instead of reading it
    /// whole: shell, job_output, job_kill, read_file, grep, list_dir, diff_since,
    /// write_file, edit_file, finish.
    pub fn standard() -> Self {
        Self {
            tools: vec![
                Box::new(ShellTool),
                Box::new(JobOutput),
                Box::new(JobKill),
                Box::new(ReadFile),
                Box::new(Grep),
                Box::new(ListDir),
                Box::new(DiffSince),
                Box::new(WriteFile),
                Box::new(EditFile),
                Box::new(Finish),
            ],
        }
    }

    /// Adds `web_search` and `web_fetch`. Either key may be missing: search then falls
    /// back to DuckDuckGo, which needs none.
    pub fn with_research(self, keys: ResearchKeys) -> Self {
        self.with_research_from(move || keys.clone(), research::Endpoints::default())
    }

    /// Like `with_research`, but asks `keys` for the current keys at the start of every
    /// search, so a key saved while the run works is used from the next search on.
    pub fn with_research_from(
        mut self,
        keys: impl Fn() -> ResearchKeys + Send + Sync + 'static,
        endpoints: research::Endpoints,
    ) -> Self {
        self.tools
            .push(Box::new(WebSearch::with_resolver(keys, endpoints)));
        self.tools.push(Box::new(WebFetch));
        self
    }

    /// Adds the git tools, and `github` when there is a token for it. `can_commit` gives
    /// commits and branch changes, left out for an executor working in a copy that is
    /// merged back as a diff. `github_writes` gives `git_push` and GitHub's comment,
    /// issue, and pull request actions, which act in public under the person's account.
    ///
    /// Without a token `github` could only read public repositories at a low rate, which
    /// `web_fetch` does as well, and its description is sent with every request, so it
    /// is left out.
    pub fn with_git(
        mut self,
        can_commit: bool,
        github_token: Option<String>,
        github_writes: bool,
    ) -> Self {
        self.tools.extend(git::tools(can_commit, github_writes));
        if github_token
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
        {
            self.tools
                .push(Box::new(github::GitHub::new(github_token, github_writes)));
        }
        self
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.iter().map(|tool| tool.spec()).collect()
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.tools.iter().map(|tool| tool.name()).collect()
    }

    /// Runs a tool by name with the raw JSON arguments the model sent. Problems with the
    /// name or the arguments come back as an error result so the model can correct itself.
    pub fn call(&self, ctx: &ToolContext, name: &str, raw_arguments: &str) -> ToolResult {
        let Some(tool) = self.tools.iter().find(|tool| tool.name() == name) else {
            return ToolFailure::new(
                "UnknownTool",
                format!("unknown tool `{name}`"),
                format!(
                    "use one of the available tools: {}",
                    self.names().join(", ")
                ),
            )
            .into();
        };
        let args: Value = if raw_arguments.trim().is_empty() {
            json!({})
        } else {
            match serde_json::from_str(raw_arguments) {
                Ok(value) => value,
                Err(e) => {
                    return ToolFailure::invalid_argument(
                        format!("arguments are not valid JSON: {e}"),
                        "send the arguments as one JSON object, with quotes, backslashes, and line breaks inside text escaped",
                    )
                    .into();
                }
            }
        };
        if !args.is_object() {
            return ToolFailure::invalid_argument(
                "arguments must be a JSON object",
                "send the arguments by name, such as {\"path\": \"notes.txt\"}",
            )
            .into();
        }
        ctx.steps.around(ctx, name, &args, || tool.call(ctx, &args))
    }
}

/// Resolves a path the model gave against the working directory and refuses anything that
/// lands outside it. When the working directory is in a linked git worktree, an absolute
/// path into the repository's main working tree becomes the same path in the worktree.
/// The check is lexical and does not follow symbolic links.
pub fn resolve_in_workdir(workdir: &Path, requested: &str) -> Result<PathBuf, String> {
    if requested.trim().is_empty() {
        return Err("path is empty".into());
    }
    paths::locate(workdir, requested)
        .ok_or_else(|| format!("path `{requested}` is outside the working directory"))
}

/// Resolves a path for the tools that read. Besides the working directory they reach the
/// selected game's folder, the current run's folder, MakingRest's bundled payload, and its
/// key-free config file, each by an absolute path. Writes and edits keep to
/// `resolve_in_workdir`.
///
/// The game's and the run's folders may themselves be inside the main working tree. They
/// are shared, not copied into a worktree, so files in them are read where they are.
/// Outside the working directory links are followed: what counts is where a path leads.
pub fn resolve_read_path(
    workdir: &Path,
    game_dir: Option<&Path>,
    run_dir: Option<&Path>,
    requested: &str,
) -> Result<PathBuf, String> {
    let located = resolve_in_workdir(workdir, requested);
    // A relative path starts at the working directory, and is refused when it climbs out.
    if !Path::new(requested).has_root() {
        return located;
    }
    let path = paths::as_given(workdir, requested);
    // The worktree's copy is the one to read, unless only the original exists.
    let original = match &located {
        Ok(used) if paths::key(used) == paths::key(&path) => return located,
        Ok(copy) => !copy.exists() && path.exists(),
        Err(_) => true,
    };
    // A shared folder kept inside the project, and not the project folder itself.
    let in_project = |dir: &Path| {
        dir.to_str()
            .and_then(|dir| paths::locate(workdir, dir))
            .is_some_and(|dir| !paths::is_inside(&dir, workdir))
    };
    let shared = [game_dir, run_dir]
        .into_iter()
        .flatten()
        .any(|dir| state::leads_into(dir, &path) && (original || in_project(dir)));
    if shared || (original && is_installed(&path)) {
        return Ok(path);
    }
    located
}

/// Whether `path` is in MakingRest's bundled payload, or is a config file it reads.
fn is_installed(path: &Path) -> bool {
    let root = makingrest_payload::root::env_root()
        .or_else(makingrest_payload::root::exe_root)
        .unwrap_or_else(makingrest_payload::root::default_install_root);
    if state::leads_into(&root.join("payload"), path) {
        return true;
    }
    let from_env = |name: &str| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let home = from_env("MAKINGREST_HOME").map(|home| home.join("config.toml"));
    [
        Some(root.join("config.toml")),
        from_env(makingrest_models::config::CONFIG_ENV),
        home,
    ]
    .into_iter()
    .flatten()
    .any(|config| paths::key(&state::absolute(&config)) == paths::key(path))
}

pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    normalize(path)
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(crate) fn string_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing string argument `{key}`"))
}

/// Reads an output cap: a number of bytes, or one with a `K` or `M` suffix.
pub(crate) fn parse_cap(text: &str) -> Result<usize, String> {
    let t = text.trim();
    let (digits, unit) = if let Some(n) = t.strip_suffix(['k', 'K']) {
        (n, 1024)
    } else if let Some(n) = t.strip_suffix(['m', 'M']) {
        (n, 1024 * 1024)
    } else {
        (t, 1)
    };
    digits
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_mul(unit))
        .filter(|n| *n >= MIN_OUTPUT_CAP)
        .ok_or_else(|| {
            format!(
                "`{text}` is not an output cap: use {MIN_OUTPUT_CAP} bytes or more, such as 2048, 16K, or 1M"
            )
        })
}

pub(crate) fn object_schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_is_offered_only_with_a_token() {
        let without = Toolbox::standard().with_git(true, None, false);
        assert!(without.names().contains(&"git_status"));
        assert!(!without.names().contains(&"github"));
        let blank = Toolbox::standard().with_git(true, Some("  ".into()), false);
        assert!(!blank.names().contains(&"github"));
        let with = Toolbox::standard().with_git(true, Some("t".into()), false);
        assert!(with.names().contains(&"github"));
    }

    #[test]
    fn reads_allow_only_the_payload_and_config_outside_the_workdir() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        unsafe { std::env::set_var("MAKINGREST_ROOT", dir.path()) };
        let template = dir.path().join("payload/templates/external/main.cpp");
        let config = dir.path().join("config.toml");
        assert_eq!(
            resolve_read_path(&work, None, None, template.to_str().unwrap()).unwrap(),
            template
        );
        assert_eq!(
            resolve_read_path(&work, None, None, config.to_str().unwrap()).unwrap(),
            config
        );
        let outside = dir.path().join("other.txt");
        assert!(resolve_read_path(&work, None, None, outside.to_str().unwrap()).is_err());
        let game = dir.path().join("game");
        let client = game.join("bin/client.dll");
        assert_eq!(
            resolve_read_path(&work, Some(&game), None, client.to_str().unwrap()).unwrap(),
            client
        );
        assert!(resolve_read_path(&work, Some(&game), None, outside.to_str().unwrap()).is_err());
        let run = dir.path().join("run");
        let menu = run.join("workbench/menu.json");
        assert_eq!(
            resolve_read_path(&work, None, Some(&run), menu.to_str().unwrap()).unwrap(),
            menu
        );
        assert!(resolve_read_path(&work, None, Some(&run), outside.to_str().unwrap()).is_err());
        assert!(resolve_in_workdir(&work, template.to_str().unwrap()).is_err());
        if cfg!(windows) {
            let shouted = template.to_str().unwrap().to_uppercase();
            assert!(resolve_read_path(&work, None, None, &shouted).is_ok());
        }
        // Only the working directory is reached by a relative path, and `..` is resolved.
        for path in ["../game/a.txt", "../../game/a.txt", "../run/a.txt"] {
            assert!(resolve_read_path(&work, Some(&game), Some(&run), path).is_err());
        }
        let climbs = game.join("../other.txt");
        assert!(resolve_read_path(&work, Some(&game), None, climbs.to_str().unwrap()).is_err());
        // An unset folder reaches nothing.
        let unset = Some(Path::new(""));
        assert!(resolve_read_path(&work, unset, unset, outside.to_str().unwrap()).is_err());
        unsafe { std::env::remove_var("MAKINGREST_ROOT") };
    }

    #[test]
    fn paths_stay_inside_the_workdir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(
            resolve_in_workdir(root, "a/b.txt").unwrap(),
            normalize(&root.join("a").join("b.txt"))
        );
        assert!(resolve_in_workdir(root, "a/../b.txt").is_ok());
        assert!(resolve_in_workdir(root, "../escape.txt").is_err());
        assert!(resolve_in_workdir(root, "a/../../escape.txt").is_err());
        assert!(resolve_in_workdir(root, "").is_err());
        let mut ctx = ToolContext::new(root);
        ctx.keep_out = vec!["report.py".into(), "pkg/".into()];
        let at = |p: &str| ctx.check_keep_out(&resolve_in_workdir(root, p).unwrap(), p);
        assert!(at("report.py").is_err());
        assert!(at("Report.PY").is_err());
        assert!(at("pkg/m.py").is_err());
        assert!(at("cli.py").is_ok());
        assert!(at("report.py.bak").is_ok());
        // An executor that owns files changes nothing else.
        let mut mine = ToolContext::new(root);
        mine.only_in = vec!["cli.py".into(), "tests/".into()];
        let own = |p: &str| mine.check_keep_out(&resolve_in_workdir(root, p).unwrap(), p);
        assert!(own("cli.py").is_ok());
        assert!(own("tests/test_cli.py").is_ok());
        assert!(
            own("report.py")
                .unwrap_err()
                .contains("outside the files you own")
        );
        assert!(own("cli.py.bak").is_err());
        let other = tempfile::tempdir().unwrap();
        let outside = other.path().join("x.txt");
        assert!(resolve_in_workdir(root, outside.to_str().unwrap()).is_err());
        let inside = root.join("ok.txt");
        assert!(resolve_in_workdir(root, inside.to_str().unwrap()).is_ok());
    }

    #[test]
    fn output_caps_parse_bytes_and_suffixes_and_have_their_defaults() {
        assert_eq!(DEFAULT_WORKBENCH_CAP, 4096);
        assert_eq!(DEFAULT_OUTPUT_CAP, 16384);
        assert_eq!(ToolContext::new(".").output_cap, DEFAULT_OUTPUT_CAP);
        for (text, bytes) in [
            ("512", 512),
            (" 8192 ", 8192),
            ("4K", 4096),
            ("16k", 16384),
            ("1M", 1024 * 1024),
        ] {
            assert_eq!(parse_cap(text), Ok(bytes), "{text}");
        }
        for text in [
            "",
            "K",
            "0",
            "511",
            "-1",
            "4KB",
            "1.5K",
            "99999999999999999999",
            "18446744073709551615K",
        ] {
            let error = parse_cap(text).unwrap_err();
            assert!(error.contains("is not an output cap"), "{error}");
        }
    }

    #[test]
    fn toolbox_reports_bad_names_and_bad_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let tools = Toolbox::standard();
        let unknown = tools.call(&ctx, "launch_rockets", "{}");
        assert!(!unknown.ok);
        assert!(unknown.content.contains("read_file"));
        assert!(!tools.call(&ctx, "read_file", "{not json").ok);
        assert!(!tools.call(&ctx, "read_file", "[1, 2]").ok);
        assert_eq!(
            tools.names(),
            [
                "shell",
                "job_output",
                "job_kill",
                "read_file",
                "grep",
                "list_dir",
                "diff_since",
                "write_file",
                "edit_file",
                "finish"
            ]
        );
        assert_eq!(tools.specs().len(), 10);
    }

    #[test]
    fn finish_needs_a_summary() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let tools = Toolbox::standard();
        let done = tools.call(&ctx, "finish", r#"{"summary": "all good"}"#);
        assert_eq!(done.finish_summary.as_deref(), Some("all good"));
        assert!(
            tools
                .call(&ctx, "finish", r#"{"summary": "  "}"#)
                .finish_summary
                .is_none()
        );
        assert!(!tools.call(&ctx, "finish", "{}").ok);
    }
}
