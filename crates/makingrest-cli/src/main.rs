//! The `makingrest` command line program.

mod bench;
mod describe;
mod desktop_cmd;
mod eval;
mod evidence_cmd;
mod launch;
mod memory_cmd;
mod re_tools;

use base64::Engine;
use clap::{Args, Parser, Subcommand};
use makingrest_control::StopSignal;
use makingrest_core::eventlog::{
    EventKind, EventLog, EventLogError, JsonlEventLog, now_ms, read_events,
};
use makingrest_core::inbox;
use makingrest_core::replay::replay;
use makingrest_core::stuck::StuckConfig;
use makingrest_core::{
    Event, GoalImage, MemoryBudgets, MemoryCapture, Outcome, Services, SupervisedReport,
    SupervisorSettings, delegate, paths, resume_run, start_run, tokens, usage,
};
use makingrest_goal::{GoalContract, TaskStore};
use makingrest_memory::{
    CurateLevel, FixOutcome, MemoryRecord, MemoryStore, Origin, ProjectIdentity, RecordBody,
    RecordId, RecordKind, RecordMeta, Scope, Source, SqliteStore, Topic, redact,
};
use makingrest_models::config::{CONFIG_ENV, CONFIG_FILE_NAME, Config, MemorySection, RunSection};
use makingrest_models::keys::{self, KeySource};
use makingrest_models::registry::{self, Overrides};
use makingrest_models::{FakeModel, FakeStep, Message, ModelProvider};
use makingrest_tools::research::Endpoints;
use makingrest_tools::{Cancel, ResearchKeys, ToolContext, Toolbox};
use makingrest_wbcore::provider::BRIDGE_ENV;
use makingrest_wbcore::runtime_driver::RUNTIME_DRIVER_ENV;
use makingrest_wbcore::workbench::{
    REMOTE_ENDPOINT_ENV, REMOTE_GAME_DIR_ENV, REMOTE_TARGET_EXE_ENV,
};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

/// Exit code when a run stops without the model calling finish.
const EXIT_STOPPED: u8 = 3;
/// Exit code when the model could not be reached or kept failing.
const EXIT_MODEL_FAILED: u8 = 4;
/// Exit code when the run got stuck and climbed the whole escalation ladder.
const EXIT_STUCK: u8 = 5;
/// Exit code when a visual check or the drive demo fails.
const EXIT_CHECK_FAILED: u8 = 6;
/// Exit code when the person stopped the run with the hotkey or `makingrest stop`.
const EXIT_USER_STOPPED: u8 = 7;
/// Exit code when the model says it is done and something is left for the person to judge.
const EXIT_NEEDS_REVIEW: u8 = 8;
/// Task store and goal state, in the state folder.
const GOALS_DB: &str = "goals.db";
/// Default memory database, in the state folder.
const MEMORY_DB: &str = "memory.db";

