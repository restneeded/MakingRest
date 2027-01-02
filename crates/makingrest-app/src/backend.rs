//! Everything the app does that is not window plumbing: finding the state folder and the
//! CLI, reading runs, tasks, memory, and the config file, and turning a request from the
//! window into CLI arguments. None of it depends on Tauri, so it is tested like any other
//! crate.

use base64::Engine;
use makingrest_core::eventlog::{Event, EventKind, read_events_page, read_events_tail};
use makingrest_core::usage::{RoleTokens, RunMetrics, TokenStats};
use makingrest_core::{draft, inbox, paths};
use makingrest_goal::{RunStatus, TITLE_FILE, TaskStatus, TaskStore, clean_title};
use makingrest_memory::{
    MemoryRecord, MemoryStore, RecordId, Scope, SqliteStore, estimate_tokens, render_compact_line,
};
use makingrest_models::config::{CONFIG_ENV, CONFIG_FILE_NAME, Config};
use makingrest_models::keys;
use makingrest_models::registry;
use makingrest_wbcore::{
    AntiCheatClass, Capability, EngineFamily, Mode, PROFILE_SCHEMA, ProfileView, TargetKindHint,
    ToolProfile, view as profile_view,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Task store and goal state, in the state folder. Same name the CLI uses.
pub const GOALS_DB: &str = "goals.db";
/// Default memory database, in the state folder. Same name the CLI uses.
pub const MEMORY_DB: &str = "memory.db";
/// Environment variable that points the app at a specific `makingrest` binary.
pub const CLI_ENV: &str = "MAKINGREST_CLI";
/// Longest string kept in an event sent to the window. The full text stays in the log.
const MAX_FIELD: usize = 4000;
/// A run whose log has not moved for this long, and that the app did not start, is shown
/// as interrupted rather than running.
const QUIET_AFTER_MS: u64 = 120_000;

/// Windows flag that keeps a console program from opening a console window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Windows flags that let a run outlive the window that started it: a process group of
/// its own, so nothing sent to the window's group reaches it, and out of the window's job,
/// which may be set to end every process in it when the window closes.
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(windows)]
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Starts a program that should keep running after the app closes, such as a run. A job
/// that does not allow leaving it refuses the first try; the program then starts inside
/// it, as before.
pub fn spawn_detached(command: &mut Command) -> std::io::Result<std::process::Child> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(
            CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB,
        );
        match command.spawn() {
            Ok(child) => return Ok(child),
            // Access denied: the job the app is in does not let processes leave it.
            Err(e) if e.raw_os_error() == Some(5) => {
                command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
            }
            Err(e) => return Err(e),
        }
    }
    command.spawn()
}

pub fn to_ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn now_ms() -> u64 {
    to_ms(SystemTime::now())
}

/// Same rule as the CLI: a run id is a plain folder name.
pub fn valid_run_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The config file the CLI would read: `MAKINGREST_CONFIG`, then `config.toml` in the
/// state folder. Returns the path and whether it came from the environment.
pub fn config_path(state_dir: &Path) -> (PathBuf, bool) {
    if let Some(path) = std::env::var_os(CONFIG_ENV).filter(|v| !v.is_empty()) {
        return (PathBuf::from(path), true);
    }
    (state_dir.join(CONFIG_FILE_NAME), false)
}

pub fn load_config(state_dir: &Path) -> Result<Config, String> {
    let (path, required) = config_path(state_dir);
    Config::load(&path, required).map_err(|e| e.to_string())
}

/// Same rule as the CLI's memory path.
pub fn memory_path(state_dir: &Path, config: &Config) -> PathBuf {
    match &config.memory.path {
        Some(path) if path.is_absolute() => path.clone(),
        Some(path) => state_dir.join(path),
        None => state_dir.join(MEMORY_DB),
    }
}

/// Finds the CLI: `MAKINGREST_CLI`, then `bin\makingrest.exe` next to the app (the
/// installed layout), then `makingrest.exe` next to the app (a cargo build), then PATH.
pub fn find_cli() -> Option<PathBuf> {
    let name = format!("makingrest{}", std::env::consts::EXE_SUFFIX);
    if let Some(path) = std::env::var_os(CLI_ENV).filter(|v| !v.is_empty()) {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    // Installed layout: MAKINGREST_ROOT points at the install root holding bin\.
    if let Some(root) = std::env::var_os("MAKINGREST_ROOT").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(root).join("bin").join(&name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        for candidate in [
            dir.join("bin").join(&name),
            dir.join(&name),
            dir.parent()
                .map(|p| p.join("bin").join(&name))
                .unwrap_or_default(),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    // PATH is a development fallback only, and can be disabled for tests.
    if std::env::var_os("MAKINGREST_PAYLOAD_ONLY").is_some_and(|v| v == "1") {
        return None;
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(&name))
            .find(|p| p.is_file())
    })
}

/// A command for the CLI that never opens a console window and never waits on input.
pub fn cli_command(cli: &Path) -> Command {
    let mut command = Command::new(cli);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Runs a short CLI command and returns its output, or its error text.
pub fn run_cli(cli: &Path, args: &[String], state_dir: &Path) -> Result<String, String> {
    let output = cli_command(cli)
        .args(args)
        .env(paths::HOME_ENV, state_dir)
        .output()
        .map_err(|e| format!("could not start {}: {e}", cli.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success() {
        Ok(stdout)
    } else {
        let text = if stderr.trim().is_empty() {
            stdout
        } else {
            stderr
        };
        Err(text.trim().trim_start_matches("error: ").to_string())
    }
}

// ----- starting runs -----

/// What the New run screen sends.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StartRequest {
    pub goal: Option<String>,
    pub goal_file: Option<String>,
    pub model: Option<String>,
    pub workdir: String,
    /// Game install folder shared read-only with planners and executors.
    pub game_dir: String,
    pub project: Option<String>,
    pub verify: Vec<String>,
    pub visual: Vec<String>,
    pub windows: Vec<String>,
    pub processes: Vec<String>,
    pub full_screen: bool,
    pub allow_control: bool,
    pub judge_model: Option<String>,
    pub max_steps: Option<u32>,
    pub max_time: Option<String>,
    pub git_checkpoints: bool,
    /// Skip the checks in the [run] defaults for this run.
    pub no_default_checks: bool,
    /// Turn mouse and keyboard off for this run even if the defaults turn it on.
    pub no_allow_control: bool,
    /// Which monitor for this run: empty for the default, or primary, all, or an id.
    pub monitor: Option<String>,
    /// Visual goal images. The CLI copies them into the run's folder.
    pub goal_images: Vec<String>,
    /// A cheaper model to hand the work to. The run's model then plans.
    pub executor: Option<String>,
    /// Let one model do all the work even if the config names an executor.
    pub no_executor: bool,
    /// Declared run intent: `cheat` or `other_work`. The interview requires this choice.
    pub work_intent: Option<String>,
    /// Workbench mode for the produced cheat: external, internal, or dma.
    pub mode: Option<String>,
    /// Trusted overlay provider selected for an External run.
    pub overlay_provider: Option<String>,
    /// Runtime memory driver selected for the generated External cheat.
    pub runtime_driver: Option<String>,
    /// Saved menu template id, or a path to a template file, pinned to this run.
    pub menu_template: Option<String>,
    /// Game profile id to preload, or `none` to leave the run on auto-detect.
    pub game_id: Option<String>,
    /// For a DMA run through the paired agent: the installed game program on the paired
    /// machine, which the run may start in place.
    pub remote_target: Option<String>,
    /// For a DMA run through the paired agent: the game's install folder on the paired
    /// machine, whose programs the run may start in place.
    pub remote_game_dir: Option<String>,
    /// Use this machine's screen even for a DMA run through the paired agent.
    pub local_desktop: bool,
}

pub(crate) fn filled(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// A full Windows path with a drive, such as `C:\Games` or `C:/Games`, as the paired PC
/// needs it: a relative path would name a folder on this machine.
pub(crate) fn is_drive_path(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

fn push_each(args: &mut Vec<String>, flag: &str, values: &[String]) {
    for value in values.iter().map(|v| v.trim()).filter(|v| !v.is_empty()) {
        args.push(flag.into());
        args.push(value.into());
    }
}

/// Turns a request into `makingrest run` arguments. The checks here only cover what the
/// window can get wrong. The CLI still validates everything.
pub fn run_args(req: &StartRequest) -> Result<Vec<String>, String> {
    let mut args = vec!["run".to_string(), "--quiet".to_string()];
    let other_work = filled(&req.work_intent) == Some("other_work");
    if other_work {
        args.push("--no-workbench".into());
    }
    match (filled(&req.goal), filled(&req.goal_file)) {
        (_, Some(file)) => {
            args.push("--goal-file".into());
            args.push(file.into());
        }
        (Some(goal), None) => {
            args.push("--goal".into());
            args.push(goal.into());
        }
        (None, None) => return Err("Write a goal or pick a goal file.".into()),
    }
    // Left out when empty, so the app can pass the Desktop folder it resolved.
    if !req.workdir.trim().is_empty() {
        args.push("--workdir".into());
        args.push(req.workdir.trim().into());
    }
    if !other_work && !req.game_dir.trim().is_empty() {
        args.push("--game-dir".into());
        args.push(req.game_dir.trim().into());
    }
    if let Some(model) = filled(&req.model) {
        if !model.contains(':') && model != "fake" {
            return Err(
                "The model needs the form provider:model, such as openrouter:minimax/minimax-m4."
                    .into(),
            );
        }
        args.push("--model".into());
        args.push(model.into());
    }
    if let Some(executor) = filled(&req.executor) {
        if !executor.contains(':') {
            return Err(
                "The executor needs the form provider:model, such as openrouter:minimax/minimax-m4."
                    .into(),
            );
        }
        args.push("--executor".into());
        args.push(executor.into());
    } else if req.no_executor {
        args.push("--no-executor".into());
    }
    if let Some(project) = filled(&req.project) {
        args.push("--project".into());
        args.push(project.into());
    }
    push_each(&mut args, "--verify", &req.verify);
    push_each(&mut args, "--visual", &req.visual);
    push_each(&mut args, "--window", &req.windows);
    push_each(&mut args, "--process", &req.processes);
    if req.full_screen {
        args.push("--full-screen".into());
    }
    if req.allow_control {
        args.push("--allow-control".into());
    } else if req.no_allow_control {
        args.push("--no-allow-control".into());
    }
    if req.no_default_checks {
        args.push("--no-default-checks".into());
    }
    if let Some(judge) = filled(&req.judge_model) {
        args.push("--judge-model".into());
        args.push(judge.into());
    }
    if let Some(steps) = req.max_steps {
        args.push("--max-steps".into());
        args.push(steps.to_string());
    }
    if let Some(time) = filled(&req.max_time) {
        args.push("--max-time".into());
        args.push(time.into());
    }
    if req.git_checkpoints {
        args.push("--git-checkpoints".into());
    }
    if let Some(monitor) = filled(&req.monitor) {
        args.push("--monitor".into());
        args.push(monitor.into());
    }
    if let Some(mode) = filled(&req.mode).filter(|_| !other_work) {
        args.push("--mode".into());
        args.push(mode.into());
    }
    if let Some(provider) = filled(&req.overlay_provider).filter(|_| !other_work) {
        args.push("--overlay-provider".into());
        args.push(provider.into());
    }
    if let Some(driver) = filled(&req.runtime_driver).filter(|_| !other_work) {
        args.push("--runtime-driver".into());
        args.push(driver.into());
    }
    if let Some(template) = filled(&req.menu_template).filter(|_| !other_work) {
        args.push("--menu-template".into());
        args.push(template.into());
    }
    if let Some(game) = filled(&req.game_id).filter(|_| !other_work) {
        args.push("--game".into());
        args.push(game.into());
    }
    if let Some(target) = filled(&req.remote_target).filter(|_| !other_work) {
        if !is_drive_path(target) {
            return Err(
                "Give the game program on the paired PC as a full path, such as C:\\Games\\Demo\\demo.exe."
                    .into(),
            );
        }
        args.push("--remote-target".into());
        args.push(target.into());
    }
    if let Some(dir) = filled(&req.remote_game_dir).filter(|_| !other_work) {
        if !is_drive_path(dir) {
            return Err(
                "Give the game folder on the paired PC as a full path, such as C:\\Games\\Demo."
                    .into(),
            );
        }
        args.push("--remote-game-dir".into());
        args.push(dir.into());
    }
    if req.local_desktop && !other_work {
        args.push("--local-desktop".into());
    }
    push_each(&mut args, "--goal-image", &req.goal_images);
    Ok(args)
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ResumeRequest {
    pub run: String,
    pub model: Option<String>,
    /// Turn control on, or with `no_allow_control` off. With neither the run keeps the
    /// control it had.
    pub allow_control: bool,
    pub no_allow_control: bool,
    /// New step limit for the whole run, counting the steps already used. Empty keeps the
    /// run's stored limit.
    pub max_steps: Option<u32>,
    /// New time limit for the whole run, such as 2h, counting the time already spent.
    pub max_time: Option<String>,
    /// Another game folder for the run, shared read-only. Empty text goes on without one,
    /// and None keeps the folder the run has.
    pub game_dir: Option<String>,
    /// Another folder for the run to work in. None or empty text keeps the one it has.
    pub workdir: Option<String>,
}

/// The game folder the person chose, or None for an empty box.
pub fn checked_game_dir(text: &str) -> Result<Option<&str>, String> {
    checked_dir("game", text)
}

/// The work folder to resume a run in, or None to keep the one it has.
pub fn checked_workdir(req: &ResumeRequest) -> Result<Option<&str>, String> {
    checked_dir("work", req.workdir.as_deref().unwrap_or_default())
}

/// A chosen folder has to be a full path: the CLI would take any other from the folder it
/// is started in.
fn checked_dir<'a>(which: &str, text: &'a str) -> Result<Option<&'a str>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let dir = Path::new(text);
    if !dir.is_absolute() {
        return Err(format!(
            "The {which} folder needs its full path, not `{text}`."
        ));
    }
    if !dir.is_dir() {
        return Err(format!(
            "The {which} folder {text} does not exist or is not a folder."
        ));
    }
    Ok(Some(text))
}

/// Reads an image for a thumbnail in the window. Refuses files that are not images or
/// are very large, so the window cannot be used to read other files.
pub fn image_preview(path: &Path) -> Result<String, String> {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") {
        return Err(format!(
            "{} is not a png, jpg, gif, or webp image",
            path.display()
        ));
    }
    let size = fs::metadata(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?
        .len();
    if size > 25 * 1024 * 1024 {
        return Err(format!("{} is larger than 25 MB", path.display()));
    }
    let bytes = fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let jpeg = makingrest_perception::Frame::from_image_bytes(&bytes)
        .ok()
        .and_then(|frame| jpeg_thumbnail(&frame, 320))
        .ok_or_else(|| format!("could not decode {} as an image", path.display()))?;
    Ok(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(jpeg)
    ))
}

pub fn resume_args(req: &ResumeRequest) -> Result<Vec<String>, String> {
    if !valid_run_id(&req.run) {
        return Err(format!("`{}` is not a run id", req.run));
    }
    let mut args = vec![
        "resume".to_string(),
        "--quiet".into(),
        "--run".into(),
        req.run.clone(),
    ];
    if let Some(model) = filled(&req.model) {
        args.push("--model".into());
        args.push(model.into());
    }
    if req.allow_control {
        args.push("--allow-control".into());
    } else if req.no_allow_control {
        args.push("--no-allow-control".into());
    }
    if let Some(steps) = req.max_steps {
        if steps == 0 {
            return Err("The step limit must be at least 1.".into());
        }
        args.push("--max-steps".into());
        args.push(steps.to_string());
    }
    if let Some(time) = filled(&req.max_time) {
        args.push("--max-time".into());
        args.push(time.into());
    }
    if let Some(dir) = filled(&req.game_dir) {
        args.push("--game-dir".into());
        args.push(dir.into());
    }
    if let Some(dir) = filled(&req.workdir) {
        args.push("--workdir".into());
        args.push(dir.into());
    }
    Ok(args)
}

/// Changes the game folder in a run's stored settings and returns the one it had. None
/// when the run is not in the task store, which the CLI refuses to resume anyway.
fn store_game_dir(state_dir: &Path, run: &str, dir: Value) -> Result<Option<Value>, String> {
    let Some(tasks) = open_tasks(state_dir) else {
        return Ok(None);
    };
    let Some(record) = tasks.run(run).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let mut settings = record.settings;
    let Some(fields) = settings.as_object_mut() else {
        return Ok(None);
    };
    let before = fields.insert("game_dir".into(), dir).unwrap_or_default();
    tasks
        .save_settings(run, &settings)
        .map_err(|e| e.to_string())?;
    Ok(Some(before))
}

/// Continues a run as asked. The CLI uses `--game-dir` for one session and has no flag to
/// go without the stored folder, so a changed one is stored here first, for this resume
/// and later ones. If the run does not go on, it gets back the folder it had.
///
/// The CLI itself stores the work folder `--workdir` names, and puts the old one back when
/// it fails, even after it has named the run.
pub fn resume(cli: &Path, req: &ResumeRequest, state_dir: &Path) -> Result<Launched, String> {
    resume_by(req, state_dir, |args| launch(cli, args, None, state_dir))
}

fn resume_by<T>(
    req: &ResumeRequest,
    state_dir: &Path,
    launch: impl FnOnce(&[String]) -> Result<T, String>,
) -> Result<T, String> {
    let args = resume_args(req)?;
    let game_dir = match req.game_dir.as_deref() {
        Some(text) => Some(checked_game_dir(text)?.map_or(Value::Null, Value::from)),
        None => None,
    };
    let workdir = checked_workdir(req)?;
    if game_dir.is_none() && workdir.is_none() {
        return launch(&args);
    }
    if inbox::is_live(&paths::run_dir(state_dir, &req.run)) {
        let which = if workdir.is_none() { "game" } else { "work" };
        return Err(format!(
            "Stop the run first, then change its {which} folder."
        ));
    }
    let old_workdir = match workdir {
        Some(_) => stored_workdir(state_dir, &req.run)?,
        None => None,
    };
    let old_game_dir = match game_dir {
        Some(dir) => store_game_dir(state_dir, &req.run, dir)?,
        None => None,
    };
    launch(&args).map_err(|mut e| {
        if let Some(Err(undo)) = old_game_dir.map(|dir| store_game_dir(state_dir, &req.run, dir)) {
            e += &format!("\nThe run's game folder could not be put back: {undo}");
        }
        // A CLI that was killed for taking too long could not put it back itself.
        if let Some(Err(undo)) = old_workdir.map(|dir| restore_workdir(state_dir, &req.run, &dir)) {
            e += &format!("\nThe run's work folder could not be put back: {undo}");
        }
        e
    })
}

/// The folder a run works in, or None when it is not in the task store.
fn stored_workdir(state_dir: &Path, run: &str) -> Result<Option<PathBuf>, String> {
    let Some(tasks) = open_tasks(state_dir) else {
        return Ok(None);
    };
    let record = tasks.run(run).map_err(|e| e.to_string())?;
    Ok(record.map(|r| r.workdir))
}

/// Gives a run back its work folder, if it has another one now.
fn restore_workdir(state_dir: &Path, run: &str, dir: &Path) -> Result<(), String> {
    if stored_workdir(state_dir, run)?.is_none_or(|now| now == dir) {
        return Ok(());
    }
    let tasks = open_tasks(state_dir).ok_or("the task store could not be opened")?;
    tasks.save_workdir(run, dir).map_err(|e| e.to_string())
}

/// Why a stopped run cannot be continued as asked: it has used up a limit, which counts
/// the whole run, and the request names no larger one. The CLI refuses the same; asked
/// here first, a message is not left queued for a run that did not go on.
pub fn spent_budget_refusal(summary: &RunSummary, req: &ResumeRequest) -> Option<String> {
    let steps = req.max_steps.or(summary.max_steps)?;
    // A new time limit is text the CLI reads, and it says so when that is too small.
    let secs = match filled(&req.max_time) {
        Some(_) => u64::MAX,
        None => summary.max_wall_secs?,
    };
    let spent = summary.metrics.spent(steps, secs)?;
    Some(if spent.steps {
        format!(
            "This run has used {} steps, and its limit of {steps} counts the whole run. Set a higher step limit to continue it.",
            summary.metrics.steps
        )
    } else {
        "This run has used up its time limit, which counts the whole run. Set a longer time limit to continue it.".into()
    })
}

/// The run id from the CLI's first lines of output: `run <id>` for a new run and
/// `resuming run <id>` for a resumed one.
pub fn run_id_from_output(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let line = line.trim();
        let id = line
            .strip_prefix("resuming run ")
            .or_else(|| line.strip_prefix("run "))?;
        valid_run_id(id).then(|| id.to_string())
    })
}

/// A CLI run the app started. Its output goes to a file rather than a pipe, so the run
/// keeps going, and keeps writing, if the window is closed.
pub struct Launched {
    pub run_id: String,
    pub child: Child,
    pub output: PathBuf,
}

/// How long the CLI output of a run the app started is kept.
const KEEP_LAUNCH_LOGS: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// Removes launch logs last written more than `keep` before `now`. The run's own log and
/// state are elsewhere; these only hold what the CLI printed.
fn prune_launch_logs(dir: &Path, now: SystemTime, keep: Duration) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with("launch-") && name.ends_with(".log")) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > keep);
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Starts the CLI and waits until it has named its run, or has failed.
pub fn launch(
    cli: &Path,
    args: &[String],
    workdir: Option<&Path>,
    state_dir: &Path,
) -> Result<Launched, String> {
    let launch_dir = state_dir.join("app");
    fs::create_dir_all(&launch_dir)
        .map_err(|e| format!("could not create {}: {e}", launch_dir.display()))?;
    prune_launch_logs(&launch_dir, SystemTime::now(), KEEP_LAUNCH_LOGS);
    let output = launch_dir.join(format!("launch-{}.log", now_ms()));
    let file = fs::File::create(&output)
        .map_err(|e| format!("could not create {}: {e}", output.display()))?;
    let err = file.try_clone().map_err(|e| e.to_string())?;
    let mut command = cli_command(cli);
    command
        .args(args)
        .env(paths::HOME_ENV, state_dir)
        .stdout(file)
        .stderr(err);
    if let Some(dir) = workdir {
        command.current_dir(dir);
    }
    // The run belongs to its own process, not the window: closing the app, or the app
    // crashing, leaves it running, and opening the app again finds it.
    let mut child = spawn_detached(&mut command)
        .map_err(|e| format!("could not start {}: {e}", cli.display()))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let text = fs::read_to_string(&output).unwrap_or_default();
        if let Some(run_id) = run_id_from_output(&text) {
            return Ok(Launched {
                run_id,
                child,
                output,
            });
        }
        if let Ok(Some(status)) = child.try_wait() {
            let text = fs::read_to_string(&output).unwrap_or_default();
            let message = text
                .lines()
                .map(|l| l.trim_start_matches("error: "))
                .collect::<Vec<_>>()
                .join("\n");
            return Err(if message.trim().is_empty() {
                format!("makingrest exited with {status} before the run started")
            } else {
                message.trim().to_string()
            });
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            return Err("makingrest did not start a run within 30 seconds".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

// ----- reading runs -----

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RunSummary {
    pub id: String,
    pub goal: String,
    /// The name a person gave the run, shown in place of the goal.
    pub title: Option<String>,
    /// running, interrupted, verified, finished, needs_review, stopped, stuck, failed, or
    /// the Phase 1 end reason for runs without a task store record.
    pub status: String,
    /// Why the run last ended, such as step_budget, which `status` only calls stopped.
    /// None while it goes, after a kill, and once it has been resumed.
    pub end: Option<String>,
    pub detail: Option<String>,
    pub model: String,
    pub workdir: String,
    /// The game install folder the run reads and never changes, when it has one.
    pub game_dir: Option<String>,
    pub project: Option<String>,
    pub started_ms: u64,
    pub last_event_ms: u64,
    pub steps: u64,
    pub tool_calls: u64,
    pub checks_total: usize,
    pub checks_passed: usize,
    pub resumable: bool,
    /// The run's step limit, counted over all its sessions.
    pub max_steps: Option<u32>,
    /// The run's time limit in seconds, counted over all its sessions.
    pub max_wall_secs: Option<u64>,
    /// Calls, resets, handoffs, and time for the whole run, executors included.
    pub metrics: RunMetrics,
    /// A process is running this run: one the app started, or one from the command line.
    pub live: bool,
    /// Tokens spent so far and how full the conversation is.
    pub tokens: TokenStats,
    /// The executor model, when the run's model plans and hands the work to it.
    pub executor: Option<String>,
    /// Tokens by role and model. More than one entry only when the run handed work off.
    pub roles: Vec<RoleTokens>,
    /// The run's cheat mode when it uses the workbench: external, internal, or dma.
    pub workbench_mode: Option<String>,
    /// The pinned menu template id, when the run has one.
    pub menu_template: Option<String>,
    /// For a DMA run through the paired agent: the game program and install folder on the
    /// paired PC that the run may start, as the run stored them.
    pub remote_target: Option<String>,
    pub remote_game_dir: Option<String>,
    /// The game profile the run was pointed at or detected, when known.
    pub game_id: Option<String>,
    pub game: Option<String>,
    /// The target binary hash the run worked on, when known.
    pub target_hash: Option<String>,
    /// The tools and guidance selected for the run's mode, game, target, and menu.
    pub profile: Option<ProfileView>,
}

/// Rebuilds a UI profile view from the compact profile object in a `run_started` event.
pub(crate) fn profile_view_from_event(value: &Value) -> Option<ProfileView> {
    if !value.is_object() {
        return None;
    }
    let mode: Mode = serde_json::from_value(value.get("mode")?.clone()).ok()?;
    let engine: EngineFamily = serde_json::from_value(value.get("engine")?.clone()).ok()?;
    let anti_cheat: AntiCheatClass =
        serde_json::from_value(value.get("anti_cheat")?.clone()).ok()?;
    let target_kind: TargetKindHint =
        serde_json::from_value(value.get("target_kind")?.clone()).ok()?;
    let capabilities: BTreeSet<Capability> =
        serde_json::from_value(value.get("capabilities")?.clone()).ok()?;
    let re_tools: Vec<String> = serde_json::from_value(value.get("re_tools")?.clone()).ok()?;
    let helper_commands: Vec<String> =
        serde_json::from_value(value.get("helper_commands")?.clone()).ok()?;
    let profile = ToolProfile {
        schema: PROFILE_SCHEMA,
        mode,
        engine,
        anti_cheat,
        target_kind,
        capabilities,
        re_tools,
        helper_commands,
        notes: Vec::new(),
    };
    Some(profile_view(&profile))
}

pub fn run_ids(state_dir: &Path) -> Vec<String> {
    let mut ids: Vec<String> = fs::read_dir(paths::runs_dir(state_dir))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|e| e.path().is_dir())
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|id| valid_run_id(id))
                .filter(|id| !paths::is_executor_run(state_dir, id))
                .collect()
        })
        .unwrap_or_default();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids
}

pub fn open_tasks(state_dir: &Path) -> Option<TaskStore> {
    let path = state_dir.join(GOALS_DB);
    path.is_file()
        .then(|| TaskStore::open(&path).ok())
        .flatten()
}

/// The name in a run's folder, which is the one that counts, or the stored one when the
/// file cannot be read.
fn run_title(state_dir: &Path, id: &str, stored: Option<&str>) -> Option<String> {
    makingrest_goal::read_title(&paths::run_dir(state_dir, id))
        .unwrap_or_else(|_| stored.map(str::to_string))
}

/// Names a run, or with an empty name lets it go by its goal again, and returns the name
/// as it was kept. Its goal, conversation, and event log are not touched, so the run may be
/// going at the time.
pub fn rename_run(state_dir: &Path, id: &str, title: &str) -> Result<Option<String>, String> {
    if !valid_run_id(id) {
        return Err(format!("`{id}` is not a run id"));
    }
    let run_dir = paths::run_dir(state_dir, id);
    if !run_dir.is_dir() {
        return Err(format!("There is no run {id}. It may have been deleted."));
    }
    // One rename at a time, so the file and the store end with the same name.
    static RENAMING: Mutex<()> = Mutex::new(());
    let _one = RENAMING.lock().unwrap_or_else(|e| e.into_inner());
    let title = clean_title(title);
    let before = run_title(state_dir, id, None);
    let failed = |e: String| format!("Could not rename the run: {e}");
    makingrest_goal::write_title(&run_dir, title.as_deref()).map_err(|e| failed(e.to_string()))?;
    if let Some(tasks) = open_tasks(state_dir)
        && let Err(e) = tasks.save_title(id, title.as_deref())
    {
        let _ = makingrest_goal::write_title(&run_dir, before.as_deref());
        return Err(failed(e.to_string()));
    }
    Ok(title)
}

/// Executor run ids a planner started in processes of their own, by the marker file in
/// each executor's run folder.
pub fn executor_run_ids(state_dir: &Path, planner_id: &str) -> Vec<String> {
    executor_run_map(state_dir)
        .remove(planner_id)
        .unwrap_or_default()
}