#[derive(Parser)]
#[command(
    name = "makingrest",
    version,
    about = "An agent runtime that works toward a goal on its own.",
    long_about = "An agent runtime that works toward a goal on its own.\n\nA run gets a goal and, ideally, checks: commands that must exit 0 before the run counts as done. The model's own claim that it is finished is never enough. Failures and fixes go to a living memory that later runs use, every step is written to an event log, and a killed run can be resumed. On Windows a run can also see approved windows and, with --allow-control, use the mouse and keyboard in them."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum KeysAction {
    /// Show each provider's key as set or not set, and where it comes from.
    List {
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Config file to read instead of config.toml in the state folder.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Save a key for a provider. It is read from the terminal without showing it, or
    /// from standard input when that is piped.
    Set {
        /// The provider, such as openrouter or venice.
        provider: String,
        #[arg(long)]
        state_dir: Option<PathBuf>,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Remove the saved key for a provider. Environment variables are not touched.
    Remove { provider: String },
}

#[derive(Subcommand)]
enum Command {
    /// Start a run toward a goal.
    Run(Box<RunArgs>),
    /// Continue a run that was killed or stopped. Every check runs again first.
    Resume(ResumeArgs),
    /// Accept a run as it is, without the proof the runtime wants. The run ends as
    /// finished, and what was not proven is marked as accepted by you.
    Accept {
        /// Run id, as printed when the run started.
        #[arg(long)]
        run: String,
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Show or add memory records.
    Memory(MemoryArgs),
    /// Run the fixed eval goals and say whether the release gate passes.
    Eval(Box<eval::EvalArgs>),
    /// Time the harness itself, with scripted models that answer at once: tools, checks,
    /// and its own work between steps. Needs no provider or key.
    Bench(bench::BenchArgs),
    /// Show what a run learned and the changes it suggests for the project.
    Debrief {
        /// Run id, as printed when the run started.
        #[arg(long)]
        run: String,
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Print the event log of a run.
    Log {
        /// Run id, as printed when the run started.
        #[arg(long)]
        run: String,
        /// Print the raw JSON lines instead of a summary.
        #[arg(long)]
        json: bool,
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Show where a run's tokens and steps went: cache use, replies with no tool call,
    /// repeated memory, how executors ended, and the tools that sent the most text.
    Audit {
        /// Run id, as printed when the run started.
        #[arg(long)]
        run: String,
        /// Print the numbers as JSON.
        #[arg(long)]
        json: bool,
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Query large results that runs stored, by their rs_... handle.
    Evidence(evidence_cmd::EvidenceArgs),
    /// List runs, newest first.
    Runs {
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// List model providers, built in and from the config file, and whether their keys
    /// are set.
    Providers {
        #[arg(long)]
        state_dir: Option<PathBuf>,
        /// Config file to read instead of config.toml in the state folder.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Save, remove, or list model keys in the system key store (Windows Credential
    /// Manager). An environment variable always wins over a saved key. Keys are never
    /// printed.
    Keys {
        #[command(subcommand)]
        action: KeysAction,
    },
    /// List monitors and open windows, the way the desktop tools see them.
    Windows {
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Only say which window is at this point, given as x,y in physical pixels.
        #[arg(long, value_name = "X,Y")]
        at: Option<String>,
    },
    /// List monitors with their names, sizes, scale, and stable ids, or flash each
    /// monitor's number on its screen.
    Monitors {
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Briefly show each monitor's number on that monitor.
        #[arg(long)]
        identify: bool,
    },
    /// Capture a window, a monitor, or the whole desktop to a PNG.
    Capture(desktop_cmd::CaptureArgs),
    /// Drive the helper window: the desktop control demo and self test.
    Drive(desktop_cmd::DriveArgs),
    /// Check an image against a description, a reference image, or both.
    VerifyVisual(desktop_cmd::VerifyVisualArgs),
    /// Send a message to a run, as if you typed it in the chat box. A run that is going
    /// reads it at its next step. A run that has ended is continued with it.
    Say(SayArgs),
    /// Show where a run stands: its state, steps, tokens, and waiting messages.
    Status {
        /// Run id, as printed when the run started.
        #[arg(long)]
        run: String,
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Change the model a planner's run hands its work to. A running run takes it at its
    /// next handoff; a stopped one uses it when it is resumed.
    SetExecutor {
        #[arg(long)]
        run: String,
        /// The executor model, as <provider>:<model>.
        #[arg(long)]
        model: String,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Change the model that runs a run's own conversation: the planner, or the only
    /// model of a run without an executor. A running run takes it at its next step; a
    /// stopped one uses it when it is resumed.
    SetPlanner {
        #[arg(long)]
        run: String,
        /// The model, as <provider>:<model>.
        #[arg(long)]
        model: String,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Ask a running run to stop before its next step or desktop action.
    Stop {
        #[arg(long)]
        run: String,
        /// Stop only this executor of the planner's run. The planner goes on, told that
        /// you stopped it.
        #[arg(long)]
        executor: Option<u32>,
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
}

#[derive(Args)]
struct RunArgs {
    /// What the agent should get done. Needed unless --goal-file gives it.
    #[arg(long, required_unless_present = "goal_file")]
    goal: Option<String>,
    /// A command that must exit 0 for the goal to count as done, such as "cargo test".
    /// Can be repeated. Without any checks the run ends when the model calls finish.
    #[arg(long = "verify", value_name = "COMMAND")]
    verify: Vec<String>,
    /// A JSON goal contract: {"goal": "...", "criteria": [{"description": "...",
    /// "verify": {"kind": "command", "command": "cargo test", "expect_exit": 0}}]}.
    #[arg(long)]
    goal_file: Option<PathBuf>,
    /// Memory scope for this run. Defaults to the working directory's folder name.
    #[arg(long)]
    project: Option<String>,
    /// Compact the conversation at this many tokens. Overrides [compaction] compact_at
    /// in the config file. Default 256000, or 80 percent of a smaller context window.
    #[arg(long)]
    compact_at: Option<u64>,
    /// Commit the working directory to git at the start and each time a check passes.
    /// Needs a git repository. It also lets the stuck ladder roll back.
    #[arg(long)]
    git_checkpoints: bool,
    /// Longest a single check may run.
    #[arg(long, default_value = "10m", value_parser = parse_duration)]
    verify_timeout: Duration,
    /// `<provider>:<model>`, such as `openrouter:minimax/minimax-m4`, `ollama:llama3.2`, or
    /// `venice:qwen-4-max`. Also `fake` or `fake:<script.json>` for testing.
    /// Defaults to `default_model` in the config file.
    #[arg(long)]
    model: Option<String>,
    /// A cheaper model to hand the hands-on work to, as `<provider>:<model>`. The run's
    /// model then plans: it looks around, writes a plan, and delegates each piece to this
    /// one. Without it one model does all the work, even if [roles] executor is set.
    #[arg(long, conflicts_with = "no_executor")]
    executor: Option<String>,
    /// Let one model do all the work. This is the default.
    #[arg(long)]
    no_executor: bool,
    /// Base URL for the provider, overriding the config file and the built in default.
    #[arg(long)]
    base_url: Option<String>,
    /// Environment variable that holds the API key, overriding the config file.
    #[arg(long)]
    api_key_env: Option<String>,
    /// Config file to read instead of config.toml in the state folder.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Folder the agent works in. File tools cannot reach outside it.
    #[arg(long, default_value = ".")]
    workdir: PathBuf,
    /// Most model calls the run may make. Default [run] max_steps in the config file, or 50.
    #[arg(long)]
    max_steps: Option<u32>,
    /// Wall clock limit for the run, such as 90s, 15m, or 2h. Default [run] max_time in
    /// the config file, or 30m.
    #[arg(long, value_parser = parse_duration)]
    max_time: Option<Duration>,
    /// Ignore the checks in the config file's [run] section for this run.
    #[arg(long)]
    no_default_checks: bool,
    /// Do not use the mouse and keyboard, even if [run] allow_control is set.
    #[arg(long, conflicts_with = "allow_control")]
    no_allow_control: bool,
    /// Do not give the model web_search and web_fetch, even if [run] research is on.
    #[arg(long)]
    no_research: bool,
    /// Workbench mode for the produced cheat: external (default), internal, or dma.
    #[arg(long)]
    mode: Option<String>,
    /// Hidden: the tool profile JSON an executor receives from its planner.
    #[arg(long, hide = true)]
    workbench_profile: Option<String>,
    /// Trusted overlay provider for an External run: nvidia, steelseries, or discord.
    #[arg(long)]
    overlay_provider: Option<String>,
    /// Required memory driver for an External cheat: ironshield or an uploaded driver.
    #[arg(long)]
    runtime_driver: Option<String>,
    /// Saved overlay menu template id or template file, pinned to this run's snapshot.
    #[arg(long, value_name = "ID|FILE")]
    menu_template: Option<String>,
    /// Game profile to preload for cheat memory, by id, name, or target hash. Omit to
    /// auto-detect from the first probed target.
    #[arg(long, value_name = "ID|NAME|HASH")]
    game: Option<String>,
    /// Game install folder the planner and every executor may read, but never write.
    #[arg(long, value_name = "DIR")]
    game_dir: Option<PathBuf>,
    /// Full path of the installed game program on the paired machine, for a DMA run through
    /// the paired agent. The run may start that program in place there, and nothing else
    /// outside its working directory.
    #[arg(long, value_name = "PATH")]
    remote_target: Option<String>,
    /// Install folder of the game on the paired machine, for a DMA run through the paired
    /// agent. The run may start programs in it in place there.
    #[arg(long, value_name = "DIR")]
    remote_game_dir: Option<String>,
    /// Turn off the workbench guidance and the helper environment for this run.
    #[arg(long)]
    no_workbench: bool,
    /// Longest a single shell command may run.
    #[arg(long, default_value = "2m", value_parser = parse_duration)]
    shell_timeout: Duration,
    /// Image to attach to the goal as a visual goal (png, jpg, gif, or webp). Can be
    /// repeated. The images are copied into the run's folder, shown to the model with the
    /// goal, and each one becomes a visual check of the screen, judged by a model.
    #[arg(long = "image", visible_alias = "goal-image")]
    images: Vec<PathBuf>,
    /// What the run shows the model, as `--visual "the page has a blue Buy button"`. Each
    /// becomes a visual check of the front most approved window. Can be repeated.
    #[arg(long = "visual", value_name = "DESCRIPTION")]
    visual: Vec<String>,
    #[command(flatten)]
    desktop: desktop_cmd::DesktopArgs,
    /// Where run data is kept. Defaults to MAKINGREST_HOME or the platform state folder.
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// Do not print events while the run goes.
    #[arg(long)]
    quiet: bool,
    /// The run id to use. Set by a planner starting one of its executors.
    #[arg(long, hide = true)]
    run_id: Option<String>,
    /// The planner's run, when this run is one of its executors in a process of its own.
    #[arg(long, hide = true, requires = "executor_number")]
    executor_of: Option<String>,
    #[arg(long, hide = true, requires = "executor_of")]
    executor_number: Option<u32>,
    /// The planner's model, which answers this executor's questions.
    #[arg(long, hide = true, requires = "executor_of")]
    planner: Option<String>,
    /// A file or folder another executor working beside this one owns, which the file
    /// tools leave alone.
    #[arg(long, hide = true, requires = "executor_of")]
    keep_out: Vec<String>,
    /// A file or folder this executor owns. Given any, its file tools change nothing else.
    #[arg(long, hide = true, requires = "executor_of")]
    owns: Vec<String>,
}

#[derive(Args)]
struct ResumeArgs {
    /// Run id, as printed when the run started.
    #[arg(long)]
    run: String,
    /// Model to continue with. Defaults to the one the run started with.
    #[arg(long)]
    model: Option<String>,
    /// Executor to continue with, for a run that hands work off. Defaults to the one the
    /// run started with.
    #[arg(long)]
    executor: Option<String>,
    #[arg(long)]
    base_url: Option<String>,
    #[arg(long)]
    api_key_env: Option<String>,
    #[arg(long)]
    config: Option<PathBuf>,
    /// New step limit for the whole run, counting the steps already used. It is saved with
    /// the run. Needed when the run has used up its stored limit; without it the run keeps
    /// that limit.
    #[arg(long)]
    max_steps: Option<u32>,
    /// New time budget for the whole run, counting the time already spent. Needed when the
    /// run has used up its stored one.
    #[arg(long, value_parser = parse_duration)]
    max_time: Option<Duration>,
    #[arg(long)]
    compact_at: Option<u64>,
    /// Let the agent use the mouse and keyboard, in the windows the run approved, even if
    /// the earlier session could not. Without a flag the run keeps what it had.
    #[arg(long, conflicts_with = "no_allow_control")]
    allow_control: bool,
    /// Do not let the agent use the mouse and keyboard, even if the earlier session could.
    #[arg(long)]
    no_allow_control: bool,
    /// Judge for visual checks, replacing the stored one.
    #[arg(long)]
    judge_model: Option<String>,
    /// Give the model web_search and web_fetch. Without a flag, [run] research decides.
    #[arg(long, conflicts_with = "no_research")]
    research: bool,
    /// Do not give the model web_search and web_fetch.
    #[arg(long)]
    no_research: bool,
    /// Override the workbench mode for the rest of the run.
    #[arg(long)]
    mode: Option<String>,
    /// Pin a different saved overlay menu template (id or file) for the rest of the run.
    #[arg(long, value_name = "ID|FILE")]
    menu_template: Option<String>,
    /// Replace the game profile this run uses, by id, name, or target hash.
    #[arg(long, value_name = "ID|NAME|HASH")]
    game: Option<String>,
    /// Replace the game install folder planners and executors may read.
    #[arg(long, value_name = "DIR")]
    game_dir: Option<PathBuf>,
    /// Full path of another folder for the run to work in, from now on. No files are moved.
    #[arg(long, value_name = "DIR")]
    workdir: Option<PathBuf>,
    /// Turn the workbench guidance off for the rest of the run.
    #[arg(long, conflicts_with = "workbench")]
    no_workbench: bool,
    /// Turn the workbench guidance on for the rest of the run.
    #[arg(long, conflicts_with = "no_workbench")]
    workbench: bool,
    #[arg(long)]
    state_dir: Option<PathBuf>,
    #[arg(long)]
    quiet: bool,
}

#[derive(Args)]
struct SayArgs {
    /// Run id, as printed when the run started.
    run: String,
    /// What to say. Several words are joined with spaces.
    #[arg(required = true, num_args = 1..)]
    message: Vec<String>,
    /// Only queue the message. Do not continue the run if it is not going.
    #[arg(long)]
    no_resume: bool,
    /// Model to continue with when the run has to be continued.
    #[arg(long)]
    model: Option<String>,
    /// New step limit for the whole run when the message continues it, counting the steps
    /// already used. Needed when the run has used up its limit.
    #[arg(long)]
    max_steps: Option<u32>,
    /// New time budget for the whole run when the message continues it.
    #[arg(long, value_parser = parse_duration)]
    max_time: Option<Duration>,
    #[arg(long)]
    state_dir: Option<PathBuf>,
    #[arg(long)]
    quiet: bool,
}

#[derive(Args)]
struct MemoryArgs {
    /// Only records with evidence from this run.
    #[arg(long, conflicts_with_all = ["id", "add"])]
    run: Option<String>,
    /// Show one record in full, with its history.
    #[arg(long, conflicts_with = "add")]
    id: Option<u64>,
    /// Include flagged, retired, and superseded records.
    #[arg(long)]
    all: bool,
    /// Add a note by hand. It starts at a higher confidence than notes from the model.
    #[arg(long)]
    add: Option<String>,
    /// Kind of note for --add or note: fact, lesson, preference, or decision.
    #[arg(long, default_value = "fact")]
    kind: String,
    /// Project scope for --add. Without it the note is global.
    #[arg(long)]
    project: Option<String>,
    /// Game scope for --add or note, by id, name, or target hash.
    #[arg(long, value_name = "ID|NAME|HASH")]
    game: Option<String>,
    /// Topic for --add or note, such as target, engine, anti_cheat, recipe, menu, tooling.
    #[arg(long)]
    topic: Option<String>,
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    action: Option<MemoryAction>,
}

#[derive(Subcommand)]
enum MemoryAction {
    /// Curate now: settle candidates left by runs that did not finish, then run the
    /// sweep over every project and the global records.
    Tidy {
        /// Only this project, by name.
        #[arg(long)]
        project: Option<String>,
    },
    /// Print the memory metrics: tokens injected, repeat rates, and store health.
    Stats {
        /// Only runs and records of this project.
        #[arg(long)]
        project: Option<String>,
        /// Only this run.
        #[arg(long)]
        run: Option<String>,
    },
    /// List records. Only active and flagged ones unless --all.
    List {
        /// Only this project, by name.
        #[arg(long)]
        project: Option<String>,
        /// Include retired and superseded records.
        #[arg(long)]
        all: bool,
    },
    /// Show one record in full, with its history.
    Show { id: u64 },
    /// Pin a record so it is always on the project card or start briefing.
    Pin { id: u64 },
    /// Unpin a record.
    Unpin { id: u64 },
    /// Rewrite a record's text as a person. It is redacted again and set to confidence 0.8.
    Edit {
        id: u64,
        /// When the note applies. Keeps the current text if left out.
        #[arg(long)]
        trigger: Option<String>,
        /// What to do or avoid. Keeps the current text if left out.
        #[arg(long)]
        action: Option<String>,
    },
    /// Move a record to another scope: `global`, or a project name.
    Scope { id: u64, to: String },
    /// Retire a record. It stays in the store and can be restored.
    Retire {
        id: u64,
        #[arg(long, default_value = "retired by hand")]
        reason: String,
    },
    /// Bring back a retired or superseded record.
    Restore { id: u64 },
    /// Retire a record and keep a tombstone so the same note is not captured again.
    Delete { id: u64 },
    /// Remove a record and its evidence and history for good, leaving only a tombstone.
    Purge {
        id: u64,
        /// Needed, since a purge cannot be undone.
        #[arg(long)]
        yes: bool,
    },
    /// Merge the second record into the first.
    Merge { keep: u64, other: u64 },
    /// Scan a project folder for commands and layout now.
    Scan {
        /// The project folder. Defaults to the current folder.
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Print the project card exactly as a run sees it, with its token count.
    Card {
        /// The project, by name. Defaults to the current folder's project.
        #[arg(long)]
        project: Option<String>,
    },
    /// Show what memory a run was given, why, the game brief, and what it wrote.
    Why { run: String },
    /// List game profiles built from probed target binaries.
    Games,
    /// Show one game profile by id, name, or target hash.
    Game { query: String },
    /// Print the compact game brief a run receives.
    Brief {
        /// The game, by id, name, or target hash. Optional when only one game exists.
        #[arg(long, value_name = "ID|NAME|HASH")]
        game: Option<String>,
    },
    /// List old target versions and stale facts.
    Stale {
        /// Only this game.
        #[arg(long, value_name = "ID|NAME|HASH")]
        game: Option<String>,
    },
    /// Search records and target facts.
    Search { query: String },
    /// Add a note, optionally scoped to a game.
    Note {
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
        #[arg(long, default_value = "fact")]
        kind: String,
        #[arg(long, value_name = "ID|NAME|HASH")]
        game: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        topic: Option<String>,
    },
    /// Write memory as markdown.
    Export {
        /// Only this project, by name.
        #[arg(long)]
        project: Option<String>,
        /// The file to write. Without it the markdown goes to standard output.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Read a markdown export back into memory.
    Import { file: PathBuf },
}

/// Stack for the thread the CLI's work runs on. A planner runs each `delegate` executor
/// inside its own call, and the reverse engineering tools walk the nested JSON a
/// dnSpyEx sends, so one thread holds several runs' frames at once. The main thread's
/// 1 MB on Windows can run out, which ends the process at once with nothing in the log.
/// The memory is only reserved; pages are used as the stack grows.
const WORK_STACK: usize = 64 * 1024 * 1024;

/// The folder of the run this process works on, once it is known, for `crash.txt`.
static RUN_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Name of the note a crash leaves in the run folder.
const CRASH_NOTE: &str = "crash.txt";

/// Notes where this process's run lives, so a crash can be written down there.
fn note_run_dir(dir: &Path) {
    let _ = RUN_DIR.set(dir.to_path_buf());
}

/// Writes a panic into the run folder as well as to the terminal, so a run that stopped
/// without ending says why: the app shows it, and it outlasts a closed window.
fn install_crash_note() {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(dir) = RUN_DIR.get() {
            let message = info
                .payload()
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a panic with no message".into());
            let at = info
                .location()
                .map(|l| format!("{}:{}", l.file(), l.line()))
                .unwrap_or_default();
            let thread = std::thread::current()
                .name()
                .unwrap_or("unnamed")
                .to_string();
            let note = format!(
                "{} MakingRest {} crashed in thread {thread} at {at}: {message}\n{}\n\n",
                makingrest_core::eventlog::now_ms(),
                env!("CARGO_PKG_VERSION"),
                std::backtrace::Backtrace::force_capture()
            );
            use std::io::Write;
            if let Ok(mut file) = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join(CRASH_NOTE))
            {
                let _ = file.write_all(note.as_bytes());
            }
        }
        usual(info);
    }));
}

fn main() -> ExitCode {
    install_crash_note();
    let work = std::thread::Builder::new()
        .name("makingrest".into())
        .stack_size(WORK_STACK)
        .spawn(cli_main);
    match work {
        Ok(handle) => handle.join().unwrap_or(ExitCode::FAILURE),
        // Without a thread of its own it runs here, on the smaller stack.
        Err(_) => cli_main(),
    }
}

fn cli_main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Run(args) => cmd_run(*args),
        Command::Eval(args) => eval::cmd_eval(*args),
        Command::Bench(args) => bench::cmd_bench(args),
        Command::Resume(args) => cmd_resume(args),
        Command::Accept { run, state_dir } => cmd_accept(&run, state_dir),
        Command::Memory(args) => cmd_memory(args),
        Command::Debrief { run, state_dir } => cmd_debrief(&run, state_dir),
        Command::Log {
            run,
            json,
            state_dir,
        } => cmd_log(&run, json, state_dir),
        Command::Audit {
            run,
            json,
            state_dir,
        } => cmd_audit(&run, json, state_dir),
        Command::Evidence(args) => evidence_cmd::cmd_evidence(args),
        Command::Runs { state_dir } => cmd_runs(state_dir),
        Command::Providers { state_dir, config } => cmd_providers(state_dir, config),
        Command::Keys { action } => cmd_keys(action, read_key),
        Command::Windows { json, at } => desktop_cmd::cmd_windows(json, at.as_deref()),
        Command::Monitors { json, identify } => desktop_cmd::cmd_monitors(json, identify),
        Command::Capture(args) => desktop_cmd::cmd_capture(args),
        Command::Drive(args) => desktop_cmd::cmd_drive(args),
        Command::VerifyVisual(args) => desktop_cmd::cmd_verify_visual(args),
        Command::Say(args) => cmd_say(args),
        Command::SetExecutor {
            run,
            model,
            config,
            state_dir,
        } => cmd_set_executor(&run, &model, config, state_dir),
        Command::SetPlanner {
            run,
            model,
            config,
            state_dir,
        } => cmd_set_planner(&run, &model, config, state_dir),
        Command::Status { run, state_dir } => cmd_status(&run, state_dir),
        Command::Stop {
            run,
            executor,
            state_dir,
        } => desktop_cmd::cmd_stop(&run, executor, state_dir),
    };
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ModelSpec {
    FakeDemo,
    FakeScript(PathBuf),
    /// `<provider>:<model>`, resolved by the models crate.
    Provider(String),
}

fn parse_model_spec(spec: &str) -> Result<ModelSpec, String> {
    let spec = spec.trim();
    if spec == "fake" {
        return Ok(ModelSpec::FakeDemo);
    }
    if let Some(path) = spec.strip_prefix("fake:") {
        if path.is_empty() {
            return Err("fake: needs a script path, as in fake:script.json".into());
        }
        return Ok(ModelSpec::FakeScript(PathBuf::from(path)));
    }
    if spec.is_empty() || spec.starts_with(':') {
        return Err(
            "the model must be <provider>:<model>, such as openrouter:minimax/minimax-m4 or ollama:llama3.2"
                .into(),
        );
    }
    Ok(ModelSpec::Provider(spec.to_string()))
}

/// Finds the config file: `--config`, then `MAKINGREST_CONFIG`, then `config.toml` in the
/// state folder. Only the last one may be missing.
fn config_path(flag: Option<PathBuf>, state_dir: &Path) -> (PathBuf, bool) {
    if let Some(path) = flag {
        return (path, true);
    }
    if let Some(path) = std::env::var_os(CONFIG_ENV).filter(|v| !v.is_empty()) {
        return (PathBuf::from(path), true);
    }
    (state_dir.join(CONFIG_FILE_NAME), false)
}

fn load_config(flag: Option<PathBuf>, state_dir: &Path) -> Result<(Config, PathBuf), String> {
    let (path, required) = config_path(flag, state_dir);
    if let Some(note) = correct_config(&path) {
        eprintln!("{note}");
    }
    let config = Config::load(&path, required).map_err(|e| e.to_string())?;
    Ok((config, path))
}

/// Names the `--config` file to the rest of the run, which reads `MAKINGREST_CONFIG`. Without
/// it, what that file turns off would count only here.
fn export_config(flag: Option<&Path>) -> Result<(), String> {
    if let Some(path) = flag {
        // Children may start in another folder.
        let path = std::path::absolute(path)
            .map_err(|e| format!("could not resolve {}: {e}", path.display()))?;
        unsafe { std::env::set_var(CONFIG_ENV, path) };
    }
    Ok(())
}

/// Raises an `executor_max_steps` below the default in the config file to the default.
/// A handoff gets at least that many steps, so a smaller number only cut every executor
/// short. The rest of the file, comments included, stays as it was written. Returns what
/// was changed, to say so.
fn correct_config(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let corrected = corrected_config_text(&text)?;
    let temp = path.with_extension("toml.correcting");
    fs::write(&temp, &corrected.0).ok()?;
    fs::rename(&temp, path).ok()?;
    Some(format!(
        "{}: executor_max_steps was {}, fewer than the {} every executor gets, so it is now {}",
        path.display(),
        corrected.1,
        delegate::DEFAULT_EXECUTOR_STEPS,
        delegate::DEFAULT_EXECUTOR_STEPS
    ))
}

/// The config text with a too small `[roles] executor_max_steps` raised, and the number it
/// had. None when there is nothing to correct.
fn corrected_config_text(text: &str) -> Option<(String, i64)> {
    let mut doc: toml_edit::DocumentMut = text.parse().ok()?;
    let roles = doc.get_mut("roles")?.as_table_like_mut()?;
    let value = roles.get_mut("executor_max_steps")?.as_value_mut()?;
    let was = value.as_integer()?;
    let floor = i64::from(delegate::DEFAULT_EXECUTOR_STEPS);
    if was >= floor {
        return None;
    }
    let decor = value.decor().clone();
    *value = toml_edit::Value::from(floor);
    *value.decor_mut() = decor;
    Some((doc.to_string(), was))
}

/// A run's executor step count, never below the default: a smaller one, from a config
/// written before handoffs could no longer go under it, only cut every executor short.
fn executor_steps(configured: Option<u32>) -> Option<u32> {
    configured.map(|n| n.max(delegate::DEFAULT_EXECUTOR_STEPS))
}

/// Whether `dir` is inside a git work tree.
fn in_git_repo(dir: &std::path::Path) -> bool {
    let mut cmd = std::process::Command::new("git");
    cmd.args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.output()
        .is_ok_and(|o| o.status.success() && o.stdout.starts_with(b"true"))
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn parse_duration(text: &str) -> Result<Duration, String> {
    let text = text.trim();
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let value: u64 = number.parse().map_err(|_| {
        format!("`{text}` is not a duration. Use a number with s, m, or h, such as 90s or 15m")
    })?;
    let seconds = match unit {
        "" | "s" => value,
        "m" => value * 60,
        "h" => value * 3600,
        _ => return Err(format!("unknown unit in `{text}`. Use s, m, or h")),
    };
    Ok(Duration::from_secs(seconds))
}

/// Builds the model. `skip` drops that many replies from the front of a fake script,
/// which is how a resumed fake run picks up where it stopped.
fn build_model(
    spec: ModelSpec,
    config: &Config,
    overrides: &Overrides,
    skip: usize,
) -> Result<Box<dyn ModelProvider>, String> {
    Ok(match spec {
        ModelSpec::FakeDemo if skip == 0 => Box::new(FakeModel::hello_demo().forgetful()),
        ModelSpec::FakeDemo => {
            return Err("the built in fake demo cannot be resumed".into());
        }
        ModelSpec::FakeScript(path) => {
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("could not read fake script {}: {e}", path.display()))?;
            let steps: Vec<FakeStep> = serde_json::from_str(&text)
                .map_err(|e| format!("fake script is not valid: {e}"))?;
            Box::new(FakeModel::new(steps.into_iter().skip(skip).collect()).forgetful())
        }
        ModelSpec::Provider(spec) => {
            let store = keys::system_store();
            let env = keys::lookup(config, store.as_ref(), &env_var);
            registry::resolve(&spec, config, &env, overrides)
                .map_err(|e| e.to_string())?
                .build()
        }
    })
}

/// The state folder, made absolute: executors started in their own processes work in
/// other folders and must still find it.
fn state_dir_or_default(flag: Option<PathBuf>) -> Result<PathBuf, String> {
    let dir = flag.or_else(paths::default_state_dir).ok_or_else(|| {
        format!(
            "could not find a place for run data. Set {} or pass --state-dir",
            paths::HOME_ENV
        )
    })?;
    std::path::absolute(&dir).map_err(|e| format!("bad state folder {}: {e}", dir.display()))
}

fn load_image(path: &Path) -> Result<GoalImage, String> {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let mime = match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => {
            return Err(format!(
                "{} is not a png, jpg, gif, or webp image",
                path.display()
            ));
        }
    };
    let bytes = fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(GoalImage {
        label: format!("{} ({} bytes)", path.display(), bytes.len()),
        url: format!("data:{mime};base64,{encoded}"),
        file: Some(path.to_path_buf()),
    })
}

/// A goal image copied into the run's folder.
struct GoalImageCopy {
    path: PathBuf,
    /// The file name the person chose, for messages.
    original_name: String,
}

/// Copies goal images into `<run dir>/goal-images`, so the run and its resumes do not
/// depend on where the originals are.
fn store_goal_images(run_dir: &Path, images: &[PathBuf]) -> Result<Vec<GoalImageCopy>, String> {
    if images.is_empty() {
        return Ok(Vec::new());
    }
    let dir = run_dir.join("goal-images");
    fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let mut copies = Vec::new();
    for (index, source) in images.iter().enumerate() {
        let name = source
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "image".into());
        let safe: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let target = dir.join(format!("{}-{safe}", index + 1));
        fs::copy(source, &target).map_err(|e| {
            format!(
                "could not copy {} into {}: {e}",
                source.display(),
                dir.display()
            )
        })?;
        copies.push(GoalImageCopy {
            path: target,
            original_name: name,
        });
    }
    Ok(copies)
}

/// Each goal image becomes a visual check of the screen. A model judge compares the
/// screen with the image, so the run only counts as done when the screen matches it.
fn add_goal_image_checks(contract: &mut GoalContract, images: &[GoalImageCopy]) {
    for image in images {
        let description = format!(
            "the screen matches the visual goal image {}",
            image.original_name
        );
        contract.add(
            Some(format!(
                "Visual goal: the screen matches {}",
                image.original_name
            )),
            makingrest_goal::Verifier::Visual {
                description,
                reference_image: Some(image.path.display().to_string()),
                window: None,
                image: None,
                threshold: None,
                judge: Some(true),
                pixel_compare: Some(false),
            },
        );
    }
}

/// A visual goal is checked against the screen, so the run needs to see it. When no
/// window, app, or full screen was approved, let it see the whole screen. This does not
/// allow the mouse and keyboard.
fn see_the_screen_for_goal_images(desktop: &mut desktop_cmd::DesktopArgs) {
    if desktop.windows.is_empty() && desktop.processes.is_empty() && !desktop.full_screen {
        desktop.full_screen = true;
    }
}

/// Writes to the real log and prints a one line summary of each event as it happens.
struct EchoLog {
    inner: JsonlEventLog,
    quiet: bool,
}

impl EchoLog {
    /// Whether the run handed work out, in this session or one before it. It only words the
    /// run's tool call count, so a log that cannot be read answers no.
    fn has_executors(&self) -> bool {
        let mut found = false;
        let _ = self.inner.scan_from(0, &mut |e| {
            found = e.kind == EventKind::Executor;
            !found
        });
        found
    }
}

impl EventLog for EchoLog {
    fn append(&mut self, kind: EventKind, data: Value) -> Result<u64, EventLogError> {
        let seq = self.inner.append(kind, data.clone())?;
        if !self.quiet {
            let event = Event {
                seq,
                at_ms: now_ms(),
                kind,
                data,
            };
            let executors = kind == EventKind::RunEnded && self.has_executors();
            eprintln!("{}", describe::line(&event, executors));
        }
        Ok(seq)
    }

    fn len(&self) -> u64 {
        self.inner.len()
    }

    fn read_from(&self, seq: u64) -> Result<Vec<Event>, EventLogError> {
        self.inner.read_from(seq)
    }

    fn scan_from(
        &self,
        seq: u64,
        each: &mut dyn FnMut(Event) -> bool,
    ) -> Result<(), EventLogError> {
        self.inner.scan_from(seq, each)
    }
}

/// Opens the task store and memory for a state folder.
fn open_stores(state_dir: &Path, config: &Config) -> Result<(TaskStore, SqliteStore), String> {
    fs::create_dir_all(state_dir)
        .map_err(|e| format!("could not create {}: {e}", state_dir.display()))?;
    let tasks = TaskStore::open(&state_dir.join(GOALS_DB)).map_err(|e| e.to_string())?;
    let memory = if config.memory.enabled == Some(false) {
        SqliteStore::in_memory()
    } else {
        SqliteStore::open(memory_path(state_dir, config))
    }
    .map_err(|e| e.to_string())?;
    Ok((tasks, memory))
}

fn memory_path(state_dir: &Path, config: &Config) -> PathBuf {
    match &config.memory.path {
        Some(path) if path.is_absolute() => path.clone(),
        Some(path) => state_dir.join(path),
        None => state_dir.join(MEMORY_DB),
    }
}

/// Whether a resumed run may use the mouse and keyboard: a flag decides, and without one
/// the run keeps what its earlier session had.
fn resumed_control(had: bool, allow: bool, deny: bool) -> bool {
    if deny { false } else { allow || had }
}

/// The token count at which runs compact: `--compact-at`, then the config file, then the
/// default, and never more than 80 percent of the model's context window.
fn compact_threshold(flag: Option<u64>, config: &Config, context_window: u32) -> usize {
    let asked = flag
        .or(config.compaction.compact_at)
        .map_or(tokens::DEFAULT_COMPACT_AT, |n| n as usize);
    tokens::compaction_threshold(asked, Some(context_window as usize))
}

const DEFAULT_MAX_STEPS: u32 = 50;
const DEFAULT_MAX_TIME: Duration = Duration::from_secs(30 * 60);

/// Fills in what the command line left out from the config file's [run] section. A flag
/// always wins, and a run that names its own checks or windows uses only those.
fn apply_run_defaults(args: &mut RunArgs, run: &RunSection) -> Result<(), String> {
    if args.max_steps.is_none() {
        args.max_steps = Some(run.max_steps.unwrap_or(DEFAULT_MAX_STEPS));
    }
    if args.max_time.is_none() {
        args.max_time = Some(match &run.max_time {
            Some(text) => parse_duration(text).map_err(|e| format!("[run] max_time: {e}"))?,
            None => DEFAULT_MAX_TIME,
        });
    }
    if args.verify.is_empty()
        && args.visual.is_empty()
        && args.goal_file.is_none()
        && !args.no_default_checks
    {
        args.verify = run.checks.clone();
        args.visual = run.visual_checks.clone();
    }
    let desktop = &mut args.desktop;
    if desktop.windows.is_empty() && desktop.processes.is_empty() && !desktop.full_screen {
        desktop.windows = run.windows.clone();
        desktop.processes = run.apps.clone();
        desktop.full_screen = run.full_desktop.unwrap_or(false);
    }
    if !desktop.allow_control && !args.no_allow_control {
        desktop.allow_control = run.allow_control.unwrap_or(false);
    }
    if desktop.judge_model.is_none() {
        desktop.judge_model = run.judge_model.clone();
    }
    if desktop.monitor.is_none() {
        desktop.monitor = run.monitor.clone();
    }
    if !args.git_checkpoints
        && run.git_checkpoints.unwrap_or(false)
        && makingrest_goal::is_git_repo(&args.workdir)
    {
        args.git_checkpoints = true;
    }
    Ok(())
}

/// How soon a run counts as stuck, from [run] when_stuck.
/// The capture switches and curation level from the `[memory]` config, with the
/// defaults for anything unset.
pub(crate) fn memory_capture(memory: &MemorySection) -> Result<MemoryCapture, String> {
    let defaults = MemoryCapture::default();
    let curate = match memory.curate.as_deref() {
        None => defaults.curate,
        Some(text) => CurateLevel::parse(text).ok_or_else(|| {
            format!("[memory] curate must be off, rules, balanced, or model, not `{text}`")
        })?,
    };
    if let Some(text) = memory.embeddings.as_deref()
        && text != "off"
    {
        return Err(format!(
            "[memory] embeddings can only be off for now, not `{text}`"
        ));
    }
    if memory.enabled == Some(false) {
        // Memory off: the run gets an empty store in memory, and nothing captures,
        // scans, or curates into it.
        return Ok(MemoryCapture {
            self_admissions: false,
            corrections: false,
            wins: false,
            scan_project: false,
            scan_reasoning: false,
            curate: CurateLevel::Off,
            ..defaults
        });
    }
    Ok(MemoryCapture {
        self_admissions: memory
            .capture_self_admissions
            .unwrap_or(defaults.self_admissions),
        corrections: memory.capture_corrections.unwrap_or(defaults.corrections),
        wins: memory.capture_wins.unwrap_or(defaults.wins),
        scan_project: memory.scan_project.unwrap_or(defaults.scan_project),
        scan_reasoning: memory.scan_reasoning.unwrap_or(defaults.scan_reasoning),
        curate,
        budgets: MemoryBudgets {
            start: memory.start_budget.unwrap_or(defaults.budgets.start),
            step: memory.step_budget.unwrap_or(defaults.budgets.step),
            stuck: memory.stuck_budget.unwrap_or(defaults.budgets.stuck),
            compaction: memory
                .compaction_budget
                .unwrap_or(defaults.budgets.compaction),
            run: memory.run_budget.unwrap_or(defaults.budgets.run),
        },
    })
}

/// The model `[memory] reflect_model` names for run end reflection, or None to use the
/// run's own model.
fn reflect_model(config: &Config) -> Result<Option<Box<dyn ModelProvider>>, String> {
    match config.memory.reflect_model.as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some(spec) => {
            let parsed = parse_model_spec(spec)?;
            build_model(parsed, config, &Overrides::default(), 0).map(Some)
        }
    }
}

/// The spec as the run stores it: a fake script path is made absolute, so `resume`
/// finds it from anywhere.
fn storable_spec(parsed: &ModelSpec, spec: &str) -> Result<String, String> {
    Ok(match parsed {
        ModelSpec::FakeScript(path) => format!(
            "fake:{}",
            std::path::absolute(path)
                .map_err(|e| format!("bad script path {}: {e}", path.display()))?
                .display()
        ),
        _ => spec.to_string(),
    })
}

/// Builds the executor for a run that hands work off, with `[roles] executor_effort`.
/// `skip` is as for `build_model`.
fn build_executor(
    spec: &str,
    config: &Config,
    skip: usize,
) -> Result<Box<dyn ModelProvider>, String> {
    let parsed = parse_model_spec(spec)?;
    let overrides = Overrides {
        effort: config.roles.executor_effort,
        ..Overrides::default()
    };
    let model = build_model(parsed, config, &overrides, skip)?;
    if !model.capabilities().tools {
        return Err(format!(
            "the executor {} is not marked as supporting tool calls. If it does, set tools = true under [models.\"{spec}\"] in the config file",
            model.name()
        ));
    }
    Ok(model)
}

/// The run's own model for `spec`, as a planner change during a run makes it: the
/// planner's effort, tool calls required, and where its window has it compact.
pub(crate) fn build_planner(
    spec: &str,
    config: &Config,
) -> Result<makingrest_core::parallel::PlannerModel, String> {
    let overrides = Overrides {
        effort: config.roles.planner_effort,
        ..Overrides::default()
    };
    let model = build_model(parse_model_spec(spec)?, config, &overrides, 0)?;
    let capabilities = model.capabilities();
    if !capabilities.tools {
        return Err(format!(
            "{} is not marked as supporting tool calls, which MakingRest needs. If it does, set tools = true under [models.\"{spec}\"] in the config file",
            model.name()
        ));
    }
    Ok(makingrest_core::parallel::PlannerModel {
        model,
        compact_at_tokens: compact_threshold(None, config, capabilities.context_window),
        context_window: known_window(capabilities.context_window),
    })
}

/// How many replies the executors of a run have used, so a resumed fake executor skips
/// them.
fn executor_replies(events: &[Event]) -> usize {
    events
        .iter()
        .filter_map(makingrest_core::delegate::unwrap)
        .filter(|(_, e)| e.kind == EventKind::ModelMessage)
        .count()
}

fn resolve_game_dir(path: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let Some(path) = path else { return Ok(None) };
    let dir = std::path::absolute(path)
        .map_err(|e| format!("bad game directory {}: {e}", path.display()))?;
    if !dir.is_dir() {
        return Err(format!("game directory {} does not exist", dir.display()));
    }
    Ok(Some(dir))
}

fn workbench_payload_root() -> Option<PathBuf> {
    makingrest_payload::Payload::discover()
        .ok()
        .map(|p| p.install_root().to_path_buf())
}

fn workbench_wb_path() -> Option<PathBuf> {
    let payload = makingrest_payload::Payload::discover().ok()?;
    let entry = payload.manifest().entries.get("makingrest-wb")?;
    let path = payload.payload_dir().join(&entry.path);
    path.is_file().then_some(path)
}

/// Builds the stored workbench settings for a run from config, flags, and the run dir.
#[allow(clippy::too_many_arguments)]
fn workbench_settings(
    config: &Config,
    mode_flag: Option<&str>,
    disabled: bool,
    run_dir: &Path,
    state_dir: &Path,
    menu_template: Option<&str>,
    overlay_provider: Option<&str>,
    runtime_driver: Option<&str>,
) -> Result<Option<makingrest_wbcore::WorkbenchSettings>, String> {
    if disabled || !config.workbench.enabled.unwrap_or(true) {
        return Ok(None);
    }
    let mut settings = makingrest_wbcore::WorkbenchSettings::default();
    let mode_text = mode_flag
        .map(str::to_string)
        .or_else(|| config.workbench.mode.clone())
        .or_else(|| std::env::var("MAKINGREST_MODE").ok());
    if let Some(text) = mode_text {
        settings.mode = text.parse()?;
    }
    if let Some(ms) = config.workbench.verify_timeout_ms {
        settings.verify_timeout_ms = ms.max(100);
    }
    if let Some(provider) = overlay_provider.map(str::trim).filter(|v| !v.is_empty()) {
        if settings.mode != makingrest_wbcore::Mode::External {
            return Err("--overlay-provider applies only to external mode".into());
        }
        let provider = provider.to_ascii_lowercase();
        if !matches!(provider.as_str(), "nvidia" | "steelseries" | "discord") {
            return Err("--overlay-provider must be nvidia, steelseries, or discord".into());
        }
        settings.overlay_provider = Some(provider);
    }
    if let Some(driver) = runtime_driver.map(str::trim).filter(|v| !v.is_empty()) {
        if settings.mode != makingrest_wbcore::Mode::External {
            return Err("--runtime-driver applies only to external mode".into());
        }
        let driver = driver.to_ascii_lowercase();
        let resolved = makingrest_wbcore::runtime_driver::resolve(state_dir, &driver)
            .map_err(|e| format!("{}: {} (fix: {})", e.code, e.message, e.fix))?;
        // Fixed adapters use their adapter name; uploaded packages retain their driver id so
        // the build and prompt can find exactly the files the user selected.
        settings.runtime_driver = Some(if resolved.adapter == "custom" {
            resolved.id
        } else {
            resolved.adapter
        });
    } else if settings.mode == makingrest_wbcore::Mode::External {
        return Err(
            "External runs require --runtime-driver ironshield or an uploaded driver".into(),
        );
    }
    settings.overlay_process = config.workbench.overlay_process.clone();
    settings.bridge = config.workbench.bridge.clone();
    settings.root = workbench_payload_root();
    settings.workbench_dir = Some(run_dir.join("workbench"));
    settings.remote_endpoint = config.remote.endpoint.clone();
    settings.dma_root = config.dma.memprocfs_root.clone();
    if let Some(launch) = &config.dma.launch {
        settings.dma_launch = launch.clone();
    }
    if let Some(transport) = &config.dma.transport {
        settings.dma_transport = transport.clone();
    }
    if let Some(spec) = menu_template.map(str::trim).filter(|spec| !spec.is_empty()) {
        let dest = run_dir.join("workbench").join("menu.json");
        let (template, hash) =
            makingrest_wbcore::menu::snapshot_template(state_dir, spec, &dest)
                .map_err(|e| format!("{}: {} (fix: {})", e.code, e.message, e.fix))?;
        settings.menu_template = Some(template.id);
        settings.menu_template_hash = Some(hash);
    }
    Ok(Some(settings))
}

/// Records the installed game on the paired machine that the run may start in place.
/// Only a DMA run through the paired agent has one; the agent checks the paths itself
/// against its own files when the run connects.
fn set_remote_target(
    workbench: Option<&mut makingrest_wbcore::WorkbenchSettings>,
    exe: Option<&str>,
    dir: Option<&str>,
) -> Result<(), String> {
    let clean = |s: Option<&str>| s.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let (exe, dir) = (clean(exe), clean(dir));
    if exe.is_none() && dir.is_none() {
        return Ok(());
    }
    let Some(wb) = workbench.filter(|wb| wb.uses_paired_agent()) else {
        return Err("--remote-target and --remote-game-dir name the game on the paired machine, so they need a DMA run through the paired agent (--mode dma with [dma] transport = \"agent\" and launch = \"paired\")".into());
    };
    for path in exe.iter().chain(dir.iter()) {
        let bytes = path.as_bytes();
        let drive_path = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/');
        if !drive_path {
            return Err(format!(
                "`{path}` is not a full path on the paired machine. Use one like C:\\Games\\Name\\game.exe"
            ));
        }
    }
    wb.remote_target_exe = exe;
    wb.remote_game_dir = dir;
    Ok(())
}

/// Sets the environment inherited by `shell` children: state/run folders, the install
/// root, and the helper path. No PATH lookup is used for the helper.
fn prepare_workbench_env(
    run_dir: &Path,
    workdir: &Path,
    run_id: &str,
    state_dir: &Path,
    settings: &SupervisorSettings,
) -> Result<(), String> {
    let wb_dir = run_dir.join("workbench");
    fs::create_dir_all(&wb_dir)
        .map_err(|e| format!("could not create {}: {e}", wb_dir.display()))?;
    let workbench = settings.workbench.as_ref();
    let configured_bridge = workbench.and_then(|wb| wb.bridge.as_ref());
    let bridge = match configured_bridge {
        Some(bridge) => Some(
            serde_json::to_string(bridge)
                .map_err(|e| format!("could not encode the bridge settings: {e}"))?,
        ),
        None if workbench.is_some_and(|wb| wb.runtime_driver.as_deref() == Some("ironshield")) => {
            // The empty-source scaffold acquires through the workbench, so the packaged
            // runtime-driver choice must also supply its signed-driver bridge.
            let payload = match workbench.and_then(|wb| wb.root.as_deref()) {
                Some(root) => makingrest_payload::Payload::open(root),
                None => makingrest_payload::Payload::discover(),
            };
            let bridge = payload
                .and_then(|payload| payload.resolve("makingrest-xhunter2-bridge"))
                .map_err(|e| format!("{}: {e} (fix: {})", e.code(), e.fix()))?;
            Some(serde_json::json!({"executable": bridge.path}).to_string())
        }
        None => None,
    };
    let paired = settings
        .workbench
        .as_ref()
        .filter(|wb| wb.uses_paired_agent());
    let remote = [
        (
            REMOTE_TARGET_EXE_ENV,
            paired.and_then(|wb| wb.remote_target_exe.as_ref()),
        ),
        (
            REMOTE_GAME_DIR_ENV,
            paired.and_then(|wb| wb.remote_game_dir.as_ref()),
        ),
        (
            REMOTE_ENDPOINT_ENV,
            paired.and_then(|wb| wb.remote_endpoint.as_ref()),
        ),
    ];
    unsafe {
        // An executor inherits its planner's environment, so absent settings are cleared.
        for (name, value) in remote {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        match bridge {
            Some(bridge) => std::env::set_var(BRIDGE_ENV, bridge),
            None => std::env::remove_var(BRIDGE_ENV),
        }
        std::env::set_var("MAKINGREST_HOME", state_dir);
        std::env::set_var("MAKINGREST_WORKBENCH_DIR", &wb_dir);
        std::env::set_var("MAKINGREST_WORKDIR", workdir);
        std::env::set_var("MAKINGREST_RUN_ID", run_id);
        if let Some(dir) = &settings.game_dir {
            std::env::set_var("MAKINGREST_GAME_DIR", dir);
        }
        if let Some(wb) = &settings.workbench {
            std::env::set_var("MAKINGREST_MODE", wb.mode.as_str());
            match &wb.overlay_provider {
                Some(provider) => std::env::set_var("MAKINGREST_OVERLAY_PROVIDER", provider),
                None => std::env::remove_var("MAKINGREST_OVERLAY_PROVIDER"),
            }
            match &wb.runtime_driver {
                Some(driver) => std::env::set_var(RUNTIME_DRIVER_ENV, driver),
                None => std::env::remove_var(RUNTIME_DRIVER_ENV),
            }
            if let Some(root) = &wb.root {
                std::env::set_var("MAKINGREST_ROOT", root);
            }
        }
    }
    if let Some(root) = workbench_payload_root() {
        unsafe {
            std::env::set_var("MAKINGREST_ROOT", &root);
        }
        if let Some(wb) = workbench_wb_path() {
            unsafe {
                std::env::set_var("MAKINGREST_WB", wb);
            }
        }
    }
    if std::env::var_os("MAKINGREST_WB").is_none()
        && let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        // Development fallback: the helper built beside the CLI in target/debug.
        for candidate in [
            dir.join("makingrest-wb.exe"),
            dir.parent()
                .map(|p| p.join("makingrest-wb.exe"))
                .unwrap_or_default(),
        ] {
            if candidate.is_file() {
                unsafe {
                    std::env::set_var("MAKINGREST_WB", candidate);
                }
                break;
            }
        }
    }
    Ok(())
}

fn stuck_config(run: &RunSection) -> Result<StuckConfig, String> {
    let normal = StuckConfig::default();
    Ok(match run.when_stuck.as_deref() {
        None | Some("normal") => normal,
        Some("early") => StuckConfig {
            repeat_count: 2,
            no_progress_steps: 3,
            criterion_step_cap: 60,
            ..normal
        },
        Some("patient") => StuckConfig {
            repeat_count: 4,
            no_progress_steps: 8,
            criterion_step_cap: 200,
            ..normal
        },
        Some(other) => {
            return Err(format!(
                "[run] when_stuck is `{other}`. Use early, normal, or patient"
            ));
        }
    })
}

fn build_contract(args: &RunArgs) -> Result<GoalContract, String> {
    let max_steps = args.max_steps.unwrap_or(DEFAULT_MAX_STEPS);
    let max_wall = args.max_time.unwrap_or(DEFAULT_MAX_TIME).as_secs();
    let mut contract = match &args.goal_file {
        Some(path) => {
            let text = fs::read_to_string(path)
                .map_err(|e| format!("could not read goal file {}: {e}", path.display()))?;
            GoalContract::from_json(&text, max_steps, max_wall)
                .map_err(|e| format!("{}: {e}", path.display()))?
        }
        None => GoalContract::new(args.goal.clone().unwrap_or_default(), max_steps, max_wall),
    };
    if let Some(goal) = &args.goal
        && args.goal_file.is_some()
    {
        contract.goal = goal.clone();
    }
    for command in &args.verify {
        contract.add_command(command.clone(), 0);
    }
    for description in &args.visual {
        contract.add_visual(description.clone());
    }
    contract.validate().map_err(|e| e.to_string())?;
    Ok(contract)
}

fn contract_has_visual(contract: &GoalContract) -> bool {
    contract
        .criteria
        .iter()
        .any(|c| matches!(c.verifier, makingrest_goal::Verifier::Visual { .. }))
}

/// How the run ended. The report counts the planner's own tool calls, so a run with executors
/// (`has_executors`) says whose they are; `metrics_line` counts everyone's.
fn print_outcome(
    report: &SupervisedReport,
    run_id: &str,
    max_steps: u32,
    has_executors: bool,
) -> ExitCode {
    let took = report.elapsed.as_secs_f64();
    let steps = report.steps;
    let whose = if has_executors { " by the planner" } else { "" };
    let calls = format!("{} tool calls{whose}", report.tool_calls);
    let code = match &report.outcome {
        Outcome::Verified { summary } => {
            println!(
                "verified: every check passed and every requirement was shown after {steps} steps, {calls}, {took:.1}s"
            );
            println!("{summary}");
            return ExitCode::SUCCESS;
        }
        Outcome::Finished { summary } => {
            println!("finished in {steps} steps, {calls}, {took:.1}s");
            println!("{summary}");
            return ExitCode::SUCCESS;
        }
        Outcome::NeedsReview { report } => {
            println!("needs review after {steps} steps, {calls}, {took:.1}s");
            println!("{report}");
            println!("accept it as it is with: makingrest accept --run {run_id}");
            EXIT_NEEDS_REVIEW
        }
        Outcome::StepBudgetExhausted => {
            println!("stopped: step budget of {max_steps} used up after {calls}");
            EXIT_STOPPED
        }
        Outcome::WallClockExhausted => {
            println!("stopped: time budget used up after {steps} steps and {took:.1}s");
            EXIT_STOPPED
        }
        Outcome::ModelStopped { last_text } => {
            println!("stopped: the model stopped calling tools after {steps} steps");
            if !last_text.is_empty() {
                println!("{last_text}");
            }
            EXIT_STOPPED
        }
        Outcome::ProviderDeclined { last_text } => {
            println!("stopped: the provider declined after one targeted recovery at {steps} steps");
            if !last_text.is_empty() {
                println!("{last_text}");
            }
            EXIT_MODEL_FAILED
        }
        Outcome::ContextExhausted { detail, .. } => {
            println!("stopped: {detail}");
            EXIT_STOPPED
        }
        Outcome::ModelFailed { message } => {
            println!("stopped: model error after {steps} steps: {message}");
            EXIT_MODEL_FAILED
        }
        Outcome::Stuck { report } => {
            println!("stuck after {steps} steps");
            println!("{report}");
            EXIT_STUCK
        }
        Outcome::Stopped { reason } => {
            println!("stopped after {steps} steps: {reason}");
            EXIT_USER_STOPPED
        }
    };
    // A run out of steps or time only ends again under the same limit.
    let limit = match &report.outcome {
        Outcome::StepBudgetExhausted => format!(" --max-steps <more than {steps}>"),
        Outcome::WallClockExhausted => {
            format!(" --max-time <more than {}s>", report.elapsed.as_secs())
        }
        _ => String::new(),
    };
    println!("continue it with: makingrest resume --run {run_id}{limit}");
    ExitCode::from(code)
}

/// Why a run cannot go on under the limits it would be resumed with, or None when it can.
/// Both limits count the whole run, so one that is used up would end it again at once. The
/// person names the larger one; it is never raised for them.
fn spent_budget_refusal(
    run: &str,
    used: &usage::RunMetrics,
    contract: &GoalContract,
    max_steps: Option<u32>,
    max_time: Option<Duration>,
) -> Option<String> {
    let steps = max_steps.unwrap_or(contract.max_steps);
    let secs = max_time.map_or(contract.max_wall_secs, |d| d.as_secs());
    let spent = used.spent(steps, secs)?;
    let mut why = Vec::new();
    let mut flags = String::new();
    if spent.steps {
        why.push(format!("{} steps of a limit of {steps}", used.steps));
        flags.push_str(&format!(" --max-steps <more than {}>", used.steps));
    }
    if spent.time {
        let active = used.active_ms / 1000;
        why.push(format!("{active}s of a time limit of {secs}s"));
        flags.push_str(&format!(" --max-time <more than {active}s>"));
    }
    Some(format!(
        "run `{run}` has used {}. The limits count the whole run, so it needs a larger one to go on:{flags}",
        why.join(" and ")
    ))
}

/// The executor of a new run: only the one it is given. `[roles] executor` is a saved choice
/// the app offers, and never splits a run by itself. A resume uses the run's stored one.
fn new_run_executor(args: &RunArgs) -> Option<String> {
    args.executor
        .clone()
        .filter(|spec| !args.no_executor && !spec.trim().is_empty())
}

fn cmd_run(mut args: RunArgs) -> Result<ExitCode, String> {
    let state_dir = state_dir_or_default(args.state_dir.clone())?;
    let (config, config_file) = load_config(args.config.clone(), &state_dir)?;
    export_config(args.config.as_deref())?;
    apply_run_defaults(&mut args, &config.run)?;
    let executor_spec = new_run_executor(&args);
    let planning = executor_spec.is_some();
    let spec = args
        .model
        .clone()
        .or_else(|| config.roles.planner.clone().filter(|_| planning))
        .or_else(|| config.default_model.clone())
        .ok_or_else(|| {
            format!(
                "no model given. Pass --model <provider>:<model> or set default_model in {}",
                config_file.display()
            )
        })?;
    let is_executor = args.executor_of.is_some();
    let overrides = Overrides {
        base_url: args.base_url.clone(),
        api_key_env: args.api_key_env.clone(),
        effort: if is_executor {
            config.roles.executor_effort
        } else {
            config.roles.planner_effort
        },
    };
    let parsed = parse_model_spec(&spec)?;
    let stored_spec = storable_spec(&parsed, &spec)?;
    let mut model = build_model(parsed, &config, &overrides, 0)?;
    let stored_executor = match &executor_spec {
        Some(e) => Some(storable_spec(&parse_model_spec(e)?, e)?),
        None => None,
    };
    let mut executor = match &stored_executor {
        Some(e) => Some(build_executor(e, &config, 0)?),
        None => None,
    };
    // An executor in its own process asks the planner's model its questions.
    let mut planner = match (&args.planner, is_executor) {
        (Some(p), true) => {
            let planner_overrides = Overrides {
                effort: config.roles.planner_effort,
                ..Overrides::default()
            };
            Some(build_model(
                parse_model_spec(p)?,
                &config,
                &planner_overrides,
                0,
            )?)
        }
        _ => None,
    };
    let mut reflector = reflect_model(&config)?;
    let capabilities = model.capabilities();
    if !capabilities.tools {
        return Err(format!(
            "{} is not marked as supporting tool calls, which MakingRest needs. If it does, set tools = true under [models.\"{spec}\"] in {}",
            model.name(),
            config_file.display()
        ));
    }
    let workdir = std::path::absolute(&args.workdir)
        .map_err(|e| format!("bad working directory {}: {e}", args.workdir.display()))?;
    if !workdir.is_dir() {
        return Err(format!(
            "working directory {} does not exist",
            workdir.display()
        ));
    }
    // Checks the files can be read and that the model takes images, before anything starts.
    for path in &args.images {
        load_image(path)?;
    }
    if !args.images.is_empty() && !capabilities.images {
        return Err(format!(
            "{} is not marked as accepting images. If it does, set images = true under [models.\"{spec}\"] in {}",
            model.name(),
            config_file.display()
        ));
    }
    let contract = build_contract(&args)?;
    let judge_spec = desktop_cmd::judge_spec(
        args.desktop.judge_model.as_deref(),
        &stored_spec,
        capabilities.images,
    );
    let (mut tasks, mut memory) = open_stores(&state_dir, &config)?;
    let (project, project_id) = resolve_project(&mut memory, args.project.as_deref(), &workdir)?;
    let run_id = match &args.run_id {
        Some(id) if !valid_run_id(id) => return Err(format!("bad run id {id}")),
        Some(id) if tasks.run(id).map_err(|e| e.to_string())?.is_some() => {
            return Err(format!("run {id} already exists"));
        }
        Some(id) => id.clone(),
        None => paths::new_run_id(),
    };
    let run_dir = paths::run_dir(&state_dir, &run_id);
    note_run_dir(&run_dir);
    let goal_images = store_goal_images(&run_dir, &args.images)?;
    let images = goal_images
        .iter()
        .map(|g| load_image(&g.path))
        .collect::<Result<Vec<_>, _>>()?;
    let mut contract = contract;
    add_goal_image_checks(&mut contract, &goal_images);
    if !goal_images.is_empty() {
        see_the_screen_for_goal_images(&mut args.desktop);
    }
    let desktop_settings = args.desktop.settings(&contract)?;
    let game = resolve_game_arg(&memory, args.game.as_deref())?;
    let mut workbench = workbench_settings(
        &config,
        args.mode.as_deref(),
        args.no_workbench,
        &run_dir,
        &state_dir,
        args.menu_template.as_deref(),
        args.overlay_provider.as_deref(),
        args.runtime_driver.as_deref(),
    )?;
    set_remote_target(
        workbench.as_mut(),
        args.remote_target.as_deref(),
        args.remote_game_dir.as_deref(),
    )?;
    if let Some(wb) = workbench.as_mut() {
        let profile = match args
            .workbench_profile
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            Some(text) => re_tools::parse_profile_flag(text)?,
            None => {
                let inputs = re_tools::profile_inputs(
                    &memory,
                    wb.mode,
                    game.as_deref(),
                    wb.menu_template.is_some(),
                    !goal_images.is_empty() || contract_has_visual(&contract),
                    desktop_settings
                        .as_ref()
                        .is_some_and(|d| d.scope.allow_control),
                );
                makingrest_wbcore::resolve(&inputs)
            }
        };
        wb.profile = Some(profile);
    }
    let settings = SupervisorSettings {
        project,
        project_id: Some(project_id),
        memory: memory_capture(&config.memory)?,
        compact_at_tokens: compact_threshold(args.compact_at, &config, capabilities.context_window),
        disk: makingrest_core::supervisor::DiskBudget::from_gb(
            config.run.disk_warn_gb,
            config.run.disk_stop_gb,
        ),
        verify_timeout_secs: args.verify_timeout.as_secs().max(1),
        git_checkpoints: args.git_checkpoints,
        model_spec: Some(stored_spec),
        shell_timeout_secs: args.shell_timeout.as_secs().max(1),
        desktop: desktop_settings.clone(),
        judge_spec: judge_spec.clone(),
        context_window: known_window(capabilities.context_window),
        research: !args.no_research && config.run.research.unwrap_or(true),
        executor_spec: stored_executor,
        executor_max_steps: executor_steps(config.roles.executor_max_steps),
        executor_of: args
            .executor_of
            .clone()
            .map(|run| makingrest_core::supervisor::ExecutorOf {
                run,
                number: args.executor_number.unwrap_or(1),
                planner: args.planner.clone(),
                areas: Some(makingrest_core::supervisor::ExecutorAreas {
                    owns: args.owns.clone(),
                    keep_out: args.keep_out.clone(),
                }),
            }),
        stuck: stuck_config(&config.run)?,
        run_dir: Some(run_dir.clone()),
        workbench,
        game_id: game,
        game_dir: resolve_game_dir(args.game_dir.as_deref())?,
        binary_db: Some(state_dir.join("binary.db")),
    };
    prepare_workbench_env(&run_dir, &workdir, &run_id, &state_dir, &settings)?;
    // The persistent shell must inherit the prepared helper and run environment.
    makingrest_tools::warm_shell();
    let run_profile = settings.workbench.as_ref().and_then(|w| w.profile.as_ref());
    let toolbox = re_tools::build_toolbox(
        toolbox(
            &config,
            settings.research,
            settings.git_checkpoints || in_git_repo(&workdir),
            settings.executor_of.is_some(),
        ),
        &config,
        &state_dir,
        run_profile,
        settings.workbench.is_some(),
        memory.path(),
        &run_dir,
        &run_id,
    );
    let mut judge = match &judge_spec {
        Some(spec) if contract_has_visual(&contract) => {
            Some(desktop_cmd::build_judge(spec, &config, &overrides)?)
        }
        _ => None,
    };
    if let Some(keep) = config.run.keep_runs.filter(|&n| n > 0) {
        let store = TaskStore::open(&state_dir.join(GOALS_DB)).ok();
        // A run that can still be resumed is kept, however old.
        let removed = paths::prune_runs(&state_dir, keep as usize, |id| {
            store
                .as_ref()
                .and_then(|s| s.run(id).ok().flatten())
                .is_some_and(|r| !r.status.is_done())
        });
        if !removed.is_empty() {
            eprintln!(
                "removed {} old run folders (keep_runs = {keep})",
                removed.len()
            );
        }
    }
    let log_path = paths::events_path(&state_dir, &run_id);
    let log = JsonlEventLog::create(&log_path).map_err(|e| e.to_string())?;
    eprintln!("run {run_id}");
    eprintln!("log {}", log_path.display());
    eprintln!("model {} ({})", model.name(), capabilities.summary());
    if let Some(e) = &executor {
        eprintln!(
            "executor {} ({}), the model above plans and hands the work to it",
            e.name(),
            e.capabilities().summary()
        );
    }
    eprintln!(
        "checks {}, compaction at {} tokens, memory project {} ({})",
        contract.criteria.len(),
        settings.compact_at_tokens,
        settings.project,
        settings.project_id.as_deref().unwrap_or("no id")
    );
    let mut desktop = match &desktop_settings {
        Some(d) => Some(desktop_cmd::open_desktop(
            d,
            settings.workbench.as_ref(),
            &paths::run_dir(&state_dir, &run_id),
            &workdir,
            capabilities.images,
        )?),
        None => None,
    };
    if let Some(run) = &desktop {
        desktop_cmd::announce(run, &run_id);
    }
    if let Some(j) = &judge {
        eprintln!("visual checks judged by {}", j.name());
    }

    let stop = run_stop(desktop.as_ref(), &run_dir)?;
    let launcher = launch::ProcessLauncher {
        state_dir: state_dir.clone(),
        config: Some(config_file.clone()).filter(|p| p.is_file()),
        models: config.clone(),
    };
    let mut ctx = ToolContext::new(workdir);
    ctx.game_dir = settings.game_dir.clone();
    ctx.run_dir = Some(run_dir.clone());
    ctx.state_dir = Some(state_dir.clone());
    ctx.shell_timeout = args.shell_timeout;
    ctx.cancel = Some(cancel_on(&stop));
    keep_to_areas(&mut ctx, &settings);
    if let Some(profile) = run_profile {
        ctx.workbench = re_tools::workbench_tool_context(
            &state_dir,
            &run_dir,
            &settings,
            profile,
            memory.path(),
        );
    }
    let mut echo = EchoLog {
        inner: log,
        quiet: args.quiet,
    };
    let max_steps = contract.max_steps;
    let services = Services {
        model: model.as_mut(),
        tools: &toolbox,
        ctx: &ctx,
        log: &mut echo,
        tasks: &mut tasks,
        memory: &mut memory,
        desktop: desktop.as_mut().map(|d| &mut d.session),
        judge: judge
            .as_mut()
            .map(|j| -> &mut dyn makingrest_perception::VisualJudge { j.as_mut() }),
        reflector: reflector
            .as_mut()
            .map(|m| -> &mut dyn ModelProvider { m.as_mut() }),
        stop: Some(stop),
        executor: executor
            .as_mut()
            .map(|m| -> &mut dyn ModelProvider { m.as_mut() }),
        planner: planner
            .as_mut()
            .map(|m| -> &mut dyn ModelProvider { m.as_mut() }),
        launcher: Some(&launcher),
    };
    let report =
        start_run(services, &run_id, contract, &images, settings).map_err(|e| e.to_string())?;
    print_debrief(&state_dir, &run_id);
    let code = print_outcome(&report, &run_id, max_steps, echo.has_executors());
    print_tokens(&state_dir, &run_id);
    Ok(code)
}

/// The run's stop switch: the desktop's when the run has one, so the hotkey works too, or
/// else the stop file alone. Every run gets one, so `makingrest stop` and the app's Stop
/// button work for runs that never touch the desktop.
fn run_stop(
    desktop: Option<&desktop_cmd::DesktopRun>,
    run_dir: &Path,
) -> Result<StopSignal, String> {
    match desktop {
        Some(d) => Ok(d.stop.clone()),
        None => desktop_cmd::stop_signal(run_dir),
    }
}

/// Lets a running shell command end early when the run is asked to stop.
fn cancel_on(stop: &StopSignal) -> Cancel {
    let stop = stop.clone();
    Cancel::new(move || stop.is_stopped())
}

/// The context window as a number, when the model has one worth showing.
fn known_window(window: u32) -> Option<usize> {
    (window > 0).then_some(window as usize)
}

/// Looks up the search keys each time it is called: the environment first, then `store`.
/// The app or `makingrest keys` may save one from another process while a run works, so
/// the store is read again every time.
fn research_keys(
    config: &Config,
    store: Box<dyn keys::KeyStore>,
    env: fn(&str) -> Option<String>,
) -> impl Fn() -> ResearchKeys + Send + Sync + use<> {
    let config = config.clone();
    move || {
        let lookup = keys::lookup(&config, store.as_ref(), &env);
        ResearchKeys {
            brave: lookup("BRAVE_API_KEY"),
            tavily: lookup("TAVILY_API_KEY"),
        }
    }
}

/// The tools for a run: the standard set, plus research and git when they are on. Keys
/// come from the environment or the saved keys, and any may be missing. Git is only
/// offered where it can work (`in_git`): a folder in a git repository, or one that git
/// checkpoints make into one. An executor working side by side (`side_by_side`) works in
/// a copy of the project that is merged back as a diff, so it gets no commits, branch
/// changes, or pushes.
fn toolbox(config: &Config, research: bool, in_git: bool, side_by_side: bool) -> Toolbox {
    let mut toolbox = Toolbox::standard();
    let store = keys::system_store();
    let lookup = keys::lookup(config, store.as_ref(), &env_var);
    if research {
        toolbox = toolbox.with_research_from(
            research_keys(config, keys::system_store(), env_var),
            Endpoints::default(),
        );
    }
    if in_git && config.run.git != Some(false) {
        // An executor working side by side does one piece of the work in its own copy; its
        // planner reads GitHub for the team, so it is not given `github`.
        let token = if side_by_side {
            None
        } else {
            lookup(keys::GITHUB_SERVICE.1)
                .or_else(|| env_var("GH_TOKEN").filter(|t| !t.trim().is_empty()))
                .or_else(makingrest_tools::github::gh_cli_token)
        };
        toolbox = toolbox.with_git(!side_by_side, token, config.run.github_writes == Some(true));
    }
    toolbox
}

/// 12345 as `12.3k`, 1234567 as `1.23M`.
fn count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}k", n as f64 / 1_000.0),
        _ => format!("{:.2}M", n as f64 / 1_000_000.0),
    }
}

/// One line about tokens: what was spent, and how full the conversation is.
fn token_line(stats: &usage::TokenStats) -> String {
    let t = &stats.totals;
    let mut line = format!("tokens: {} in", count(t.input));
    if t.cached > 0 {
        line.push_str(&format!(" ({} cached)", count(t.cached)));
    }
    line.push_str(&format!(", {} out", count(t.output)));
    if let Some(cost) = t.cost_text() {
        line.push_str(&format!(", {cost}"));
    }
    if stats.context_tokens > 0 {
        line.push_str(&format!("; context {}", count(stats.context_tokens)));
        if let Some(limit) = stats.context_limit.filter(|l| *l > 0) {
            line.push_str(&format!(
                " of {} ({}%)",
                count(limit),
                stats.context_tokens * 100 / limit
            ));
        }
        if let Some(at) = stats.compact_at.filter(|a| *a > 0) {
            line.push_str(&format!(", compacts at {}", count(at)));
        }
    }
    line
}

/// One line about what the whole run did: calls, conversation resets, handoffs, and the
/// time it worked.
fn metrics_line(m: &usage::RunMetrics) -> String {
    let part = |delegated: u64| match delegated {
        0 => String::new(),
        n => format!(" ({n} by executors)"),
    };
    let mut line = format!(
        "calls: {} model{}, {} tool{}; {} compaction{}",
        m.model_calls,
        part(m.delegated_model_calls),
        m.tool_calls,
        part(m.delegated_tool_calls),
        m.compactions,
        if m.compactions == 1 { "" } else { "s" },
    );
    if m.delegated_runs > 0 {
        line.push_str(&format!(", {} executor runs", m.delegated_runs));
    }
    if m.sessions > 1 {
        line.push_str(&format!(", {} sessions", m.sessions));
    }
    let secs = m.active_ms / 1000;
    line.push_str(&match (secs / 3600, secs / 60 % 60, secs % 60) {
        (0, 0, s) => format!("; active {s}s"),
        (0, min, s) => format!("; active {min}m {s}s"),
        (h, min, _) => format!("; active {h}h {min}m"),
    });
    line
}

fn print_tokens(state_dir: &Path, run_id: &str) {
    let events = read_events(&paths::events_path(state_dir, run_id)).unwrap_or_default();
    println!("{}", metrics_line(&usage::metrics_from_events(&events)));
    let mut stats = usage::stats_from_events(&events);
    let roles = usage::role_totals(&events);
    if roles.len() > 1 {
        // The headline counts every model. The context stays the planner's.
        stats.totals = usage::TokenTotals::default();
        for role in &roles {
            stats.totals.merge(&role.totals);
        }
    }
    if stats.totals.requests > 0 {
        println!("{}", token_line(&stats));
    }
    if roles.len() > 1 {
        for role in roles {
            let t = role.totals;
            let cost = t.cost_text().map(|c| format!(", {c}")).unwrap_or_default();
            println!(
                "  {} {}: {} in ({} cached), {} out, {} replies{cost}",
                role.role,
                role.model,
                count(t.input),
                count(t.cached),
                count(t.output),
                t.requests
            );
        }
    }
}

fn cmd_say(args: SayArgs) -> Result<ExitCode, String> {
    if !valid_run_id(&args.run) {
        return Err(format!("`{}` is not a run id", args.run));
    }
    let state_dir = state_dir_or_default(args.state_dir.clone())?;
    let run_dir = paths::run_dir(&state_dir, &args.run);
    if !paths::events_path(&state_dir, &args.run).exists() {
        return Err(format!(
            "no run `{}` under {}",
            args.run,
            state_dir.display()
        ));
    }
    // Said before the message is queued, so saying it again with a limit does not leave the
    // run two copies of it.
    let goals = state_dir.join(GOALS_DB);
    if !args.no_resume && !inbox::is_live(&run_dir) && goals.is_file() {
        let record = TaskStore::open(&goals)
            .and_then(|tasks| tasks.run(&args.run))
            .map_err(|e| e.to_string())?;
        if let Some(record) = record {
            let events = read_events(&paths::events_path(&state_dir, &args.run))
                .map_err(|e| e.to_string())?;
            if let Some(refusal) = spent_budget_refusal(
                &args.run,
                &usage::metrics_from_events(&events),
                &record.contract,
                args.max_steps,
                args.max_time,
            ) {
                return Err(format!("{refusal}. The message was not sent"));
            }
        }
    }
    inbox::push(&run_dir, &args.message.join(" "))?;
    if inbox::is_live(&run_dir) {
        println!(
            "queued. Run {} is going and reads it at its next step",
            args.run
        );
        return Ok(ExitCode::SUCCESS);
    }
    if args.no_resume {
        println!(
            "queued. Run {} is not going. Continue it with: makingrest resume --run {}",
            args.run, args.run
        );
        return Ok(ExitCode::SUCCESS);
    }
    println!(
        "run {} is not going, so this message continues it",
        args.run
    );
    cmd_resume(ResumeArgs {
        run: args.run,
        model: args.model,
        executor: None,
        base_url: None,
        api_key_env: None,
        config: None,
        max_steps: args.max_steps,
        max_time: args.max_time,
        compact_at: None,
        allow_control: false,
        no_allow_control: false,
        judge_model: None,
        research: false,
        no_research: false,
        mode: None,
        menu_template: None,
        game: None,
        game_dir: None,
        workdir: None,
        no_workbench: false,
        workbench: false,
        state_dir: args.state_dir,
        quiet: args.quiet,
    })
}

fn cmd_status(run_id: &str, state_dir: Option<PathBuf>) -> Result<ExitCode, String> {
    if !valid_run_id(run_id) {
        return Err(format!("`{run_id}` is not a run id"));
    }
    let state_dir = state_dir_or_default(state_dir)?;
    let log_path = paths::events_path(&state_dir, run_id);
    if !log_path.exists() {
        return Err(format!("no run `{run_id}` under {}", state_dir.display()));
    }
    let events = read_events(&log_path).map_err(|e| e.to_string())?;
    let run_dir = paths::run_dir(&state_dir, run_id);
    let goal = events
        .iter()
        .find(|e| e.kind == EventKind::RunStarted)
        .and_then(|e| e.data["goal"].as_str())
        .unwrap_or("?");
    let end = usage::last_end(&events).map(usage::end_label);
    let live = inbox::is_live(&run_dir);
    let steps = events
        .iter()
        .filter(|e| e.kind == EventKind::ModelMessage)
        .count();
    println!("run {run_id}");
    println!("goal {}", describe::shorten(goal, 120));
    let state = match (live, end.as_deref()) {
        (true, _) => "running",
        (false, Some(end)) => end,
        (false, None) => "not running, not ended (interrupted)",
    };
    println!("state {state}, {steps} model steps");
    print_tokens(&state_dir, run_id);
    let waiting = inbox::pending(&run_dir).len();
    if waiting > 0 {
        println!("{waiting} message(s) waiting to be read");
    }
    if let Ok(tasks) = TaskStore::open(&state_dir.join(GOALS_DB)) {
        for item in tasks.requirements(run_id).map_err(|e| e.to_string())? {
            println!("requirement {}", requirement_line(&item));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn requirement_line(item: &makingrest_goal::LedgerItem) -> String {
    let mut line = format!(
        "{} [{}, needs {}]",
        describe::shorten(&item.requirement.text, 100),
        item.status.as_str(),
        item.requirement.proof.describe()
    );
    if let Some(note) = &item.note {
        line.push_str(&format!(": {}", describe::shorten(note, 160)));
    }
    line
}

/// `accept`: the person takes a run as it is.
fn cmd_accept(run_id: &str, state_dir: Option<PathBuf>) -> Result<ExitCode, String> {
    if !valid_run_id(run_id) {
        return Err(format!("`{run_id}` is not a run id"));
    }
    let state_dir = state_dir_or_default(state_dir)?;
    let log_path = paths::events_path(&state_dir, run_id);
    if !log_path.exists() {
        return Err(format!("no run `{run_id}` under {}", state_dir.display()));
    }
    let run_dir = paths::run_dir(&state_dir, run_id);
    // Opening the log repairs its end, which must not happen under a run writing to it.
    if inbox::is_live(&run_dir) {
        return Err(format!(
            "run `{run_id}` is running right now. Stop it with `makingrest stop --run {run_id}` first"
        ));
    }
    let mut tasks = TaskStore::open(&state_dir.join(GOALS_DB)).map_err(|e| e.to_string())?;
    let mut log = JsonlEventLog::open(&log_path).map_err(|e| e.to_string())?;
    let accepted = makingrest_core::accept_run(&mut tasks, &mut log, run_id, &run_dir)
        .map_err(|e| e.to_string())?;
    println!("run {run_id} is finished, on your word");
    for item in accepted {
        println!("accepted without proof: {}", item.requirement.text);
    }
    Ok(ExitCode::SUCCESS)
}

/// Prints what the run learned, when it wrote anything down. Kept short: the full text is
/// in the log and in `makingrest debrief`.
fn print_debrief(state_dir: &Path, run_id: &str) {
    let Ok(events) = read_events(&paths::events_path(state_dir, run_id)) else {
        return;
    };
    let Some(event) = events
        .iter()
        .rev()
        .find(|e| e.kind == EventKind::Memory && e.data["action"] == "debrief")
    else {
        return;
    };
    let insights = event.data["insights"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let proposals = event.data["proposals"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if insights.is_empty() && proposals.is_empty() {
        return;
    }
    println!("\nthis run learned {} thing(s)", insights.len());
    for proposal in proposals.iter().take(3) {
        println!(
            "  suggested for review: {}",
            proposal["title"].as_str().unwrap_or("?")
        );
    }
    if !proposals.is_empty() {
        println!("see them with: makingrest debrief --run {run_id}");
    }
}

/// `set-executor`: changes the executor of a planner's run, now or for its resume.
fn cmd_set_executor(
    run: &str,
    model: &str,
    config: Option<PathBuf>,
    state_dir: Option<PathBuf>,
) -> Result<ExitCode, String> {
    if !valid_run_id(run) {
        return Err(format!("`{run}` is not a run id"));
    }
    let state_dir = state_dir_or_default(state_dir)?;
    let (config, _) = load_config(config, &state_dir)?;
    let tasks = TaskStore::open(&state_dir.join(GOALS_DB)).map_err(|e| e.to_string())?;
    let record = tasks
        .run(run)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("no run `{run}` under {}", state_dir.display()))?;
    let mut settings: SupervisorSettings = serde_json::from_value(record.settings.clone())
        .map_err(|e| format!("the stored settings for this run are not readable: {e}"))?;
    if let Some(of) = &settings.executor_of {
        return Err(format!(
            "`{run}` is an executor of run {}. Change the executor on that run",
            of.run
        ));
    }
    if settings.executor_spec.is_none() {
        return Err(format!(
            "run `{run}` does all its work with one model and hands nothing to an executor"
        ));
    }
    let spec = storable_spec(&parse_model_spec(model)?, model)?;
    // Built once here, so a model without a key or tool calls is refused now rather
    // than in the middle of the run.
    let built = build_executor(&spec, &config, 0)?;
    let run_dir = paths::run_dir(&state_dir, run);
    // Stored at once, live or not, so the run view shows the choice from now on and a
    // resume uses it, even when the planner stops before it takes the request.
    settings.executor_spec = Some(spec.clone());
    let stored = serde_json::to_value(&settings).map_err(|e| e.to_string())?;
    tasks
        .save_settings(run, &stored)
        .map_err(|e| e.to_string())?;
    if inbox::is_live(&run_dir) {
        inbox::request_executor_model(&run_dir, &spec)?;
        println!(
            "run {run} hands its work to {} from its next handoff. An executor already working keeps its model",
            built.name()
        );
        return Ok(ExitCode::SUCCESS);
    }
    inbox::clear_executor_model(&run_dir);
    println!(
        "run {run} is not going. It hands its work to {} when it is resumed",
        built.name()
    );
    Ok(ExitCode::SUCCESS)
}

/// `set-planner`: changes the model of a run's own conversation, now or for its resume.
fn cmd_set_planner(
    run: &str,
    model: &str,
    config: Option<PathBuf>,
    state_dir: Option<PathBuf>,
) -> Result<ExitCode, String> {
    if !valid_run_id(run) {
        return Err(format!("`{run}` is not a run id"));
    }
    let state_dir = state_dir_or_default(state_dir)?;
    let (config, _) = load_config(config, &state_dir)?;
    let tasks = TaskStore::open(&state_dir.join(GOALS_DB)).map_err(|e| e.to_string())?;
    let record = tasks
        .run(run)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("no run `{run}` under {}", state_dir.display()))?;
    let mut settings: SupervisorSettings = serde_json::from_value(record.settings.clone())
        .map_err(|e| format!("the stored settings for this run are not readable: {e}"))?;
    if let Some(of) = &settings.executor_of {
        return Err(format!(
            "`{run}` is an executor of run {}. Change the executor on that run",
            of.run
        ));
    }
    let role = if settings.executor_spec.is_some() {
        "plans"
    } else {
        "works"
    };
    let spec = storable_spec(&parse_model_spec(model)?, model)?;
    // Built once here, so a model without a key or tool calls is refused now rather
    // than in the middle of the run.
    let built = build_planner(&spec, &config)?;
    let run_dir = paths::run_dir(&state_dir, run);
    // Stored at once, live or not, so the run view shows the choice and a resume uses it.
    settings.model_spec = Some(spec.clone());
    settings.context_window = built.context_window;
    settings.compact_at_tokens = built.compact_at_tokens;
    let stored = serde_json::to_value(&settings).map_err(|e| e.to_string())?;
    tasks
        .save_settings(run, &stored)
        .map_err(|e| e.to_string())?;
    if inbox::is_live(&run_dir) {
        inbox::request_planner_model(&run_dir, &spec)?;
        println!(
            "run {run} {role} on {} from its next step",
            built.model.name()
        );
        return Ok(ExitCode::SUCCESS);
    }
    inbox::clear_planner_model(&run_dir);
    println!(
        "run {run} is not going. It {role} on {} when it is resumed",
        built.model.name()
    );
    Ok(ExitCode::SUCCESS)
}

/// The folder a resumed run moves to. It is kept with the run, so it has to be named in
/// full: a relative one would depend on where the resume was typed.
fn checked_workdir(dir: &Path) -> Result<(), String> {
    if !dir.is_absolute() {
        return Err(format!(
            "working directory {} has to be a full path",
            dir.display()
        ));
    }
    if !dir.is_dir() {
        return Err(format!(
            "working directory {} does not exist",
            dir.display()
        ));
    }
    Ok(())
}

/// How often a run has been resumed, by its log.
fn resumes(log_path: &Path) -> Result<usize, String> {
    let events = read_events(log_path).map_err(|e| e.to_string())?;
    Ok(events
        .iter()
        .filter(|e| e.kind == EventKind::RunResumed)
        .count())
}

/// Continues a run. A new working folder is stored first, so everything the resume sets up
/// comes from the updated record. If the run does not go on, it gets back the one it had.
fn cmd_resume(mut args: ResumeArgs) -> Result<ExitCode, String> {
    let Some(workdir) = args.workdir.take() else {
        return resume_stored(args);
    };
    checked_workdir(&workdir)?;
    let run = args.run.clone();
    if !valid_run_id(&run) {
        return Err(format!("`{run}` is not a run id"));
    }
    let state_dir = state_dir_or_default(args.state_dir.clone())?;
    let log_path = paths::events_path(&state_dir, &run);
    let goals = state_dir.join(GOALS_DB);
    // Refused by the resume itself, which says why. Nothing is stored for it.
    if !log_path.exists() || !goals.is_file() || inbox::is_live(&paths::run_dir(&state_dir, &run)) {
        return resume_stored(args);
    }
    let resumed_before = resumes(&log_path)?;
    let tasks = TaskStore::open(&goals).map_err(|e| e.to_string())?;
    let Some(record) = tasks.run(&run).map_err(|e| e.to_string())? else {
        return resume_stored(args);
    };
    tasks
        .save_workdir(&run, &workdir)
        .map_err(|e| e.to_string())?;
    drop(tasks);
    resume_stored(args).map_err(|e| {
        // Once the run has gone on, it has worked in the new folder and stays there.
        if resumes(&log_path).is_ok_and(|now| now > resumed_before) {
            return e;
        }
        let undone =
            TaskStore::open(&goals).and_then(|tasks| tasks.save_workdir(&run, &record.workdir));
        match undone {
            Ok(()) => e,
            Err(undo) => {
                format!("{e}\nThe run's working directory could not be put back: {undo}")
            }
        }
    })
}

/// Holds an executor's file tools to the areas saved with its run, the same when it starts
/// and when it is resumed. Other runs have none and are not limited.
fn keep_to_areas(ctx: &mut ToolContext, settings: &SupervisorSettings) {
    if let Some(areas) = settings
        .executor_of
        .as_ref()
        .and_then(|of| of.areas.as_ref())
    {
        ctx.only_in = areas.owns.clone();
        ctx.keep_out = areas.keep_out.clone();
    }
}

fn resume_stored(args: ResumeArgs) -> Result<ExitCode, String> {
    if !valid_run_id(&args.run) {
        return Err(format!("`{}` is not a run id", args.run));
    }
    let state_dir = state_dir_or_default(args.state_dir.clone())?;
    let (config, config_file) = load_config(args.config.clone(), &state_dir)?;
    export_config(args.config.as_deref())?;
    let log_path = paths::events_path(&state_dir, &args.run);
    if !log_path.exists() {
        return Err(format!(
            "no run `{}` under {}",
            args.run,
            state_dir.display()
        ));
    }
    let (mut tasks, mut memory) = open_stores(&state_dir, &config)?;
    let record = tasks
        .run(&args.run)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            format!(
                "run `{}` is not in the task store, so it cannot be resumed. Runs started before Phase 2 are not recorded there.",
                args.run
            )
        })?;
    let mut settings: SupervisorSettings = serde_json::from_value(record.settings.clone())
        .map_err(|e| format!("the stored settings for this run are not readable: {e}"))?;
    settings.executor_max_steps = executor_steps(settings.executor_max_steps);
    // Going on without them would let it change the files of the others.
    if let Some(of) = settings
        .executor_of
        .as_ref()
        .filter(|of| of.areas.is_none())
    {
        return Err(format!(
            "run `{}` is an executor saved by an older version, without the files it may change, so it cannot be resumed safely. Resume its planner instead, which can hand the work out again: makingrest resume --run {}",
            args.run, of.run
        ));
    }
    let run_dir = paths::run_dir(&state_dir, &args.run);
    // Checked before the stop file is cleared, so a resume cannot undo a stop that a
    // running process has not seen yet.
    if inbox::is_live(&run_dir) {
        return Err(format!(
            "run `{}` is running right now. Send it a message with `makingrest say` instead.",
            args.run
        ));
    }
    let events = read_events(&log_path).map_err(|e| e.to_string())?;
    if let Some(refusal) = spent_budget_refusal(
        &args.run,
        &usage::metrics_from_events(&events),
        &record.contract,
        args.max_steps,
        args.max_time,
    ) {
        return Err(refusal);
    }
    settings.run_dir = Some(run_dir.clone());
    settings.binary_db = Some(state_dir.join("binary.db"));
    if args.game_dir.is_some() {
        settings.game_dir = resolve_game_dir(args.game_dir.as_deref())?;
    } else {
        settings.game_dir = resolve_game_dir(settings.game_dir.as_deref())?;
    }
    let profile_changed =
        args.mode.is_some() || args.menu_template.is_some() || args.game.is_some();
    if let Some(spec) = args.game.as_deref() {
        let resolved = resolve_game_arg(&memory, Some(spec))?;
        if resolved.is_some() {
            settings.game_id = resolved;
        }
    }
    if let Some(mode) = args.mode.as_deref() {
        let parsed: makingrest_wbcore::Mode = mode.parse().map_err(|e: String| e)?;
        settings
            .workbench
            .get_or_insert_with(makingrest_wbcore::WorkbenchSettings::default)
            .mode = parsed;
    }
    if args.no_workbench {
        settings.workbench = None;
    } else if args.workbench && settings.workbench.is_none() {
        settings.workbench = Some(makingrest_wbcore::WorkbenchSettings::default());
    }
    let typed =
        |e: makingrest_wbcore::TypedFailure| format!("{}: {} (fix: {})", e.code, e.message, e.fix);
    let mut menu_repinned = false;
    if let (Some(spec), Some(wb)) = (
        args.menu_template
            .as_deref()
            .map(str::trim)
            .filter(|spec| !spec.is_empty()),
        settings.workbench.as_mut(),
    ) {
        let dest = run_dir.join("workbench").join("menu.json");
        let (template, hash) =
            makingrest_wbcore::menu::snapshot_template(&state_dir, spec, &dest).map_err(typed)?;
        wb.menu_template = Some(template.id);
        wb.menu_template_hash = Some(hash);
        menu_repinned = true;
    } else if let Some(wb) = &settings.workbench
        && wb.menu_template.is_some()
    {
        // The pinned snapshot is authoritative: editing or deleting the saved template
        // later does not change a run that already started.
        let dest = run_dir.join("workbench").join("menu.json");
        makingrest_wbcore::menu::verify_snapshot(&dest, wb.menu_template_hash.as_deref())
            .map_err(typed)?;
    }
    if let Some(wb) = settings.workbench.as_ref() {
        let needs_profile = profile_changed || wb.profile.is_none();
        if needs_profile {
            let inputs = re_tools::profile_inputs(
                &memory,
                wb.mode,
                settings.game_id.as_deref(),
                wb.menu_template.is_some(),
                contract_has_visual(&record.contract),
                settings
                    .desktop
                    .as_ref()
                    .is_some_and(|d| d.scope.allow_control),
            );
            let profile = makingrest_wbcore::resolve(&inputs);
            if let Some(wb) = settings.workbench.as_mut() {
                wb.profile = Some(profile);
            }
        }
    }
    if menu_repinned {
        // The run's `menu.json` is already the new template, so the stored name and hash
        // have to follow it, or the next resume would refuse the snapshot as changed.
        let mut stored = record.settings.clone();
        stored["workbench"] =
            serde_json::to_value(&settings.workbench).map_err(|e| e.to_string())?;
        tasks
            .save_settings(&args.run, &stored)
            .map_err(|e| e.to_string())?;
    }
    prepare_workbench_env(&run_dir, &record.workdir, &args.run, &state_dir, &settings)?;
    // Resume also prepares the environment before the persistent shell starts.
    makingrest_tools::warm_shell();
    note_run_dir(&run_dir);
    let spec = args
        .model
        .clone()
        .or_else(|| settings.model_spec.clone())
        .ok_or_else(|| {
            "this run has no stored model. Pass --model <provider>:<model>".to_string()
        })?;
    let parsed = parse_model_spec(&spec)?;
    // A fake script does not look at the conversation, so it has to skip the replies the
    // run already used.
    let skip = match parsed {
        ModelSpec::FakeDemo | ModelSpec::FakeScript(_) => {
            replay(&events, &Message::system("")).model_replies as usize
        }
        ModelSpec::Provider(_) => 0,
    };
    if let Some(e) = &args.executor {
        settings.executor_spec = Some(storable_spec(&parse_model_spec(e)?, e)?);
    }
    let overrides = Overrides {
        base_url: args.base_url.clone(),
        api_key_env: args.api_key_env.clone(),
        effort: config.roles.planner_effort,
    };
    let mut model = build_model(parsed, &config, &overrides, skip)?;
    let mut executor = match &settings.executor_spec {
        Some(e) => {
            let skip = match parse_model_spec(e)? {
                ModelSpec::FakeDemo | ModelSpec::FakeScript(_) => executor_replies(&events),
                ModelSpec::Provider(_) => 0,
            };
            Some(build_executor(e, &config, skip)?)
        }
        None => None,
    };
    let mut reflector = reflect_model(&config)?;
    let capabilities = model.capabilities();
    if !capabilities.tools {
        return Err(format!(
            "{} is not marked as supporting tool calls, which MakingRest needs. If it does, set tools = true under [models.\"{spec}\"] in {}",
            model.name(),
            config_file.display()
        ));
    }
    if !record.workdir.is_dir() {
        return Err(format!(
            "the run's working directory {} is gone",
            record.workdir.display()
        ));
    }
    settings.compact_at_tokens =
        compact_threshold(args.compact_at, &config, capabilities.context_window);
    settings.context_window = known_window(capabilities.context_window);
    // The flag wins, then the current [run] research setting.
    settings.research = if args.research {
        true
    } else if args.no_research {
        false
    } else {
        config.run.research.unwrap_or(true)
    };
    if let Some(d) = settings.desktop.as_mut() {
        // The run keeps the control it had unless a flag says otherwise.
        d.scope.allow_control = resumed_control(
            d.scope.allow_control,
            args.allow_control,
            args.no_allow_control,
        );
    } else if args.allow_control {
        return Err(
            "this run was started without a desktop scope, so there is nothing to control".into(),
        );
    }
    if let Some(flag) = &args.judge_model {
        settings.judge_spec = desktop_cmd::judge_spec(Some(flag), &spec, capabilities.images);
    }
    settings.model_spec = Some(spec);
    let mut judge = match &settings.judge_spec {
        Some(j) if contract_has_visual(&record.contract) => {
            Some(desktop_cmd::build_judge(j, &config, &overrides)?)
        }
        _ => None,
    };
    let log = JsonlEventLog::open(&log_path).map_err(|e| e.to_string())?;
    eprintln!("resuming run {}", args.run);
    eprintln!("log {}", log_path.display());
    eprintln!("model {} ({})", model.name(), capabilities.summary());
    if let Some(e) = &executor {
        eprintln!("executor {}", e.name());
    }
    let mut desktop = match &settings.desktop {
        Some(d) => Some(desktop_cmd::open_desktop(
            d,
            settings.workbench.as_ref(),
            &run_dir,
            &record.workdir,
            capabilities.images,
        )?),
        None => None,
    };
    if let Some(run) = &desktop {
        desktop_cmd::announce(run, &args.run);
    }

    let stop = run_stop(desktop.as_ref(), &run_dir)?;
    let mut ctx = ToolContext::new(record.workdir.clone());
    ctx.game_dir = settings.game_dir.clone();
    ctx.run_dir = Some(run_dir.clone());
    ctx.state_dir = Some(state_dir.clone());
    ctx.shell_timeout = Duration::from_secs(settings.shell_timeout_secs);
    ctx.cancel = Some(cancel_on(&stop));
    keep_to_areas(&mut ctx, &settings);
    let mut echo = EchoLog {
        inner: log,
        quiet: args.quiet,
    };
    let max_steps = args.max_steps.unwrap_or(record.contract.max_steps);
    let toolbox = re_tools::build_toolbox(
        toolbox(
            &config,
            settings.research,
            settings.git_checkpoints || in_git_repo(&record.workdir),
            settings.executor_of.is_some(),
        ),
        &config,
        &state_dir,
        settings.workbench.as_ref().and_then(|w| w.profile.as_ref()),
        settings.workbench.is_some(),
        memory.path(),
        &run_dir,
        &args.run,
    );
    if let Some(profile) = settings.workbench.as_ref().and_then(|w| w.profile.as_ref()) {
        ctx.workbench = re_tools::workbench_tool_context(
            &state_dir,
            &run_dir,
            &settings,
            profile,
            memory.path(),
        );
    }
    let services = Services {
        model: model.as_mut(),
        tools: &toolbox,
        ctx: &ctx,
        log: &mut echo,
        tasks: &mut tasks,
        memory: &mut memory,
        desktop: desktop.as_mut().map(|d| &mut d.session),
        judge: judge
            .as_mut()
            .map(|j| -> &mut dyn makingrest_perception::VisualJudge { j.as_mut() }),
        reflector: reflector
            .as_mut()
            .map(|m| -> &mut dyn ModelProvider { m.as_mut() }),
        stop: Some(stop),
        executor: executor
            .as_mut()
            .map(|m| -> &mut dyn ModelProvider { m.as_mut() }),
        planner: None,
        launcher: Some(&launch::ProcessLauncher {
            state_dir: state_dir.clone(),
            config: Some(config_file.clone()).filter(|p| p.is_file()),
            models: config.clone(),
        }),
    };
    let report = resume_run(
        services,
        &args.run,
        &events,
        settings,
        args.max_steps,
        args.max_time.map(|d| d.as_secs()),
    )
    .map_err(|e| e.to_string())?;
    let code = print_outcome(&report, &args.run, max_steps, echo.has_executors());
    print_tokens(&state_dir, &args.run);
    Ok(code)
}

/// The project a run belongs to: the name given with `--project`, mapped to an id
/// through the projects table, or else the project of the working folder. Either way
/// legacy records with the display name are claimed. Returns the name and the id.
fn resolve_project(
    memory: &mut SqliteStore,
    flag: Option<&str>,
    workdir: &Path,
) -> Result<(String, String), String> {
    match flag {
        Some(name) => {
            let id = memory.project_for_name(name).map_err(|e| e.to_string())?;
            Ok((name.to_string(), id))
        }
        None => {
            let identity = ProjectIdentity::resolve(workdir);
            let id = memory
                .resolve_project(&identity)
                .map_err(|e| e.to_string())?;
            Ok((identity.name, id))
        }
    }
}

/// Display names of known project ids, so a listing reads `project:app`, not the id.
fn project_names(memory: &SqliteStore) -> Result<HashMap<String, String>, String> {
    let mut names: HashMap<String, String> = memory
        .projects()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|p| (p.id, p.name))
        .collect();
    for game in memory.games().map_err(|e| e.to_string())? {
        names.insert(game.id, game.name);
    }
    Ok(names)
}

/// Resolves `--game` to a stored game id. `none` or `off` disables game memory for the run.
fn resolve_game_arg(memory: &SqliteStore, spec: Option<&str>) -> Result<Option<String>, String> {
    let Some(spec) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if spec.eq_ignore_ascii_case("none") || spec.eq_ignore_ascii_case("off") {
        return Ok(Some("none".to_string()));
    }
    if let Some(game) = memory.find_game(spec).map_err(|e| e.to_string())? {
        return Ok(Some(game.id));
    }
    let names: Vec<String> = memory
        .games()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|g| g.name)
        .collect();
    Err(if names.is_empty() {
        format!(
            "no game matches `{spec}` yet; probe a target binary first or run `makingrest memory games`"
        )
    } else {
        format!(
            "no game matches `{spec}`. Known games: {}",
            names.join(", ")
        )
    })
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

fn print_record(record: &MemoryRecord, names: &HashMap<String, String>) {
    println!(
        "{} {} {} confidence {:.2} {}: {}",
        record.id,
        record.body.kind,
        record.status,
        record.confidence.value(),
        scope_label(&record.body.scope, names),
        describe::shorten(&record.body.note, 160)
    );
}

fn cmd_memory(args: MemoryArgs) -> Result<ExitCode, String> {
    let state_dir = state_dir_or_default(args.state_dir.clone())?;
    let (config, _) = load_config(args.config.clone(), &state_dir)?;
    fs::create_dir_all(&state_dir)
        .map_err(|e| format!("could not create {}: {e}", state_dir.display()))?;
    let mut memory =
        SqliteStore::open(memory_path(&state_dir, &config)).map_err(|e| e.to_string())?;
    if let Some(MemoryAction::Tidy { project }) = &args.action {
        print!("{}", memory_cmd::tidy(&mut memory, project.as_deref())?);
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(action) = &args.action
        && !matches!(action, MemoryAction::Stats { .. })
    {
        return memory_manage(&mut memory, &state_dir, action);
    }
    if let Some(MemoryAction::Stats { project, run }) = &args.action {
        if let Some(run) = run
            && !valid_run_id(run)
        {
            return Err(format!("`{run}` is not a run id"));
        }
        let stats = memory_cmd::compute(&state_dir, &memory, project.as_deref(), run.as_deref())?;
        let label = match (project, run) {
            (_, Some(run)) => format!("run {run}"),
            (Some(project), None) => format!("project {project}"),
            (None, None) => "all projects".to_string(),
        };
        print!("{}", memory_cmd::render(&stats, &label));
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(text) = &args.add {
        let id = add_memory_note(
            &mut memory,
            text,
            &args.kind,
            args.project.as_deref(),
            args.game.as_deref(),
            args.topic.as_deref(),
        )?;
        println!("saved memory {id}");
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(id) = args.id {
        show_record(&memory, RecordId(id))?;
        return Ok(ExitCode::SUCCESS);
    }
    let records = match &args.run {
        Some(run) => memory.records_for_run(run).map_err(|e| e.to_string())?,
        None => memory.all(args.all).map_err(|e| e.to_string())?,
    };
    if records.is_empty() {
        println!("no memory records");
    }
    let names = project_names(&memory)?;
    for record in &records {
        print_record(record, &names);
    }
    Ok(ExitCode::SUCCESS)
}

fn show_record(memory: &SqliteStore, id: RecordId) -> Result<(), String> {
    let record = memory.get(id).map_err(|e| e.to_string())?;
    print_record(&record, &project_names(memory)?);
    if let Some(project_id) = &record.project_id {
        println!("  project id {project_id}");
    }
    println!(
        "  source {}, platforms {:?}",
        record.body.source,
        record
            .body
            .platforms
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
    );
    println!(
        "  confirmed {}, contradicted {}",
        record.confirmations, record.contradictions
    );
    if let Some(fp) = &record.body.fingerprint {
        println!("  fingerprint {fp}");
    }
    println!("  context: {}", record.body.context);
    if let Some(error) = &record.body.error {
        println!("  error: {}", describe::shorten(error.as_str(), 400));
    }
    println!("  outcome: {}", record.body.outcome);
    if let Some(fix) = &record.body.attempted_fix {
        println!(
            "  attempts:\n{}",
            fix.lines()
                .map(|l| format!("    {l}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    let links = memory.links_of(id).map_err(|e| e.to_string())?;
    if !links.is_empty() {
        let shown: Vec<String> = links.iter().map(ToString::to_string).collect();
        println!("  linked: {}", shown.join(", "));
    }
    println!("  history:");
    for entry in memory.history(id).map_err(|e| e.to_string())? {
        println!("    {}: {}", entry.change, entry.reason);
    }
    Ok(())
}

/// Adds a note from the CLI, with project, game, and topic scopes.
fn add_memory_note(
    memory: &mut SqliteStore,
    text: &str,
    kind: &str,
    project: Option<&str>,
    game: Option<&str>,
    topic: Option<&str>,
) -> Result<RecordId, String> {
    let kind = RecordKind::parse(kind)
        .filter(|k| {
            matches!(
                k,
                RecordKind::Fact
                    | RecordKind::Lesson
                    | RecordKind::Preference
                    | RecordKind::Decision
            )
        })
        .ok_or_else(|| {
            format!("--kind must be fact, lesson, preference, or decision, not `{kind}`")
        })?;
    let (scope, game_id) = if let Some(spec) = game.map(str::trim).filter(|g| !g.is_empty()) {
        let profile = memory
            .find_game(spec)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("no game matches `{spec}`"))?;
        (Scope::Game(profile.id.clone()), Some(profile.id))
    } else if let Some(name) = project {
        (
            Scope::Project(memory.project_for_name(name).map_err(|e| e.to_string())?),
            None,
        )
    } else {
        (Scope::Global, None)
    };
    let topic = match topic.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => Some(Topic::parse(t).ok_or_else(|| format!("unknown topic `{t}`"))?),
        None if game_id.is_some() => Some(Topic::Target),
        None => None,
    };
    let mut meta = RecordMeta::new(Origin::Note);
    meta.topic = topic;
    meta.game_id = game_id;
    memory
        .record(RecordBody {
            kind,
            source: Source::Human,
            scope,
            platforms: vec![],
            fingerprint: None,
            context: "added by hand with makingrest memory".into(),
            error: None,
            note: redact(text).as_str().to_string(),
            attempted_fix: None,
            outcome: FixOutcome::Untried,
            evidence: vec![],
            linked: vec![],
            meta,
        })
        .map_err(|e| e.to_string())
}

/// The `makingrest memory` subcommands that change or show single records, and the
/// card, scan, why, export, and import commands.
fn memory_manage(
    memory: &mut SqliteStore,
    state_dir: &Path,
    action: &MemoryAction,
) -> Result<ExitCode, String> {
    let err = |e: makingrest_memory::MemoryError| e.to_string();
    match action {
        MemoryAction::Tidy { .. } | MemoryAction::Stats { .. } => {}
        MemoryAction::List { project, all } => {
            let project_id = match project {
                Some(name) => Some(memory_cmd::find_project(memory, name)?),
                None => None,
            };
            let records: Vec<MemoryRecord> = memory
                .all(*all)
                .map_err(err)?
                .into_iter()
                .filter(|r| project_id.is_none() || r.project_id == project_id)
                .collect();
            if records.is_empty() {
                println!("no memory records");
            }
            let names = project_names(memory)?;
            for record in &records {
                print_record(record, &names);
            }
        }
        MemoryAction::Show { id } => show_record(memory, RecordId(*id))?,
        MemoryAction::Pin { id } => {
            memory.set_pinned(RecordId(*id), true).map_err(err)?;
            println!("pinned memory {id}");
        }
        MemoryAction::Unpin { id } => {
            memory.set_pinned(RecordId(*id), false).map_err(err)?;
            println!("unpinned memory {id}");
        }
        MemoryAction::Edit {
            id,
            trigger,
            action,
        } => {
            let current = memory.get(RecordId(*id)).map_err(err)?;
            let trigger = trigger.clone().unwrap_or(current.body.context);
            let action = action.clone().unwrap_or(current.body.note);
            memory
                .edit_record(RecordId(*id), &trigger, &action)
                .map_err(err)?;
            println!("edited memory {id}");
        }
        MemoryAction::Scope { id, to } => {
            let scope = if to == "global" {
                Scope::Global
            } else if let Some(game) = to.strip_prefix("game:") {
                let profile = memory
                    .find_game(game)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("no game matches `{game}`"))?;
                Scope::Game(profile.id)
            } else {
                Scope::Project(memory_cmd::find_project(memory, to)?)
            };
            memory.set_scope(RecordId(*id), scope).map_err(err)?;
            println!("moved memory {id} to {to}");
        }
        MemoryAction::Retire { id, reason } => {
            memory.retire(RecordId(*id), reason).map_err(err)?;
            println!("retired memory {id}");
        }
        MemoryAction::Restore { id } => {
            memory.restore(RecordId(*id)).map_err(err)?;
            println!("restored memory {id}");
        }
        MemoryAction::Delete { id } => {
            memory.delete(RecordId(*id)).map_err(err)?;
            println!("deleted memory {id}; a tombstone keeps it from being captured again");
        }
        MemoryAction::Purge { id, yes } => {
            if !yes {
                return Err(format!(
                    "a purge removes memory {id} with its evidence and history for good. Run it again with --yes to go ahead."
                ));
            }
            let report = memory.purge(RecordId(*id)).map_err(err)?;
            println!(
                "purged memory {id}: {} evidence rows, {} history rows, {} injections; a tombstone is left",
                report.evidence, report.history, report.injections
            );
        }
        MemoryAction::Merge { keep, other } => {
            memory
                .merge_into(RecordId(*keep), RecordId(*other))
                .map_err(err)?;
            println!("merged memory {other} into {keep}");
        }
        MemoryAction::Scan { project } => {
            let root = match project {
                Some(dir) => dir.clone(),
                None => std::env::current_dir().map_err(|e| e.to_string())?,
            };
            print!("{}", memory_cmd::scan(memory, &root)?);
        }
        MemoryAction::Card { project } => {
            let project_id = match project {
                Some(name) => memory_cmd::find_project(memory, name)?,
                None => {
                    let dir = std::env::current_dir().map_err(|e| e.to_string())?;
                    memory
                        .resolve_project(&ProjectIdentity::resolve(&dir))
                        .map_err(err)?
                }
            };
            print!("{}", memory_cmd::card(memory, &project_id)?);
        }
        MemoryAction::Why { run } => {
            if !valid_run_id(run) {
                return Err(format!("`{run}` is not a run id"));
            }
            print!("{}", memory_cmd::why(memory, state_dir, run)?);
        }
        MemoryAction::Games => {
            let db = state_dir.join("binary.db");
            print!("{}", memory_cmd::games(memory, &db)?);
        }
        MemoryAction::Game { query } => {
            let db = state_dir.join("binary.db");
            print!("{}", memory_cmd::game(memory, &db, query)?);
        }
        MemoryAction::Brief { game } => {
            let db = state_dir.join("binary.db");
            print!("{}", memory_cmd::brief(memory, &db, game.as_deref())?);
        }
        MemoryAction::Stale { game } => {
            let db = state_dir.join("binary.db");
            print!("{}", memory_cmd::stale(memory, &db, game.as_deref())?);
        }
        MemoryAction::Search { query } => {
            let db = state_dir.join("binary.db");
            print!("{}", memory_cmd::search(memory, &db, query)?);
        }
        MemoryAction::Note {
            text,
            kind,
            game,
            project,
            topic,
        } => {
            let text = text.join(" ");
            let id = add_memory_note(
                memory,
                &text,
                kind,
                project.as_deref(),
                game.as_deref(),
                topic.as_deref(),
            )?;
            println!("saved memory {id}");
        }
        MemoryAction::Export { project, out } => {
            let (project_id, label) = match project {
                Some(name) => (
                    Some(memory_cmd::find_project(memory, name)?),
                    format!("project {name}"),
                ),
                None => (None, "all projects".to_string()),
            };
            let text = memory.export(project_id.as_deref(), &label).map_err(err)?;
            match out {
                Some(path) => {
                    fs::write(path, &text)
                        .map_err(|e| format!("could not write {}: {e}", path.display()))?;
                    println!("wrote {}", path.display());
                }
                None => print!("{text}"),
            }
        }
        MemoryAction::Import { file } => {
            let text = fs::read_to_string(file)
                .map_err(|e| format!("could not read {}: {e}", file.display()))?;
            let source = fs::canonicalize(file)
                .unwrap_or_else(|_| file.clone())
                .to_string_lossy()
                .to_string();
            let report = memory.import(&text, Some(&source)).map_err(err)?;
            print!("{}", memory_cmd::import_summary(&report));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn valid_run_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn cmd_debrief(run_id: &str, state_dir: Option<PathBuf>) -> Result<ExitCode, String> {
    if !valid_run_id(run_id) {
        return Err(format!("`{run_id}` is not a run id"));
    }
    let state_dir = state_dir_or_default(state_dir)?;
    let path = paths::events_path(&state_dir, run_id);
    if !path.exists() {
        return Err(format!("no run `{run_id}` under {}", state_dir.display()));
    }
    let events = read_events(&path).map_err(|e| e.to_string())?;
    let Some(event) = events
        .iter()
        .rev()
        .find(|e| e.kind == EventKind::Memory && e.data["action"] == "debrief")
    else {
        println!(
            "run {run_id} has no debrief. It either learned nothing new or ended before it could write one down."
        );
        return Ok(ExitCode::SUCCESS);
    };
    let insights = event.data["insights"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let proposals = event.data["proposals"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let written = event.data["written"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    println!("What run {run_id} learned:");
    if insights.is_empty() {
        println!("- nothing new");
    }
    for insight in &insights {
        println!("- {}", insight["summary"].as_str().unwrap_or("?"));
    }
    if !written.is_empty() {
        let ids: Vec<String> = written
            .iter()
            .filter_map(|id| id.as_u64().map(|n| format!("#{n}")))
            .collect();
        println!("\nWritten to memory: {}", ids.join(", "));
    }
    if !proposals.is_empty() {
        println!(
            "\nSuggested changes to this project. Nothing has been changed; these are for you to review:"
        );
        for proposal in &proposals {
            println!("- {}", proposal["title"].as_str().unwrap_or("?"));
            println!("  why: {}", proposal["reason"].as_str().unwrap_or("?"));
            println!("  change: {}", proposal["change"].as_str().unwrap_or("?"));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_log(run_id: &str, json: bool, state_dir: Option<PathBuf>) -> Result<ExitCode, String> {
    if !valid_run_id(run_id) {
        return Err(format!("`{run_id}` is not a run id"));
    }
    let state_dir = state_dir_or_default(state_dir)?;
    let path = paths::events_path(&state_dir, run_id);
    if !path.exists() {
        return Err(format!("no run `{run_id}` under {}", state_dir.display()));
    }
    if json {
        let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        print!("{text}");
        return Ok(ExitCode::SUCCESS);
    }
    let events = read_events(&path).map_err(|e| e.to_string())?;
    let executors = events.iter().any(|e| e.kind == EventKind::Executor);
    for event in &events {
        println!("{}", describe::line(event, executors));
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_audit(run: &str, json: bool, state_dir: Option<PathBuf>) -> Result<ExitCode, String> {
    let state_dir = state_dir_or_default(state_dir)?;
    let path = paths::events_path(&state_dir, run);
    if !path.exists() {
        return Err(format!("no run {run} under {}", state_dir.display()));
    }
    let events = read_events(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let audit = makingrest_core::audit::audit(&events);
    if json {
        let text = serde_json::to_string_pretty(&audit).map_err(|e| e.to_string())?;
        println!("{text}");
    } else {
        print!("{}", audit.render());
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_runs(state_dir: Option<PathBuf>) -> Result<ExitCode, String> {
    let state_dir = state_dir_or_default(state_dir)?;
    let runs_dir = paths::runs_dir(&state_dir);
    let mut ids: Vec<String> = match fs::read_dir(&runs_dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|id| !paths::is_executor_run(&state_dir, id))
            .collect(),
        Err(_) => Vec::new(),
    };
    if ids.is_empty() {
        println!("no runs under {}", state_dir.display());
        return Ok(ExitCode::SUCCESS);
    }
    ids.sort_unstable_by(|a, b| b.cmp(a));
    for id in ids {
        let events = read_events(&paths::events_path(&state_dir, &id)).unwrap_or_default();
        let goal = events
            .iter()
            .find(|e| e.kind == EventKind::RunStarted)
            .and_then(|e| e.data["goal"].as_str())
            .unwrap_or("?")
            .to_string();
        let end = usage::last_end(&events).map_or("not ended".to_string(), usage::end_label);
        let spent: u64 = usage::role_totals(&events)
            .iter()
            .map(|r| r.totals.input + r.totals.output)
            .sum();
        let spent = if spent > 0 {
            count(spent)
        } else {
            "-".to_string()
        };
        println!(
            "{id}  {end:<19}  {spent:>7} tok  {}",
            describe::shorten(&goal, 80)
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_providers(state_dir: Option<PathBuf>, config: Option<PathBuf>) -> Result<ExitCode, String> {
    let state_dir = state_dir_or_default(state_dir)?;
    let (config, config_file) = load_config(config, &state_dir)?;
    let exists = if config_file.exists() {
        ""
    } else {
        ", not created yet"
    };
    println!("config {}{exists}", config_file.display());
    let store = keys::system_store();
    let env = keys::lookup(&config, store.as_ref(), &env_var);
    for p in registry::list_providers(&config, &env) {
        let key = match (&p.api_key_env, p.key_set) {
            (Some(var), true) if env_var(var).is_some_and(|v| !v.trim().is_empty()) => {
                format!("key {var} is set")
            }
            (Some(_), true) => "key is saved".to_string(),
            (Some(var), false) => format!("key {var} is not set"),
            (None, _) => "no key".to_string(),
        };
        let url = match p.kind {
            registry::ProviderKind::ClaudeAgent => "(the claude program)",
            _ => p.base_url.as_deref().unwrap_or("(needs a base URL)"),
        };
        let origin = if p.from_config && registry::find_preset(&p.name).is_some() {
            format!("{}, changed in config", p.about)
        } else {
            p.about.clone()
        };
        println!(
            "{:<12} {:<14} {:<52} {key}. {origin}",
            p.name,
            p.kind.to_string(),
            url
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_keys(
    action: KeysAction,
    read_key: impl FnOnce(&str) -> Result<String, String>,
) -> Result<ExitCode, String> {
    let store = keys::system_store();
    let known = |state_dir: Option<PathBuf>, config: Option<PathBuf>| -> Result<_, String> {
        let state_dir = state_dir_or_default(state_dir)?;
        let (config, _) = load_config(config, &state_dir)?;
        Ok(keys::key_vars(&config))
    };
    match action {
        KeysAction::List { state_dir, config } => {
            println!("keys are saved in {}", store.describe());
            for (provider, var) in known(state_dir, config)? {
                let line = match keys::key_source(&var, &provider, store.as_ref(), &env_var) {
                    KeySource::Environment => format!("set, from {var}"),
                    KeySource::Saved => "set, saved".to_string(),
                    KeySource::Missing => format!("not set (save one, or set {var})"),
                };
                println!("{provider:<12} {line}");
            }
        }
        KeysAction::Set {
            provider,
            state_dir,
            config,
        } => {
            let vars = known(state_dir, config)?;
            let Some(var) = vars.get(&provider) else {
                let names: Vec<&str> = vars.keys().map(String::as_str).collect();
                return Err(format!(
                    "`{provider}` takes no key. Providers with keys: {}",
                    names.join(", ")
                ));
            };
            if !store.can_save() {
                return Err(format!(
                    "keys cannot be saved here ({}). Set {var} instead",
                    store.describe()
                ));
            }
            let key = read_key(&provider)?;
            store.set(&provider, &key)?;
            println!("saved the {provider} key in {}", store.describe());
            if env_var(var).is_some_and(|v| !v.trim().is_empty()) {
                println!("note: {var} is set and wins over the saved key");
            }
        }
        KeysAction::Remove { provider } => {
            store.remove(&provider)?;
            println!("removed the saved {provider} key, if there was one");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Reads a key without echoing it in a terminal, or one line from piped input.
fn read_key(provider: &str) -> Result<String, String> {
    use std::io::{BufRead, IsTerminal};
    let key = if std::io::stdin().is_terminal() {
        rpassword::prompt_password(format!("{provider} key (not shown): "))
            .map_err(|e| format!("could not read the key: {e}"))?
    } else {
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|e| format!("could not read the key: {e}"))?;
        line
    };
    let key = key.trim().to_string();
    if key.is_empty() {
        return Err("no key given".into());
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_that_gives_executors_too_few_steps_is_corrected_and_the_rest_kept() {
        let text = "# my setup\n[roles]\nexecutor = \"x:y\"\nexecutor_max_steps = 25   # short\n\n[run]\nmax_steps = 30\n";
        let (fixed, was) = corrected_config_text(text).unwrap();
        assert_eq!(was, 25);
        assert_eq!(
            fixed,
            "# my setup\n[roles]\nexecutor = \"x:y\"\nexecutor_max_steps = 60   # short\n\n[run]\nmax_steps = 30\n"
        );
        let config = Config::parse(&fixed).unwrap();
        assert_eq!(config.roles.executor_max_steps, Some(60));
        assert_eq!(config.run.max_steps, Some(30));
        for fine in [
            "[roles]\nexecutor_max_steps = 80\n",
            "[roles]\nexecutor = \"x:y\"\n",
            "[run]\nmax_steps = 10\n",
            "not toml [",
        ] {
            assert!(corrected_config_text(fine).is_none(), "{fine}");
        }
        assert_eq!(executor_steps(Some(25)), Some(60));
        assert_eq!(executor_steps(Some(90)), Some(90));
        assert_eq!(executor_steps(None), None);
    }

    #[test]
    fn correcting_the_config_file_rewrites_it_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[roles]\nexecutor_max_steps = 25\n").unwrap();
        let note = correct_config(&path).unwrap();
        assert!(note.contains("was 25") && note.contains("now 60"), "{note}");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[roles]\nexecutor_max_steps = 60\n"
        );
        assert!(correct_config(&path).is_none());
        assert!(correct_config(&dir.path().join("missing.toml")).is_none());
        let (config, _) = load_config(Some(path), dir.path()).unwrap();
        assert_eq!(config.roles.executor_max_steps, Some(60));
    }

    #[test]
    fn a_new_run_has_an_executor_only_when_it_is_given_one() {
        let executor = |more: &[&str]| {
            let words = ["makingrest", "run", "--goal", "x"];
            let cli = Cli::try_parse_from(words.iter().chain(more)).unwrap();
            let Command::Run(args) = cli.command else {
                panic!("not a run")
            };
            new_run_executor(&args)
        };
        assert_eq!(executor(&[]), None);
        assert_eq!(executor(&["--no-executor"]), None);
        assert_eq!(executor(&["--executor", " "]), None);
        assert_eq!(executor(&["--executor", "x:y"]).as_deref(), Some("x:y"));
    }

    #[test]
    fn a_resumed_run_keeps_its_control_unless_told() {
        assert!(resumed_control(true, false, false));
        assert!(!resumed_control(false, false, false));
        assert!(resumed_control(false, true, false));
        assert!(!resumed_control(true, false, true));
    }

    #[test]
    fn memory_off_turns_off_capture_and_curation() {
        let section = MemorySection {
            enabled: Some(false),
            ..MemorySection::default()
        };
        let capture = memory_capture(&section).unwrap();
        assert!(!capture.self_admissions && !capture.corrections && !capture.wins);
        assert!(!capture.scan_project);
        assert_eq!(capture.curate, CurateLevel::Off);
        let config = Config {
            memory: section,
            ..Config::default()
        };
        let state = tempfile::tempdir().unwrap();
        open_stores(state.path(), &config).unwrap();
        assert!(!state.path().join(MEMORY_DB).exists());
    }

    #[test]
    fn unbuilt_memory_options_are_refused() {
        let embeddings = MemorySection {
            embeddings: Some("local".into()),
            ..MemorySection::default()
        };
        assert!(memory_capture(&embeddings).is_err());
        let off = MemorySection {
            embeddings: Some("off".into()),
            ..MemorySection::default()
        };
        assert!(memory_capture(&off).is_ok());
    }

    #[test]
    fn say_queues_for_a_live_run_and_for_one_that_is_not_resumed() {
        let state = tempfile::tempdir().unwrap();
        let id = "20261207T120000Z-abcd";
        let run_dir = paths::run_dir(state.path(), id);
        fs::create_dir_all(&run_dir).unwrap();
        fs::write(paths::events_path(state.path(), id), "").unwrap();
        let say = |words: &[&str], no_resume: bool| {
            cmd_say(SayArgs {
                run: id.into(),
                message: words.iter().map(|w| w.to_string()).collect(),
                no_resume,
                model: None,
                max_steps: None,
                max_time: None,
                state_dir: Some(state.path().to_path_buf()),
                quiet: true,
            })
        };
        // A running run just gets the message queued.
        let alive = inbox::mark_live(Some(&run_dir));
        let _ = say(&["use", "tabs"], false).unwrap();
        drop(alive);
        // One that is not running is left alone with --no-resume.
        let _ = say(&["and", "a", "readme"], true).unwrap();
        let waiting = inbox::pending(&run_dir);
        assert_eq!(
            waiting.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
            ["use tabs", "and a readme"]
        );
        assert!(say(&[" "], true).is_err());
        let missing = cmd_say(SayArgs {
            run: "20261207T120000Z-ffff".into(),
            message: vec!["hi".into()],
            no_resume: true,
            model: None,
            max_steps: None,
            max_time: None,
            state_dir: Some(state.path().to_path_buf()),
            quiet: true,
        });
        assert!(missing.is_err());
    }

    #[test]
    fn a_spent_limit_is_refused_until_the_person_names_a_larger_one() {
        let contract = GoalContract::new("g", 50, 1800);
        let used = usage::RunMetrics {
            steps: 50,
            active_ms: 90_000,
            ..Default::default()
        };
        let refusal = |steps, time| spent_budget_refusal("r", &used, &contract, steps, time);
        let why = refusal(None, None).unwrap();
        assert!(why.contains("50 steps of a limit of 50"), "{why}");
        assert!(why.contains("--max-steps <more than 50>"), "{why}");
        assert!(!why.contains("--max-time"), "{why}");
        // The limit counts the whole run, so the steps already used are not a new budget.
        assert!(refusal(Some(50), None).is_some());
        assert_eq!(refusal(Some(51), None), None);
        // A larger step limit does not stand in for spent time.
        let late = refusal(Some(80), Some(Duration::from_secs(90))).unwrap();
        assert!(late.contains("--max-time <more than 90s>"), "{late}");
        assert!(!late.contains("--max-steps"), "{late}");
    }

    #[test]
    fn a_runs_metrics_read_well() {
        let mut m = usage::RunMetrics {
            steps: 4,
            model_calls: 4,
            tool_calls: 7,
            compactions: 1,
            sessions: 1,
            active_ms: 42_900,
            ..Default::default()
        };
        assert_eq!(
            metrics_line(&m),
            "calls: 4 model, 7 tool; 1 compaction; active 42s"
        );
        m.model_calls = 90;
        m.delegated_model_calls = 60;
        m.tool_calls = 200;
        m.delegated_tool_calls = 180;
        m.compactions = 0;
        m.delegated_runs = 3;
        m.sessions = 2;
        m.active_ms = 3_725_000;
        assert_eq!(
            metrics_line(&m),
            "calls: 90 model (60 by executors), 200 tool (180 by executors); 0 compactions, 3 executor runs, 2 sessions; active 1h 2m"
        );
    }

    #[test]
    fn token_counts_read_well() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(12_345), "12.3k");
        assert_eq!(count(1_234_567), "1.23M");
        let stats = usage::TokenStats {
            totals: usage::TokenTotals {
                input: 120_000,
                output: 4_000,
                cached: 50_000,
                requests: 9,
                unpriced: 9,
                ..Default::default()
            },
            context_tokens: 40_000,
            context_limit: Some(400_000),
            compact_at: Some(256_000),
            memory: usage::MemoryTokens::default(),
        };
        assert_eq!(
            token_line(&stats),
            "tokens: 120.0k in (50.0k cached), 4.0k out; context 40.0k of 400.0k (10%), compacts at 256.0k"
        );
        // With a known cost for every call, the cost follows the token counts.
        let mut priced = stats;
        priced.totals.unpriced = 0;
        priced.totals.cost_micros = 1_234_000;
        assert!(
            token_line(&priced)
                .starts_with("tokens: 120.0k in (50.0k cached), 4.0k out, $1.23; context")
        );
    }

    #[test]
    fn a_dma_run_through_the_paired_agent_gets_the_paired_desktop_and_others_stay_local() {
        let dir = tempfile::tempdir().unwrap();
        let run_dir = dir.path().join("run");
        let mut config = Config::default();
        config.remote.endpoint = Some("192.168.1.20:47100".into());
        config.dma.transport = Some("agent".into());
        config.dma.launch = Some("paired".into());
        let screen = desktop_cmd::DesktopArgs {
            windows: vec!["Game".into()],
            ..Default::default()
        }
        .settings(&GoalContract::new("play", 5, 60))
        .unwrap()
        .unwrap();

        let mut dma = workbench_settings(
            &config,
            Some("dma"),
            false,
            &run_dir,
            dir.path(),
            None,
            None,
            None,
        )
        .unwrap();
        set_remote_target(
            dma.as_mut(),
            Some(r" C:\Games\Fixture\game.exe "),
            Some(r"C:\Games\Fixture"),
        )
        .unwrap();
        let wb = dma.as_ref().unwrap();
        assert!(wb.uses_paired_agent());
        // The workbench's own paired endpoint is the one the desktop connects to.
        assert_eq!(wb.remote_endpoint.as_deref(), Some("192.168.1.20:47100"));
        assert_eq!(
            wb.remote_target_exe.as_deref(),
            Some(r"C:\Games\Fixture\game.exe")
        );
        assert_eq!(wb.remote_game_dir.as_deref(), Some(r"C:\Games\Fixture"));
        assert!(desktop_cmd::uses_paired_desktop(&screen, dma.as_ref()));
        // It is stored with the run, so a resume connects the same way.
        let stored: makingrest_wbcore::WorkbenchSettings =
            serde_json::from_value(serde_json::to_value(wb).unwrap()).unwrap();
        assert!(desktop_cmd::uses_paired_desktop(&screen, Some(&stored)));
        assert_eq!(stored.remote_target_exe, wb.remote_target_exe);
        // A relative or network path is not a path on the paired machine.
        for bad in [r"game.exe", r"\\server\share\game.exe", r"C:game.exe"] {
            assert!(
                set_remote_target(dma.as_mut(), Some(bad), None).is_err(),
                "{bad}"
            );
        }

        // An ordinary run, or one without the workbench, keeps this machine's screen and
        // cannot name a game on the paired machine.
        let mut ordinary = workbench_settings(
            &config,
            Some("external"),
            false,
            &run_dir,
            dir.path(),
            None,
            None,
            Some("ironshield"),
        )
        .unwrap();
        assert!(!desktop_cmd::uses_paired_desktop(
            &screen,
            ordinary.as_ref()
        ));
        assert!(!desktop_cmd::uses_paired_desktop(&screen, None));
        assert!(
            set_remote_target(ordinary.as_mut(), Some(r"C:\Games\Fixture\game.exe"), None).is_err()
        );
        assert!(set_remote_target(None, None, Some(r"C:\Games\Fixture")).is_err());
        // Nothing named is fine for any run.
        set_remote_target(ordinary.as_mut(), Some("  "), None).unwrap();
        assert_eq!(ordinary.as_ref().unwrap().remote_target_exe, None);
        // A DMA run that reads memory through MemProcFS has no paired screen.
        config.dma.transport = Some("memprocfs".into());
        let memprocfs = workbench_settings(
            &config,
            Some("dma"),
            false,
            &run_dir,
            dir.path(),
            None,
            None,
            None,
        )
        .unwrap();
        assert!(!desktop_cmd::uses_paired_desktop(
            &screen,
            memprocfs.as_ref()
        ));
    }

    /// Runs again in a process of its own, because it sets this process's environment.
    #[test]
    fn only_a_paired_dma_run_passes_its_remote_game_to_the_helper() {
        const CHILD: &str = "MAKINGREST_TEST_REMOTE_ENV_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::only_a_paired_dma_run_passes_its_remote_game_to_the_helper",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let paired = makingrest_wbcore::WorkbenchSettings {
            mode: makingrest_wbcore::Mode::Dma,
            remote_endpoint: Some("192.168.1.20:47100".into()),
            remote_target_exe: Some(r"C:\Games\Fixture\game.exe".into()),
            remote_game_dir: Some(r"C:\Games\Fixture".into()),
            ..Default::default()
        };
        let prepare = |workbench: Option<makingrest_wbcore::WorkbenchSettings>| {
            let mut settings: SupervisorSettings = serde_json::from_value(serde_json::json!({
                "project": "fixture",
                "compact_at_tokens": 1000,
                "verify_timeout_secs": 60,
                "git_checkpoints": false,
            }))
            .unwrap();
            settings.workbench = workbench;
            prepare_workbench_env(
                &dir.path().join("run"),
                dir.path(),
                "run-1",
                dir.path(),
                &settings,
            )
            .unwrap();
            [
                "MAKINGREST_REMOTE_TARGET_EXE",
                "MAKINGREST_REMOTE_GAME_DIR",
                "MAKINGREST_REMOTE_ENDPOINT",
            ]
            .map(|name| std::env::var(name).ok())
        };
        let declared = [
            paired.remote_target_exe.clone(),
            paired.remote_game_dir.clone(),
            paired.remote_endpoint.clone(),
        ];
        let external = makingrest_wbcore::WorkbenchSettings {
            mode: makingrest_wbcore::Mode::External,
            ..paired.clone()
        };
        let memprocfs = makingrest_wbcore::WorkbenchSettings {
            dma_transport: "memprocfs".into(),
            ..paired.clone()
        };
        // Each of the others clears what the paired run before it left behind.
        for other in [Some(external), Some(memprocfs), None] {
            assert_eq!(prepare(Some(paired.clone())), declared);
            assert_eq!(prepare(other.clone()), [None, None, None], "{other:?}");
        }
        // A setting the run does not have is cleared on its own.
        let no_dir = makingrest_wbcore::WorkbenchSettings {
            remote_game_dir: None,
            ..paired.clone()
        };
        let [exe, _, endpoint] = declared;
        assert_eq!(prepare(Some(no_dir)), [exe, None, endpoint]);
    }

    #[test]
    fn the_configured_bridge_is_stored_with_the_run_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let run_dir = dir.path().join("run");
        let settings = |config: &Config| {
            workbench_settings(
                config,
                Some("external"),
                false,
                &run_dir,
                dir.path(),
                None,
                None,
                Some("ironshield"),
            )
            .unwrap()
            .unwrap()
        };
        let mut config = Config::default();
        assert_eq!(settings(&config).bridge, None);

        let bridge: makingrest_wbcore::BridgeConfig = serde_json::from_value(serde_json::json!({
            "executable": dir.path().join("bridge.exe"),
            "args": ["--device", "a b"],
            "timeout_ms": 250,
        }))
        .unwrap();
        config.workbench.bridge = Some(bridge.clone());
        let stored: makingrest_wbcore::WorkbenchSettings =
            serde_json::from_value(serde_json::to_value(settings(&config)).unwrap()).unwrap();
        assert_eq!(stored.bridge, Some(bridge));
    }

    #[test]
    fn personal_runtime_drivers_resolve_to_their_fixed_adapter() {
        let dir = tempfile::tempdir().unwrap();
        makingrest_wbcore::runtime_driver::save_user(
            dir.path(),
            &makingrest_wbcore::UserRuntimeDriver {
                id: "personal-tvk".into(),
                name: "Personal tvk".into(),
                adapter: "ironshield".into(),
                folder: None,
            },
            false,
        )
        .unwrap();
        let selected = |mode, driver| {
            workbench_settings(
                &Config::default(),
                Some(mode),
                false,
                &dir.path().join("run"),
                dir.path(),
                None,
                None,
                Some(driver),
            )
        };
        assert_eq!(
            selected("external", "personal-tvk")
                .unwrap()
                .unwrap()
                .runtime_driver
                .as_deref(),
            Some("ironshield")
        );
        assert!(selected("external", "missing").is_err());
        assert!(selected("internal", "personal-tvk").is_err());
        assert!(selected("external", "process").is_err());
    }

    #[test]
    fn uploaded_drivers_keep_their_id_for_prompt_and_build() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("package");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("driver.hpp"), "// driver").unwrap();
        makingrest_wbcore::runtime_driver::save_user(
            dir.path(),
            &makingrest_wbcore::UserRuntimeDriver {
                id: "cracked".into(),
                name: "Cracked".into(),
                adapter: "custom".into(),
                folder: Some(package.display().to_string()),
            },
            false,
        )
        .unwrap();
        let settings = workbench_settings(
            &Config::default(),
            Some("external"),
            false,
            &dir.path().join("run"),
            dir.path(),
            None,
            None,
            Some("cracked"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(settings.runtime_driver.as_deref(), Some("cracked"));
        let prompt = makingrest_wbcore::prompt(&settings);
        assert!(prompt.contains("driver = \"cracked\""), "{prompt}");
        assert!(
            prompt.contains("driver.hpp") || prompt.contains("cracked"),
            "{prompt}"
        );
    }

    #[test]
    fn research_follows_the_flag_and_the_config() {
        let config = Config::default();
        assert!(
            !toolbox(&config, false, false, false)
                .names()
                .contains(&"web_search")
        );
        let with = toolbox(&config, true, false, false);
        assert!(with.names().contains(&"web_search"));
        assert!(with.names().contains(&"web_fetch"));
    }

    #[test]
    fn a_search_key_in_the_environment_wins_over_the_saved_one() {
        use keys::KeyStore;
        let store = keys::MemoryKeyStore::default();
        store.set("brave", "saved-brave").unwrap();
        store.set("tavily", "saved-tavily").unwrap();
        let env = |name: &str| (name == "BRAVE_API_KEY").then(|| "env-brave".to_string());
        let found = research_keys(&Config::default(), Box::new(store), env)();
        assert_eq!(found.brave.as_deref(), Some("env-brave"));
        assert_eq!(found.tavily.as_deref(), Some("saved-tavily"));
    }

    /// Answers DuckDuckGo with one result and Tavily with one result, or with 401 when the
    /// key has `bad` in it. Returns the address and the requests seen.
    #[cfg(windows)]
    fn search_server() -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut head, mut length) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap_or(0);
                    }
                    head.push_str(&line);
                }
                let _ = reader.read_exact(&mut vec![0; length]);
                let (status, body) = if !head.starts_with("POST /tavily") {
                    (
                        200,
                        r#"<a class="result__a" href="https://d.example/">D</a><div class="result__snippet">d</div>"#,
                    )
                } else if head.contains("bad") {
                    (401, "{}")
                } else {
                    (
                        200,
                        r#"{"results":[{"title":"T","url":"https://t.example/","content":"t"}]}"#,
                    )
                };
                log.lock().unwrap().push(head);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (base, seen)
    }

    /// Saves with `makingrest keys set`, in the real key store. The config points the
    /// Tavily variable at a name only this test uses, so a person's own keys are neither
    /// read nor changed.
    #[cfg(windows)]
    #[test]
    fn a_search_key_saved_after_the_toolbox_was_made_is_used() {
        if !keys::system_store().can_save() {
            return;
        }
        struct Saved(String);
        impl Drop for Saved {
            fn drop(&mut self) {
                let _ = keys::system_store().remove(&self.0);
            }
        }
        let name = Saved(format!("search-key-test-{}", std::process::id()));
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(
            &file,
            format!(
                "[providers.tavily]\napi_key_env = \"UNUSED_TAVILY\"\n[providers.brave]\napi_key_env = \"UNUSED_BRAVE\"\n[providers.{}]\napi_key_env = \"TAVILY_API_KEY\"\n",
                name.0
            ),
        )
        .unwrap();
        let config = Config::load(&file, true).unwrap();
        let (base, seen) = search_server();
        let tools = Toolbox::standard().with_research_from(
            research_keys(&config, keys::system_store(), |_| None),
            Endpoints {
                duckduckgo_html: format!("{base}/html/"),
                duckduckgo_lite: format!("{base}/lite/"),
                brave: format!("{base}/brave"),
                tavily: format!("{base}/tavily"),
                parallel: format!("{base}/parallel"),
                stack_overflow: format!("{base}/stack"),
                wikipedia: format!("{base}/wiki"),
            },
        );
        let search = || {
            seen.lock().unwrap().clear();
            let result = tools.call(&ToolContext::new("."), "web_search", r#"{"query":"q"}"#);
            assert!(result.ok, "{}", result.content);
            assert!(!result.content.contains("secret"), "{}", result.content);
            result.content
        };
        let save = |key: &str| {
            let action = KeysAction::Set {
                provider: name.0.clone(),
                state_dir: Some(dir.path().to_path_buf()),
                config: Some(file.clone()),
            };
            let _ = cmd_keys(action, |_| Ok(key.to_string())).unwrap();
        };

        assert!(search().contains("from DuckDuckGo:"));

        save("secret-one");
        assert!(search().contains("from Tavily:"));
        assert!(seen.lock().unwrap()[0].contains("Bearer secret-one\r\n"));

        // A key the service refuses is not quoted, and the search goes on without it.
        save("secret-bad");
        let content = search();
        assert!(content.contains("Tavily failed") && content.contains("from DuckDuckGo"));

        let provider = name.0.clone();
        let _ = cmd_keys(KeysAction::Remove { provider }, read_key).unwrap();
        assert!(search().contains("from DuckDuckGo:"));
    }

    #[test]
    fn git_tools_follow_the_config_the_folder_and_the_role() {
        let mut config = Config::default();
        assert!(
            !toolbox(&config, false, false, false)
                .names()
                .contains(&"git_status")
        );
        let names = toolbox(&config, false, true, false).names();
        assert!(names.contains(&"git_commit"));
        // Pushing is off unless the config turns it on.
        assert!(!names.contains(&"git_push"));
        let side = toolbox(&config, false, true, true).names();
        assert!(side.contains(&"git_diff") && !side.contains(&"git_commit"));
        assert!(!side.contains(&"github"));
        config.run.github_writes = Some(true);
        assert!(
            toolbox(&config, false, true, false)
                .names()
                .contains(&"git_push")
        );
        assert!(
            !toolbox(&config, false, true, true)
                .names()
                .contains(&"git_push")
        );
        config.run.git = Some(false);
        let none = toolbox(&config, false, true, false).names();
        assert!(!none.iter().any(|n| n.starts_with("git")));
        let repo = tempfile::tempdir().unwrap();
        assert!(!in_git_repo(repo.path()));
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo.path())
            .status()
            .unwrap();
        assert!(in_git_repo(repo.path()));
    }

    #[test]
    fn goal_images_are_copied_into_the_run_folder_and_become_checks() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("My Mockup.png");
        fs::write(&source, b"png bytes").unwrap();
        let run_dir = dir.path().join("run");
        let copies = store_goal_images(&run_dir, std::slice::from_ref(&source)).unwrap();
        assert_eq!(copies.len(), 1);
        assert!(copies[0].path.starts_with(run_dir.join("goal-images")));
        assert_eq!(copies[0].original_name, "My Mockup.png");
        fs::remove_file(&source).unwrap();
        assert_eq!(fs::read(&copies[0].path).unwrap(), b"png bytes");

        let mut contract = GoalContract::new("match the mockup", 10, 60);
        add_goal_image_checks(&mut contract, &copies);
        assert_eq!(contract.criteria.len(), 1);
        match &contract.criteria[0].verifier {
            makingrest_goal::Verifier::Visual {
                reference_image,
                judge,
                pixel_compare,
                ..
            } => {
                assert_eq!(
                    reference_image.as_deref(),
                    Some(copies[0].path.display().to_string().as_str())
                );
                assert_eq!(*judge, Some(true));
                assert_eq!(*pixel_compare, Some(false));
            }
            other => panic!("expected a visual check, got {other:?}"),
        }
    }

    #[test]
    fn model_specs_parse() {
        assert_eq!(parse_model_spec("fake"), Ok(ModelSpec::FakeDemo));
        assert_eq!(
            parse_model_spec("fake:script.json"),
            Ok(ModelSpec::FakeScript(PathBuf::from("script.json")))
        );
        assert_eq!(
            parse_model_spec("openrouter:openai/gpt-4o-mini"),
            Ok(ModelSpec::Provider("openrouter:openai/gpt-4o-mini".into()))
        );
        assert_eq!(
            parse_model_spec("ollama:qwen2.5-coder:14b"),
            Ok(ModelSpec::Provider("ollama:qwen2.5-coder:14b".into()))
        );
        assert!(parse_model_spec("fake:").is_err());
        assert!(parse_model_spec("").is_err());
        assert!(parse_model_spec(":gpt").is_err());
    }

    #[test]
    fn durations_parse() {
        assert_eq!(parse_duration("90"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("15m"), Ok(Duration::from_secs(900)));
        assert_eq!(parse_duration("2h"), Ok(Duration::from_secs(7200)));
        assert!(parse_duration("soon").is_err());
        assert!(parse_duration("5d").is_err());
        assert!(parse_duration("").is_err());
    }

    #[test]
    fn config_run_defaults_fill_only_what_flags_leave_out() {
        let run = RunSection {
            allow_control: Some(true),
            apps: vec!["notepad.exe".into()],
            checks: vec!["cargo test".into()],
            max_steps: Some(12),
            max_time: Some("5m".into()),
            ..Default::default()
        };
        let mut args = Cli::try_parse_from(["makingrest", "run", "--goal", "x"]).unwrap();
        let Command::Run(ref mut plain) = args.command else {
            panic!()
        };
        apply_run_defaults(plain, &run).unwrap();
        assert_eq!(plain.max_steps, Some(12));
        assert_eq!(plain.max_time, Some(Duration::from_secs(300)));
        assert_eq!(plain.verify, ["cargo test"]);
        assert_eq!(plain.desktop.processes, ["notepad.exe"]);
        assert!(plain.desktop.allow_control);

        let mut args = Cli::try_parse_from([
            "makingrest",
            "run",
            "--goal",
            "x",
            "--max-steps",
            "3",
            "--verify",
            "true",
            "--window",
            "Paint",
            "--no-allow-control",
        ])
        .unwrap();
        let Command::Run(ref mut flags) = args.command else {
            panic!()
        };
        apply_run_defaults(flags, &run).unwrap();
        assert_eq!(flags.max_steps, Some(3));
        assert_eq!(flags.verify, ["true"]);
        assert_eq!(flags.desktop.windows, ["Paint"]);
        assert!(flags.desktop.processes.is_empty());
        assert!(!flags.desktop.allow_control);

        let mut args =
            Cli::try_parse_from(["makingrest", "run", "--goal", "x", "--no-default-checks"])
                .unwrap();
        let Command::Run(ref mut none) = args.command else {
            panic!()
        };
        apply_run_defaults(none, &run).unwrap();
        assert!(none.verify.is_empty());
    }

    #[test]
    fn stuck_settings_have_three_levels() {
        let level = |name: &str| RunSection {
            when_stuck: Some(name.into()),
            ..Default::default()
        };
        assert_eq!(
            stuck_config(&RunSection::default())
                .unwrap()
                .no_progress_steps,
            StuckConfig::default().no_progress_steps
        );
        assert!(
            stuck_config(&level("early")).unwrap().no_progress_steps
                < StuckConfig::default().no_progress_steps
        );
        assert!(
            stuck_config(&level("patient")).unwrap().no_progress_steps
                > StuckConfig::default().no_progress_steps
        );
        assert!(stuck_config(&level("never")).is_err());
    }

    #[test]
    fn a_run_without_the_desktop_still_has_a_stop_switch() {
        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join(desktop_cmd::STOP_FILE);
        fs::write(&stale, "stop\n").unwrap();
        let stop = run_stop(None, dir.path()).unwrap();
        // A stop left from an earlier session is cleared, so the run does not end at once.
        assert!(!stale.exists());
        assert!(!stop.is_stopped());
        let cancel = cancel_on(&stop);
        assert!(!cancel.is_set());
        // `makingrest stop` writes the file, and both the run and its commands see it.
        fs::write(&stale, "stop\n").unwrap();
        assert!(stop.is_stopped());
        assert!(cancel.is_set());
    }

    #[test]
    fn run_ids_are_plain_names() {
        assert!(valid_run_id("20261207T143100Z-3f2a"));
        assert!(!valid_run_id("../secrets"));
        assert!(!valid_run_id(""));
    }

    #[test]
    fn images_become_data_urls_with_labels() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("shot.PNG");
        fs::write(&png, [1u8, 2, 3]).unwrap();
        let image = load_image(&png).unwrap();
        assert_eq!(image.url, "data:image/png;base64,AQID");
        assert!(image.label.ends_with("(3 bytes)"));
        let txt = dir.path().join("notes.txt");
        fs::write(&txt, "x").unwrap();
        assert!(load_image(&txt).is_err());
    }
}