/// All planner-to-executor ownership links with one directory scan. Clear Runs uses this
/// once rather than rescanning the complete run folder for every planner.
fn executor_run_map(state_dir: &Path) -> HashMap<String, Vec<String>> {
    let mut by_planner: HashMap<String, Vec<String>> = HashMap::new();
    let Ok(entries) = fs::read_dir(paths::runs_dir(state_dir)) else {
        return by_planner;
    };
    for entry in entries.filter_map(Result::ok).filter(|e| e.path().is_dir()) {
        let Some(id) = entry
            .file_name()
            .into_string()
            .ok()
            .filter(|id| valid_run_id(id))
        else {
            continue;
        };
        let mark = entry.path().join(paths::EXECUTOR_MARK);
        let Ok(planner) = fs::read_to_string(mark) else {
            continue;
        };
        let planner = planner.trim();
        if valid_run_id(planner) {
            by_planner.entry(planner.to_string()).or_default().push(id);
        }
    }
    for ids in by_planner.values_mut() {
        ids.sort_unstable();
    }
    by_planner
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteRunOut {
    pub removed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearRunsOut {
    /// Planner run ids (or orphan database rows) whose folders and rows were removed.
    pub removed: Vec<String>,
    /// Run ids skipped because a process is still using them.
    pub running: Vec<String>,
}

fn evict_facts(events_path: &Path) {
    let mut guard = FACTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cache) = guard.as_mut() {
        cache.remove(events_path);
    }
}

/// Deletes one run: its run folder, every executor run folder it owns, and their task,
/// claim, checkpoint, and run rows. `memory.db` and `binary.db` are left alone. A folder
/// that cannot be removed (a file lock on Windows, say) returns an error before the task
/// row is deleted, so the delete can be retried.
pub fn delete_run(state_dir: &Path, id: &str, is_live: bool) -> Result<DeleteRunOut, String> {
    if !valid_run_id(id) {
        return Err(format!("`{id}` is not a run id"));
    }
    if is_live {
        return Err("Stop the run first.".into());
    }
    let executors = executor_run_ids(state_dir, id);
    for executor in &executors {
        if inbox::is_live(&paths::run_dir(state_dir, executor)) {
            return Err("Stop the run first.".into());
        }
    }
    let mut folders: Vec<PathBuf> = vec![paths::run_dir(state_dir, id)];
    folders.extend(
        executors
            .iter()
            .map(|executor| paths::run_dir(state_dir, executor)),
    );
    let mut existed = false;
    for folder in &folders {
        if !folder.exists() {
            continue;
        }
        existed = true;
        fs::remove_dir_all(folder)
            .map_err(|e| format!("could not delete {}: {e}", folder.display()))?;
    }
    let db_removed = if state_dir.join(GOALS_DB).is_file() {
        let mut store = TaskStore::open(&state_dir.join(GOALS_DB)).map_err(|e| e.to_string())?;
        let mut removed = store.delete_run(id).map_err(|e| e.to_string())?;
        for executor in &executors {
            removed |= store.delete_run(executor).map_err(|e| e.to_string())?;
        }
        removed
    } else {
        false
    };
    if !existed && !db_removed {
        return Err(format!("no run `{id}`"));
    }
    evict_facts(&paths::events_path(state_dir, id));
    for executor in &executors {
        evict_facts(&paths::events_path(state_dir, executor));
    }
    Ok(DeleteRunOut { removed: true })
}

/// Deletes every stopped run: stopped planner folders (and their executor folders),
/// plus any orphaned database rows whose folder is already gone. Live runs are skipped
/// and returned in `running`. `memory.db` and `binary.db` stay untouched.
///
/// A folder that cannot be removed keeps its run, rows and all, so clearing can be tried
/// again. The other runs are still cleared before the error is returned.
pub fn clear_runs(
    state_dir: &Path,
    is_live: impl Fn(&str) -> bool,
) -> Result<ClearRunsOut, String> {
    let mut ids = run_ids(state_dir);
    if state_dir.join(GOALS_DB).is_file()
        && let Ok(store) = TaskStore::open(&state_dir.join(GOALS_DB))
        && let Ok(stored) = store.run_ids()
    {
        for id in stored {
            if valid_run_id(&id) && !ids.contains(&id) && !paths::run_dir(state_dir, &id).exists() {
                ids.push(id);
            }
        }
    }
    ids.sort_unstable_by(|a, b| b.cmp(a));
    ids.dedup();
    let executors = executor_run_map(state_dir);
    let mut removed = Vec::new();
    let mut running = Vec::new();
    let mut database_ids = Vec::new();
    let mut failed = None;
    for id in ids {
        let children = executors.get(&id).map(Vec::as_slice).unwrap_or_default();
        if is_live(&id)
            || children
                .iter()
                .any(|child| inbox::is_live(&paths::run_dir(state_dir, child)))
        {
            running.push(id);
            continue;
        }
        // The planner goes last: while its folder is there, its executors can be found.
        let error = children.iter().chain([&id]).find_map(|run| {
            let folder = paths::run_dir(state_dir, run);
            if !folder.exists() {
                return None;
            }
            fs::remove_dir_all(&folder)
                .err()
                .map(|e| format!("could not delete {}: {e}", folder.display()))
        });
        if let Some(error) = error {
            failed.get_or_insert(error);
            continue;
        }
        database_ids.extend(children.iter().cloned());
        database_ids.push(id.clone());
        removed.push(id);
    }
    if !database_ids.is_empty() && state_dir.join(GOALS_DB).is_file() {
        let mut store = TaskStore::open(&state_dir.join(GOALS_DB)).map_err(|e| e.to_string())?;
        store
            .delete_runs(&database_ids)
            .map_err(|e| e.to_string())?;
    }
    for run in &database_ids {
        evict_facts(&paths::events_path(state_dir, run));
    }
    match failed {
        Some(error) => Err(error),
        None => Ok(ClearRunsOut { removed, running }),
    }
}

/// What the run list needs from a run's log, kept so the list does not read every log
/// again on every refresh.
#[derive(Debug, Clone, Default)]
struct LogFacts {
    started: Option<Event>,
    ended: Option<Event>,
    steps: u64,
    tool_calls: u64,
    last_event_ms: u64,
    tokens: TokenStats,
    roles: Vec<RoleTokens>,
    metrics: RunMetrics,
}

/// Each log's reader, by path, with what it has read so far.
type FactsCache = HashMap<PathBuf, FactsReader>;
static FACTS: Mutex<Option<FactsCache>> = Mutex::new(None);

/// Reads the facts of one log. Tool results and messages, most of a long log, are skipped
/// without being parsed, since nothing in the summary comes from them.
fn log_facts(path: &Path) -> LogFacts {
    let stamp = fs::metadata(path)
        .ok()
        .map(|m| (m.len(), m.modified().map(|t| to_ms(t) as u128).unwrap_or(0)));
    let mut guard = FACTS.lock().unwrap_or_else(|e| e.into_inner());
    let cache = guard.get_or_insert_with(HashMap::new);
    if let Some(entry) = cache.get(path)
        && stamp.is_some()
        && entry.stamp == stamp
    {
        return entry.facts.clone();
    }
    if cache.len() > 2_000 {
        cache.clear();
    }
    let entry = cache
        .entry(path.to_path_buf())
        .or_insert_with(|| FactsReader::new(path));
    // A log shorter than what was read of it is a new log at the same path.
    if stamp.is_none_or(|(len, _)| len < entry.tail.offset()) {
        *entry = FactsReader::new(path);
    }
    entry.read_on(stamp);
    entry.facts.clone()
}

/// The events from before `before` that the part of a run from `before` on needs to be
/// shown by itself: the newest plan, for each executor still working at `before`, its
/// start and newest plan, and the start of each background job that had not ended, which
/// says whose executors go on when the planner does. In order.
pub fn run_context(state_dir: &Path, id: &str, before: u64) -> Vec<EventOut> {
    let path = paths::events_path(state_dir, id);
    let _ = log_facts(&path);
    let guard = FACTS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(reader) = guard.as_ref().and_then(|c| c.get(&path)) else {
        return Vec::new();
    };
    let mut events: Vec<Event> = Vec::new();
    if let Some(plan) = reader.plan.as_ref().filter(|p| p.seq < before) {
        events.push(plan.clone());
    }
    for facts in reader.executors.values() {
        let Some(start) = facts.start.as_ref().filter(|s| s.seq < before) else {
            continue;
        };
        if facts.ended_seq.is_some_and(|end| end < before) {
            continue;
        }
        events.push(start.clone());
        if let Some(plan) = facts.plan.as_ref().filter(|p| p.seq < before) {
            events.push(plan.clone());
        }
    }
    for job in reader.jobs.values() {
        if job.start.seq < before && job.ended_seq.is_none_or(|end| end >= before) {
            events.push(job.start.clone());
        }
    }
    events.sort_by_key(|e| e.seq);
    events.into_iter().map(event_out).collect()
}

/// The newest `max` events of a run, read from the end of its log.
pub fn events_tail(state_dir: &Path, id: &str, max: usize) -> Vec<EventOut> {
    read_events_tail(&paths::events_path(state_dir, id), max)
        .unwrap_or_default()
        .into_iter()
        .map(event_out)
        .collect()
}

/// What a run's log says so far, kept per log and brought up to date by reading only the
/// lines written since. A live run's log grows every few seconds and the window asks for
/// its summary each time, so it is never read from the start again, and no event is
/// kept: only the start and end events and running totals.
struct FactsReader {
    tail: makingrest_core::eventlog::LogTail,
    /// The newest plan, and for each executor its start, newest plan, and end: what the
    /// newest part of a long run needs to be shown without the rest (`run_context`).
    plan: Option<Event>,
    executors: std::collections::BTreeMap<u32, ExecutorFacts>,
    /// The work handed out in the background, by job id.
    jobs: std::collections::BTreeMap<String, JobFacts>,
    stamp: Option<(u64, u128)>,
    started: Option<Event>,
    ended: Option<Event>,
    steps: u64,
    tool_calls: u64,
    /// Tool calls its executors made, counted like its own without being parsed.
    executor_tool_calls: u64,
    last_ms: u64,
    usage: makingrest_core::usage::UsageFold,
    facts: LogFacts,
}

#[derive(Default)]
struct ExecutorFacts {
    start: Option<Event>,
    plan: Option<Event>,
    ended_seq: Option<u64>,
}

/// A background job. The planner goes on while its executors work.
struct JobFacts {
    /// The entry that says it started, without the briefings in it.
    start: Event,
    executors: Vec<u32>,
    ended_seq: Option<u64>,
}

/// Reads a background job's start or end from a memory event, and takes the executors of
/// one that ended as ended, logged or not.
fn note_job(
    jobs: &mut std::collections::BTreeMap<String, JobFacts>,
    executors: &mut std::collections::BTreeMap<u32, ExecutorFacts>,
    event: &Event,
) {
    let job = &event.data["job"];
    match event.data["action"].as_str() {
        Some("delegate_started") => {
            let Some(id) = job["id"].as_str() else { return };
            let numbers = job["executors"].as_array().into_iter().flatten();
            let numbers = numbers.filter_map(|e| e["number"].as_u64().map(|n| n as u32));
            let numbers: Vec<u32> = numbers.collect();
            let mut start = event.clone();
            if let Some(data) = start.data.as_object_mut() {
                data.remove("delegations");
            }
            jobs.entry(id.to_string()).or_insert(JobFacts {
                start,
                executors: numbers,
                ended_seq: None,
            });
        }
        Some("delegate_ended") => {
            let Some(facts) = job.as_str().and_then(|id| jobs.get_mut(id)) else {
                return;
            };
            facts.ended_seq.get_or_insert(event.seq);
            for number in &facts.executors {
                if let Some(executor) = executors.get_mut(number) {
                    executor.ended_seq.get_or_insert(event.seq);
                }
            }
        }
        _ => {}
    }
}

impl FactsReader {
    fn new(path: &Path) -> Self {
        Self {
            tail: makingrest_core::eventlog::LogTail::new(path.to_path_buf()),
            plan: None,
            executors: Default::default(),
            jobs: Default::default(),
            stamp: None,
            started: None,
            ended: None,
            steps: 0,
            tool_calls: 0,
            executor_tool_calls: 0,
            last_ms: 0,
            usage: Default::default(),
            facts: LogFacts::default(),
        }
    }

    fn read_on(&mut self, stamp: Option<(u64, u128)>) {
        let (mut tool_calls, mut executor_tool_calls) = (0u64, 0u64);
        // Only what the summary needs is parsed: a step's reply for its tokens, the
        // start, resume, and end, failed model calls, which use up a step, memory
        // injections, compactions, and an executor's start, replies, compactions, and the
        // planner's answers to it. Tool calls are only counted.
        let (mut started, mut ended) = (self.started.take(), self.ended.take());
        let (mut steps, mut last_ms) = (self.steps, self.last_ms);
        let usage = &mut self.usage;
        let (plan, executors, jobs) = (&mut self.plan, &mut self.executors, &mut self.jobs);
        self.tail.read_new_each(
            |outer, inner| {
                if outer == "tool_call" {
                    tool_calls += 1;
                } else if outer == "executor" && inner == "tool_call" {
                    executor_tool_calls += 1;
                }
                matches!(
                    outer,
                    "run_started"
                        | "run_resumed"
                        | "run_ended"
                        | "model_message"
                        | "model_error"
                        | "memory"
                        | "compaction"
                        | "requirements"
                        | "plan"
                ) || (outer == "executor"
                    && matches!(
                        inner,
                        "run_started"
                            | "model_message"
                            | "advice"
                            | "compaction"
                            | "plan"
                            | "run_ended"
                    ))
            },
            |event| {
                last_ms = event.at_ms;
                usage.add(&event);
                if event.kind == EventKind::Executor
                    && let Some((number, inner)) =
                        makingrest_core::eventlog::unwrap_executor(&event)
                {
                    let facts = executors.entry(number).or_default();
                    match inner.kind {
                        EventKind::RunStarted if facts.start.is_none() => {
                            facts.start = Some(event.clone())
                        }
                        EventKind::Plan => facts.plan = Some(event.clone()),
                        EventKind::RunEnded => facts.ended_seq = Some(event.seq),
                        _ => {}
                    }
                }
                // The planner waits while a handoff is out: its next step or a resume means
                // every such executor has stopped, logged or not. Those in the background
                // work on through both, and the run's end ends them too.
                let run_ended = event.kind == EventKind::RunEnded;
                if run_ended
                    || matches!(event.kind, EventKind::ModelMessage | EventKind::RunResumed)
                {
                    for (number, facts) in executors.iter_mut() {
                        if facts.start.is_some()
                            && facts.ended_seq.is_none()
                            && (run_ended || !jobs.values().any(|j| j.executors.contains(number)))
                        {
                            facts.ended_seq = Some(event.seq);
                        }
                    }
                }
                if run_ended {
                    for job in jobs.values_mut() {
                        job.ended_seq.get_or_insert(event.seq);
                    }
                }
                match event.kind {
                    EventKind::Memory => note_job(jobs, executors, &event),
                    EventKind::RunStarted if started.is_none() => started = Some(event),
                    EventKind::RunEnded => ended = Some(event),
                    // Resumed since, so how it ended before is no longer how it stands.
                    EventKind::RunResumed => ended = None,
                    EventKind::ModelMessage => steps += 1,
                    EventKind::Plan => *plan = Some(event),
                    _ => {}
                }
            },
        );
        (self.started, self.ended, self.steps, self.last_ms) = (started, ended, steps, last_ms);
        self.tool_calls += tool_calls;
        self.executor_tool_calls += executor_tool_calls;
        self.stamp = stamp;
        self.facts = LogFacts {
            started: self.started.clone(),
            ended: self.ended.clone(),
            steps: self.steps,
            tool_calls: self.tool_calls,
            // A skipped event can be the last one; the file's own time stands in for it.
            last_event_ms: self.last_ms.max(stamp.map_or(0, |(_, m)| m as u64)),
            tokens: self.usage.stats(),
            roles: self.usage.roles(),
            metrics: RunMetrics {
                tool_calls: self.tool_calls + self.executor_tool_calls,
                delegated_tool_calls: self.executor_tool_calls,
                ..self.usage.metrics()
            },
        };
    }
}

pub fn summarize(state_dir: &Path, id: &str, tasks: Option<&TaskStore>, live: bool) -> RunSummary {
    let facts = log_facts(&paths::events_path(state_dir, id));
    let started = facts.started.as_ref();
    let field = |key: &str| {
        started
            .and_then(|e| e.data[key].as_str())
            .unwrap_or("")
            .to_string()
    };
    let ended = facts.ended.as_ref();
    let steps = facts.steps;
    let tool_calls = facts.tool_calls;
    let last_event_ms = facts.last_event_ms;
    let record = tasks.and_then(|t| t.run(id).ok().flatten());
    let checks = tasks.and_then(|t| t.tasks(id).ok()).unwrap_or_default();
    let event_profile = started.and_then(|e| profile_view_from_event(&e.data["profile"]));
    let stored_profile = record.as_ref().and_then(|r| {
        let value = r.settings.get("workbench")?.get("profile")?.clone();
        serde_json::from_value::<ToolProfile>(value)
            .ok()
            .map(|profile| profile_view(&profile))
    });
    let mut summary = RunSummary {
        id: id.to_string(),
        goal: field("goal"),
        title: run_title(
            state_dir,
            id,
            record.as_ref().and_then(|r| r.title.as_deref()),
        ),
        status: String::new(),
        end: ended
            .filter(|_| !live)
            .and_then(|e| e.data["end"].as_str())
            .map(str::to_string),
        detail: None,
        model: field("model"),
        workdir: field("workdir"),
        game_dir: started
            .and_then(|e| e.data["settings"]["game_dir"].as_str())
            .map(str::to_string),
        project: None,
        started_ms: started.map(|e| e.at_ms).unwrap_or(0),
        last_event_ms,
        steps,
        tool_calls,
        checks_total: checks.len(),
        checks_passed: checks
            .iter()
            .filter(|t| t.status == TaskStatus::Verified)
            .count(),
        resumable: false,
        max_steps: None,
        max_wall_secs: None,
        metrics: facts.metrics,
        live,
        tokens: facts.tokens,
        executor: started
            .and_then(|e| e.data["executor"].as_str())
            .map(str::to_string),
        roles: facts.roles.clone(),
        workbench_mode: None,
        menu_template: None,
        remote_target: None,
        remote_game_dir: None,
        game_id: started
            .and_then(|e| e.data["game_id"].as_str())
            .map(str::to_string),
        game: started
            .and_then(|e| e.data["game"].as_str())
            .map(str::to_string),
        target_hash: started
            .and_then(|e| e.data["target_hash"].as_str())
            .map(str::to_string),
        profile: event_profile.or(stored_profile),
    };
    match record {
        Some(record) => {
            if summary.goal.is_empty() {
                summary.goal = record.contract.goal.clone();
            }
            if summary.model.is_empty() {
                summary.model = record.model.clone();
            }
            // The stored folders, which a resume may have changed since the start.
            summary.workdir = record.workdir.display().to_string();
            summary.game_dir = record.settings["game_dir"].as_str().map(str::to_string);
            summary.project = Some(record.project.clone());
            summary.detail = record.detail.clone();
            // The stored model, which the person may have changed since the start.
            if let Some(spec) = record.settings["model_spec"].as_str() {
                summary.model = spec.to_string();
            }
            // The stored executor, which the person may have changed since the start.
            if summary.executor.is_some()
                && let Some(spec) = record.settings["executor_spec"].as_str()
            {
                summary.executor = Some(spec.to_string());
            }
            // A finished run can be resumed too, to carry it on.
            summary.resumable = !live;
            summary.max_steps = Some(record.contract.max_steps);
            summary.max_wall_secs = Some(record.contract.max_wall_secs);
            if let Some(workbench) = record.settings.get("workbench") {
                summary.workbench_mode = workbench["mode"].as_str().map(str::to_string);
                summary.menu_template = workbench["menu_template"].as_str().map(str::to_string);
                summary.remote_target = workbench["remote_target_exe"].as_str().map(str::to_string);
                summary.remote_game_dir = workbench["remote_game_dir"].as_str().map(str::to_string);
            }
            if summary.game_id.is_none()
                && let Some(game_id) = record.settings["game_id"].as_str()
                && game_id != "none"
            {
                summary.game_id = Some(game_id.to_string());
            }
            summary.status = match record.status {
                RunStatus::Running
                    if !live && now_ms().saturating_sub(last_event_ms) > QUIET_AFTER_MS =>
                {
                    "interrupted".into()
                }
                status => status.as_str().into(),
            };
        }
        None => {
            summary.status = match ended.and_then(|e| e.data["end"].as_str()) {
                Some(end) => end.to_string(),
                None if live => "running".into(),
                None => "not ended".into(),
            };
            summary.detail = ended
                .and_then(|e| e.data["detail"].as_str())
                .map(str::to_string);
        }
    }
    // A run that stopped without ending, after which its process wrote down a crash.
    if matches!(summary.status.as_str(), "interrupted" | "not ended")
        && let Some(note) = crash_note(&paths::run_dir(state_dir, id), last_event_ms)
    {
        summary.detail = Some(note);
    }
    summary
}

/// The newest crash the run's process wrote down (`crash.txt`), in a line, when it came
/// after the run's last event. Older crashes were followed by a resume.
fn crash_note(run_dir: &Path, last_event_ms: u64) -> Option<String> {
    let path = run_dir.join("crash.txt");
    let modified = fs::metadata(&path).ok()?.modified().ok().map(to_ms)?;
    if modified + 2_000 < last_event_ms {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    let last = text.trim_end().rsplit("\n\n").next()?;
    let line = last.lines().next()?;
    // The line starts with the time in milliseconds.
    let line = line.split_once(' ').map_or(line, |(_, rest)| rest);
    Some(format!(
        "{}. The details are in {}.",
        line.chars()
            .take(300)
            .collect::<String>()
            .trim_end_matches('.'),
        path.display()
    ))
}

/// Cuts long strings in an event so the window gets a readable amount.
///
/// A call's `arguments` are JSON written as a string. Cutting that string would leave
/// JSON the window cannot read, so it would lose the call's label (the path, the
/// command) and the tasks of a side by side handoff. Their long values are cut inside
/// the JSON instead, which stays whole.
pub fn trim_value(value: &mut Value) {
    match value {
        Value::String(text) => cut_text(text, MAX_FIELD),
        Value::Array(items) => items.iter_mut().for_each(trim_value),
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if key == "arguments"
                    && let Value::String(text) = item
                    && text.chars().count() > MAX_FIELD
                    && let Ok(mut parsed) = serde_json::from_str::<Value>(text)
                {
                    trim_value(&mut parsed);
                    *text = parsed.to_string();
                    continue;
                }
                trim_value(item);
            }
        }
        _ => {}
    }
}

fn cut_text(text: &mut String, max: usize) {
    let count = text.chars().count();
    if count > max {
        let cut: String = text.chars().take(max).collect();
        *text = format!("{cut}\n[{} more characters in the log]", count - max);
    }
}

/// How much of a tool's result a page of events carries. The rest is read when the call
/// is opened (`event_data`), so a long run's output, most of its log, is not all held in
/// the window at once.
pub const RESULT_PREVIEW: usize = 600;

/// Cuts a tool result to its preview, noting how long it really is in `content_chars`.
fn preview_result(data: &mut Value) {
    if let Some(Value::String(content)) = data.get_mut("content") {
        let count = content.chars().count();
        if count > RESULT_PREVIEW {
            *content = content.chars().take(RESULT_PREVIEW).collect();
            data["content_chars"] = Value::from(count as u64);
        }
    }
}

/// One event's data with the window's usual cuts but the whole of a tool result up to
/// `MAX_RESULT`, for a call the person opened. None when the run has no such event.
pub fn event_data(state_dir: &Path, id: &str, seq: u64) -> Option<Value> {
    let mut found = None;
    let _ = makingrest_core::eventlog::scan_events_while(
        &paths::events_path(state_dir, id),
        seq,
        |_, _| true,
        |event| {
            if event.seq == seq {
                found = Some(event);
            }
            false
        },
    );
    let mut data = found?.data;
    for pointer in ["/content", "/data/content"] {
        if let Some(Value::String(text)) = data.pointer_mut(pointer) {
            cut_text(text, MAX_RESULT);
        }
    }
    Some(data)
}

/// Longest tool result shown when a call is opened.
const MAX_RESULT: usize = 60_000;

#[derive(Debug, Clone, Serialize)]
pub struct EventOut {
    pub seq: u64,
    pub at_ms: u64,
    pub kind: Value,
    pub data: Value,
}

/// Every event from `from_seq` on, for tests; the window reads a page at a time.
#[cfg(test)]
pub fn events_from(state_dir: &Path, id: &str, from_seq: u64) -> Vec<EventOut> {
    makingrest_core::eventlog::read_events_from(&paths::events_path(state_dir, id), from_seq)
        .unwrap_or_default()
        .into_iter()
        .map(event_out)
        .collect()
}

/// Events shown in the window: at most this many go over in one read, so opening a run
/// that has gone on for hours hands the window pages it can take in turn rather than the
/// whole log at once.
pub const EVENTS_PER_READ: usize = 1_500;

/// A page of events from `from_seq` on, and whether there are more after it.
pub fn events_page(state_dir: &Path, id: &str, from_seq: u64) -> (Vec<EventOut>, bool) {
    let (events, more) = read_events_page(
        &paths::events_path(state_dir, id),
        from_seq,
        EVENTS_PER_READ,
    )
    .unwrap_or_default();
    (events.into_iter().map(event_out).collect(), more)
}

fn event_out(e: Event) -> EventOut {
    let mut data = e.data;
    // The raw reasoning blocks are for sending back to the provider, often
    // encrypted, and as long again as the reasoning text the window shows.
    if let Some(reasoning) = data.get_mut("reasoning").and_then(Value::as_object_mut) {
        reasoning.remove("blocks");
    }
    // The same inside an executor's event.
    if let Some(reasoning) = data
        .pointer_mut("/data/reasoning")
        .and_then(Value::as_object_mut)
    {
        reasoning.remove("blocks");
    }
    // A tool's result goes over as a preview, its own or inside an executor's event.
    if e.kind == EventKind::ToolResult {
        preview_result(&mut data);
    } else if e.kind == EventKind::Executor
        && data["kind"] == "tool_result"
        && let Some(inner) = data.get_mut("data")
    {
        preview_result(inner);
    }
    trim_value(&mut data);
    EventOut {
        seq: e.seq,
        at_ms: e.at_ms,
        kind: serde_json::to_value(e.kind).unwrap_or(Value::Null),
        data,
    }
}

/// A short string that changes whenever there is something new to show for a run: an
/// event, a change to the reply being written, a message sent or read, or a new name. The
/// window waits for it to change instead of reading the whole run every second.
pub fn run_stamp(state_dir: &Path, id: &str) -> String {
    let run_dir = paths::run_dir(state_dir, id);
    let file = |path: &Path| {
        fs::metadata(path)
            .ok()
            .map(|m| (m.len(), m.modified().map(to_ms).unwrap_or(0)))
    };
    let inbox = fs::read_dir(inbox::inbox_dir(&run_dir)).map_or(0, |d| d.count());
    let executors: Vec<_> = executor_dirs(state_dir, id)
        .iter()
        .map(|d| file(&draft::draft_path(d)))
        .collect();
    format!(
        "{:?}/{:?}/{inbox}/{executors:?}/{:?}",
        file(&paths::events_path(state_dir, id)),
        file(&draft::draft_path(&run_dir)),
        file(&run_dir.join(TITLE_FILE)),
    )
}

/// Where a message to executor `number` of run `id` goes: the run folder of an executor
/// working side by side in a process of its own, or its box inside the planner's run
/// folder when it runs in the planner's process.
pub fn executor_inbox(state_dir: &Path, id: &str, number: u32) -> PathBuf {
    inbox::executor_folder(state_dir, id, number)
}

/// The run folders of the executors a planner's run started in processes of their own,
/// for `delegate_parallel`. Only a run that has made worktrees has any, so other runs
/// cost one folder check.
fn executor_dirs(state_dir: &Path, id: &str) -> Vec<PathBuf> {
    if !paths::run_dir(state_dir, id).join("worktrees").is_dir() {
        return Vec::new();
    }
    let prefix = format!("{id}-x");
    let Ok(entries) = fs::read_dir(paths::runs_dir(state_dir)) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with(&prefix) && paths::is_executor_run(state_dir, name))
        .map(|name| paths::run_dir(state_dir, &name))
        .collect()
}

/// Waits until `run_stamp` differs from `seen`, or `limit` passes, and returns the stamp.
pub fn wait_for_change(state_dir: &Path, id: &str, seen: &str, limit: Duration) -> String {
    let until = Instant::now() + limit;
    loop {
        let stamp = run_stamp(state_dir, id);
        if stamp != seen || Instant::now() >= until {
            return stamp;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The reply the model is writing now, if the run is streaming one. While executors work
/// side by side in their own processes, the newest of their drafts.
pub fn draft_of(state_dir: &Path, id: &str) -> Option<draft::DraftView> {
    draft::read(&paths::run_dir(state_dir, id)).or_else(|| {
        executor_dirs(state_dir, id)
            .iter()
            .filter_map(|d| draft::read(d))
            .max_by_key(|d| d.updated_ms)
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskOut {
    pub id: u32,
    pub description: String,
    pub check: String,
    pub status: String,
    pub attempts: u32,
    pub last_output: Option<String>,
}

pub fn tasks_of(tasks: Option<&TaskStore>, id: &str) -> Vec<TaskOut> {
    tasks
        .and_then(|t| t.tasks(id).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|t| TaskOut {
            id: t.id,
            description: t.description,
            check: t.verifier.describe(),
            status: t.status.as_str().into(),
            attempts: t.attempts,
            last_output: t.last_output.map(|mut o| {
                if o.chars().count() > 1500 {
                    o = o.chars().take(1500).collect::<String>() + "...";
                }
                o
            }),
        })
        .collect()
}

/// Screenshot file names in `<run dir>/screens`, oldest first.
pub fn screens_of(state_dir: &Path, id: &str) -> Vec<String> {
    let dir = paths::run_dir(state_dir, id).join("screens");
    let mut names: Vec<(SystemTime, String)> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|e| {
                    let name = e.file_name().into_string().ok()?;
                    let lower = name.to_ascii_lowercase();
                    if !(lower.ends_with(".png") || lower.ends_with(".jpg")) {
                        return None;
                    }
                    let modified = e.metadata().and_then(|m| m.modified()).ok()?;
                    Some((modified, name))
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    const RECENT_SCREENS: usize = 24;
    let skip = names.len().saturating_sub(RECENT_SCREENS);
    names.into_iter().skip(skip).map(|(_, n)| n).collect()
}

/// Widest a screenshot is sent to the window at: the run view never shows one larger.
pub const SHOT_MAX_WIDTH: u32 = 1600;
/// JPEG quality of a screenshot made smaller for the window.
const SHOT_QUALITY: u8 = 82;

/// A screenshot as a data URL, at most `max_width` pixels wide (and never wider than
/// `SHOT_MAX_WIDTH`). The name must be a plain file name in the run's screens folder.
///
/// A check frame is saved as a full resolution PNG, which on a large monitor is ten
/// megabytes or more, and as a data URL in the window it is a third larger again and is
/// decoded at full size even to draw a thumbnail. So anything larger than asked for is
/// shrunk and sent as a JPEG; a screenshot already small enough goes as it is.
pub fn screenshot(
    state_dir: &Path,
    id: &str,
    name: &str,
    max_width: Option<u32>,
) -> Result<String, String> {
    if !valid_run_id(id) || name.contains(['/', '\\']) || name.contains("..") || name.is_empty() {
        return Err("not a screenshot of this run".into());
    }
    let path = paths::run_dir(state_dir, id).join("screens").join(name);
    let bytes = fs::read(&path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let mime = if name.to_ascii_lowercase().ends_with(".jpg") {
        "image/jpeg"
    } else {
        "image/png"
    };
    let width = max_width
        .unwrap_or(SHOT_MAX_WIDTH)
        .clamp(64, SHOT_MAX_WIDTH);
    let encoded = match shrink_image(&bytes, width) {
        Some(jpeg) => format!(
            "data:image/jpeg;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(jpeg)
        ),
        None => format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ),
    };
    Ok(encoded)
}

/// The picture as a JPEG at most `width` wide, or None when it is already that small
/// and is best sent as it is (or cannot be read, in which case the window shows what it
/// can of the original).
fn shrink_image(bytes: &[u8], width: u32) -> Option<Vec<u8>> {
    use makingrest_perception::Frame;
    let frame = Frame::from_image_bytes(bytes).ok()?;
    if frame.width <= width {
        return None;
    }
    jpeg_thumbnail(&frame, width)
}

/// Always returns a small JPEG, including for an already-small PNG. Goal image previews
/// are thumbnails, so sending their original bytes only wastes base64 and decode work.
fn jpeg_thumbnail(frame: &makingrest_perception::Frame, width: u32) -> Option<Vec<u8>> {
    let height = ((frame.height as u64 * width as u64) / frame.width as u64).max(1) as u32;
    let (small, _) = frame.fit_within(width, height);
    small.to_jpeg(SHOT_QUALITY).ok()
}

// ----- memory -----

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MemoryOut {
    pub id: u64,
    pub kind: String,
    pub status: String,
    /// `global`, or `project:<name>` with the project's display name when the store
    /// knows it, so the view does not show a raw project id.
    pub scope: String,
    /// The project id behind a project scope, for tools that need it.
    pub project_id: Option<String>,
    pub source: String,
    pub note: String,
    pub context: String,
    pub error: Option<String>,
    pub attempted_fix: Option<String>,
    pub outcome: String,
    pub confidence: f32,
    pub confirmations: u32,
    pub contradictions: u32,
    pub shown: u32,
    pub helped: u32,
    pub misled: u32,
    pub linked: Vec<u64>,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub pinned: bool,
    /// Runs that confirmed it.
    pub distinct_runs: u32,
    pub last_used_ms: Option<u64>,
    /// The signal that produced it, such as `self_admission` or `scan`.
    pub origin: String,
    pub topic: Option<String>,
    pub slot: Option<String>,
    pub why: Option<String>,
    pub paths: Vec<String>,
    /// What its line costs in a briefing.
    pub tokens: u32,
    /// The game and target this record was linked to, when known.
    pub game_id: Option<String>,
    pub target_hash: Option<String>,
}

/// Project and game id to display name, from the store's tables.
pub(crate) fn project_names(store: &SqliteStore) -> HashMap<String, String> {
    let mut names: HashMap<String, String> = store
        .projects()
        .map(|rows| rows.into_iter().map(|p| (p.id, p.name)).collect())
        .unwrap_or_default();
    if let Ok(games) = store.games() {
        for game in games {
            names.insert(game.id, game.name);
        }
    }
    names
}

fn scope_label(scope: &Scope, names: &HashMap<String, String>) -> String {
    match scope {
        Scope::Project(id) => match names.get(id) {
            Some(name) => format!("project:{name}"),
            None => scope.to_db(),
        },
        Scope::Game(id) => match names.get(id) {
            Some(name) => format!("game:{name}"),
            None => scope.to_db(),
        },
        Scope::Global => scope.to_db(),
    }
}

impl MemoryOut {
    pub(crate) fn new(r: &MemoryRecord, names: &HashMap<String, String>) -> Self {
        MemoryOut {
            id: r.id.0,
            kind: r.body.kind.as_str().into(),
            status: r.status.as_str().into(),
            scope: scope_label(&r.body.scope, names),
            project_id: r.project_id.clone(),
            source: r.body.source.as_str().into(),
            note: r.body.note.clone(),
            context: r.body.context.clone(),
            error: r.body.error.as_ref().map(|e| e.as_str().to_string()),
            attempted_fix: r.body.attempted_fix.clone(),
            outcome: r.body.outcome.as_str().into(),
            confidence: r.confidence.value(),
            confirmations: r.confirmations,
            contradictions: r.contradictions,
            shown: r.feedback.shown,
            helped: r.feedback.helped,
            misled: r.feedback.misled,
            linked: r.body.linked.iter().map(|l| l.0).collect(),
            created_ms: to_ms(r.created_at),
            updated_ms: to_ms(r.updated_at),
            pinned: r.pinned,
            distinct_runs: r.distinct_runs,
            last_used_ms: r.last_used_at.map(to_ms),
            origin: r.body.meta.origin.as_str().into(),
            topic: r.body.meta.topic.map(|t| t.as_str().to_string()),
            slot: r.body.meta.slot.clone(),
            why: r.body.meta.why.clone(),
            paths: r.body.meta.paths.clone(),
            tokens: match r.tokens {
                0 => estimate_tokens(&render_compact_line(r)) as u32,
                n => n,
            },
            game_id: r.game_id.clone().or_else(|| match &r.body.scope {
                Scope::Game(id) => Some(id.clone()),
                _ => None,
            }),
            target_hash: r.target_hash.clone(),
        }
    }
}

/// Opens the memory database only if it exists, so looking never creates one.
pub fn open_memory(state_dir: &Path) -> Result<Option<SqliteStore>, String> {
    let config = load_config(state_dir).unwrap_or_default();
    let path = memory_path(state_dir, &config);
    if !path.is_file() {
        return Ok(None);
    }
    SqliteStore::open(&path)
        .map(Some)
        .map_err(|e| format!("could not open {}: {e}", path.display()))
}

/// Deletes the memory database with its journal files, so the next run starts with no
/// memory at all. The caller makes sure no run is going.
pub fn memory_wipe(state_dir: &Path) -> Result<String, String> {
    let config = load_config(state_dir).unwrap_or_default();
    let path = memory_path(state_dir, &config);
    if !path.exists() {
        return Ok("Memory was already empty.".into());
    }
    let records = memory_list(state_dir, true).map(|r| r.len()).unwrap_or(0);
    let mut files = vec![path.clone()];
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.clone().into_os_string();
        name.push(suffix);
        files.push(PathBuf::from(name));
    }
    for file in files.iter().filter(|f| f.exists()) {
        fs::remove_file(file).map_err(|e| {
            format!(
                "could not delete {}: {e}. If a run is going, stop it, then try again.",
                file.display()
            )
        })?;
    }
    let removed = match records {
        0 => "Memory wiped.".to_string(),
        1 => "Memory wiped: 1 record removed.".to_string(),
        n => format!("Memory wiped: {n} records removed."),
    };
    // The next run of a project reads its files again and notes what it finds, which
    // looks like memory coming back. Say so, and where to turn it off.
    Ok(if config.memory.scan_project == Some(false) {
        removed
    } else {
        format!(
            "{removed} The next run of a project reads its files again (languages, build and test commands); turn that off in Settings, Memory."
        )
    })
}

pub fn memory_list(state_dir: &Path, include_inactive: bool) -> Result<Vec<MemoryOut>, String> {
    let Some(store) = open_memory(state_dir)? else {
        return Ok(Vec::new());
    };
    let names = project_names(&store);
    let mut records: Vec<MemoryOut> = store
        .all(include_inactive)
        .map_err(|e| e.to_string())?
        .iter()
        .map(|r| MemoryOut::new(r, &names))
        .collect();
    records.sort_by_key(|r| std::cmp::Reverse(r.updated_ms));
    Ok(records)
}

pub fn memory_for_run(state_dir: &Path, id: &str) -> Vec<MemoryOut> {
    open_memory(state_dir)
        .ok()
        .flatten()
        .and_then(|store| {
            let names = project_names(&store);
            store
                .records_for_run(id)
                .ok()
                .map(|records| records.iter().map(|r| MemoryOut::new(r, &names)).collect())
        })
        .unwrap_or_default()
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryOut {
    pub at_ms: u64,
    pub change: String,
    pub reason: String,
}

pub fn memory_history(state_dir: &Path, id: u64) -> Result<Vec<HistoryOut>, String> {
    let Some(store) = open_memory(state_dir)? else {
        return Ok(Vec::new());
    };
    Ok(store
        .history(RecordId(id))
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|h| HistoryOut {
            at_ms: to_ms(h.at),
            change: h.change.as_str().into(),
            reason: h.reason,
        })
        .collect())
}

// ----- settings -----

#[derive(Debug, Clone, Serialize)]
pub struct ProviderOut {
    pub name: String,
    pub kind: String,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    /// Whether a key is set. The key itself never leaves the backend.
    pub key_set: bool,
    /// `env` when the environment variable is set, `saved` when the key is in the key
    /// store, `missing` otherwise.
    pub key_source: String,
    pub from_config: bool,
    pub about: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Settings {
    pub state_dir: String,
    pub config_path: String,
    pub config_from_env: bool,
    pub config_exists: bool,
    pub raw: String,
    pub parse_error: Option<String>,
    pub default_model: Option<String>,
    pub compact_at: Option<u64>,
    pub memory_path: String,
    pub memory_path_set: bool,
    pub models: Vec<String>,
    pub providers: Vec<ProviderOut>,
    /// Where saved keys live, such as `Windows Credential Manager`.
    pub key_store: String,
    pub can_save_keys: bool,
    /// The optional search keys for the research tools.
    pub search_keys: Vec<SearchKeyOut>,
    /// The optional GitHub token for the `github` tool.
    pub github_key: SearchKeyOut,
}

/// A search service the research tools can use with a key. Search works without one.
#[derive(Debug, Clone, Serialize)]
pub struct SearchKeyOut {
    pub name: String,
    pub label: String,
    pub api_key_env: String,
    pub key_set: bool,
    /// `env`, `saved`, `missing`, or for GitHub `gh`, the `gh` command line's sign-in.
    pub key_source: String,
    pub about: String,
}

fn search_keys(store: &dyn keys::KeyStore) -> Vec<SearchKeyOut> {
    [
        (
            "tavily",
            "Tavily",
            "Returns a short answer with its sources. Free tier at tavily.com.",
        ),
        (
            "brave",
            "Brave Search",
            "Independent web index. Free tier at brave.com/search/api.",
        ),
    ]
    .into_iter()
    .filter_map(|(name, label, about)| {
        let var = keys::SEARCH_SERVICES.iter().find(|(n, _)| *n == name)?.1;
        let source = keys::key_source(var, name, store, &crate::keys::env_var);
        Some(SearchKeyOut {
            name: name.into(),
            label: label.into(),
            api_key_env: var.into(),
            key_set: source != keys::KeySource::Missing,
            key_source: crate::keys::source_name(source).into(),
            about: about.into(),
        })
    })
    .collect()
}

/// `gh auth status` starts a process and is needed only for a Settings label. Keep the
/// answer briefly so reopening or refreshing Settings does not repeatedly start `gh`.
fn gh_cli_signed_in() -> bool {
    static GH_SIGN_IN: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    remembered(&GH_SIGN_IN, Duration::from_secs(60), || {
        makingrest_tools::github::gh_cli_token().is_some()
    })
}

/// The last answer while it is younger than `keep`, else a new one from `ask`.
fn remembered(
    cache: &Mutex<Option<(Instant, bool)>>,
    keep: Duration,
    ask: impl FnOnce() -> bool,
) -> bool {
    let mut cached = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((asked, answer)) = *cached
        && asked.elapsed() < keep
    {
        return answer;
    }
    let answer = ask();
    *cached = Some((Instant::now(), answer));
    answer
}

/// Where the `github` tool's token comes from: GITHUB_TOKEN or GH_TOKEN, the saved one,
/// or the `gh` command line's sign-in.
fn github_key(store: &dyn keys::KeyStore) -> SearchKeyOut {
    let (name, var) = keys::GITHUB_SERVICE;
    let source = keys::key_source(var, name, store, &crate::keys::env_var);
    let source = match source {
        keys::KeySource::Missing
            if crate::keys::env_var("GH_TOKEN").is_some_and(|t| !t.trim().is_empty()) =>
        {
            "env"
        }
        keys::KeySource::Missing if gh_cli_signed_in() => "gh",
        other => crate::keys::source_name(other),
    };
    SearchKeyOut {
        name: name.into(),
        label: "GitHub".into(),
        api_key_env: var.into(),
        key_set: source != "missing",
        key_source: source.into(),
        about: "Lets runs read private repositories and, when allowed under Behavior, push branches, comment, and open issues and pull requests. A fine grained token for the repositories you want is safest. Without one, public repositories can still be read, and a `gh auth login` sign-in is used if there is one.".into(),
    }
}

pub fn settings(state_dir: &Path) -> Settings {
    let (path, from_env) = config_path(state_dir);
    let raw = fs::read_to_string(&path).unwrap_or_default();
    let (config, parse_error) = match Config::load(&path, from_env) {
        Ok(config) => (config, None),
        Err(e) => (Config::default(), Some(e.to_string())),
    };
    let store = keys::system_store();
    let env = keys::lookup(&config, store.as_ref(), &crate::keys::env_var);
    let providers = registry::list_providers(&config, &env)
        .into_iter()
        .map(|p| ProviderOut {
            key_source: match &p.api_key_env {
                Some(var) => crate::keys::source_name(keys::key_source(
                    var,
                    &p.name,
                    store.as_ref(),
                    &crate::keys::env_var,
                ))
                .to_string(),
                None => "none".to_string(),
            },
            name: p.name,
            kind: p.kind.to_string(),
            base_url: p.base_url,
            api_key_env: p.api_key_env,
            key_set: p.key_set,
            from_config: p.from_config,
            about: p.about,
        })
        .collect();
    Settings {
        state_dir: state_dir.display().to_string(),
        config_path: path.display().to_string(),
        config_from_env: from_env,
        config_exists: path.is_file(),
        raw,
        parse_error,
        default_model: config.default_model.clone(),
        compact_at: config.compaction.compact_at,
        memory_path: memory_path(state_dir, &config).display().to_string(),
        memory_path_set: config.memory.path.is_some(),
        models: config.models.keys().cloned().collect(),
        providers,
        key_store: store.describe().to_string(),
        can_save_keys: store.can_save(),
        search_keys: search_keys(store.as_ref()),
        github_key: github_key(store.as_ref()),
    }
}

/// Saves the config file after checking it parses the way the CLI will read it. A file
/// that puts a key in the config is refused by the same check the CLI uses.
pub fn save_settings(state_dir: &Path, raw: &str) -> Result<Settings, String> {
    Config::parse(raw).map_err(|e| e.to_string())?;
    let (path, _) = config_path(state_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    fs::write(&path, raw).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    Ok(settings(state_dir))
}

/// Model specs worth offering in the picker: the config default, configured models, and
/// the models of recent runs, without repeats.
pub fn model_suggestions(state_dir: &Path, recent: &[RunSummary]) -> Vec<String> {
    let config = load_config(state_dir).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    let mut push = |m: &str| {
        let m = m.trim();
        if !m.is_empty() && m.contains(':') && !out.iter().any(|o| o == m) {
            out.push(m.to_string());
        }
    };
    if let Some(m) = &config.default_model {
        push(m);
    }
    for m in [&config.roles.planner, &config.roles.executor]
        .into_iter()
        .flatten()
    {
        push(m);
    }
    for m in config.models.keys() {
        push(m);
    }
    for run in recent {
        push(&run.model);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use makingrest_wbcore::{ProfileInputs, resolve as resolve_profile};
    use serde_json::json;

    #[test]
    fn wiping_memory_removes_the_database_and_its_journals() {
        let state = tempfile::tempdir().unwrap();
        assert_eq!(
            memory_wipe(state.path()).unwrap(),
            "Memory was already empty."
        );
        let path = state.path().join(MEMORY_DB);
        {
            let mut store = SqliteStore::open(&path).unwrap();
            makingrest_memory::MemoryStore::record(
                &mut store,
                makingrest_memory::RecordBody {
                    kind: makingrest_memory::RecordKind::Fact,
                    source: makingrest_memory::Source::Human,
                    scope: makingrest_memory::Scope::Global,
                    platforms: vec![],
                    fingerprint: None,
                    context: "the build".into(),
                    error: None,
                    note: "use cargo build --release".into(),
                    attempted_fix: None,
                    outcome: makingrest_memory::FixOutcome::Untried,
                    evidence: vec![],
                    linked: vec![],
                    meta: makingrest_memory::RecordMeta::new(makingrest_memory::Origin::Note),
                },
            )
            .unwrap();
        }
        let mut wal = path.clone().into_os_string();
        wal.push("-wal");
        std::fs::write(&wal, b"x").unwrap();
        let said = memory_wipe(state.path()).unwrap();
        assert!(
            said.starts_with("Memory wiped: 1 record removed."),
            "{said}"
        );
        assert!(said.contains("reads its files again"), "{said}");
        assert!(!path.exists());
        assert!(!PathBuf::from(wal).exists());
    }

    #[test]
    fn the_memory_list_names_projects_instead_of_showing_ids() {
        use makingrest_memory::{Origin, ProjectIdentity, Proposed, RecordKind};
        let state = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let project = ProjectIdentity::resolve(work.path());
        {
            let mut store = SqliteStore::open(state.path().join(MEMORY_DB)).unwrap();
            store.upsert_project(&project).unwrap();
            store
                .place(Proposed {
                    run_id: "r1".into(),
                    project_id: Some(project.id.clone()),
                    game_id: None,
                    target_hash: None,
                    kind: RecordKind::Fact,
                    origin: Origin::Note,
                    topic: None,
                    slot: None,
                    trigger: "running the tests".into(),
                    action: "cargo test".into(),
                    why: None,
                    paths: vec![],
                    check: None,
                    evidence: vec![],
                })
                .unwrap();
        }
        let list = memory_list(state.path(), false).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].scope, format!("project:{}", project.name));
        assert_eq!(list[0].project_id.as_deref(), Some(project.id.as_str()));
        assert_eq!(memory_for_run(state.path(), "r1")[0].scope, list[0].scope);
    }

    #[test]
    fn old_launch_logs_are_removed_and_other_files_kept() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["launch-1.log", "launch-2.log", "notes.txt"] {
            fs::write(dir.path().join(name), "x").unwrap();
        }
        // Nothing is old yet.
        prune_launch_logs(dir.path(), SystemTime::now(), Duration::from_secs(60));
        assert!(dir.path().join("launch-1.log").exists());
        // Seen from a day later, with a keep of an hour, the logs go and the rest stays.
        let later = SystemTime::now() + Duration::from_secs(24 * 60 * 60);
        prune_launch_logs(dir.path(), later, Duration::from_secs(60 * 60));
        assert!(!dir.path().join("launch-1.log").exists());
        assert!(!dir.path().join("launch-2.log").exists());
        assert!(dir.path().join("notes.txt").exists());
    }

    #[test]
    fn run_ids_are_found_in_cli_output() {
        let out = "run 20261207T143100Z-3f2a\nlog C:\\x\\events.jsonl\n";
        assert_eq!(
            run_id_from_output(out).as_deref(),
            Some("20261207T143100Z-3f2a")
        );
        let resumed = "resuming run 20261207T143100Z-3f2a\nlog x\n";
        assert_eq!(
            run_id_from_output(resumed).as_deref(),
            Some("20261207T143100Z-3f2a")
        );
        assert_eq!(run_id_from_output("error: no model\n"), None);
        assert_eq!(run_id_from_output("run ../x\n"), None);
    }

    #[test]
    fn requests_become_cli_arguments() {
        let req = StartRequest {
            goal: Some("  make hello.txt ".into()),
            model: Some("openrouter:minimax/minimax-m4".into()),
            workdir: "C:\\work".into(),
            game_dir: "D:\\Games\\Demo".into(),
            verify: vec!["cargo test".into(), " ".into()],
            windows: vec!["Notepad".into()],
            allow_control: true,
            max_steps: Some(20),
            ..Default::default()
        };
        let args = run_args(&req).unwrap();
        assert_eq!(
            args,
            [
                "run",
                "--quiet",
                "--goal",
                "make hello.txt",
                "--workdir",
                "C:\\work",
                "--game-dir",
                "D:\\Games\\Demo",
                "--model",
                "openrouter:minimax/minimax-m4",
                "--verify",
                "cargo test",
                "--window",
                "Notepad",
                "--allow-control",
                "--max-steps",
                "20"
            ]
        );
    }

    #[test]
    fn a_goal_file_wins_and_overrides_become_flags() {
        let req = StartRequest {
            goal: Some("ignored".into()),
            goal_file: Some("goal.json".into()),
            workdir: ".".into(),
            ..Default::default()
        };
        let args = run_args(&req).unwrap();
        assert!(args.windows(2).any(|w| w == ["--goal-file", "goal.json"]));
        assert!(!args.contains(&"--goal".to_string()));

        let overrides = StartRequest {
            goal: Some("x".into()),
            workdir: ".".into(),
            no_allow_control: true,
            no_default_checks: true,
            ..Default::default()
        };
        let args = run_args(&overrides).unwrap();
        assert!(args.contains(&"--no-allow-control".to_string()));
        assert!(args.contains(&"--no-default-checks".to_string()));
        assert!(run_args(&StartRequest::default()).is_err());
        let bad_model = StartRequest {
            goal: Some("x".into()),
            workdir: ".".into(),
            model: Some("gpt-4o".into()),
            ..Default::default()
        };
        assert!(run_args(&bad_model).is_err());
    }

    #[test]
    fn cheat_mode_becomes_a_flag() {
        let base = StartRequest {
            goal: Some("x".into()),
            workdir: ".".into(),
            ..Default::default()
        };
        let args = run_args(&StartRequest {
            mode: Some("dma".into()),
            ..base.clone()
        })
        .unwrap();
        let index = args.iter().position(|a| a == "--mode").unwrap();
        assert_eq!(args[index + 1], "dma");
        let args = run_args(&StartRequest {
            mode: Some(" ".into()),
            ..base
        })
        .unwrap();
        assert!(!args.contains(&"--mode".to_string()));
    }

    /// A request with every cheat-only setting filled in.
    fn with_every_cheat_setting(work_intent: Option<&str>) -> StartRequest {
        StartRequest {
            goal: Some("make it".into()),
            workdir: r"C:\work".into(),
            game_dir: r"C:\Games\Demo".into(),
            work_intent: work_intent.map(str::to_string),
            mode: Some("dma".into()),
            overlay_provider: Some("discord".into()),
            runtime_driver: Some("driver".into()),
            menu_template: Some("neon".into()),
            game_id: Some("demo".into()),
            remote_target: Some(r"D:\Games\Demo\demo.exe".into()),
            remote_game_dir: Some(r"D:\Games\Demo".into()),
            local_desktop: true,
            ..Default::default()
        }
    }

    /// What `with_every_cheat_setting` becomes when the run is for a cheat.
    const EVERY_CHEAT_ARG: [&str; 23] = [
        "run",
        "--quiet",
        "--goal",
        "make it",
        "--workdir",
        r"C:\work",
        "--game-dir",
        r"C:\Games\Demo",
        "--mode",
        "dma",
        "--overlay-provider",
        "discord",
        "--runtime-driver",
        "driver",
        "--menu-template",
        "neon",
        "--game",
        "demo",
        "--remote-target",
        r"D:\Games\Demo\demo.exe",
        "--remote-game-dir",
        r"D:\Games\Demo",
        "--local-desktop",
    ];

    #[test]
    fn other_work_turns_the_workbench_off_and_drops_every_cheat_setting() {
        assert_eq!(
            run_args(&with_every_cheat_setting(Some("other_work"))).unwrap(),
            [
                "run",
                "--quiet",
                "--no-workbench",
                "--goal",
                "make it",
                "--workdir",
                r"C:\work",
            ]
        );
    }

    #[test]
    fn cheat_work_passes_every_cheat_setting() {
        assert_eq!(
            run_args(&with_every_cheat_setting(Some("cheat"))).unwrap(),
            EVERY_CHEAT_ARG
        );
    }

    #[test]
    fn a_request_without_a_work_intent_keeps_its_cheat_settings() {
        let old: StartRequest = serde_json::from_str(r#"{"goal":"make it"}"#).unwrap();
        assert_eq!(old.work_intent, None);
        assert_eq!(
            run_args(&with_every_cheat_setting(None)).unwrap(),
            EVERY_CHEAT_ARG
        );
    }

    #[test]
    fn only_the_canonical_other_work_value_turns_the_workbench_off() {
        for alias in ["other", "other-work"] {
            assert_eq!(
                run_args(&with_every_cheat_setting(Some(alias))).unwrap(),
                EVERY_CHEAT_ARG,
                "{alias}"
            );
        }
    }

    #[test]
    fn the_paired_machines_game_and_the_local_screen_choice_become_flags() {
        let base = StartRequest {
            goal: Some("x".into()),
            workdir: ".".into(),
            mode: Some("dma".into()),
            ..Default::default()
        };
        let args = run_args(&StartRequest {
            remote_target: Some(r" C:\Games\Demo\demo.exe ".into()),
            remote_game_dir: Some(r"C:\Games\Demo".into()),
            local_desktop: true,
            ..base.clone()
        })
        .unwrap();
        let after = |flag: &str| {
            let i = args.iter().position(|a| a == flag).unwrap();
            args[i + 1].clone()
        };
        assert_eq!(after("--remote-target"), r"C:\Games\Demo\demo.exe");
        assert_eq!(after("--remote-game-dir"), r"C:\Games\Demo");
        assert!(args.contains(&"--local-desktop".to_string()));
        // Forward slashes are a full path too; a relative or drive-less path is not.
        assert!(
            run_args(&StartRequest {
                remote_target: Some("D:/Games/demo.exe".into()),
                ..base.clone()
            })
            .is_ok()
        );
        for bad in [r"Games\demo.exe", r"\Games\demo.exe", "C:demo.exe"] {
            let err = run_args(&StartRequest {
                remote_target: Some(bad.into()),
                ..base.clone()
            })
            .unwrap_err();
            assert!(err.contains("full path"), "{bad}: {err}");
        }
        assert!(
            run_args(&StartRequest {
                remote_game_dir: Some("Games".into()),
                ..base.clone()
            })
            .unwrap_err()
            .contains("game folder")
        );
        // Blank or missing, nothing is passed and the CLI picks the screen itself.
        let plain = run_args(&StartRequest {
            remote_target: Some("  ".into()),
            ..base
        })
        .unwrap();
        assert!(
            !plain
                .iter()
                .any(|a| a.starts_with("--remote") || a == "--local-desktop")
        );
        // A request from an older window without these fields still parses.
        let old: StartRequest = serde_json::from_str(r#"{"goal": "x"}"#).unwrap();
        assert_eq!(old.remote_target, None);
        assert!(!old.local_desktop);
    }

    #[test]
    fn menu_template_becomes_a_flag() {
        let base = StartRequest {
            goal: Some("x".into()),
            workdir: ".".into(),
            ..Default::default()
        };
        let args = run_args(&StartRequest {
            menu_template: Some("default".into()),
            ..base.clone()
        })
        .unwrap();
        let index = args.iter().position(|a| a == "--menu-template").unwrap();
        assert_eq!(args[index + 1], "default");
        let args = run_args(&StartRequest {
            menu_template: Some(" ".into()),
            ..base
        })
        .unwrap();
        assert!(!args.contains(&"--menu-template".to_string()));
    }

    #[test]
    fn overlay_provider_becomes_a_flag() {
        let args = run_args(&StartRequest {
            goal: Some("x".into()),
            overlay_provider: Some("discord".into()),
            ..Default::default()
        })
        .unwrap();
        let index = args.iter().position(|a| a == "--overlay-provider").unwrap();
        assert_eq!(args[index + 1], "discord");
        let args = run_args(&StartRequest {
            goal: Some("x".into()),
            runtime_driver: Some("ironshield".into()),
            ..Default::default()
        })
        .unwrap();
        let index = args.iter().position(|a| a == "--runtime-driver").unwrap();
        assert_eq!(args[index + 1], "ironshield");
    }

    #[test]
    fn a_selected_game_becomes_a_flag_and_auto_detect_omits_it() {
        let base = StartRequest {
            goal: Some("x".into()),
            workdir: ".".into(),
            ..Default::default()
        };
        let args = run_args(&StartRequest {
            game_id: Some("demo-game".into()),
            ..base.clone()
        })
        .unwrap();
        let index = args.iter().position(|a| a == "--game").unwrap();
        assert_eq!(args[index + 1], "demo-game");
        let args = run_args(&StartRequest {
            game_id: Some(" ".into()),
            ..base
        })
        .unwrap();
        assert!(!args.contains(&"--game".to_string()));
    }

    #[test]
    fn an_executor_becomes_a_flag_or_is_turned_off() {
        let base = StartRequest {
            goal: Some("x".into()),
            workdir: ".".into(),
            ..Default::default()
        };
        let with = StartRequest {
            executor: Some(" openrouter:minimax/minimax-m4 ".into()),
            no_executor: true,
            ..base.clone()
        };
        let args = run_args(&with).unwrap();
        assert!(
            args.windows(2)
                .any(|w| w == ["--executor", "openrouter:minimax/minimax-m4"])
        );
        assert!(!args.contains(&"--no-executor".to_string()));
        let without = StartRequest {
            no_executor: true,
            ..base.clone()
        };
        assert!(
            run_args(&without)
                .unwrap()
                .contains(&"--no-executor".to_string())
        );
        let bad = StartRequest {
            executor: Some("haiku".into()),
            ..base
        };
        assert!(run_args(&bad).is_err());
    }

    #[test]
    fn resume_can_set_the_step_limit() {
        let args = resume_args(&ResumeRequest {
            run: "20261207T143100Z-3f2a".into(),
            max_steps: Some(25),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(&args[args.len() - 2..], ["--max-steps", "25"]);
        assert!(
            resume_args(&ResumeRequest {
                run: "20261207T143100Z-3f2a".into(),
                max_steps: Some(0),
                ..Default::default()
            })
            .is_err()
        );
        let longer = resume_args(&ResumeRequest {
            run: "20261207T143100Z-3f2a".into(),
            max_time: Some(" 2h ".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(&longer[longer.len() - 2..], ["--max-time", "2h"]);
        // Left out, neither limit is touched.
        let keep = resume_args(&ResumeRequest {
            run: "20261207T143100Z-3f2a".into(),
            ..Default::default()
        })
        .unwrap();
        assert!(!keep.iter().any(|a| a.starts_with("--max")), "{keep:?}");
    }

    #[test]
    fn a_run_out_of_steps_says_so_and_needs_a_larger_limit_to_go_on() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let id = "20261207T143100Z-3f32";
        let events = paths::events_path(state, id);
        fs::create_dir_all(events.parent().unwrap()).unwrap();
        let x = |seq: u64, kind: &str, data: Value| json!({"seq": seq, "at_ms": seq * 1000, "kind": "executor", "data": {"executor": 1, "kind": kind, "data": data}});
        let mut lines = vec![
            json!({"seq": 0, "at_ms": 0, "kind": "run_started", "data": {"goal": "g", "model": "m"}}),
            json!({"seq": 1, "at_ms": 1000, "kind": "model_message", "data": {"step": 1}}),
            json!({"seq": 2, "at_ms": 2000, "kind": "tool_call", "data": {"step": 1, "id": "a", "name": "delegate"}}),
            x(3, "run_started", json!({"model": "e"})),
            x(4, "model_message", json!({"step": 1})),
            x(5, "tool_call", json!({"step": 1, "id": "b"})),
            x(6, "tool_call", json!({"step": 1, "id": "c"})),
            json!({"seq": 7, "at_ms": 7000, "kind": "compaction", "data": {"step": 1, "after_tokens": 5}}),
            // The second step was used by a model call that failed.
            json!({"seq": 8, "at_ms": 8000, "kind": "model_error", "data": {"step": 2, "message": "busy"}}),
            json!({"seq": 9, "at_ms": 9000, "kind": "run_ended", "data": {"end": "step_budget", "steps": 2}}),
        ];
        // Written as the log writes them: the kinds are read by where they are on a line.
        let write = |lines: &[Value]| {
            let line = |l: &Value| {
                let event: Event = serde_json::from_value(l.clone()).unwrap();
                format!("{}\n", serde_json::to_string(&event).unwrap())
            };
            fs::write(&events, lines.iter().map(line).collect::<String>()).unwrap();
        };
        // Opened before the log is there, or the store would rebuild the run from it.
        let mut tasks = TaskStore::open(&state.join(GOALS_DB)).unwrap();
        write(&lines);
        let contract = makingrest_goal::GoalContract::new("g", 2, 60);
        tasks
            .create_run(id, &contract, state, "p", "fake", &json!({}))
            .unwrap();
        tasks.set_run_status(id, RunStatus::Stopped, None).unwrap();

        let summary = summarize(state, id, Some(&tasks), false);
        // The stored status is only `stopped`; the end says why.
        assert_eq!(summary.status, "stopped");
        assert_eq!(summary.end.as_deref(), Some("step_budget"));
        assert_eq!(
            (summary.max_steps, summary.max_wall_secs),
            (Some(2), Some(60))
        );
        assert_eq!(
            summary.metrics,
            RunMetrics {
                steps: 2,
                model_calls: 2,
                delegated_model_calls: 1,
                tool_calls: 3,
                delegated_tool_calls: 2,
                compactions: 1,
                delegated_runs: 1,
                sessions: 1,
                active_ms: 9000,
            }
        );
        let ask = |max_steps, max_time: Option<&str>| {
            spent_budget_refusal(
                &summary,
                &ResumeRequest {
                    run: id.into(),
                    max_steps,
                    max_time: max_time.map(str::to_string),
                    ..Default::default()
                },
            )
        };
        assert!(ask(None, None).unwrap().contains("has used 2 steps"));
        assert!(ask(Some(2), None).is_some());
        assert!(ask(None, Some("2h")).is_some(), "time is not steps");
        assert_eq!(ask(Some(3), None), None);

        // Resumed, how it ended before is no longer how it stands, and the totals go on.
        lines.push(json!({"seq": 10, "at_ms": 900_000, "kind": "run_resumed", "data": {"session": 2, "steps": 2}}));
        lines.push(
            json!({"seq": 11, "at_ms": 901_000, "kind": "model_message", "data": {"step": 3}}),
        );
        write(&lines);
        let on = summarize(state, id, Some(&tasks), true);
        assert_eq!(on.end, None);
        assert_eq!(
            (on.metrics.steps, on.metrics.sessions, on.metrics.active_ms),
            (3, 2, 10_000)
        );
        assert_eq!((on.metrics.tool_calls, on.metrics.compactions), (3, 1));
    }

    #[test]
    fn a_game_folder_has_to_be_a_folder_named_in_full() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().display().to_string();
        assert_eq!(
            checked_game_dir(&format!(" {game} ")),
            Ok(Some(game.as_str()))
        );
        assert_eq!(checked_game_dir("  "), Ok(None));
        let file = dir.path().join("game.exe");
        fs::write(&file, "").unwrap();
        for wrong in [file, dir.path().join("gone")] {
            let error = checked_game_dir(wrong.to_str().unwrap()).unwrap_err();
            assert!(error.contains("does not exist"), "{error}");
        }
        let error = checked_game_dir("Games").unwrap_err();
        assert!(error.contains("full path"), "{error}");
    }

    #[test]
    fn a_start_without_a_game_folder_names_none() {
        let args = run_args(&StartRequest {
            goal: Some("g".into()),
            game_dir: "  ".into(),
            ..Default::default()
        })
        .unwrap();
        assert!(!args.iter().any(|a| a == "--game-dir"), "{args:?}");
    }

    #[test]
    fn resume_names_a_game_folder_only_when_it_gets_another() {
        let args = |game_dir: Option<&str>| {
            resume_args(&ResumeRequest {
                run: "20261207T143100Z-3f2a".into(),
                game_dir: game_dir.map(str::to_string),
                ..Default::default()
            })
            .unwrap()
        };
        let other = args(Some(" D:\\Games\\Demo "));
        assert_eq!(&other[other.len() - 2..], ["--game-dir", "D:\\Games\\Demo"]);
        for same in [None, Some(" ")] {
            assert!(!args(same).iter().any(|a| a == "--game-dir"));
        }
    }

    /// A stand-in for the CLI: it names the run it resumes, or fails as the CLI does.
    #[cfg(windows)]
    fn fake_cli(dir: &Path, resumes: bool) -> PathBuf {
        let cli = dir.join(if resumes { "resumes.cmd" } else { "fails.cmd" });
        let script = if resumes {
            "@echo resuming run %4\r\n"
        } else {
            "@echo error: no model\r\n@exit /b 1\r\n"
        };
        fs::write(&cli, script).unwrap();
        cli
    }

    #[cfg(windows)]
    #[test]
    fn a_resume_keeps_changes_or_clears_the_stored_game_folder() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let [old, new] = ["old", "new"].map(|name| {
            let path = state.join(name);
            fs::create_dir(&path).unwrap();
            path.display().to_string()
        });
        let id = "20261207T143100Z-3f33";
        let mut tasks = TaskStore::open(&state.join(GOALS_DB)).unwrap();
        let contract = makingrest_goal::GoalContract::new("g", 2, 60);
        let settings = json!({"game_dir": old, "model_spec": "fake"});
        tasks
            .create_run(id, &contract, state, "p", "fake", &settings)
            .unwrap();
        tasks.set_run_status(id, RunStatus::Stopped, None).unwrap();
        let shown = || summarize(state, id, open_tasks(state).as_ref(), false).game_dir;
        let resume_with = |cli: &Path, game_dir: Option<&str>| {
            let req = ResumeRequest {
                run: id.into(),
                game_dir: game_dir.map(str::to_string),
                ..Default::default()
            };
            resume(cli, &req, state).map(|mut launched| {
                launched.child.wait().unwrap();
                launched.run_id
            })
        };
        let (resumes, fails) = (fake_cli(state, true), fake_cli(state, false));

        assert_eq!(resume_with(&resumes, None).as_deref(), Ok(id));
        assert_eq!(shown().as_deref(), Some(old.as_str()));

        // An invalid folder, or a resume that fails, leaves the run as it was.
        let gone = state.join("gone").display().to_string();
        let error = resume_with(&resumes, Some(&gone)).unwrap_err();
        assert!(error.contains("does not exist"), "{error}");
        assert_eq!(shown().as_deref(), Some(old.as_str()));
        for change in [new.as_str(), ""] {
            assert_eq!(
                resume_with(&fails, Some(change)),
                Err("no model".to_string())
            );
            assert_eq!(shown().as_deref(), Some(old.as_str()));
        }

        assert_eq!(resume_with(&resumes, Some(&new)).as_deref(), Ok(id));
        assert_eq!(shown().as_deref(), Some(new.as_str()));
        assert_eq!(resume_with(&resumes, Some(" ")).as_deref(), Ok(id));
        assert_eq!(shown(), None);
        // Nothing else in the settings is touched.
        let record = tasks.run(id).unwrap().unwrap();
        assert_eq!(
            record.settings,
            json!({"game_dir": null, "model_spec": "fake"})
        );
    }

    #[test]
    fn a_resume_keeps_or_changes_the_stored_work_folder() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let [old, new, game] = ["old", "new", "game"].map(|name| {
            let path = state.join(name);
            fs::create_dir(&path).unwrap();
            path.display().to_string()
        });
        let id = "20261207T143100Z-3f35";
        let mut tasks = TaskStore::open(&state.join(GOALS_DB)).unwrap();
        let contract = makingrest_goal::GoalContract::new("g", 2, 60);
        let settings = json!({"game_dir": null, "model_spec": "fake"});
        tasks
            .create_run(id, &contract, Path::new(&old), "p", "fake", &settings)
            .unwrap();
        tasks.set_run_status(id, RunStatus::Stopped, None).unwrap();
        // The log still names the folder the run started in.
        let events = paths::events_path(state, id);
        fs::create_dir_all(events.parent().unwrap()).unwrap();
        let started = json!({"seq": 0, "at_ms": 1, "kind": "run_started", "data": {"goal": "g", "workdir": old}});
        fs::write(&events, format!("{started}\n")).unwrap();
        let shown = || {
            let summary = summarize(state, id, open_tasks(state).as_ref(), false);
            (summary.workdir, summary.game_dir)
        };
        // Stores the folder it is given as the CLI does, then goes on or is cut off.
        let resume_with = |workdir: Option<&str>, game_dir: Option<&str>, goes_on: bool| {
            let req = ResumeRequest {
                run: id.into(),
                workdir: workdir.map(str::to_string),
                game_dir: game_dir.map(str::to_string),
                ..Default::default()
            };
            resume_by(&req, state, |args| {
                let named = args.iter().position(|a| a == "--workdir");
                let named = named.map(|at| args[at + 1].clone());
                if let Some(dir) = &named {
                    tasks.save_workdir(id, Path::new(dir)).unwrap();
                }
                if goes_on {
                    Ok(named)
                } else {
                    Err("no model".to_string())
                }
            })
        };

        for same in [None, Some(""), Some("  ")] {
            assert_eq!(resume_with(same, None, true), Ok(None));
            assert_eq!(shown(), (old.clone(), None));
        }
        let gone = state.join("gone").display().to_string();
        let error = resume_with(Some(&gone), Some(&game), true).unwrap_err();
        assert!(
            error.contains("work folder") && error.contains("does not exist"),
            "{error}"
        );
        let error = resume_with(Some("Projects"), Some(&game), true).unwrap_err();
        assert!(error.contains("full path"), "{error}");
        assert_eq!(shown(), (old.clone(), None));

        // A resume that fails gives back both folders.
        assert_eq!(
            resume_with(Some(&new), Some(&game), false),
            Err("no model".to_string())
        );
        assert_eq!(shown(), (old.clone(), None));

        let padded = format!(" {new} ");
        assert_eq!(
            resume_with(Some(&padded), None, true),
            Ok(Some(new.clone()))
        );
        assert_eq!(shown(), (new, None));
    }

    #[test]
    fn a_run_shows_the_game_folder_it_started_with() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let id = "20261207T143100Z-3f34";
        let events = paths::events_path(state, id);
        fs::create_dir_all(events.parent().unwrap()).unwrap();
        let started = json!({"seq": 0, "at_ms": 1, "kind": "run_started", "data": {"goal": "g", "settings": {"game_dir": "D:\\Games\\Demo"}}});
        fs::write(&events, format!("{started}\n")).unwrap();
        let summary = summarize(state, id, None, false);
        assert_eq!(summary.game_dir.as_deref(), Some("D:\\Games\\Demo"));
    }

    #[test]
    fn a_run_shows_the_paired_pcs_game_from_its_stored_settings() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let id = "20261207T143100Z-3f35";
        let mut tasks = TaskStore::open(&state.join(GOALS_DB)).unwrap();
        let contract = makingrest_goal::GoalContract::new("g", 2, 60);
        let settings = json!({"workbench": {
            "mode": "dma",
            "remote_target_exe": r"C:\Games\Demo\demo.exe",
            "remote_game_dir": r"C:\Games\Demo",
        }});
        tasks
            .create_run(id, &contract, state, "p", "fake", &settings)
            .unwrap();
        tasks.set_run_status(id, RunStatus::Stopped, None).unwrap();
        let summary = summarize(state, id, Some(&tasks), false);
        assert_eq!(
            summary.remote_target.as_deref(),
            Some(r"C:\Games\Demo\demo.exe")
        );
        assert_eq!(summary.remote_game_dir.as_deref(), Some(r"C:\Games\Demo"));
        // A run without them shows neither.
        let other = "20261207T143100Z-3f36";
        tasks
            .create_run(
                other,
                &contract,
                state,
                "p",
                "fake",
                &json!({"workbench": {"mode": "dma"}}),
            )
            .unwrap();
        let plain = summarize(state, other, Some(&tasks), false);
        assert_eq!((plain.remote_target, plain.remote_game_dir), (None, None));
    }

    #[test]
    fn resume_can_turn_control_off() {
        let off = resume_args(&ResumeRequest {
            run: "20261207T143100Z-3f2a".into(),
            no_allow_control: true,
            ..Default::default()
        })
        .unwrap();
        assert!(off.contains(&"--no-allow-control".to_string()));
        let keep = resume_args(&ResumeRequest {
            run: "20261207T143100Z-3f2a".into(),
            ..Default::default()
        })
        .unwrap();
        assert!(!keep.iter().any(|a| a.contains("allow-control")));
    }

    #[test]
    fn resume_needs_a_real_run_id() {
        let ok = resume_args(&ResumeRequest {
            run: "20261207T143100Z-3f2a".into(),
            allow_control: true,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            ok,
            [
                "resume",
                "--quiet",
                "--run",
                "20261207T143100Z-3f2a",
                "--allow-control"
            ]
        );
        assert!(
            resume_args(&ResumeRequest {
                run: "..\\x".into(),
                ..Default::default()
            })
            .is_err()
        );
    }

    #[test]
    fn long_strings_are_cut_for_the_window() {
        let mut value = json!({"content": "a".repeat(MAX_FIELD + 10), "n": 3, "list": ["short"]});
        trim_value(&mut value);
        let content = value["content"].as_str().unwrap();
        assert!(content.starts_with(&"a".repeat(MAX_FIELD)));
        assert!(content.ends_with("[10 more characters in the log]"));
        assert_eq!(value["list"][0], "short");
    }

    #[test]
    fn runs_are_read_from_the_event_log() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let id = "20261207T143100Z-3f2a";
        let events = paths::events_path(state, id);
        fs::create_dir_all(events.parent().unwrap()).unwrap();
        let lines = [
            json!({"seq": 0, "at_ms": 1000, "kind": "run_started", "data": {"goal": "say hi", "model": "fake", "workdir": "C:\\w"}}),
            json!({"seq": 1, "at_ms": 1100, "kind": "model_message", "data": {"step": 1, "text": "hi", "tool_calls": []}}),
            json!({"seq": 2, "at_ms": 1200, "kind": "run_ended", "data": {"end": "finished", "steps": 1, "tool_calls": 0}}),
        ];
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        fs::write(&events, text).unwrap();
        assert_eq!(run_ids(state), [id]);
        let summary = summarize(state, id, None, false);
        assert_eq!(summary.goal, "say hi");
        assert_eq!(summary.status, "finished");
        assert_eq!(summary.steps, 1);
        assert_eq!(summary.started_ms, 1000);
        assert!(!summary.resumable);
        let later = events_from(state, id, 1);
        assert_eq!(later.len(), 2);
        assert_eq!(later[0].kind, json!("model_message"));
    }

    #[test]
    fn a_long_result_goes_as_a_preview_and_whole_when_opened() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let id = "20261207T143100Z-3f2e";
        let events = paths::events_path(state, id);
        fs::create_dir_all(events.parent().unwrap()).unwrap();
        let long = "x".repeat(10_000);
        let args = json!({"path": "src/main.rs", "content": "y".repeat(9_000)}).to_string();
        let lines = [
            json!({"seq": 0, "at_ms": 1, "kind": "tool_call", "data": {"step": 1, "id": "c1", "name": "write_file", "arguments": args}}),
            json!({"seq": 1, "at_ms": 2, "kind": "tool_result", "data": {"step": 1, "id": "c1", "ok": true, "content": long}}),
            json!({"seq": 2, "at_ms": 3, "kind": "executor", "data": {"executor": 1, "kind": "tool_result",
                "data": {"step": 1, "id": "c9", "ok": true, "content": long}}}),
        ];
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        fs::write(&events, text).unwrap();
        let shown = events_from(state, id, 0);
        // The arguments are still JSON the window can read, with the long value cut.
        let shown_args: Value =
            serde_json::from_str(shown[0].data["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(shown_args["path"], "src/main.rs");
        assert!(shown_args["content"].as_str().unwrap().len() < 5_000);
        assert_eq!(
            shown[1].data["content"].as_str().unwrap().len(),
            RESULT_PREVIEW
        );
        assert_eq!(shown[1].data["content_chars"], 10_000);
        assert_eq!(
            shown[2].data["data"]["content"].as_str().unwrap().len(),
            RESULT_PREVIEW
        );
        assert_eq!(shown[2].data["data"]["content_chars"], 10_000);
        // Opened, the whole result is read from the log.
        assert_eq!(
            event_data(state, id, 1).unwrap()["content"]
                .as_str()
                .unwrap(),
            long
        );
        assert_eq!(
            event_data(state, id, 2).unwrap()["data"]["content"]
                .as_str()
                .unwrap(),
            long
        );
        assert!(event_data(state, id, 9).is_none());
    }

    #[test]
    fn the_newest_part_of_a_run_comes_with_the_plan_and_open_executors_from_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let id = "20261207T143100Z-3f30";
        let events = paths::events_path(state, id);
        fs::create_dir_all(events.parent().unwrap()).unwrap();
        let x = |seq: u64, n: u32, kind: &str, data: Value| json!({"seq": seq, "at_ms": seq, "kind": "executor", "data": {"executor": n, "kind": kind, "data": data}});
        let mut lines = vec![
            json!({"seq": 0, "at_ms": 0, "kind": "run_started", "data": {"goal": "g", "model": "m"}}),
            json!({"seq": 1, "at_ms": 1, "kind": "plan", "data": {"steps": [{"title": "old"}]}}),
            x(
                2,
                1,
                "run_started",
                json!({"goal": "first piece", "model": "e"}),
            ),
            x(3, 1, "run_ended", json!({"end": "verified"})),
            x(
                4,
                2,
                "run_started",
                json!({"goal": "second piece", "model": "e"}),
            ),
            x(5, 2, "plan", json!({"steps": [{"title": "its step"}]})),
            json!({"seq": 6, "at_ms": 6, "kind": "plan", "data": {"steps": [{"title": "new"}]}}),
        ];
        for seq in 7..2007u64 {
            lines.push(x(
                seq,
                2,
                "tool_call",
                json!({"step": 1, "id": seq.to_string(), "name": "shell"}),
            ));
        }
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        fs::write(&events, text).unwrap();
        let tail = events_tail(state, id, 500);
        assert_eq!(tail.len(), 500);
        assert_eq!(tail[0].seq, 1507);
        let context = run_context(state, id, tail[0].seq);
        let seqs: Vec<u64> = context.iter().map(|e| e.seq).collect();
        // The newest plan, and executor 2's start and plan; executor 1 had ended.
        assert_eq!(seqs, [4, 5, 6]);
        assert_eq!(context[2].data["steps"][0]["title"], "new");
        // An executor that never logged its end, after which the planner took a step, is
        // not brought along as working.
        let mut more: String = fs::read_to_string(&events).unwrap();
        more.push_str(&format!(
            "{}\n{}\n",
            json!({"seq": 2007, "at_ms": 2007, "kind": "model_message", "data": {"step": 2}}),
            json!({"seq": 2008, "at_ms": 2008, "kind": "tool_call", "data": {"step": 2, "id": "z", "name": "read_file"}}),
        ));
        fs::write(&events, more).unwrap();
        let later: Vec<u64> = run_context(state, id, 2008).iter().map(|e| e.seq).collect();
        assert_eq!(later, [6]);
        // Nothing comes before the very start.
        assert!(run_context(state, id, 0).is_empty());
    }

    #[test]
    fn a_run_opened_partway_brings_along_its_background_executors() {
        // The run the step view's own tests replay, which also open it with this context.
        let fixture: Value =
            serde_json::from_str(include_str!("../ui/src/fixtures/background-run.json")).unwrap();
        let events = fixture["events"].as_array().unwrap();
        for opened in fixture["opened"].as_array().unwrap() {
            let dir = tempfile::tempdir().unwrap();
            let id = "20261224T103115Z-76e0";
            let path = paths::events_path(dir.path(), id);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let (before, logged) = (
                opened["before"].as_u64().unwrap(),
                opened["logged"].as_u64().unwrap() as usize,
            );
            // Read once while the log is shorter, then on from there, as a live run is.
            let lines: Vec<String> = events.iter().map(|e| format!("{e}\n")).collect();
            fs::write(&path, lines[..logged / 2].concat()).unwrap();
            run_context(dir.path(), id, before);
            fs::write(&path, lines[..logged].concat()).unwrap();
            let context = run_context(dir.path(), id, before);
            let seqs: Vec<u64> = context.iter().map(|e| e.seq).collect();
            assert_eq!(json!(seqs), opened["context"], "{}", opened["why"]);
            assert!(context.iter().all(|e| e.data["delegations"].is_null()));
        }
    }

    #[test]
    fn a_run_that_stopped_after_a_crash_says_what_crashed() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let id = "20261207T143100Z-3f31";
        let events = paths::events_path(state, id);
        fs::create_dir_all(events.parent().unwrap()).unwrap();
        fs::write(
            &events,
            format!(
                "{}\n",
                json!({"seq": 0, "at_ms": 1000, "kind": "run_started", "data": {"goal": "g"}})
            ),
        )
        .unwrap();
        assert_eq!(summarize(state, id, None, false).detail, None);
        let note =
            "1 MakingRest 1.6.0 crashed in thread makingrest at src\\x.rs:4: boom\nstack\n\n";
        fs::write(paths::run_dir(state, id).join("crash.txt"), note).unwrap();
        let summary = summarize(state, id, None, false);
        assert_eq!(summary.status, "not ended");
        let detail = summary.detail.unwrap();
        assert!(detail.starts_with("MakingRest 1.6.0 crashed in thread makingrest at src\\x.rs:4: boom. The details are in"), "{detail}");
    }

    #[test]
    fn a_summary_follows_a_growing_log_without_reading_it_again() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let id = "20261207T143100Z-3f2f";
        let events = paths::events_path(state, id);
        fs::create_dir_all(events.parent().unwrap()).unwrap();
        let usage = json!({"prompt_tokens": 100, "completion_tokens": 10});
        let mut text = format!(
            "{}\n{}\n",
            json!({"seq": 0, "at_ms": 1000, "kind": "run_started", "data": {"goal": "g", "model": "m"}}),
            json!({"seq": 1, "at_ms": 1100, "kind": "model_message", "data": {"step": 1, "usage": usage}}),
        );
        fs::write(&events, &text).unwrap();
        let first = summarize(state, id, None, true);
        assert_eq!(first.steps, 1);
        assert_eq!(first.tokens.totals.input, 100);
        text.push_str(&format!(
            "{}\n{}\n{}\n",
            json!({"seq": 2, "at_ms": 1200, "kind": "tool_call", "data": {"step": 1, "id": "a", "name": "shell"}}),
            json!({"seq": 3, "at_ms": 1300, "kind": "executor", "data": {"executor": 1, "kind": "model_message", "data": {"step": 1, "usage": usage}}}),
            json!({"seq": 4, "at_ms": 1400, "kind": "model_message", "data": {"step": 2, "usage": usage}}),
        ));
        fs::write(&events, &text).unwrap();
        let later = summarize(state, id, None, true);
        assert_eq!(later.steps, 2);
        assert_eq!(later.tool_calls, 1);
        assert_eq!(later.tokens.totals.input, 200);
        let roles: Vec<(&str, u64)> = later
            .roles
            .iter()
            .map(|r| (r.role.as_str(), r.totals.input))
            .collect();
        assert_eq!(roles, [("planner", 200), ("executor", 100)]);
        // A log written again from the start, shorter, is read afresh.
        fs::write(
            &events,
            format!(
                "{}\n",
                json!({"seq": 0, "at_ms": 5, "kind": "run_started", "data": {"goal": "new"}})
            ),
        )
        .unwrap();
        let fresh = summarize(state, id, None, true);
        assert_eq!((fresh.goal.as_str(), fresh.steps), ("new", 0));
    }

    #[test]
    fn a_run_is_renamed_while_it_goes_and_after_without_touching_its_goal_or_log() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let (id, other) = ("20261207T143100Z-3f2c", "20261207T143200Z-4a1b");
        for (run, goal) in [(id, "make a menu"), (other, "map the player")] {
            fs::create_dir_all(paths::run_dir(state, run)).unwrap();
            let line = json!({"seq": 0, "at_ms": 5, "kind": "run_started", "data": {"goal": goal}});
            fs::write(paths::events_path(state, run), format!("{line}\n")).unwrap();
        }
        let log = fs::read(paths::events_path(state, id)).unwrap();
        let shown = |run: &str, tasks: Option<&TaskStore>, live: bool| {
            let s = summarize(state, run, tasks, live);
            (s.goal, s.title)
        };
        let named = |goal: &str, title: Option<&str>| (goal.to_string(), title.map(str::to_string));

        // Without a task store, as for a run from before there was one.
        assert_eq!(shown(id, None, true), named("make a menu", None));
        let stamp = run_stamp(state, id);
        assert_eq!(
            rename_run(state, id, "  Меню 🎯 ").unwrap().as_deref(),
            Some("Меню 🎯")
        );
        assert_ne!(run_stamp(state, id), stamp, "an open page hears of it");
        assert_eq!(shown(id, None, true), named("make a menu", Some("Меню 🎯")));
        assert_eq!(shown(other, None, true), named("map the player", None));

        // A store made later reads it from the folder, and both follow the next name.
        let tasks = TaskStore::open(&state.join(GOALS_DB)).unwrap();
        let stored = || tasks.run(id).unwrap().unwrap().title;
        assert_eq!(stored().as_deref(), Some("Меню 🎯"));
        let long = rename_run(state, id, &"n".repeat(900)).unwrap().unwrap();
        assert_eq!(long.len(), makingrest_goal::TITLE_MAX);
        assert_eq!(stored(), Some(long.clone()));
        assert_eq!(
            shown(id, Some(&tasks), false),
            named("make a menu", Some(&long))
        );

        // Two runs named at the same time each keep their own.
        std::thread::scope(|s| {
            for run in [id, other] {
                s.spawn(move || {
                    for n in 0..20 {
                        rename_run(state, run, &format!("{run} {n}")).unwrap();
                    }
                });
            }
        });
        for run in [id, other] {
            let last = Some(format!("{run} 19"));
            assert_eq!(shown(run, Some(&tasks), false).1, last);
            assert_eq!(tasks.run(run).unwrap().unwrap().title, last);
        }

        assert_eq!(rename_run(state, id, " \t ").unwrap(), None);
        assert_eq!(shown(id, Some(&tasks), false), named("make a menu", None));
        assert_eq!(stored(), None);
        assert_eq!(fs::read(paths::events_path(state, id)).unwrap(), log);
        assert!(rename_run(state, "../runs", "x").is_err());
        assert!(rename_run(state, "20261207T143300Z-0000", "x").is_err());
    }

    #[test]
    fn the_stamp_changes_with_new_events_drafts_and_messages_and_wakes_a_wait() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let id = "20261207T143100Z-3f2c";
        let events = paths::events_path(state, id);
        let run_dir = paths::run_dir(state, id);
        fs::create_dir_all(&run_dir).unwrap();
        let first = json!({"seq": 0, "at_ms": 1, "kind": "model_message", "data": {"step": 1, "text": "hi", "tool_calls": [],
            "reasoning": {"format": "anthropic", "text": "think", "blocks": [{"type": "thinking", "thinking": "think", "signature": "s"}]}}});
        fs::write(&events, format!("{first}\n")).unwrap();

        let a = run_stamp(state, id);
        assert_eq!(run_stamp(state, id), a);
        // The window gets the reasoning text, not the blocks sent back to the provider.
        let shown = events_from(state, id, 0);
        assert_eq!(shown[0].data["reasoning"]["text"], "think");
        assert!(shown[0].data["reasoning"].get("blocks").is_none());

        let mut draft = makingrest_core::draft::Draft::new(Some(&run_dir), 2);
        draft.add(makingrest_models::LiveDelta::Text("writing".into()));
        let b = run_stamp(state, id);
        assert_ne!(b, a);
        assert_eq!(draft_of(state, id).unwrap().text, "writing");
        drop(draft);
        assert!(draft_of(state, id).is_none());

        // An executor working side by side writes its draft in its own run folder.
        fs::create_dir_all(run_dir.join("worktrees")).unwrap();
        let child = paths::run_dir(state, &format!("{id}-x2"));
        fs::create_dir_all(&child).unwrap();
        fs::write(child.join(paths::EXECUTOR_MARK), id).unwrap();
        let before = run_stamp(state, id);
        let mut side = makingrest_core::draft::Draft::new(Some(&child), 4).for_executor(Some(2));
        side.add(makingrest_models::LiveDelta::Text("side by side".into()));
        assert_ne!(run_stamp(state, id), before);
        let shown = draft_of(state, id).unwrap();
        assert_eq!(
            (shown.executor, shown.text.as_str()),
            (Some(2), "side by side")
        );
        drop(side);
        assert!(draft_of(state, id).is_none());

        let c = run_stamp(state, id);
        inbox::push(&run_dir, "use tabs").unwrap();
        let d = run_stamp(state, id);
        assert_ne!(c, d);

        // A wait returns at once on a change, and at its limit without one.
        let started = Instant::now();
        assert_eq!(wait_for_change(state, id, &c, Duration::from_secs(5)), d);
        assert!(started.elapsed() < Duration::from_secs(1));
        let started = Instant::now();
        assert_eq!(
            wait_for_change(state, id, &d, Duration::from_millis(300)),
            d
        );
        assert!(started.elapsed() >= Duration::from_millis(300));

        let writer = {
            let events = events.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                let more = json!({"seq": 1, "at_ms": 2, "kind": "run_ended", "data": {}});
                let mut text = fs::read_to_string(&events).unwrap();
                text.push_str(&format!("{more}\n"));
                fs::write(&events, text).unwrap();
            })
        };
        let started = Instant::now();
        assert_ne!(wait_for_change(state, id, &d, Duration::from_secs(5)), d);
        assert!(started.elapsed() < Duration::from_secs(2));
        writer.join().unwrap();
    }

    #[test]
    fn a_run_summary_carries_its_tokens_and_live_state() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let id = "20261207T143100Z-3f2b";
        let events = paths::events_path(state, id);
        fs::create_dir_all(events.parent().unwrap()).unwrap();
        let lines = [
            json!({"seq": 0, "at_ms": 1000, "kind": "run_started", "data": {"goal": "g", "model": "fake", "workdir": "C:\\w", "compact_at_tokens": 256000, "context_window": 400000}}),
            json!({"seq": 1, "at_ms": 1100, "kind": "model_message", "data": {"step": 1, "text": "hi", "tool_calls": [],
                "usage": {"prompt_tokens": 900, "completion_tokens": 100, "cached_tokens": 400},
                "context": {"tokens": 1000, "limit": 400000, "compact_at": 256000}}}),
            json!({"seq": 2, "at_ms": 1200, "kind": "model_message", "data": {"step": 2, "text": "", "tool_calls": [],
                "usage": {"prompt_tokens": 1500, "completion_tokens": 50},
                "context": {"tokens": 1550, "limit": 400000, "compact_at": 256000}}}),
        ];
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        fs::write(&events, text).unwrap();
        let summary = summarize(state, id, None, false);
        assert_eq!(summary.tokens.totals.input, 2400);
        assert_eq!(summary.tokens.totals.output, 150);
        assert_eq!(summary.tokens.totals.cached, 400);
        assert_eq!(summary.tokens.context_tokens, 1550);
        assert_eq!(summary.tokens.context_limit, Some(400_000));
        assert_eq!(summary.tokens.compact_at, Some(256_000));
        assert!(!summary.live);
        assert!(summary.profile.is_none(), "old logs have no profile");
    }

    #[test]
    fn a_run_summary_carries_the_profile_from_the_start_event() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let id = "20261207T143100Z-3f2c";
        let events = paths::events_path(state, id);
        fs::create_dir_all(events.parent().unwrap()).unwrap();
        let profile = resolve_profile(&ProfileInputs {
            mode: Mode::Internal,
            engine: Some(EngineFamily::DotNet),
            ..ProfileInputs::default()
        });
        let mut data = serde_json::json!({
            "goal": "g", "model": "fake", "workdir": "C:\\w",
            "profile": {
                "mode": profile.mode,
                "engine": profile.engine,
                "anti_cheat": profile.anti_cheat,
                "target_kind": profile.target_kind,
                "capabilities": profile.capabilities,
                "re_tools": profile.re_tools,
                "helper_commands": profile.helper_commands,
            }
        });
        data["profile"].as_object_mut().unwrap().remove("schema");
        let lines = [json!({"seq": 0, "at_ms": 1000, "kind": "run_started", "data": data})];
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        fs::write(&events, text).unwrap();
        let summary = summarize(state, id, None, false);
        let view = summary.profile.expect("profile view from run_started");
        assert_eq!(view.mode, Mode::Internal);
        assert_eq!(view.engine, EngineFamily::DotNet);
        assert_eq!(view.tool_count, 11);
        assert!(view.groups.iter().any(|g| g.id == "analysis"));
        assert!(view.groups.iter().any(|g| g.id == "memory"));
    }

    #[test]
    fn deleting_a_run_removes_folders_executors_and_rows_but_keeps_memory() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        // Opened before the logs are written, as a run does, or it would rebuild them.
        let mut tasks = TaskStore::open(&state.join(GOALS_DB)).unwrap();
        for id in ["run-a", "run-b"] {
            fs::create_dir_all(paths::run_dir(state, id)).unwrap();
            fs::write(
                paths::events_path(state, id),
                "{\"seq\":0,\"at_ms\":1,\"kind\":\"run_started\",\"data\":{\"goal\":\"g\"}}\n",
            )
            .unwrap();
        }
        let exec = "run-a-x1";
        fs::create_dir_all(paths::run_dir(state, exec)).unwrap();
        fs::write(
            paths::run_dir(state, exec).join(paths::EXECUTOR_MARK),
            "run-a",
        )
        .unwrap();
        fs::write(state.join(MEMORY_DB), b"memory").unwrap();
        fs::write(state.join("binary.db"), b"binary").unwrap();
        let contract = makingrest_goal::GoalContract::new("g", 5, 60);
        for id in ["run-a", exec, "run-b"] {
            tasks
                .create_run(id, &contract, state, "p", "fake", &json!({}))
                .unwrap();
        }
        drop(tasks);
        assert_eq!(run_ids(state), vec!["run-b", "run-a"]);
        assert_eq!(executor_run_ids(state, "run-a"), vec![exec]);

        let out = delete_run(state, "run-a", false).unwrap();
        assert!(out.removed);
        assert!(!paths::run_dir(state, "run-a").exists());
        assert!(!paths::run_dir(state, exec).exists());
        assert!(paths::run_dir(state, "run-b").exists());
        let store = TaskStore::open(&state.join(GOALS_DB)).unwrap();
        assert!(store.run("run-a").unwrap().is_none());
        assert!(store.run(exec).unwrap().is_none());
        assert!(store.run("run-b").unwrap().is_some());
        assert_eq!(fs::read(state.join(MEMORY_DB)).unwrap(), b"memory");
        assert_eq!(fs::read(state.join("binary.db")).unwrap(), b"binary");

        // Live runs are refused and stay on disk.
        let err = delete_run(state, "run-b", true).unwrap_err();
        assert!(err.contains("Stop the run first"), "{err}");
        assert!(paths::run_dir(state, "run-b").exists());
        // Missing and invalid ids are errors.
        assert!(
            delete_run(state, "run-nope", false)
                .unwrap_err()
                .contains("no run")
        );
        assert!(
            delete_run(state, "../bad", false)
                .unwrap_err()
                .contains("not a run id")
        );
    }

    #[test]
    fn clear_runs_removes_stopped_runs_and_skips_live_ones() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        // Opened before the logs are written, as a run does, or it would rebuild them.
        let mut tasks = TaskStore::open(&state.join(GOALS_DB)).unwrap();
        for id in ["run-1", "run-2"] {
            fs::create_dir_all(paths::run_dir(state, id)).unwrap();
            fs::write(
                paths::events_path(state, id),
                "{\"seq\":0,\"at_ms\":1,\"kind\":\"run_started\",\"data\":{\"goal\":\"g\"}}\n",
            )
            .unwrap();
        }
        let exec = "run-1-x1";
        fs::create_dir_all(paths::run_dir(state, exec)).unwrap();
        fs::write(
            paths::run_dir(state, exec).join(paths::EXECUTOR_MARK),
            "run-1",
        )
        .unwrap();
        fs::write(state.join(MEMORY_DB), b"memory").unwrap();
        fs::write(state.join("binary.db"), b"binary").unwrap();
        let contract = makingrest_goal::GoalContract::new("g", 5, 60);
        for id in ["run-1", exec, "run-2", "orphan-run"] {
            tasks
                .create_run(id, &contract, state, "p", "fake", &json!({}))
                .unwrap();
        }
        drop(tasks);

        let out = clear_runs(state, |id| id == "run-2").unwrap();
        assert_eq!(out.running, vec!["run-2"]);
        assert!(out.removed.contains(&"run-1".to_string()), "{out:?}");
        assert!(out.removed.contains(&"orphan-run".to_string()), "{out:?}");
        assert!(!paths::run_dir(state, "run-1").exists());
        assert!(!paths::run_dir(state, exec).exists());
        assert!(paths::run_dir(state, "run-2").exists());
        let store = TaskStore::open(&state.join(GOALS_DB)).unwrap();
        assert!(store.run("run-1").unwrap().is_none());
        assert!(store.run(exec).unwrap().is_none());
        assert!(store.run("orphan-run").unwrap().is_none());
        assert!(store.run("run-2").unwrap().is_some());
        assert_eq!(fs::read(state.join(MEMORY_DB)).unwrap(), b"memory");
        assert_eq!(fs::read(state.join("binary.db")).unwrap(), b"binary");
    }

    #[cfg(windows)]
    #[test]
    fn a_run_that_cannot_be_deleted_keeps_its_rows_and_the_rest_are_cleared() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let mut tasks = TaskStore::open(&state.join(GOALS_DB)).unwrap();
        let contract = makingrest_goal::GoalContract::new("g", 5, 60);
        for id in ["run-1", "run-2", "run-2-x1", "run-3"] {
            fs::create_dir_all(paths::run_dir(state, id)).unwrap();
            tasks
                .create_run(id, &contract, state, "p", "fake", &json!({}))
                .unwrap();
        }
        drop(tasks);
        let executor = paths::run_dir(state, "run-2-x1");
        fs::write(executor.join(paths::EXECUTOR_MARK), "run-2").unwrap();
        let locked = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(executor.join("locked.txt"))
            .unwrap();

        let err = clear_runs(state, |_| false).unwrap_err();
        assert!(err.contains("run-2-x1"), "{err}");
        let has_row = |id: &str| {
            let store = TaskStore::open(&state.join(GOALS_DB)).unwrap();
            store.run(id).unwrap().is_some()
        };
        for id in ["run-1", "run-3"] {
            assert!(!paths::run_dir(state, id).exists(), "{id}");
            assert!(!has_row(id), "{id}");
        }
        assert!(paths::run_dir(state, "run-2").exists());
        assert!(has_row("run-2") && has_row("run-2-x1"));

        drop(locked);
        clear_runs(state, |_| false).unwrap();
        assert!(!executor.exists());
        assert!(!paths::run_dir(state, "run-2").exists());
        assert!(!has_row("run-2") && !has_row("run-2-x1"));
    }

    #[test]
    fn image_previews_are_small_jpegs() {
        use makingrest_perception::Frame;
        let dir = tempfile::tempdir().unwrap();
        let size = |name: &str, width, height| {
            let path = dir.path().join(name);
            Frame::solid(width, height, [40, 80, 120, 255])
                .save(&path)
                .unwrap();
            let url = image_preview(&path).unwrap();
            let data = url.strip_prefix("data:image/jpeg;base64,").expect("a jpeg");
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap();
            let frame = Frame::from_image_bytes(&bytes).unwrap();
            (frame.width, frame.height)
        };
        assert_eq!(size("wide.png", 1600, 800), (320, 160));
        assert_eq!(size("small.png", 100, 50), (100, 50), "never made larger");

        let fake = dir.path().join("fake.png");
        fs::write(&fake, b"not an image").unwrap();
        assert!(
            image_preview(&fake)
                .unwrap_err()
                .contains("could not decode")
        );
        let other = dir.path().join("notes.txt");
        fs::write(&other, b"text").unwrap();
        assert!(image_preview(&other).unwrap_err().contains("is not a png"));
    }

    #[test]
    fn only_the_newest_screenshots_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        let id = "20261207T143100Z-3f2a";
        let screens = paths::run_dir(dir.path(), id).join("screens");
        fs::create_dir_all(&screens).unwrap();
        let start = SystemTime::now() - Duration::from_secs(1000);
        for i in 0..30 {
            let file = fs::File::create(screens.join(format!("screen-{i:04}.png"))).unwrap();
            file.set_modified(start + Duration::from_secs(i)).unwrap();
        }
        let listed = screens_of(dir.path(), id);
        assert_eq!(listed.len(), 24);
        assert_eq!(listed[0], "screen-0006.png");
        assert_eq!(listed[23], "screen-0029.png");
    }

    #[test]
    fn a_remembered_answer_is_asked_for_again_once_it_is_old() {
        let cache = Mutex::new(None);
        let keep = Duration::from_secs(60);
        assert!(remembered(&cache, keep, || true));
        assert!(remembered(&cache, keep, || panic!("asked again")));
        assert!(!remembered(&cache, Duration::ZERO, || false));
        assert!(!remembered(&cache, keep, || panic!("asked again")));
    }

    #[test]
    fn settings_list_the_search_keys_without_values() {
        let dir = tempfile::tempdir().unwrap();
        let s = settings(dir.path());
        let names: Vec<&str> = s.search_keys.iter().map(|k| k.name.as_str()).collect();
        assert_eq!(names, ["tavily", "brave"]);
        assert_eq!(s.search_keys[0].api_key_env, "TAVILY_API_KEY");
        assert!(s.search_keys.iter().all(|k| !k.about.is_empty()));
        // They are search services, not model providers.
        assert!(
            s.providers
                .iter()
                .all(|p| p.name != "brave" && p.name != "tavily")
        );
    }

    #[test]
    fn screenshots_must_be_plain_names() {
        let dir = tempfile::tempdir().unwrap();
        let id = "20261207T143100Z-3f2a";
        let screens = paths::run_dir(dir.path(), id).join("screens");
        fs::create_dir_all(&screens).unwrap();
        fs::write(screens.join("screen-0001.png"), [1u8, 2, 3]).unwrap();
        assert_eq!(screens_of(dir.path(), id), ["screen-0001.png"]);
        assert_eq!(
            screenshot(dir.path(), id, "screen-0001.png", None).unwrap(),
            "data:image/png;base64,AQID"
        );
        assert!(screenshot(dir.path(), id, "..\\goals.db", None).is_err());
        assert!(screenshot(dir.path(), "../x", "a.png", None).is_err());
    }

    #[test]
    fn a_large_screenshot_is_sent_shrunk() {
        let dir = tempfile::tempdir().unwrap();
        let id = "20261207T143100Z-3f2a";
        let screens = paths::run_dir(dir.path(), id).join("screens");
        fs::create_dir_all(&screens).unwrap();
        let big = makingrest_perception::Frame::solid(2400, 1200, [40, 80, 120, 255]);
        big.save(&screens.join("check-0001.png")).unwrap();
        let decode = |url: String| {
            let b64 = url.split_once(',').unwrap().1.to_string();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .unwrap();
            makingrest_perception::Frame::from_image_bytes(&bytes).unwrap()
        };
        let thumb = screenshot(dir.path(), id, "check-0001.png", Some(192)).unwrap();
        assert!(thumb.starts_with("data:image/jpeg;base64,"));
        let frame = decode(thumb);
        assert_eq!((frame.width, frame.height), (192, 96));
        // The large view is capped too.
        let main = decode(screenshot(dir.path(), id, "check-0001.png", None).unwrap());
        assert_eq!(main.width, SHOT_MAX_WIDTH);
    }

    #[test]
    fn settings_refuse_keys_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(save_settings(dir.path(), "[providers.openai]\napi_key = \"sk-1\"\n").is_err());
        let saved = save_settings(dir.path(), "default_model = \"ollama:llama3.2\"\n").unwrap();
        assert_eq!(saved.default_model.as_deref(), Some("ollama:llama3.2"));
        assert!(saved.config_exists);
        assert!(saved.providers.iter().any(|p| p.name == "openrouter"));
    }

    #[test]
    fn settings_with_retired_backend_keys_do_not_fall_back_to_the_defaults() {
        const OLD: &str = include_str!("../../../fixtures/config/retired-backends.toml");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, OLD).unwrap();
        let read = settings(dir.path());
        assert_eq!(read.parse_error, None);
        assert_eq!(read.default_model.as_deref(), Some("ollama:llama3.2"));
        assert_eq!(read.compact_at, Some(128_000));
        let defaults = crate::defaults::read(dir.path()).unwrap();
        assert_eq!(defaults.max_steps, Some(40));
        assert_eq!(defaults.workbench_mode, "internal");

        // Saving leaves an old file, and one with only current keys, as it was written.
        let current =
            "default_model = \"ollama:llama3.2\"\n\n[re]\ncall_timeout_secs = 300 # short\n";
        for raw in [OLD, current] {
            let saved = save_settings(dir.path(), raw).unwrap();
            assert_eq!(saved.parse_error, None);
            assert_eq!(saved.raw, raw);
            assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        }

        let unknown = OLD.replace("[re]\n", "[re]\nunknown = 1\n");
        assert!(save_settings(dir.path(), &unknown).is_err());
        fs::write(&path, unknown).unwrap();
        assert!(settings(dir.path()).parse_error.is_some());
    }

    #[cfg(windows)]
    #[test]
    fn a_detached_program_starts_and_writes_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.txt");
        let file = fs::File::create(&out).unwrap();
        let mut command = Command::new("cmd");
        command
            .args(["/C", "echo detached"])
            .stdout(file)
            .stdin(Stdio::null());
        let status = spawn_detached(&mut command).unwrap().wait().unwrap();
        assert!(status.success());
        assert!(fs::read_to_string(&out).unwrap().contains("detached"));
    }
}
