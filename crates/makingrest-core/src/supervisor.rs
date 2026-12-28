//! The supervisor: the agent loop driven by a goal contract.
//!
//! The model gets the Phase 1 tools plus `verify` (run the checks now) and `memory_note`
//! (save a note). When the run has desktop access, it also gets the desktop tools from
//! `crate::desktop`, and their screenshots are shown to the model in the next message. Its `finish` call is only a claim: the supervisor reruns every check,
//! and when they pass a finish audit in a fresh context (`crate::finish_audit`) matches
//! everything the goal asks for to a result of the run. Only then does the run end as
//! verified. A run with no checks, or with something only the person can confirm, ends as
//! needing review. An executor's run has no audit: its planner looks at the work.
//!
//! Along the way the supervisor:
//!
//! * writes failures to memory in the step that sees them, links the next attempts to
//!   them, and writes a lesson when a fix works (docs/memory-v2.md, Capture);
//! * briefs the model before risky or repeated actions and cross checks memory against
//!   what happened (Cross checking);
//! * refuses identical repeats of approaches memory is confident do not work (Forbid);
//! * watches the stuck signals and climbs the escalation ladder (Never stuck);
//! * takes a checkpoint when the run starts and each time a check passes, with an
//!   optional git commit;
//! * compacts the conversation at a token limit, flushing memory first and guarding
//!   against compacting over and over;
//! * saves its state to the task store after every step and logs every message it adds,
//!   so `resume_run` can rebuild the run after a kill;
//! * runs visual checks itself, from a capture or an image file, with a reference diff, a
//!   judge model, or both;
//! * adds the screen to stuck detection, so a run whose files and screen both stay the
//!   same is seen as making no progress;
//! * stops at the start of the next step, or before the next desktop action, when the
//!   person presses the stop hotkey or runs `makingrest stop`.

use crate::agent::{Budget, GoalImage, complete_with_retry};
use crate::delegate::{
    self, ASK_TOOL, DEFAULT_EXECUTOR_STEPS, DELEGATE_TOOL, Delegation, EXECUTOR_ONLY, ExecutorLog,
    PLAN_TOOL, PLANNER_QUESTIONS, PlanStep, Report, StepStatus,
};
use crate::desktop::{DesktopSession, DesktopSettings, ScreenImage};
use crate::draft::Draft;
use crate::eventlog::{Event, EventKind, EventLog, EventLogError};
use crate::finish_audit::{self, Audit, Catalog, NEEDS_PERSON};
use crate::inbox;
use crate::memory_glue::{
    self, ACTION_CHARS, BRIEF_RECORDS, CARRY_HEADER, CARRY_HEADER_EMPTY, CARRY_TOKENS,
    CaptureState, CarryInput, Ctx, GOAL_RECORDS, GOAL_TOKENS, LEARNED_AFTER, MemoryCapture,
    ModelReflector, PULL_RECORDS, PULL_TOKENS, STEP_RECORDS, TOUCHED_STEPS, bare_task, carry_block,
    curate_checkpoint, curate_run_end, injected_event, memory_note,
};
use crate::parallel::{
    self, COLLECT_TOOL, ExecutorLaunch, Follower, Job, JobExecutor, Launcher, MAX_PARALLEL,
    PARALLEL_TOOL, STATUS_TOOL,
};
use crate::prompt_memo::{self, ScreenInput, Stable, StableInputs};
use crate::replay::{
    GAME_BRIEF_AGAIN, drop_game_briefs, is_game_brief, png_data_url, replay, unanswered_calls,
};
use crate::stuck::{EXECUTOR_LADDER, Ladder, Rung, StuckConfig, StuckSignal, StuckState};
use crate::tokens::{compaction_threshold, estimate_request};
use crate::usage::{TokenTotals, totals_from_events};
use crate::worktree::{file_hash, largest_since, newest_change, tree_hash, tree_size};
use makingrest_control::StopSignal;
use makingrest_goal::{
    CheckUpdate, GoalContract, Proof, Requirement, RequirementStatus, RunStatus, StoreError,
    TaskStatus, TaskStore, Verdict, Verifier, add_worktree, apply_patch, changed_files,
    commit_checkpoint, diff as git_diff, diff_commits, init_repo, is_git_repo, patch_is_applied,
    remove_worktree, repo_root, rollback_to, run_verifier, snapshot,
};
use makingrest_memory::Verdict as AttemptVerdict;
use makingrest_memory::{
    ActionDescriptor, ActionKind, Attempt, Briefing, Captured, CrossCheck, DebriefInput, Evidence,
    FailureCapture, FeedbackMap, Fingerprint, FixOutcome, GAME_BRIEF_TOKENS, GameBrief, Ledger,
    MemoryError, MemoryStore, ObservedOutcome, Pattern, PlatformTag, PredictionOutcome, ReTarget,
    RecordBody, RecordId, RecordKind, Scope, Source, Stance, TargetMemory, advice_matches,
    apply_feedback, capture_failure, detect_patterns, error_signature, fingerprint,
    format_attempts, no_effect_fingerprint, parse_attempts, pattern_advice, program_of, redact,
    write_lesson,
};
use makingrest_memory::{
    BRIEFING_HEADER, BriefingItem, Card, InjectionPhase, MEMORY_FRAMING, Origin, Query, RecordMeta,
    Rendered, RunBudget, SqliteStore, run_cap, stance_for,
};
use makingrest_models::{
    ContentPart, Message, ModelProvider, ModelRequest, Role, ToolCall, ToolSpec,
};
use makingrest_perception::{DEFAULT_THRESHOLD, Frame, VisualCheck, VisualJudge, run_visual_check};
use makingrest_tools::{ToolContext, Toolbox, resolve_in_workdir};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

type CoupledPairs = Vec<(Vec<String>, Vec<String>)>;

pub const VERIFY_TOOL: &str = "verify";
pub const UPDATE_CHECK_TOOL: &str = "update_check";
pub const NOTE_TOOL: &str = "memory_note";
pub const SEARCH_TOOL: &str = "memory_search";
/// Claims the finish audit sends back for more work before the person is asked instead.
const AUDIT_REJECTIONS: u32 = 2;
/// Audits made without a claim, because every check passed.
const EARLY_AUDITS: u32 = 2;
/// Most characters of evidence shown to the audit, and most pictures.
const AUDIT_CHARS: usize = 60_000;
const AUDIT_PICTURES: usize = 2;
/// What the model is told when the audit found something unproven.
const SHOW_IT: &str = "Do what is left, then show each of these with a result from after your last file change: a command that succeeds, log output, a screenshot, or a test of the real thing, whichever it needs. Commands an executor ran count. Edits, notes, and your summary are not evidence. If one cannot be done or shown here, call finish again and say why: the person then decides.";
/// After this many replies in a row with no tool call, the run ends.
const MAX_IDLE_REPLIES: u32 = 2;
/// Replies in a row cut off at the output token limit before the run ends: the first, and
/// the one adjusted try after it.
const MAX_TRUNCATED_REPLIES: u32 = 2;
const NUDGE: &str = "Your last reply had no tool call. Use a tool to make progress, or call finish with a short summary if you believe the goal is met.";
/// Sent after a plain reply to the person, so the next model call has a user turn to answer.
/// The nudge, with what the model just wrote when it said what it meant to do next, since
/// a reply with no tool call is most often a step announced and not taken.
fn nudge(text: &str) -> String {
    let said = flatten(text.trim(), 200);
    if said.is_empty() {
        NUDGE.to_string()
    } else {
        format!(
            "{NUDGE} You wrote: \"{said}\". If that names your next step, make that tool call now."
        )
    }
}

const CHAT_NUDGE: &str = "Carry on with the goal. Use a tool to make progress, or call finish with a short summary if it is met.";
/// Most characters of an action or check quoted in a memory briefing's heading, so the
/// heading does not eat the step budget.
const HEADING_CHARS: usize = 100;
/// Paths remembered for the first touch trigger. Older ones drop first.
const TOUCHED_MAX: usize = 200;
/// A record shown in a briefing is not shown again for this many steps.
const BRIEFING_REPEAT_STEPS: u32 = 10;
/// Same normalized action within this many recent actions counts as repeated.
const RECENT_ACTIONS: usize = 20;
/// Memory is consolidated every this many steps, as well as at the start and after each
/// passed check.
const CONSOLIDATE_EVERY: u32 = 50;
/// Messages from the person kept for the brief after a reset, newest last.
const PERSON_MESSAGES_KEPT: usize = 5;
/// Most characters of one such message quoted in the brief.
const PERSON_MESSAGE_CHARS: usize = 1_500;
/// Thrash guard: this many compactions within `THRASH_WINDOW` steps stops the run.
const THRASH_LIMIT: usize = 3;
const THRASH_WINDOW: u32 = 10;
/// Open failures tracked at once. The oldest are dropped from the working list when a
/// new one arrives; their memory records stay in the store. Without a cap a long run of
/// distinct failing commands grows the compaction brief until compacting cannot free
/// enough room.
const MAX_OPEN_FAILURES: usize = 20;
/// Open failures, and attempts per failure, that a compaction brief lists.
const BRIEF_FAILURES: usize = 8;
const BRIEF_ATTEMPTS: usize = 3;
/// Most characters of the model's last reasoning quoted in the brief after a reset.
const BRIEF_REASONING_CHARS: usize = 4_000;
const REASONING_CUT: &str = "[... earlier reasoning left out ...]\n";
/// Output from a check kept in the log and shown to the model.
const CHECK_OUTPUT_LOGGED: usize = 4_000;
const CHECK_OUTPUT_SHOWN: usize = 1_500;
/// Screenshots kept in the conversation. Older ones are replaced by a short note, so a
/// long desktop session does not fill the context with images.
const KEEP_SCREENSHOTS: usize = 3;
/// How many screenshots past `KEEP_SCREENSHOTS` build up before older ones are dropped.
/// Dropping one edits earlier history, which restarts the provider's prompt cache and
/// makes the reasoning sent back after it invalid, so it is done in batches rather than
/// one screenshot at every step.
const SCREENSHOT_BATCH: usize = 8;
/// Marks the runtime messages that carry screenshots.
pub const SCREENSHOT_MARK: &str = "[screenshot]";
const SCREENSHOT_DROPPED: &str = "[an older screenshot was removed to save context]";
/// Sent when a reply hit the output token limit.
const TRUNCATED: &str = "Your last reply was cut off at the output token limit, so its tool calls were not run: their arguments may be incomplete. Make smaller calls, for example write a large file in several parts with write_file and edit_file, and keep the text around them short.";
const NOT_RUN_TRUNCATED: &str = "not run: the reply was cut off at the output token limit, so these arguments may be incomplete";
const INTERRUPTED: &str = "interrupted: the run was stopped before this call returned, so its effect is unknown. Check the state before relying on it.";

/// Options saved with the run, so a resume uses the same ones.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SupervisorSettings {
    /// The project's display name.
    pub project: String,
    /// The project id memory uses for this run's records (see `ProjectIdentity`). Runs
    /// saved before memory v2 have none, and keep using `project` as their scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Which memory capture signals are on.
    #[serde(default)]
    pub memory: MemoryCapture,
    /// Compact when the conversation reaches this many tokens (already reduced for the
    /// model's window, see `tokens::compaction_threshold`).
    pub compact_at_tokens: usize,
    pub verify_timeout_secs: u64,
    /// Commit the working tree at each checkpoint, which also enables rollback.
    pub git_checkpoints: bool,
    /// How the caller built the model, such as `openrouter:minimax/minimax-m4`. The
    /// supervisor only stores it, so a resume can build the same model again.
    #[serde(default)]
    pub model_spec: Option<String>,
    /// Longest a single shell command may run. Stored for the same reason.
    #[serde(default = "default_shell_timeout")]
    pub shell_timeout_secs: u64,
    /// The desktop scope, when the run may see or control windows. Stored so a resume
    /// gets the same scope; the caller still builds the desktop itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<DesktopSettings>,
    /// The model that judges visual checks, as a spec, when it is not the run's model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_spec: Option<String>,
    /// The model's context window in tokens, when known. Used to show how full the
    /// conversation is and to set memory's run cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<usize>,
    /// Whether the model was given the research tools. The caller builds the toolbox;
    /// this records the choice.
    #[serde(default = "default_research")]
    pub research: bool,
    /// The executor model as a spec, when the run's model plans and hands the work to
    /// another model. Stored so a resume builds the same executor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_spec: Option<String>,
    /// Most steps one handed off piece of work may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_max_steps: Option<u32>,
    /// Set on an executor's run: the planner's run and which piece of work this is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_of: Option<ExecutorOf>,
    #[serde(skip)]
    pub stuck: StuckConfig,
    /// The run's folder in the state folder, where goal images are kept. Not stored: the
    /// caller sets it from the state folder and the run id.
    #[serde(skip)]
    pub run_dir: Option<PathBuf>,
    /// Game-cheat workbench guidance and mode. None for runs that predate the workbench.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workbench: Option<makingrest_wbcore::WorkbenchSettings>,
    /// The game profile selected for this run, when the person picked one. None means
    /// auto-detect from the first probed target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_id: Option<String>,
    /// The selected game's install folder, readable by every planner and executor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_dir: Option<PathBuf>,
    /// Path to binary.db for the target memory read model. Not stored; the caller sets
    /// it from the state folder on every start and resume.
    #[serde(skip)]
    pub binary_db: Option<PathBuf>,
    /// How much the run may add to the working folder.
    #[serde(default)]
    pub disk: DiskBudget,
}

/// How much a run may add to its working folder before the model is told, and before the
/// run is paused. A run that writes dumps, captures, or archives in a loop can otherwise
/// fill a drive. 0 turns a limit off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskBudget {
    pub warn_bytes: u64,
    pub stop_bytes: u64,
}

pub const GIB: u64 = 1024 * 1024 * 1024;

impl Default for DiskBudget {
    fn default() -> Self {
        Self {
            warn_bytes: 5 * GIB,
            stop_bytes: 50 * GIB,
        }
    }
}

impl DiskBudget {
    /// From gigabyte settings, with the defaults where none is set.
    pub fn from_gb(warn: Option<u64>, stop: Option<u64>) -> Self {
        let default = Self::default();
        Self {
            warn_bytes: warn.map_or(default.warn_bytes, |gb| gb.saturating_mul(GIB)),
            stop_bytes: stop.map_or(default.stop_bytes, |gb| gb.saturating_mul(GIB)),
        }
    }
}

/// What the planner is told about a handoff that ran out of steps.
fn split_hint(outcome: &str) -> &'static str {
    if outcome == "step_budget" {
        "It ran out of steps, so the piece was too big: split it, and hand out the first part with what this run got done."
    } else {
        ""
    }
}

/// The context prefix of a memory fact about files that change together.
const COUPLED: &str = "files that change together:";

/// The files or folders an executor's goal says it owns, from the area line the runtime
/// adds to its task.
fn goal_area(goal: &str) -> Vec<String> {
    for marker in [
        "Your area is: ",
        "This step's area is: ",
        "You own only these files and folders: ",
    ] {
        if let Some(at) = goal.find(marker) {
            let rest = &goal[at + marker.len()..];
            let end = rest
                .find(". ")
                .or_else(|| rest.find(".\n"))
                .unwrap_or(rest.len());
            return rest[..end]
                .trim_end_matches('.')
                .split(", ")
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect();
        }
    }
    Vec::new()
}

/// Characters of the plan's brief kept and sent to each executor.
const PLAN_BRIEF_CHARS: usize = 3_000;

/// Finished handoffs listed in each executor's team brief, newest last.
const TEAM_BRIEF_DONE: usize = 8;
/// Characters of a handoff's report kept for the team brief.
const TEAM_SUMMARY_CHARS: usize = 240;

/// A handoff this close in words to one that failed is refused once, and for good after
/// its one retry failed too.
const REPEAT_JACCARD: f64 = 0.8;

/// The last warning comes with this many steps left.
const BUDGET_LAST_STEPS: u32 = 3;
/// Progress this many steps before the budget runs out earns an executor its extension.
const PROGRESS_WINDOW: u32 = 5;

/// The disk budget is measured every this many steps.
const DISK_CHECK_EVERY: u32 = 5;
/// Most files the disk measure looks at.
const DISK_FILES_MAX: usize = 200_000;

/// What a planner said when it checked in on an executor: go on (`Some(true)`) or stop
/// (`Some(false)`), or `None` when its answer opens with neither; the steps it named after
/// CONTINUE; and its words on what to do next.
fn read_check_in(answer: &str) -> (Option<bool>, Option<u32>, Option<String>) {
    let answer = answer.trim_start();
    // Planners often open with bold or a heading.
    let bare = answer.trim_start_matches(['*', '#', '_', '`', ' ']);
    let head: String = bare.chars().take(40).collect::<String>().to_uppercase();
    let verdict =
        if head.starts_with("STOP") || (head.contains("STOP") && !head.contains("CONTINUE")) {
            Some(false)
        } else if head.contains("CONTINUE") {
            Some(true)
        } else {
            None
        };
    let named = head
        .split(|c: char| !c.is_ascii_digit())
        .find(|d| !d.is_empty())
        .and_then(|d| d.parse::<u32>().ok())
        .filter(|_| verdict == Some(true));
    let rest = ["CONTINUE", "Continue", "continue"]
        .iter()
        .find_map(|word| bare.strip_prefix(word))
        .unwrap_or(bare);
    let guidance = rest
        .trim_start_matches(|c: char| {
            c.is_ascii_digit() || matches!(c, ':' | '.' | ',' | '-' | ' ' | '\n' | '*' | '_')
        })
        .trim()
        .to_string();
    (verdict, named, (!guidance.is_empty()).then_some(guidance))
}

/// Where an executor's run belongs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutorOf {
    /// The planner's run id.
    pub run: String,
    /// Which handed off piece of work this is, counted from 1.
    pub number: u32,
    /// The planner's model spec, which answers the executor's questions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planner: Option<String>,
}

fn default_shell_timeout() -> u64 {
    120
}

fn default_research() -> bool {
    true
}

/// How a supervised run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Every check passed, and the finish audit matched everything the goal asks for to
    /// evidence. `summary` is the model's claim, or a note from the runtime.
    Verified {
        summary: String,
    },
    /// An executor called finish on work with no checks. Its planner looks at the result.
    Finished {
        summary: String,
    },
    /// The model called finish, but nothing proves all of what the goal asks for. `report`
    /// is written for the person, who accepts the run or resumes it.
    NeedsReview {
        report: String,
    },
    StepBudgetExhausted,
    WallClockExhausted,
    ModelStopped {
        last_text: String,
    },
    ModelFailed {
        message: String,
    },
    /// The ladder reached its last rung. `report` is written for a person.
    Stuck {
        report: String,
    },
    /// Compaction could not bring the conversation under the limit, or kept repeating.
    ContextExhausted {
        tokens: usize,
        detail: String,
    },
    /// The person pressed the stop hotkey or ran `makingrest stop`.
    Stopped {
        reason: String,
    },
}

impl Outcome {
    pub fn label(&self) -> &'static str {
        match self {
            Outcome::Verified { .. } => "verified",
            Outcome::Finished { .. } => "finished",
            Outcome::NeedsReview { .. } => "needs_review",
            Outcome::StepBudgetExhausted => "step_budget",
            Outcome::WallClockExhausted => "wall_clock",
            Outcome::ModelStopped { .. } => "model_stopped",
            Outcome::ModelFailed { .. } => "model_failed",
            Outcome::Stuck { .. } => "stuck",
            Outcome::ContextExhausted { .. } => "context_exhausted",
            Outcome::Stopped { .. } => "stopped",
        }
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            Outcome::Verified { summary } | Outcome::Finished { summary } => Some(summary),
            Outcome::ModelStopped { last_text } => Some(last_text),
            Outcome::ModelFailed { message } => Some(message),
            Outcome::Stuck { report } | Outcome::NeedsReview { report } => Some(report),
            Outcome::ContextExhausted { detail, .. } => Some(detail),
            Outcome::Stopped { reason } => Some(reason),
            Outcome::StepBudgetExhausted | Outcome::WallClockExhausted => None,
        }
    }

    pub fn run_status(&self) -> RunStatus {
        match self {
            Outcome::Verified { .. } => RunStatus::Verified,
            Outcome::Finished { .. } => RunStatus::Finished,
            Outcome::NeedsReview { .. } => RunStatus::NeedsReview,
            Outcome::Stuck { .. } => RunStatus::Stuck,
            Outcome::ModelFailed { .. } => RunStatus::Failed,
            Outcome::StepBudgetExhausted
            | Outcome::WallClockExhausted
            | Outcome::ModelStopped { .. }
            | Outcome::ContextExhausted { .. }
            | Outcome::Stopped { .. } => RunStatus::Stopped,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisedReport {
    pub outcome: Outcome,
    /// Model calls across every session of the run.
    pub steps: u32,
    pub tool_calls: u32,
    /// Wall clock time across every session.
    pub elapsed: Duration,
}

#[derive(Debug)]
pub enum SupervisorError {
    Log(EventLogError),
    Store(StoreError),
    Memory(MemoryError),
    Setup(String),
}

impl fmt::Display for SupervisorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SupervisorError::Log(e) => write!(f, "{e}"),
            SupervisorError::Store(e) => write!(f, "{e}"),
            SupervisorError::Memory(e) => write!(f, "{e}"),
            SupervisorError::Setup(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for SupervisorError {}

impl From<EventLogError> for SupervisorError {
    fn from(e: EventLogError) -> Self {
        SupervisorError::Log(e)
    }
}

impl From<StoreError> for SupervisorError {
    fn from(e: StoreError) -> Self {
        SupervisorError::Store(e)
    }
}

impl From<MemoryError> for SupervisorError {
    fn from(e: MemoryError) -> Self {
        SupervisorError::Memory(e)
    }
}

/// What the supervisor works with. The caller owns all of it.
pub struct Services<'a> {
    pub model: &'a mut dyn ModelProvider,
    pub tools: &'a Toolbox,
    pub ctx: &'a ToolContext,
    pub log: &'a mut dyn EventLog,
    pub tasks: &'a mut TaskStore,
    pub memory: &'a mut SqliteStore,
    /// Screen capture and control, when the run has a desktop scope.
    pub desktop: Option<&'a mut DesktopSession>,
    /// Judges visual checks. Without one, checks that need a judge fail with a reason.
    pub judge: Option<&'a mut dyn VisualJudge>,
    /// The model for memory reflection at run end, when `reflect_model` names one.
    /// Without it the run's own model is used.
    pub reflector: Option<&'a mut dyn ModelProvider>,
    /// Stops the run at the start of the next step when it fires.
    pub stop: Option<StopSignal>,
    /// The executor, when the run's model plans and hands the work to another model.
    /// `settings.executor_spec` records which one.
    pub executor: Option<&'a mut dyn ModelProvider>,
    /// The planner, when this run is an executor's. It answers `ask_planner` and is asked
    /// on the stuck ladder.
    pub planner: Option<&'a mut dyn ModelProvider>,
    /// Starts executor runs in their own processes, so a planner can hand out work side
    /// by side with `delegate_parallel`.
    pub launcher: Option<&'a dyn Launcher>,
}

/// An action that failed and has not been fixed yet, with what was tried since.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct OpenFailure {
    /// The action's description, such as `shell: cargo build` or `verify #1: cargo test`.
    key: String,
    record: u64,
    fingerprint: String,
    /// Event log entry of the most recent failure.
    seq: u64,
    attempts: Vec<TriedAction>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct TriedAction {
    key: String,
    description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Forbidden {
    key: String,
    description: String,
    record: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct RecentAction {
    step: u32,
    key: String,
    description: String,
    ok: bool,
}

/// Everything the supervisor needs to carry across a kill. Saved after every step.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct RunState {
    open_failures: Vec<OpenFailure>,
    forbidden: Vec<Forbidden>,
    ladder: Ladder,
    stuck: StuckState,
    /// The planner's record of failed visual probes when this executor's run started. The
    /// planner takes in what the run added to it. See `VisualGuard::absorb`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    visual_seed: Option<crate::stuck::VisualGuard>,
    recent: VecDeque<RecentAction>,
    /// (record id, step) for records shown in a briefing.
    shown: Vec<(u64, u32)>,
    /// Steps at which the conversation was compacted.
    compactions: Vec<u32>,
    idle_replies: u32,
    /// Every action this run has tried and how it went. This is what stops a loop: the
    /// third identical attempt is refused with the reason, and the loop shapes read from
    /// it name the way out.
    ledger: Ledger,
    /// What memory showed and whether it helped, by record id.
    feedback: FeedbackMap,
    /// Tokens spent so far, kept here too so they survive a resume.
    tokens: TokenTotals,
    /// Memory capture: scratch notes, pending wins, and what the signals need to see.
    capture: CaptureState,
    /// Memory tokens injected in this run, against the run cap.
    budget: RunBudget,
    /// Records on the project card, which is in the system message for the whole run.
    in_card: Vec<u64>,
    /// Paths the run's tools have touched, with the step of the latest touch.
    touched: Vec<(String, u32)>,
    /// The open criterion the last check run saw, 0 before the first.
    criterion: u32,
    /// The last few messages the person sent, so a compaction or fresh start keeps what
    /// they asked for.
    person_messages: Vec<String>,
    /// The visual stages the person's messages brought in, beyond what the goal calls for.
    /// See `delegate::visual_stages_of`. Kept here so a resume has them though the messages
    /// are gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    visual_follow_up: Option<bool>,
    /// The planner's plan, when the run has an executor.
    plan: Vec<PlanStep>,
    /// Each piece of work handed to the executor, oldest first.
    delegations: Vec<Delegation>,
    /// The handoffs that went out in the background, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    jobs: Vec<Job>,
    /// Questions this executor run asked the planner with `ask_planner`.
    planner_questions: u32,
    /// This executor's checks, by number, that passed before it had done anything. Such a
    /// check shows nothing about the work, so it does not count until it is changed.
    #[serde(default)]
    passed_at_start: Vec<u32>,
    /// Claims the finish audit has sent back since the person last said something.
    audit_rejections: u32,
    /// What the last finish audit found the person asked for that no requirement covers
    /// and nothing shows. The requirements themselves are in the task store.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    audit_missing: Vec<String>,
    /// Audits made without a claim since then.
    early_audits: u32,
    /// Records already put in front of the model in this conversation. A briefing does
    /// not show them again until a compaction starts the conversation over.
    #[serde(default)]
    briefed: Vec<u64>,
    /// Bytes in the working folder when the run started, and when (ms since the epoch).
    #[serde(default)]
    disk_start: Option<(u64, u64)>,
    /// The model was told the run passed the disk warning.
    #[serde(default)]
    disk_warned: bool,
    /// The last step that changed files or the screen, or saw a check pass.
    #[serde(default)]
    last_progress: u32,
    /// The executor run was given its one extension of the step budget.
    #[serde(default)]
    budget_extended: bool,
    /// The resolved tool profile for the run, updated as the target becomes known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_profile: Option<makingrest_wbcore::ToolProfile>,
    /// A stable key for the profile, so auto-detection only injects real changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_profile_key: Option<String>,
    /// The short profile note kept across compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile_note: Option<String>,
    /// Step budget warnings already given, by steps left when given.
    #[serde(default)]
    budget_warned: Vec<u32>,
    /// Files this executor run changed, for ticking its plan off as it works.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    plan_changed: Vec<String>,
    /// An executor's replies since it last marked its plan.
    #[serde(default)]
    replies_since_mark: u32,
    /// The planner's hands-on calls refused since its last handoff.
    #[serde(default)]
    hands_on_refused: u32,
    /// Times this executor's planner checked in at the end of its step budget.
    #[serde(default)]
    check_ins: u32,
    /// The step budget this executor run was handed, before any check-in added to it.
    #[serde(default)]
    first_budget: u32,
    /// Times this executor's planner let it go on when the stuck ladder would end it.
    #[serde(default)]
    stuck_check_ins: u32,
    /// Failed handoffs a near copy was already refused against once.
    #[serde(default)]
    repeats_refused: Vec<u32>,
    /// What every executor is told about the project before its step.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    plan_brief: String,
    /// Phases (0 for none) a lone handoff was already sent back for once, to be split
    /// side by side.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lone_refused: Vec<u32>,
    /// Handoffs refused in a row as too vague. After `VAGUE_REFUSALS` the next one goes
    /// out as it is: a model that cannot give the fields asked for sent the same handoff
    /// back nineteen times rather than add them.
    #[serde(default)]
    vague_streak: u32,
    /// The game and target currently active in this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    game_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    game_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_hash: Option<String>,
    /// The game brief as last shown, at its full budget, and the game:target key it was
    /// shown for. Only compared with the store's: a reset or resume renders it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    game_brief: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    game_brief_key: Option<String>,
}

impl RunState {
    /// Keys the failed visual probes, and an executor's seed of them, to the current target,
    /// so guesses rejected for one binary never refuse probes of another. See
    /// `VisualGuard::bind_target`.
    fn bind_visual_target(&mut self) {
        let target = self.target_hash.as_deref();
        self.stuck.visual.bind_target(target);
        if let Some(seed) = &mut self.visual_seed {
            seed.bind_target(target);
        }
    }
}

/// The steps still to do in `new` that `old` did not have. Marking, reordering, or dropping
/// steps adds none.
fn added_steps<'a>(old: &'a [PlanStep], new: &'a [PlanStep]) -> impl Iterator<Item = &'a PlanStep> {
    new.iter().filter(|step| !step.settled()).filter(|step| {
        !old.iter()
            .any(|o| o.title == step.title && o.detail == step.detail && o.actions == step.actions)
    })
}

/// The system prompt for supervised runs.
pub fn supervised_system_prompt(workdir: &Path) -> String {
    system_prompt(workdir, false)
}

/// The system prompt, for a run that works with its own hands or, with `planner`, for a
/// planner that leads executors and only plans, reads, and checks.
/// The event shape for the run profile: the fields the desktop Run view and eval read.
fn profile_event(profile: &makingrest_wbcore::ToolProfile) -> Value {
    json!({
        "mode": profile.mode,
        "engine": profile.engine,
        "anti_cheat": profile.anti_cheat,
        "target_kind": profile.target_kind,
        "capabilities": profile.capabilities,
        "re_tools": makingrest_wbcore::ALL_RE_TOOLS,
        "helper_commands": profile.helper_commands,
    })
}

/// A stable digest of the profile's model-facing shape, used to avoid duplicate notes.
fn profile_key(profile: &makingrest_wbcore::ToolProfile) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}",
        profile.schema,
        profile.mode,
        profile.engine,
        profile.anti_cheat,
        profile.target_kind,
        profile.re_tools.len(),
        profile.helper_commands.join(",")
    )
}

/// The profile at the start of a new or pre-profile run: the stored profile when present,
/// else a fallback resolved from the workbench mode and menu settings.
fn initial_profile(
    workbench: Option<&makingrest_wbcore::WorkbenchSettings>,
    allow_control: bool,
) -> Option<makingrest_wbcore::ToolProfile> {
    let wb = workbench?;
    if let Some(profile) = &wb.profile {
        return Some(profile.clone());
    }
    Some(makingrest_wbcore::resolve(
        &makingrest_wbcore::ProfileInputs {
            mode: wb.mode,
            engine: None,
            anti_cheat: None,
            preferred_mode: None,
            target_kind: None,
            menu_template: wb.menu_template.is_some(),
            visual_goal: false,
            allow_control,
        },
    ))
}

/// Resolves run choices and the selected game's persisted facts into profile inputs.
/// Session and target facts discovered later are folded in by the supervisor.
pub fn profile_inputs(
    memory: &SqliteStore,
    mode: makingrest_wbcore::Mode,
    game_id: Option<&str>,
    menu_template: bool,
    visual_goal: bool,
    allow_control: bool,
) -> makingrest_wbcore::ProfileInputs {
    let mut inputs = makingrest_wbcore::ProfileInputs {
        mode,
        menu_template,
        visual_goal,
        allow_control,
        ..makingrest_wbcore::ProfileInputs::default()
    };
    if let Some(gid) = game_id.filter(|g| !g.eq_ignore_ascii_case("none") && !g.is_empty())
        && let Ok(Some(game)) = memory.game_profile(gid)
    {
        if let Some(engine) = game
            .engine
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            inputs.engine = Some(makingrest_wbcore::EngineFamily::parse(engine));
        }
        if let Some(anti_cheat) = game.anti_cheat.as_deref() {
            inputs.anti_cheat = makingrest_wbcore::AntiCheatClass::parse(anti_cheat);
        }
        if let Some(preferred) = game.preferred_mode.as_deref() {
            inputs.preferred_mode = preferred.parse::<makingrest_wbcore::Mode>().ok();
        }
    }
    inputs
}

/// The game selection inherited by an executor. An explicit `none` is meaningful: it
/// disables target auto-detection in the child instead of silently re-enabling it.
fn executor_game_id(configured: Option<&str>, detected: Option<String>) -> Option<String> {
    if configured.is_some_and(|id| id.eq_ignore_ascii_case("none")) {
        Some("none".into())
    } else {
        detected.or_else(|| configured.map(str::to_string))
    }
}

fn system_prompt(workdir: &Path, planner: bool) -> String {
    let shell = makingrest_tools::shell_name();
    let (who, how, failing) = if planner {
        (
            "You are MakingRest's planner. You lead a team of executor agents toward one goal on this computer, without a person watching. You are the team's lead engineer and its reviewer: you decide what gets built and how the work is split, you brief each executor so well that it cannot go wrong, and you check every piece before you trust it. You do none of the hands-on work yourself.",
            "File paths are relative to the working directory.",
            "hand out a fix",
        )
    } else {
        (
            "You are MakingRest, an agent working toward one goal on this computer without a person watching.",
            "Use the tools to do the work. File paths are relative to the working directory, and the file tools cannot reach outside it.",
            "keep working",
        )
    };
    format!(
        "{who}\n\n\
         Working directory: {}\n\
         Operating system: {}. The shell tool runs {shell}.\n\n\
         {how}\n\
         Calls that do not depend on each other, such as reading several files, go in one reply: the runtime runs them together. Keep the text of a reply to a line or two on what you are doing next; your work is in the calls.\n\
         The goal comes with checks that the runtime runs itself. Calling finish is a claim that the goal is met: the runtime then reruns every check, and the run only ends when they all pass. If a check fails you will see its output, and you {failing}. You can run the checks at any time with the verify tool.\n\
         When the goal comes with a list of what it asks for, finishing also takes proof: an audit that sees the goal and this run's results, but none of your reasoning, matches each item to a result from after the last file change. So test the finished work, the real thing where the goal names it, and only then call finish.\n\
         {MEMORY_FRAMING}\n\
         The runtime refuses an exact repeat of an approach that memory is confident does not work. When that happens, try something different.\n\
         When you learn something worth keeping, such as a fix that worked, a cheat fact about this game (offsets, signatures, engine, anti-cheat), a recipe step, or something that does not work, save it with memory_note. To look up what memory knows about something, such as how this project runs its tests or a game's offsets, signatures, and crashes, use memory_search.\n\
         You cannot ask the user questions in this version.",
        workdir.display(),
        std::env::consts::OS,
    )
}

/// Builds the part of the system prompt that stays the same for a whole run, and the
/// profile a fresh run starts with. It reads nothing but `inputs`, which `prompt_memo`
/// keys the result on, and facts that hold for the whole process, such as the shell.
fn stable_prompt(inputs: &StableInputs) -> Stable {
    #[cfg(test)]
    tests::STABLE_BUILDS.with(|n| n.set(n.get() + 1));
    let planner = inputs.planner;
    let mut prompt = system_prompt(Path::new(&inputs.workdir), planner);
    if let Some(dir) = &inputs.game_dir {
        prompt.push_str(&format!(
            "\nGame files directory: {}. Every planner and executor may read this folder and its files, but never write there. Use this exact path for game binaries and related files; do not search other drives or folders for the game.\n",
            Path::new(dir).display()
        ));
    }
    // Cheat workflow comes before the longer delegation and analysis instructions so the
    // planner sees the goal, exact helper commands, and build/launch/verify order first.
    if let Some(workbench) = &inputs.workbench {
        let guidance = makingrest_wbcore::prompt(workbench);
        if !guidance.is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(&guidance);
            if planner {
                prompt.push_str("\n- As planner, use `workbench` and `re_*` for read-only inspection yourself. Delegate session init, signature creation, builds, launches, memory writes, and other changes to an executor.\n");
            }
        }
    }
    prompt.push_str("\n\n");
    match &inputs.screen {
        ScreenInput::Planner {
            control,
            side_by_side,
            paired,
        } => {
            prompt.push_str(&delegate::planner_prompt(*control, *side_by_side));
            if *paired && let Some(control) = control {
                let installed = inputs
                    .workbench
                    .as_ref()
                    .and_then(crate::desktop::installed_target_of);
                prompt.push_str(&delegate::paired_planner_prompt(
                    *control,
                    installed.as_ref(),
                ));
            }
            if *side_by_side {
                prompt.push_str("\n\n");
                prompt.push_str(&parallel::background_prompt());
            }
        }
        ScreenInput::Desktop(text) => prompt.push_str(text),
        ScreenInput::None => prompt.push_str(crate::desktop::NO_SCREEN_PROMPT),
    }
    if inputs.asks_planner {
        prompt.push_str("\n\n");
        prompt.push_str(&delegate::executor_prompt());
    }
    if inputs.marks_plan {
        prompt.push_str("\n\n");
        prompt.push_str(&delegate::mark_prompt());
    }
    // Binary analysis is always on; its guidance stays byte-stable for the run.
    prompt.push_str("\n\n");
    prompt.push_str(&crate::re_profile::prompt(planner, inputs.parallel));
    Stable {
        text: prompt.into(),
        profile: initial_profile(inputs.workbench.as_ref(), inputs.profile_control),
    }
}

/// What a planner's system prompt ends with, before the card, while its executor keeps its
/// refusals.
fn guarded_section() -> String {
    format!("\n\n{}", delegate::guarded_executor_prompt())
}

/// What the system prompt has after its stable text, and before the guarded section, when
/// the work calls for `stages`.
fn stages_section(reader: delegate::StagesFor, stages: Option<bool>) -> String {
    stages.map_or_else(String::new, |visibility| {
        format!("\n\n{}", delegate::visual_stages_prompt(reader, visibility))
    })
}

/// Added to the report of an executor run the person stopped on its own.
const PERSON_STOPPED: &str = "\n\nThe person stopped this executor run while it worked; the rest of the run goes on. What it changed before it stopped is kept. Do not hand the same task out again as it was: look at what it did, then go on another way, give the work a different shape, or leave it out.";

/// Told to an executor whose handoff only reports.
const REPORT_ONLY: &str = "This handoff only reports: find out what it asks and change no files, neither the project's nor a report file of your own. Reading, building, running, and testing to find it out are fine. Your summary when you call finish is the report: what you found with the evidence for it (file and line, command output, values), what you ruled out, and what is still open. If you see the fix, describe it and leave it to the planner.";

/// Whether a handoff is to find something out and change nothing.
fn reads_only(ask: &delegate::DelegateArgs) -> bool {
    ask.report_only || ask.probe
}

/// The toolbox tools a planner has. `shell` runs only commands that only read. Anything
/// else in the toolbox, and any tool it was not offered, is refused.
const PLANNER_KEEPS: &[&str] = &[
    "finish",
    "web_search",
    "web_fetch",
    "read_file",
    "grep",
    "list_dir",
    "diff_since",
    "shell",
    "job_output",
    "job_kill",
    "git_status",
    "git_diff",
    "git_log",
    "git_show",
    "github",
];

/// The shell tool as the planner is offered it.
const PLANNER_SHELL: &str = "Run a command that only reads, to look at the project and check executors' work: Get-Content, Select-String, git status, git diff, git log, and the like. A command that writes, builds, installs, or runs the project is refused: hand that work to an executor.";

/// The workbench tool as the planner is offered it.
const PLANNER_WORKBENCH: &str = "Read workbench targets, local binaries, memory, and saved knowledge without changing the target or the project. Read-only commands are target probe, session show, db brief/find/explain/stats/stale, static inspect/disasm/xrefs/decompile/sig find, dump show, mem read/regions/modules/ptr/struct/scan/diff, mode show, payload path/verify/verify-all/list/pins, and `goal visual-status --binary <id> --feature overlay|chams|aim`, which says whether the binary's visual recipe is READY or which roles are missing or invalid. `--root driver` is refused, since it starts the driver service. Delegate session init, signature creation, builds, launches, memory writes, and every other change to an executor.";

fn planner_tool_kept(name: &str) -> bool {
    PLANNER_KEEPS.contains(&name) || name == "workbench" || name.starts_with("re_")
}

/// The workbench commands a planner may run itself. Everything that initializes a session,
/// writes memory, creates a snapshot/signature, builds, or launches is delegated. The
/// command is split as the tool splits it, so quoting cannot hide what will run.
fn planner_workbench_read_only(args: &Value) -> bool {
    let Ok(words) = makingrest_tools::workbench::split_command(str_arg(args, "command")) else {
        return false;
    };
    // Opening the driver root starts its kernel service, even for a read.
    let starts_driver = words.iter().enumerate().any(|(i, word)| {
        let root = match word.as_str() {
            "--root" => words.get(i + 1).map(String::as_str),
            other => other.strip_prefix("--root="),
        };
        root.is_some_and(|root| root.trim().eq_ignore_ascii_case("driver"))
    });
    if starts_driver {
        return false;
    }
    let command: Vec<&str> = words.iter().map(String::as_str).collect();
    matches!(
        command.as_slice(),
        ["target", "probe", ..]
            | ["session", "show", ..]
            | ["db", "brief" | "find" | "explain" | "stats" | "stale", ..]
            | ["static", "inspect" | "disasm" | "xrefs" | "decompile", ..]
            | ["static", "sig", "find", ..]
            | ["dump", "show", ..]
            | [
                "mem",
                "read" | "regions" | "modules" | "ptr" | "struct" | "scan" | "diff",
                ..
            ]
            | ["mode", "show", ..]
            | [
                "payload",
                "path" | "verify" | "verify-all" | "list" | "pins",
                ..
            ]
    ) || matches!(command.as_slice(), ["goal", "visual-status", rest @ ..] if visual_status_args(rest))
}

/// Whether `rest` is what `goal visual-status` takes: `--binary <id>` and
/// `--feature overlay|chams|aim`, each at most once. Only reads the recipe's status.
fn visual_status_args(rest: &[&str]) -> bool {
    let mut seen = Vec::new();
    let mut words = rest.iter();
    while let Some(word) = words.next() {
        let (flag, value) = match word.split_once('=') {
            Some((flag, value)) => (flag, Some(value).filter(|v| !v.is_empty())),
            None => (*word, words.next().copied()),
        };
        let Some(value) = value.filter(|v| !v.starts_with("--")) else {
            return false;
        };
        let fits = match flag {
            "--binary" => !value.trim().is_empty(),
            "--feature" => matches!(value, "overlay" | "chams" | "aim"),
            _ => false,
        };
        if !fits || seen.contains(&flag) {
            return false;
        }
        seen.push(flag);
    }
    true
}

/// Refused hands-on calls since the planner's last handoff before it is reminded, in
/// full, of what it is for.
const HANDS_ON_REMINDER: u32 = 2;

/// Replies an executor makes without marking its plan before it is shown the plan as the
/// person sees it and asked to mark where it is.
const MARK_REMINDER: u32 = 3;

/// Most files of an executor's plan whose state is taken around each of its commands.
const PLAN_FILES_WATCHED: usize = 40;
/// Times an executor's planner may let it go on after the stuck ladder would end it.
const STUCK_CHECK_INS: u32 = 2;

fn runtime_specs(with_checks: bool) -> Vec<ToolSpec> {
    let mut specs = vec![ToolSpec {
        name: NOTE_TOOL.into(),
        description: "Save a note to long term memory, or with kind scratch keep a short working note for this run only. Save such things as a fix that worked, a fact about this project or machine, a cheat fact about the active game (offset, signature, engine, anti-cheat), a build/launch/verify recipe step, or something that does not work. Notes start as claims and gain or lose confidence as later steps agree or disagree with them. Valid `kind` values: lesson, fact, failure, preference, decision, scratch. Valid `topic` values: command, layout, convention, gotcha, decision, preference, process, target, engine, anti_cheat, recipe, menu, tooling.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "kind": {"type": "string", "enum": ["lesson", "fact", "failure", "preference", "decision", "scratch"], "description": "lesson: in this situation, do this. fact: something stable about the project, game, or machine. failure: something that does not work. preference: how the person wants things done. decision: a choice with its reason. scratch: where the work stands or what to do next, kept in view for this run when the conversation is compacted, and not saved to long term memory."},
                "text": {"type": "string", "description": format!("The note, in one or two sentences. A scratch note holds at most {ACTION_CHARS} characters; send a longer one as several.")},
                "topic": {"type": "string", "enum": ["command", "layout", "convention", "gotcha", "decision", "preference", "process", "target", "engine", "anti_cheat", "recipe", "menu", "tooling"], "description": "What the note is about."},
                "scope": {"type": "string", "enum": ["project", "game", "global"], "description": "game for notes about the active game (the default when one is active), project for this workspace folder, or global for notes that hold everywhere."}
            },
            "required": ["kind", "text"],
            "additionalProperties": false
        }),
    }, ToolSpec {
        name: SEARCH_TOOL.into(),
        description: "Search long term memory for notes about something, such as a command, an error, a part of this project, or the active game's facts, offsets, signatures, recipes, and crashes. Returns a few short notes, best first.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "What to look for, in a few words."},
                "kind": {"type": "string", "enum": ["failure", "lesson", "fact", "preference", "mistake", "win", "decision"], "description": "Only notes of this kind."}
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    }];
    if with_checks {
        specs.push(ToolSpec {
            name: VERIFY_TOOL.into(),
            description: "Run the goal's open checks now and see which pass. If every check passes and the run's results show everything the goal asks for, the run ends as done.".into(),
            parameters: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        });
        specs.push(ToolSpec {
            name: UPDATE_CHECK_TOOL.into(),
            description: "Change the command of one of the goal's checks when the check itself is wrong: it is malformed and can never pass, or it is stale, because it already passed before the work or tests something that has since been renamed, moved, or dropped. The new check must still show the same thing is done. It is not for a check that fails because the work is not done. The old check, the new one, and your reason are kept in the run's history for whoever reviews it.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "check": {"type": "integer", "description": "The check's number, as in #1."},
                    "command": {"type": "string", "description": "The new command, in the shell the shell tool runs. It passes when it exits with `expect_exit`."},
                    "problem": {"type": "string", "enum": ["malformed", "stale"], "description": "malformed: it cannot pass however good the work is. stale: it no longer tests the work, or never did."},
                    "reason": {"type": "string", "description": "What is wrong with the check as it is, and why the new one shows the same thing."},
                    "expect_exit": {"type": "integer", "description": "The exit code that passes. Left out, it stays as it was."}
                },
                "required": ["check", "command", "problem", "reason"],
                "additionalProperties": false
            }),
        });
    }
    specs
}

/// What a check's open failure is kept under. Another command is another failure.
fn check_key(task: u32, verifier: &Verifier) -> String {
    format!("verify #{task}: {}", verifier.describe())
}

/// How a refusal over a handoff's checks ends.
const HAND_OUT_AGAIN: &str = "Then hand it out again.";

/// The failed handoffs a new one repeats.
struct RepeatedFailure<'a> {
    /// The latest of them.
    last: &'a Delegation,
    failures: usize,
    /// The planner was warned about one of them and a later one failed as well.
    retried: bool,
}

/// Whether an executor run ended without doing its task. One the person stopped, or that
/// never started, says nothing about the task.
fn handoff_failed(d: &Delegation) -> bool {
    d.outcome
        .as_deref()
        .is_some_and(|o| !matches!(o, "verified" | "finished" | "stopped" | "not_run"))
}

/// The failures a handoff of `task` owning `owns` repeats, or `None` when it may be handed
/// out: nothing like it failed, or it is the one retry allowed after the warning. `warned`
/// holds the numbers of the handoffs a near copy was already refused against.
fn repeated_failure<'a>(
    delegations: &'a [Delegation],
    warned: &[u32],
    task: &str,
    owns: &[String],
) -> Option<RepeatedFailure<'a>> {
    let failed: Vec<&Delegation> = delegations.iter().filter(|d| handoff_failed(d)).collect();
    let near: Vec<&Delegation> = failed
        .iter()
        .copied()
        .filter(|d| same_handoff((&d.task, &d.owns), (task, owns)))
        .collect();
    let last = *near.last()?;
    // With what those repeated in turn, so a task reworded a little each time does not
    // drift away from its first failure.
    let group: Vec<&Delegation> = failed
        .iter()
        .copied()
        .filter(|d| {
            near.iter()
                .any(|n| same_handoff((&n.task, &n.owns), (&d.task, &d.owns)))
        })
        .collect();
    let first_warned = group
        .iter()
        .map(|d| d.number)
        .filter(|n| warned.contains(n))
        .min();
    let retried = first_warned.is_some_and(|w| group.iter().any(|d| d.number > w));
    if !retried && warned.contains(&last.number) {
        return None;
    }
    Some(RepeatedFailure {
        last: if retried { group.last()? } else { last },
        failures: group.len(),
        retried,
    })
}

/// Whether two handoffs, each a task and what it owns, are nearly the same one. The same
/// words for files that do not touch are different work, as side by side tasks often are.
fn same_handoff((a, a_owns): (&str, &[String]), (b, b_owns): (&str, &[String])) -> bool {
    let keys = |owns: &[String]| -> Option<Vec<String>> {
        owns.iter().map(|p| parallel::claim_key(p)).collect()
    };
    let apart = !a_owns.is_empty()
        && !b_owns.is_empty()
        && keys(a_owns).zip(keys(b_owns)).is_some_and(|(a, b)| {
            !a.iter()
                .any(|a| b.iter().any(|b| parallel::claims_overlap(a, b)))
        });
    !apart && same_task(a, b)
}

/// Whether two tasks ask for nearly the same thing: close in words, and about the same
/// paths and numbers, which the word comparison leaves out. Which attempt a task says it
/// is does not count.
fn same_task(a: &str, b: &str) -> bool {
    let (a, b) = (
        without_attempt_numbers(asked_task(a)),
        without_attempt_numbers(asked_task(b)),
    );
    makingrest_memory::token_jaccard(&a, &b) >= REPEAT_JACCARD
        && task_specifics(&a) == task_specifics(&b)
}

/// `bare_task`, also without what the runtime adds to a handoff that comes with no
/// briefing or owns no files.
fn asked_task(task: &str) -> &str {
    let task = bare_task(task);
    let cut = [
        "\n\nYou own no files.",
        "\n\nThis handoff only reports:",
        "\n\nRead these first, all in one reply",
        "\n\nKeep this plan marked as you work",
    ]
    .iter()
    .filter_map(|m| task.find(m))
    .min()
    .unwrap_or(task.len());
    &task[..cut]
}

/// `task` without the words that only say which attempt it is, such as "Attempt 3:",
/// "(retry 2 of 5)" or "third attempt". A number that counts something stays, as in
/// "retry 3 times".
fn without_attempt_numbers(task: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for line in task.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let start = out.len();
        let mut i = 0;
        while i < words.len() {
            let before = out[start..].last().map(|w| word_core(w));
            match attempt_label(&words[i..], before.as_deref()) {
                0 => {
                    out.push(words[i]);
                    i += 1;
                }
                n => {
                    // "Retry attempt 3" is one label.
                    if before.as_deref() == Some("retry") {
                        out.pop();
                    }
                    i += n;
                }
            }
        }
    }
    out.join(" ")
}

/// How many of `words`, from the first, are a label that says which attempt this is; 0
/// when they do not start with one. `before` is the word ahead of them on the line.
fn attempt_label(words: &[&str], before: Option<&str>) -> usize {
    let core = |i: usize| words.get(i).map(|w| word_core(w)).unwrap_or_default();
    // Whether the label can end after word `i`: at the end of the line, at punctuation, or
    // before a word that leads on to the work. Otherwise the number counts what follows.
    let ends = |i: usize| {
        words[i].ends_with(|c: char| !c.is_alphanumeric() && c != '%')
            || words
                .get(i + 1)
                .is_none_or(|w| !w.starts_with(|c: char| c.is_alphanumeric() || "`'\"".contains(c)))
            || matches!(
                core(i + 1).as_str(),
                "to" | "at" | "on" | "for" | "in" | "with" | "after" | "since" | "because"
            )
    };
    let first = core(0);
    if is_ordinal(&first) {
        let named = matches!(core(1).as_str(), "attempt" | "retry" | "try");
        return if named && ends(1) { 2 } else { 0 };
    }
    let digits = |t: &str| !t.is_empty() && t.len() <= 2 && t.bytes().all(|b| b.is_ascii_digit());
    let number = |t: &str| {
        const WORDS: [&str; 10] = [
            "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        ];
        digits(t)
            || WORDS.contains(&t)
            || t.split_once('/')
                .is_some_and(|(n, of)| digits(n) && digits(of))
    };
    let joined = ["attempt", "retry"].iter().any(|m| {
        first
            .strip_prefix(m)
            .is_some_and(|rest| digits(rest.trim_start_matches(['-', '_', '#'])))
    });
    let at = if joined {
        0
    } else {
        let attempt = first == "attempt";
        // "retry: 3" is more likely a setting than a label, and so is "max retry 3".
        if !(attempt || first == "retry")
            || words[0].ends_with(|c: char| !c.is_alphanumeric() && !(attempt && c == ':'))
            || matches!(before, Some("max" | "maximum" | "set"))
        {
            return 0;
        }
        let at = match core(1).as_str() {
            "" | "no" | "number" | "nr" => 2,
            _ => 1,
        };
        if !number(&core(at)) {
            return 0;
        }
        at
    };
    if core(at + 1) == "of" && digits(&core(at + 2)) {
        return at + 3;
    }
    if core(at + 1) == "out" && core(at + 2) == "of" && digits(&core(at + 3)) {
        return at + 4;
    }
    // "Attempt 3 create it" at the start, but not "Attempt 3 connections".
    let opens = first == "attempt" && before.is_none() && !core(at + 1).ends_with('s');
    if joined || opens || ends(at) {
        at + 1
    } else {
        0
    }
}

/// "first" to "tenth", or a number like "3rd".
fn is_ordinal(word: &str) -> bool {
    const WORDS: [&str; 10] = [
        "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth",
        "tenth",
    ];
    WORDS.contains(&word)
        || ["st", "nd", "rd", "th"].iter().any(|end| {
            word.strip_suffix(end)
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
}

/// A word in lower case without the punctuation around it.
fn word_core(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

/// The paths and numbers a task names.
fn task_specifics(task: &str) -> std::collections::BTreeSet<String> {
    task.split_whitespace()
        .map(|t| word_core(t).replace('\\', "/"))
        .filter(|t| t.contains('/') || t.contains(|c: char| c.is_ascii_digit()))
        .collect()
}

/// A check that passes when `command` exits with 0.
fn exits_well(command: &str) -> Verifier {
    Verifier::Command {
        command: command.to_string(),
        expect_exit: 0,
    }
}

fn flatten(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max).collect();
        format!("{cut}...")
    }
}

/// The last `max` characters of `text`.
/// `text` on one line, cut to `max` characters.
fn clip_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut cut: String = flat.chars().take(max).collect();
    cut.push('…');
    cut
}

fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        text.to_string()
    } else {
        let kept: String = text.chars().skip(count - max).collect();
        format!("[... earlier output left out ...]\n{kept}")
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether a call starts a shell command as a background job instead of running it.
pub(crate) fn starts_job(name: &str, args: &Value) -> bool {
    name == "shell" && args["background"] == true
}

/// Identifies an exact action: the tool and its arguments, with shell commands
/// whitespace normalized and their timeout ignored. A command started in the background
/// is another action than the same command waited for.
fn approach_key(name: &str, args: &Value) -> String {
    let canonical = if name == "shell" {
        let command = args.get("command").and_then(Value::as_str).unwrap_or("");
        let mut shell =
            json!({ "command": command.split_whitespace().collect::<Vec<_>>().join(" ") });
        if starts_job(name, args) {
            shell["background"] = json!(true);
        }
        shell
    } else {
        args.clone()
    };
    let digest = Sha256::digest(format!("{name}\n{canonical}").as_bytes());
    hex(&digest[..6])
}

fn str_arg<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

/// A short readable description of a tool call. It doubles as the memory context for
/// failures of that call, so it is kept stable for the same call.
pub(crate) fn describe_call(name: &str, args: &Value) -> String {
    match name {
        // Failures are matched by this text, so a job's start must not read like a run
        // of its command.
        "shell" if starts_job(name, args) => format!(
            "start background job: {}",
            flatten(str_arg(args, "command"), 200)
        ),
        "shell" => format!("shell: {}", flatten(str_arg(args, "command"), 200)),
        "write_file" => format!(
            "write_file {} ({} bytes)",
            str_arg(args, "path"),
            str_arg(args, "content").len()
        ),
        "edit_file" => format!(
            "edit_file {}: replace \"{}\" with \"{}\"",
            str_arg(args, "path"),
            flatten(str_arg(args, "old_text"), 40),
            flatten(str_arg(args, "new_text"), 40)
        ),
        "read_file" => format!("read_file {}", str_arg(args, "path")),
        other => format!("{other} {}", flatten(&args.to_string(), 120)),
    }
}

const TEST_COMMANDS: [&str; 15] = [
    "cargo test",
    "cargo nextest",
    "npm test",
    "npm run test",
    "pnpm test",
    "yarn test",
    "pytest",
    "python -m pytest",
    "python3 -m pytest",
    "go test",
    "dotnet test",
    "mvn test",
    "gradle test",
    "ctest",
    "make test",
];

fn is_test_command(command: &str) -> bool {
    let lower = command.trim().to_ascii_lowercase();
    TEST_COMMANDS.iter().any(|t| lower.starts_with(t))
}

/// What kind of action a tool call is, for memory. None for read only tools.
/// Whether a "do not repeat" line is about this action. Such a line names a failed
/// approach, so it only helps before something like that approach: the same fingerprint,
/// or a description that shares enough words with it. A failure is held to the same test
/// unless it matched the action's fingerprint. Lessons, facts, and the like pass.
fn bears_on(item: &BriefingItem, description: &str) -> bool {
    let body = &item.record.body;
    // A failure found by its words alone can share nothing with the action but the
    // tool: `shell: ls -la` failing in PowerShell was shown before `python check.py`.
    if item.exact || (item.stance != Stance::ForbidsApproach && body.kind != RecordKind::Failure) {
        return true;
    }
    let about = format!(
        "{} {} {}",
        body.context,
        body.note,
        body.attempted_fix.as_deref().unwrap_or("")
    );
    makingrest_memory::token_jaccard(&about, description) >= BEARS_ON_JACCARD
        || makingrest_memory::token_jaccard(&body.context, description) >= BEARS_ON_JACCARD
}

/// Whether a failed tool call's output shows the model's own slip in calling it, not
/// something about the project: an argument left out, or a command the shell could not
/// parse. One executor's syntax mistakes filled memory with nine records of them.
fn own_slip(output: &str) -> bool {
    let said = what_failed(output);
    let said = said.trim_start();
    (said.starts_with("missing ") && said.contains(" argument `"))
        || said.contains("ParserError")
        || said.contains("ParseException")
        || said.contains("is not a valid statement separator")
}

/// The part of a failed call's result that says what went wrong. A tool's own error is
/// `{ok, code, message, fix, retryable}`, and only its `message` does, with its line
/// breaks back. Anything else, such as a command's output, is taken whole.
fn what_failed(output: &str) -> std::borrow::Cow<'_, str> {
    match serde_json::from_str::<Value>(output) {
        Ok(Value::Object(mut e))
            if e.get("ok") == Some(&json!(false)) && e.contains_key("code") =>
        {
            match e.remove("message") {
                Some(Value::String(message)) => message.into(),
                _ => output.into(),
            }
        }
        _ => output.into(),
    }
}

/// Whether what `job_output` returned shows a job getting on: it still runs, or it printed
/// something since the last read. The first paragraph is the job's state, and the rest is
/// its new output or a note that there is none.
fn job_moved(content: &str) -> bool {
    let (state, printed) = content.split_once("\n\n").unwrap_or((content, ""));
    state.contains(" is still running after ") || printed != "(no new output)"
}

/// The unchanged read of the same thing, counted from the first repeat, from which on it
/// gets only a note to move on rather than its text.
const REREAD_NUDGE_AT: u32 = 3;

/// Vague handoffs refused in a row before the next one goes out as it is.
const VAGUE_REFUSALS: u32 = 2;
/// Longest a working folder hash is used again without walking the folder.
const TREE_KEPT: Duration = Duration::from_secs(30);
/// Tools whose calls only read and take long enough to be worth running side by side
/// when a reply asks for several. The shell is left out: a read-only command is quick
/// in the shell kept running, and several at once would each wait for a new one. So is
/// `job_output`, which can wait and hands out each piece of output only once.
const PREFETCH_TOOLS: &[&str] = &[
    "read_file",
    "grep",
    "list_dir",
    "diff_since",
    "git_status",
    "git_diff",
    "git_log",
    "git_show",
    "web_search",
    "web_fetch",
];

/// The share of words a failure and an action must have in common for the failure's
/// "do not repeat" line to be shown before the action.
const BEARS_ON_JACCARD: f64 = 0.3;

/// Programs and cmdlets that only read, list, or print.
const READ_ONLY_PROGRAMS: &[&str] = &[
    "get-content",
    "gc",
    "cat",
    "type",
    "more",
    "head",
    "tail",
    "less",
    "get-childitem",
    "gci",
    "ls",
    "dir",
    "tree",
    "select-string",
    "sls",
    "grep",
    "rg",
    "findstr",
    "ag",
    "test-path",
    "get-item",
    "gi",
    "get-itemproperty",
    "resolve-path",
    "split-path",
    "join-path",
    "get-filehash",
    "get-acl",
    "get-location",
    "pwd",
    "gl",
    "measure-object",
    "measure",
    "select-object",
    "select",
    "where-object",
    "where",
    "?",
    "sort-object",
    "sort",
    "group-object",
    "format-table",
    "ft",
    "format-list",
    "fl",
    "format-wide",
    "out-string",
    "convertto-json",
    "convertfrom-json",
    "get-unique",
    "uniq",
    "wc",
    "cut",
    "jq",
    "file",
    "stat",
    "du",
    "df",
    "echo",
    "write-output",
    "write-host",
    "printf",
    "set-location",
    "cd",
    "sl",
    "push-location",
    "pop-location",
    "get-process",
    "ps",
    "tasklist",
    "get-service",
    "get-command",
    "gcm",
    "where.exe",
    "which",
    "whoami",
    "hostname",
    "get-date",
    "date",
    "get-volume",
    "get-psdrive",
    "env",
    "printenv",
    "true",
    "nl",
    "od",
    "xxd",
    "hexdump",
    "strings",
    "sha256sum",
    "md5sum",
    "find",
    "out-null",
    "get-member",
    "gm",
    "compare-object",
    "diff",
    "cmp",
    "get-help",
    "get-alias",
    "get-variable",
    "get-module",
    "get-ciminstance",
    "get-computerinfo",
    "systeminfo",
    "basename",
    "dirname",
    "realpath",
    "readlink",
    "tr",
    "get-itemproperty",
    "get-childitem",
    "test-json",
    "select-xml",
    "rev",
    "column",
];

/// Git subcommands that only read.
const READ_ONLY_GIT: &[&str] = &[
    "status",
    "log",
    "diff",
    "show",
    "blame",
    "branch",
    "rev-parse",
    "ls-files",
    "grep",
    "describe",
    "remote",
    "shortlog",
    "cat-file",
    "ls-tree",
    "reflog",
];

/// Whether a shell command only reads: every statement and every stage of every pipeline,
/// and of every script block and subexpression inside them, starts with a reading
/// program, nothing is redirected into a file, and no .NET method is called. Quoted text is
/// data, except a `$( )` inside double quotes, which runs. Anything the check does not
/// know counts as a change, so a command that writes is never let through as a reader.
pub(crate) fn is_read_only_command(command: &str) -> bool {
    let command = command.trim();
    if command.is_empty() {
        return false;
    }
    let bare = outside_quotes(command);
    // A redirect into a file writes; into `$null`, `/dev/null`, `nul`, or another stream
    // it does not.
    let mut redirects = bare.to_ascii_lowercase();
    while redirects.contains("> ") {
        redirects = redirects.replace("> ", ">");
    }
    for harmless in [">&1", ">&2", ">$null", ">/dev/null", ">nul"] {
        redirects = redirects.replace(harmless, " ");
    }
    if redirects.contains('>') {
        return false;
    }
    // In sh a backtick runs a command; in PowerShell it only escapes the next character.
    if !cfg!(windows) && bare.contains('`') {
        return false;
    }
    // A method call can do anything: `$f.Delete()`, `[IO.File]::WriteAllText(...)`.
    if calls_a_method(&bare) {
        return false;
    }
    block_reads(&bare, 0)
}

/// The command with what is inside its quotes blanked out, since quoted text is data. A
/// `$( )` inside double quotes runs, so it is kept, whole.
fn outside_quotes(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut quote: Option<char> = None;
    while i < chars.len() {
        let c = chars[i];
        match quote {
            None => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                }
                out.push(c);
            }
            Some(q) if c == q => {
                quote = None;
                out.push(c);
            }
            Some('"') if c == '$' && chars.get(i + 1) == Some(&'(') => {
                // Close the string, copy the subexpression through its closing
                // parenthesis as code, and open the string again after it.
                out.push_str("\" ");
                let mut depth = 0;
                while i < chars.len() {
                    let d = chars[i];
                    out.push(d);
                    if d == '(' {
                        depth += 1;
                    } else if d == ')' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    i += 1;
                }
                out.push_str(" \"");
            }
            Some(_) => out.push(' '),
        }
        i += 1;
    }
    out
}

/// Whether text calls a .NET method: `.Name(` or `::Name(`.
fn calls_a_method(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let start = if chars[i] == '.' {
            i + 1
        } else if chars[i] == ':' && chars.get(i + 1) == Some(&':') {
            i + 2
        } else {
            i += 1;
            continue;
        };
        let mut end = start;
        while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
            end += 1;
        }
        let named = end > start && !chars[start].is_ascii_digit();
        if named && chars.get(end) == Some(&'(') {
            return true;
        }
        i = end.max(i + 1);
    }
    false
}

/// The statements and pipeline stages of a piece of shell text, split only where the
/// split is its own: not inside quotes, brackets, braces, or parentheses.
fn split_stages(text: &str) -> Vec<String> {
    let mut stages = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            current.push(c);
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        let ends = depth == 0
            && (c == ';' || c == '\n' || c == '|' || (c == '&' && chars.peek() == Some(&'&')));
        if ends {
            if matches!(c, '|' | '&') && chars.peek() == Some(&c) {
                chars.next();
            }
            stages.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    stages.push(current);
    stages
}

/// The insides of the parentheses and braces at the top of a stage, which run as code of
/// their own. Square brackets are type names and indexes; groups inside them count.
fn code_groups(stage: &str) -> Vec<String> {
    let mut groups = Vec::new();
    let mut stack: Vec<char> = Vec::new();
    let mut quote: Option<char> = None;
    let mut current = String::new();
    for c in stage.chars() {
        let inside = stack.iter().any(|b| *b != '[');
        if let Some(q) = quote {
            if inside {
                current.push(c);
            }
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '(' | '{' | '[' => {
                if inside {
                    current.push(c);
                }
                stack.push(c);
                continue;
            }
            ')' | '}' | ']' => {
                let open = stack.pop();
                if stack.iter().any(|b| *b != '[') {
                    current.push(c);
                } else if matches!(open, Some('(' | '{')) {
                    groups.push(std::mem::take(&mut current));
                }
                continue;
            }
            _ => {}
        }
        if inside {
            current.push(c);
        }
    }
    groups
}

/// A stage with its parentheses, braces, and brackets, and what is inside them, removed.
fn without_groups(stage: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for c in stage.chars() {
        match c {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// Strips `$name =` or `name =` from the front of a stage: an assignment, or a key in an
/// `@{key = value}` table. What is assigned is what runs.
fn after_assignment(stage: &str) -> &str {
    let text = stage.trim_start();
    let body = text.strip_prefix('$').unwrap_or(text);
    let name_len = body
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
        .unwrap_or(body.len());
    if name_len == 0 {
        return text;
    }
    let rest = body[name_len..].trim_start();
    let rest = rest.strip_prefix(['+', '-', '*', '/']).unwrap_or(rest);
    match rest.strip_prefix('=') {
        Some(value) if !value.starts_with('=') => value,
        _ => text,
    }
}

/// Whether every stage of a piece of shell text only reads, looking inside the script
/// blocks and subexpressions it runs.
fn block_reads(text: &str, depth: usize) -> bool {
    if depth > 8 {
        return false;
    }
    let mut any = false;
    for stage in split_stages(text) {
        let stage = after_assignment(&stage).trim();
        if stage.is_empty() {
            continue;
        }
        any = true;
        // Every script block and subexpression in the stage runs, so each must read too.
        if !code_groups(stage)
            .iter()
            .all(|g| g.trim().is_empty() || block_reads(g, depth + 1))
        {
            return false;
        }
        // A value: a variable, a literal, a type, a table, or a subexpression.
        let first = stage.chars().next().unwrap_or(' ');
        if matches!(first, '$' | '[' | '@' | '"' | '\'' | '(' | '{') || first.is_ascii_digit() {
            continue;
        }
        let words: Vec<&str> = stage.split_whitespace().collect();
        let Some(first) = words.first() else {
            continue;
        };
        let program = first
            .trim_start_matches(['&', '.'])
            .trim_matches(['"', '\''])
            .to_ascii_lowercase();
        let program = program
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .trim_end_matches(".exe")
            .to_string();
        let reads = if program == "git" {
            words
                .iter()
                .skip(1)
                .find(|w| !w.starts_with('-'))
                .is_some_and(|sub| READ_ONLY_GIT.contains(&sub.to_ascii_lowercase().as_str()))
                // `git branch -d` and `git remote add` change things.
                && !words.iter().any(|w| {
                    matches!(*w, "-d" | "-D" | "-m" | "-M" | "add" | "remove" | "rm" | "set-url" | "--delete")
                })
        } else {
            READ_ONLY_PROGRAMS.contains(&program.as_str())
                // These run the block they are given, which was looked at above.
                || matches!(program.as_str(), "foreach-object" | "%" | "foreach")
        };
        if !reads || first.starts_with('&') {
            return false;
        }
        let flags: Vec<String> = words.iter().map(|w| w.to_ascii_lowercase()).collect();
        // `-exec`, `-ok`, `-delete`, and `-fprint` turn `find` into a writer.
        if program == "find"
            && flags.iter().any(|w| {
                matches!(
                    w.as_str(),
                    "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir"
                ) || w.starts_with("-fprint")
                    || w.starts_with("-fls")
            })
        {
            return false;
        }
        // `ForEach-Object Delete` calls a method on each object; only a script block,
        // which was looked at above, may follow.
        if matches!(program.as_str(), "foreach-object" | "%" | "foreach")
            && without_groups(stage)
                .split_whitespace()
                .skip(1)
                .any(|w| !w.starts_with('-'))
        {
            return false;
        }
    }
    any
}

fn classify(name: &str, args: &Value) -> Option<ActionKind> {
    match name {
        "shell" if is_test_command(str_arg(args, "command")) => Some(ActionKind::Test),
        "shell" => Some(ActionKind::Command),
        "write_file" | "edit_file" => Some(ActionKind::Edit),
        _ => None,
    }
}

/// The exit code at the start of a shell tool result (`exit code 2`). None when the
/// command timed out or ended without a code.
fn exit_code_of(content: &str) -> Option<i32> {
    content
        .strip_prefix("exit code ")?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// Why `maybe_compact` is called.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CompactMode {
    /// The check before each step. It compacts only at the size limit.
    Automatic,
    /// The person asked for it.
    Requested,
    /// The provider refused the request as too long, whatever the estimate says.
    TooLong,
}

impl CompactMode {
    /// The reason logged with the compaction.
    fn reason(self) -> &'static str {
        match self {
            CompactMode::Automatic => "token_limit",
            CompactMode::Requested => "manual",
            CompactMode::TooLong => "too_long",
        }
    }

    /// The first line of the brief.
    fn header(self) -> &'static str {
        match self {
            CompactMode::Automatic => {
                "The conversation was compacted to stay under the context limit. This brief replaces it."
            }
            CompactMode::Requested => {
                "The person asked for the conversation to be compacted. This brief replaces it."
            }
            CompactMode::TooLong => {
                "The conversation was compacted because the model provider said it was too long. This brief replaces it."
            }
        }
    }
}

/// The run's own model: the one it was started with, or one the person changed to
/// during this session.
enum ModelSlot<'a> {
    Given(&'a mut dyn ModelProvider),
    Changed(Box<dyn ModelProvider>),
}

impl<'a> std::ops::Deref for ModelSlot<'a> {
    type Target = dyn ModelProvider + 'a;
    fn deref(&self) -> &Self::Target {
        match self {
            ModelSlot::Given(m) => &**m,
            ModelSlot::Changed(m) => &**m,
        }
    }
}

impl std::ops::DerefMut for ModelSlot<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            ModelSlot::Given(m) => &mut **m,
            ModelSlot::Changed(m) => &mut **m,
        }
    }
}

/// What the finish audit found.
enum Gate {
    /// Every check passed and every requirement has evidence.
    Proven,
    /// Something the model can still do or show is left.
    Unmet(String),
    /// What is left is for the person.
    Review(String),
    /// The person stopped the run during the audit.
    Stopped,
}

/// Executors handed out together, each in its own process and copy of the repository.
struct Batch {
    /// The commit their copies were made from.
    base: String,
    /// When that was, taken before it.
    started_ms: u64,
    followers: Vec<Follower>,
}

/// What became of handing work out.
enum HandOut {
    Out(Batch),
    /// Nothing went out, and the call was answered with why.
    Refused,
    /// The person stopped the run meanwhile. The call was answered.
    Stopped,
}

/// What a batch of executors got done, once their changes were merged.
struct Settled {
    report: String,
    all_done: bool,
    numbers: Vec<u32>,
    outcomes: Vec<String>,
    /// The outcome of the first that failed on its own.
    failed: Option<String>,
}

/// A background job still to settle, with its executors as this process follows them.
struct LiveJob {
    id: String,
    followers: Vec<Follower>,
    /// The planner was told that it ended.
    told: bool,
}

impl LiveJob {
    fn ended(&self) -> bool {
        self.followers.iter().all(Follower::ended)
    }
}

struct Supervisor<'a> {
    model: ModelSlot<'a>,
    reflector: Option<&'a mut dyn ModelProvider>,
    /// The executor. With one, this run's model is the planner.
    executor: Option<&'a mut dyn ModelProvider>,
    /// The executor the person changed to during this session, used in place of
    /// `executor` from then on.
    own_executor: Option<Box<dyn ModelProvider>>,
    /// The planner, when this run is an executor's.
    planner: Option<&'a mut dyn ModelProvider>,
    launcher: Option<&'a dyn Launcher>,
    /// The background jobs still to settle. Each has its record in `state.jobs`.
    live_jobs: Vec<LiveJob>,
    /// Background executors did something since the planner last looked.
    job_news: bool,
    desktop: Option<&'a mut DesktopSession>,
    judge: Option<&'a mut dyn VisualJudge>,
    stop: Option<StopSignal>,
    /// Screenshots to show the model with the next runtime message.
    pending_images: Vec<ScreenImage>,
    /// Results of the calls in the current reply that only read, run at the same time
    /// before the reply's calls are handled in order. Keyed by call id.
    prefetched: HashMap<String, makingrest_tools::ToolResult>,
    /// The tool and arguments of the last handoff refused for what is in its fields. The
    /// planner may answer with only those to correct, and the rest is taken from here.
    refused_handoff: Option<(&'static str, Value)>,
    /// The working folder's hash, with the change counter of `checkmemo` and the time it
    /// was taken. Used again while nothing that changes things has run since.
    tree_at: Option<(u64, Instant, String)>,
    /// Screen hash seen during the current step, added to memory evidence.
    step_screen: Option<String>,
    tools: &'a Toolbox,
    ctx: &'a ToolContext,
    log: &'a mut dyn EventLog,
    tasks: &'a mut TaskStore,
    memory: &'a mut SqliteStore,
    run_id: String,
    contract: GoalContract,
    settings: SupervisorSettings,
    state: RunState,
    messages: Vec<Message>,
    /// Which of `messages` the runtime wrote and may have put game memory in, as
    /// `Replayed::runtime` has it.
    runtime_messages: Vec<usize>,
    system: Message,
    specs: Vec<ToolSpec>,
    /// Every distinct action this session has taken that worked.
    seen_actions: std::collections::HashSet<String>,
    /// This step took a successful action it had not taken before.
    step_learned: bool,
    /// What the model wrote along with the calls being handled.
    reply_text: String,
    /// Set when the last check verdict was reused instead of run. See checkmemo.
    check_reused: std::cell::Cell<bool>,
    /// In the last round of checks, all that kept them from passing was that some passed
    /// before the executor had done anything.
    only_unproven: bool,
    steps: u32,
    tool_calls: u32,
    session_start: Instant,
    prior_elapsed: Duration,
    pending_notes: Vec<String>,
    consult: Option<(String, Briefing)>,
    /// Tokens the provider reported for the last request, prompt plus reply.
    reported_tokens: usize,
    /// `read_file` arguments, with the hash of what they returned, the step the whole
    /// text was last shown, whether the last read got the short "unchanged" note, and how
    /// many times in a row they were read unchanged.
    reads: HashMap<String, (u64, u32, bool, u32)>,
    /// The model was found not to take images: none are sent for the rest of the run.
    text_only: bool,
    /// Limits the provider put on the images in one request.
    image_limit: Option<crate::quirks::ImageLimit>,
    /// Requests sent again after the provider refused their images, this step.
    image_retries: u32,
    /// Requests sent again after the provider said they were too long, this step.
    length_retries: u32,
    /// Where `model_quirks.json` lives, when the run has a state folder.
    quirks_dir: Option<PathBuf>,
    /// The step of the last trim of old output.
    trimmed_at: u32,
    /// The last message the model saw came from the person, so a plain text reply is an
    /// answer to them rather than a missed tool call.
    answering_person: bool,
    /// The id of the last call answered and whether it succeeded, so a step can tell
    /// whether a handoff earlier in the same reply went out.
    last_answer: Option<(String, bool)>,
    /// The handoff being handled was let through after vague refusals.
    vague_let_through: bool,
    scope: Scope,
    platform: PlatformTag,
    /// The project card in the system message.
    card: Card,
    /// The system prompt without the card, so the card can be rebuilt after a reset.
    base_prompt: String,
    /// Who the visual stages are worded for, None for an executor, which is never told them.
    stages_for: Option<delegate::StagesFor>,
}

/// Starts a new supervised run. Writes the run and its tasks to the task store, logs the
/// start, runs the checks once so the first failure is on record before the model acts,
/// and then drives the model until the run ends.
pub fn start_run(
    services: Services<'_>,
    run_id: &str,
    mut contract: GoalContract,
    images: &[GoalImage],
    settings: SupervisorSettings,
) -> Result<SupervisedReport, SupervisorError> {
    contract
        .validate()
        .map_err(|e| SupervisorError::Setup(e.to_string()))?;
    for check in &contract.criteria {
        if let Some(why) = makingrest_goal::syntax_problem(&check.verifier) {
            return Err(SupervisorError::Setup(format!(
                "check #{} ({}) cannot be read by the shell: {why}",
                check.id,
                check.verifier.describe()
            )));
        }
    }
    // An executor's run inside the planner's process shares the planner's folder, which the
    // planner already keeps marked as live. One in a process of its own has its own folder,
    // and the mark is how a planner that was killed finds it again.
    let child = settings.executor_of.is_some();
    if !child {
        contract.ensure_requirements();
    }
    let _live = inbox::mark_live(settings.run_dir.as_deref().filter(|dir| {
        !child
            || dir
                .file_name()
                .is_some_and(|name| name.to_string_lossy() == run_id)
    }));
    let settings_json =
        serde_json::to_value(&settings).map_err(|e| SupervisorError::Setup(e.to_string()))?;
    services.tasks.create_run(
        run_id,
        &contract,
        &services.ctx.workdir,
        &settings.project,
        services.model.name(),
        &settings_json,
    )?;
    // The planner saved its state just before the handoff, also for an executor in a process
    // of its own, so failed visual probes are not guessed again by each new executor.
    let mut state = RunState::default();
    if let Some(of) = &settings.executor_of
        && delegate::visual_goal(&contract.goal)
        && let Some(planner) = services.tasks.run(&of.run)?
        && let Ok(seed) = serde_json::from_value::<crate::stuck::VisualGuard>(
            planner.state["stuck"]["visual"].clone(),
        )
    {
        state.stuck.visual = seed.clone();
        state.visual_seed = Some(seed);
    }
    let mut sup = Supervisor::new(services, run_id, contract, settings, state);
    let image_labels: Vec<&str> = images.iter().map(|i| i.label.as_str()).collect();
    sup.event(
        EventKind::RunStarted,
        json!({
            "goal": sup.contract.goal,
            // The complete machine-readable start data lets a damaged task store be
            // rebuilt without flattening visual checks or desktop/workbench settings.
            "contract": serde_json::to_value(&sup.contract).unwrap_or(Value::Null),
            "settings": settings_json,
            "model": sup.model.name(),
            "workdir": sup.ctx.workdir.display().to_string(),
            "os": std::env::consts::OS,
            "max_steps": sup.contract.max_steps,
            "max_wall_secs": sup.contract.max_wall_secs,
            "tools": sup.specs.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
            "images": image_labels,
            "checks": sup.contract.criteria.iter().map(|c| c.description.clone()).collect::<Vec<_>>(),
            "project": sup.settings.project,
            "project_id": sup.settings.project_id,
            "compact_at_tokens": sup.settings.compact_at_tokens,
            "context_window": sup.settings.context_window,
            "research": sup.settings.research,
            "profile": sup.state.tool_profile.as_ref().map(profile_event),
            "desktop": sup.desktop.as_deref().map(|d| json!({
                "backend": d.backend(),
                "scope": d.settings().scope.approvals,
                "allow_control": d.allow_control(),
            })),
            "judge": sup.judge.as_deref().map(|j| j.name().to_string()),
            "executor": sup.executor.as_deref().map(|m| m.name().to_string()),
            "executor_of": sup.settings.executor_of,
            "game_id": sup.state.game_id,
            "game": sup.state.game_name,
            "game_dir": sup.settings.game_dir,
            "target_hash": sup.state.target_hash,
            "workbench_mode": sup.settings.workbench.as_ref().map(|w| w.mode.as_str()),
        }),
    )?;
    // An executor's plan, from its handoff, is its own plan: shown, and marked as it works.
    if sup.settings.executor_of.is_some() {
        sup.state.plan = delegate::goal_actions(&sup.contract.goal)
            .into_iter()
            .map(|action| PlanStep {
                title: action,
                detail: String::new(),
                checks: Vec::new(),
                owns: Vec::new(),
                actions: Vec::new(),
                needs: Vec::new(),
                status: StepStatus::Pending,
            })
            .collect();
        if let Some(first) = sup.state.plan.first_mut() {
            first.status = StepStatus::Running;
            sup.event(
                EventKind::Plan,
                delegate::plan_event(&sup.state.plan, "handoff"),
            )?;
        }
    }
    let goal_text = sup.goal_message()?;
    let image_files: Vec<String> = images
        .iter()
        .filter_map(|i| i.file.as_ref().map(|f| f.display().to_string()))
        .collect();
    sup.event(
        EventKind::UserMessage,
        json!({ "from": "user", "text": goal_text, "images": image_labels, "image_files": image_files }),
    )?;
    sup.messages.push(Message::user_with_images(
        goal_text,
        images.iter().map(|i| i.url.clone()).collect(),
    ));

    // The planner's run already did this upkeep for an executor's.
    let report = if child {
        Default::default()
    } else {
        sup.memory.consolidate()?
    };
    if !report.is_empty() {
        sup.event(
            EventKind::Memory,
            json!({"action": "consolidated", "report": format!("{report:?}")}),
        )?;
    }
    if !child
        && sup.settings.memory.scan_project
        && let Some(project_id) = sup.settings.project_id.clone()
    {
        let root = makingrest_memory::ProjectIdentity::resolve(&sup.ctx.workdir).root;
        if let Some(data) =
            memory_glue::maybe_scan(&mut *sup.memory, &sup.run_id, &project_id, &root)?
        {
            sup.event(EventKind::Memory, data)?;
        }
    }
    if !child && sup.settings.memory.curate != makingrest_memory::CurateLevel::Off {
        let root = sup.project_root();
        let project = sup.settings.project_id.clone();
        if let Some(data) =
            memory_glue::sweep_at_start(&mut *sup.memory, project.as_deref(), root.as_deref())?
        {
            sup.event(EventKind::Memory, data)?;
        }
    }
    if !child {
        sup.make_repo_for_checkpoints()?;
    }
    let seq = sup.log.len().saturating_sub(1);
    sup.checkpoint(None, seq)?;

    let mut early = None;
    if !sup.contract.criteria.is_empty() {
        let (changed_at, round) = sup.before_checks();
        let (all, report) = sup.verify("start", false)?;
        if all {
            early = sup.end_if_proven(
                "start",
                "Every check already passed before the first step.",
                changed_at,
                round,
            )?;
        } else {
            sup.pending_notes.push(format!(
                "Before you started, the runtime ran the checks.\n{report}"
            ));
            // A kill before the first step's save must not lose which ones passed.
            if !sup.state.passed_at_start.is_empty() {
                sup.save()?;
            }
        }
    }
    if early.is_none() {
        if !sup.card.text.is_empty() {
            let card = sup.card.clone();
            sup.state.budget.used += card.tokens;
            sup.note_injection(InjectionPhase::Start, &card.text, &card.rows)?;
        }
        let game_room = GAME_BRIEF_TOKENS.min(
            sup.settings
                .memory
                .budgets
                .start
                .saturating_sub(sup.card.tokens),
        );
        let game_tokens = sup
            .maybe_inject_game_brief(game_room)?
            .map_or(0, |brief| brief.tokens);
        let room = sup
            .settings
            .memory
            .budgets
            .start
            .saturating_sub(sup.card.tokens + game_tokens)
            .min(GOAL_TOKENS);
        let briefing = sup.goal_briefing(room, GOAL_RECORDS)?;
        if !briefing.is_empty() {
            sup.note_injection(InjectionPhase::Start, &briefing.text, &briefing.rows)?;
            sup.pending_notes.push(briefing.text);
        }
        sup.flush_notes()?;
    }
    sup.finish(early)
}

/// Continues a run from its event log and the task store. Tool calls that never got a
/// result are answered as interrupted, every check is run again (including ones that had
/// passed, since the kill may have landed mid change), and the model picks up where the
/// conversation left off. `max_steps` and `max_wall_secs` replace the stored budgets when
/// given, and either new limit is saved with the run. Both budgets count the whole run,
/// so a run that exhausted one needs a larger limit to do more work after a resume.
pub fn resume_run(
    services: Services<'_>,
    run_id: &str,
    events: &[Event],
    settings: SupervisorSettings,
    max_steps: Option<u32>,
    max_wall_secs: Option<u64>,
) -> Result<SupervisedReport, SupervisorError> {
    // A check's change is logged before it is stored, so a kill in between is made good.
    let mut late_updates = Vec::new();
    for event in events.iter().filter(|e| e.kind == EventKind::CheckUpdated) {
        if let Ok(mut update) = serde_json::from_value::<CheckUpdate>(event.data.clone()) {
            update.event_seq = event.seq;
            update.at_ms = event.at_ms;
            if services.tasks.update_check(run_id, &update)? {
                late_updates.push(update.task);
            }
        }
    }
    let record = services
        .tasks
        .run(run_id)?
        .ok_or_else(|| SupervisorError::Setup(format!("the task store has no run `{run_id}`")))?;
    // A message waiting for an ended run continues it as a follow up.
    let queued = settings
        .run_dir
        .as_deref()
        .map_or(0, |dir| inbox::pending(dir).len());
    // A run that ended done, resumed with no message, is one the person wants carried on:
    // it goes on rather than ending again as soon as its checks pass.
    let reopened =
        (record.status.is_done() || record.status == RunStatus::NeedsReview) && queued == 0;
    let carry_on = queued > 0 || reopened;
    if settings.run_dir.as_deref().is_some_and(inbox::is_live) {
        return Err(SupervisorError::Setup(format!(
            "run `{run_id}` is running right now. Send it a message with `makingrest say` instead."
        )));
    }
    let _live = inbox::mark_live(settings.run_dir.as_deref());
    let mut contract = record.contract.clone();
    if let Some(steps) = max_steps {
        contract.max_steps = steps;
    }
    if let Some(secs) = max_wall_secs {
        contract.max_wall_secs = secs;
    }
    // A run from before the ledger gets one now.
    let derived = settings.executor_of.is_none() && contract.ensure_requirements();
    let mut state: RunState = serde_json::from_value(record.state.clone()).unwrap_or_default();
    state
        .passed_at_start
        .retain(|id| !late_updates.contains(id));
    if settings.game_id.is_some() && settings.game_id != state.game_id {
        state.game_id = if settings.game_id.as_deref() == Some("none") {
            None
        } else {
            settings.game_id.clone()
        };
        state.game_name = None;
        state.target_hash = None;
        state.game_brief = None;
        state.game_brief_key = None;
    }
    for event in events {
        parallel::note_job(&mut state.jobs, &mut state.delegations, event);
    }
    if record.status == RunStatus::Stuck {
        // A person has had a look. Give the ladder a fresh start.
        state.ladder.reset();
    }
    if carry_on {
        state.audit_rejections = 0;
        state.early_audits = 0;
    }
    let mut sup = Supervisor::new(services, run_id, contract, settings, state);
    sup.update_active_target()?;
    let replayed = replay(events, &sup.system);
    sup.messages = replayed.messages;
    sup.runtime_messages = replayed.runtime;
    sup.steps = replayed.steps;
    if max_steps.is_some() || max_wall_secs.is_some() || derived {
        // Keep new limits for later resumes too.
        let stored = serde_json::to_value(&sup.contract)
            .map_err(|e| SupervisorError::Setup(e.to_string()))?;
        sup.tasks.save_contract(run_id, &stored)?;
    }
    sup.tool_calls = replayed.tool_calls;
    sup.prior_elapsed = replayed.elapsed;
    // The log is the record of what was spent. Take the totals from it, so a kill between
    // a reply and the state save loses nothing.
    sup.state.tokens = totals_from_events(events);
    sup.tasks.set_run_status(run_id, RunStatus::Running, None)?;
    sup.event(
        EventKind::RunResumed,
        json!({
            "session": replayed.sessions + 1,
            "steps": sup.steps,
            "tool_calls": sup.tool_calls,
            "prior_elapsed_ms": replayed.elapsed.as_millis() as u64,
            "interrupted": replayed.interrupted.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
            "model": sup.model.name(),
            "game_id": sup.state.game_id,
            "game": sup.state.game_name,
            "game_dir": sup.settings.game_dir,
            "workdir": sup.ctx.workdir.display().to_string(),
            "target_hash": sup.state.target_hash,
        }),
    )?;
    if derived {
        sup.event(
            EventKind::Requirements,
            json!({"action": "derived", "requirements": sup.contract.requirements}),
        )?;
    }
    // After the resume is logged, so the time the run was stopped does not count as its own.
    sup.refresh_game_memory()?;
    for call in &replayed.interrupted {
        sup.answer(
            sup.steps,
            call,
            false,
            INTERRUPTED,
            json!({"interrupted": true}),
        )?;
    }
    // The replay brings back every screenshot since the last reset. Dropping the old ones
    // waits until each call has its result, and comes before anything counts their tokens.
    prune_screenshots(&mut sup.messages);
    sup.settle_interrupted_delegation()?;
    sup.follow_jobs_again(events)?;
    let open_claim = sup.tasks.open_claim(run_id)?;
    let has_checks = !sup.contract.criteria.is_empty();
    let (changed_at, round) = sup.before_checks();
    let mut all = true;
    if has_checks {
        let (passed, report) = sup.verify("resume", true)?;
        all = passed;
        sup.pending_notes.push(if reopened {
            format!("The runtime ran the checks again.\n{report}")
        } else {
            format!(
                "This run was stopped and has now been resumed. The runtime ran the checks again.\n{report}"
            )
        });
    }
    // The kill may have come between a claim and its verdict. It is settled now, as it
    // would have been then, unless the person has asked for more since.
    let early = match open_claim {
        Some(claim) if !all => {
            sup.tasks.settle_claim(claim.id, "rejected")?;
            None
        }
        Some(claim) if carry_on || sup.uncollected().is_some() => {
            sup.tasks.settle_claim(claim.id, "superseded")?;
            None
        }
        Some(claim) => sup.settle_by_audit(claim.id, claim.summary, changed_at, round)?,
        None if has_checks && all && !carry_on => sup.end_if_proven(
            "resume",
            "Every check passed when the run was resumed.",
            changed_at,
            round,
        )?,
        None => None,
    };
    if reopened {
        sup.pending_notes.push(format!(
            "The person resumed this run after it ended as {}, so they want it carried on. Look over the goal and the work as it stands: finish what is left undone, fix what is wrong or weak, and finish again when the work is truly done.",
            record.status.as_str()
        ));
        if record.status == RunStatus::NeedsReview
            && let Some(why) = &record.detail
        {
            sup.pending_notes
                .push(format!("What was left for the person to review:\n{why}"));
        }
    }
    if early.is_none() {
        sup.flush_notes()?;
    }
    sup.finish(early)
}

impl<'a> Supervisor<'a> {
    fn new(
        services: Services<'a>,
        run_id: &str,
        contract: GoalContract,
        settings: SupervisorSettings,
        state: RunState,
    ) -> Self {
        let planner = services.executor.is_some();
        let mut specs = services.tools.specs();
        specs.retain(|s| s.name != VERIFY_TOOL && s.name != NOTE_TOOL && s.name != SEARCH_TOOL);
        if planner {
            // The executors run the commands and tool calls. The planner plans them and
            // checks the work: it keeps finish, web research, read_file, and the shell for
            // commands that only read, for as many steps as it likes. It never writes.
            specs.retain(|s| {
                !EXECUTOR_ONLY.contains(&s.name.as_str()) && planner_tool_kept(&s.name)
            });
            for spec in &mut specs {
                if spec.name == "shell" {
                    spec.description = PLANNER_SHELL.to_string();
                } else if spec.name == "workbench" {
                    spec.description = PLANNER_WORKBENCH.to_string();
                }
            }
        }
        specs.extend(runtime_specs(!contract.criteria.is_empty()));
        let parallel = specs.iter().any(|s| s.name == parallel::PARALLEL_TOOL);
        let screen = if planner {
            // The planner hands desktop work to the executor, so it gets no desktop tools.
            specs.extend(delegate::planner_specs());
            // Side by side work gives each executor a copy of the repository, since file
            // ownership does not constrain shell writes; a folder outside git is made a
            // repository first.
            // The screen is not shared: side by side executors run without the mouse and
            // keyboard, and desktop work goes through delegate.
            let side_by_side = services.launcher.is_some();
            if side_by_side {
                specs.push(parallel::spec());
                parallel::offer_background(&mut specs);
            }
            ScreenInput::Planner {
                control: services
                    .desktop
                    .as_deref()
                    .map(DesktopSession::allow_control),
                side_by_side,
                paired: services
                    .desktop
                    .as_deref()
                    .is_some_and(DesktopSession::paired),
            }
        } else if let Some(desktop) = services.desktop.as_deref() {
            specs.extend(desktop.specs());
            ScreenInput::Desktop(desktop.prompt())
        } else {
            ScreenInput::None
        };
        let asks_planner = services.planner.is_some();
        if asks_planner {
            specs.extend(delegate::executor_specs());
        }
        // Marking is for a task that came with a plan. Offered without one, models called
        // it anyway and were told there was nothing to mark.
        let marks_plan =
            settings.executor_of.is_some() && contract.goal.contains(delegate::PLAN_MARKER);
        if marks_plan {
            specs.push(delegate::mark_spec());
        }
        let stable = prompt_memo::stable(
            StableInputs {
                workdir: prompt_memo::spelled(&services.ctx.workdir),
                planner,
                game_dir: settings.game_dir.as_deref().map(prompt_memo::spelled),
                workbench: settings
                    .workbench
                    .as_ref()
                    .map(prompt_memo::workbench_inputs),
                profile_control: settings
                    .desktop
                    .as_ref()
                    .is_some_and(|d| d.scope.allow_control),
                screen,
                parallel,
                asks_planner,
                marks_plan,
            },
            stable_prompt,
        );
        let mut base_prompt = stable.text.to_string();
        // A goal that draws on the game's view has its planner stage the work, or the model
        // itself when it works alone. It depends on the goal and on what the person has
        // asked for since, so it stays out of the stable text, and comes before the guarded
        // section so that one can still be taken off the end.
        let stages_for = if planner {
            Some(delegate::StagesFor::Planner)
        } else if settings.executor_of.is_none() && !asks_planner {
            Some(delegate::StagesFor::Alone)
        } else {
            None
        };
        if let Some(reader) = stages_for {
            let stages = delegate::visual_stages_of(&contract.goal).max(state.visual_follow_up);
            base_prompt.push_str(&stages_section(reader, stages));
        }
        // Last, so a change of executor during the run can add it or take it off again.
        if services
            .executor
            .as_deref()
            .is_some_and(|e| e.capabilities().guarded)
        {
            base_prompt.push_str(&guarded_section());
        }
        let mut prompt = base_prompt.clone();
        let scope = Scope::Project(
            settings
                .project_id
                .clone()
                .unwrap_or_else(|| settings.project.clone()),
        );
        let platform = PlatformTag::current();
        let mut state = state;
        let game_disabled = settings.game_id.as_deref() == Some("none");
        if game_disabled {
            state.game_id = None;
            state.game_name = None;
            state.game_brief = None;
            state.game_brief_key = None;
        }
        // A selected game preloads its profile and current target before the first call. A
        // resumed run goes by the game its state carries.
        let game_id = state
            .game_id
            .clone()
            .or_else(|| settings.game_id.clone().filter(|_| !game_disabled));
        if let Some(gid) = game_id
            && let Ok(Some(game)) = services.memory.game_profile(&gid)
        {
            state.game_id = Some(game.id.clone());
            state.game_name = Some(game.name);
            if state.target_hash.is_none()
                && let Ok(Some(target)) = services.memory.game_current_target(&game.id)
            {
                state.target_hash = Some(target.target_hash);
            }
        }
        // Also on a resume whose game changed, and for an executor whose target is not its
        // planner's.
        state.bind_visual_target();
        // The card goes in the system message once, so it is byte identical on every
        // request of the run. A card that cannot be built is left out rather than
        // stopping the run.
        let card = services
            .memory
            .project_card(&scope, platform)
            .unwrap_or_default();
        let card = if card.tokens <= settings.memory.budgets.start {
            card
        } else {
            Card::default()
        };
        if !card.text.is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(&card.text);
        }
        state.in_card = card.rows.iter().map(|(id, _)| id.0).collect();
        if state.budget.cap == 0 {
            state.budget = RunBudget::new(
                settings
                    .memory
                    .budgets
                    .run
                    .min(run_cap(settings.context_window)),
            );
        }
        let system = Message::system(prompt);
        let quirks_dir = settings
            .run_dir
            .as_deref()
            .and_then(crate::quirks::state_dir_of)
            .map(Path::to_path_buf);
        let known = quirks_dir
            .as_deref()
            .map(|dir| crate::quirks::load(dir, services.model.name()))
            .unwrap_or_default();
        let mut settings = settings;
        if let Some(window) = known.context_window {
            settings.compact_at_tokens =
                compaction_threshold(settings.compact_at_tokens, Some(window as usize));
        }
        // Seed the tool profile from the stored workbench settings when this is a fresh
        // or pre-profile run; a resumed run keeps the profile its state already carries.
        if state.tool_profile.is_none() {
            if let Some(profile) = stable.profile {
                state.tool_profile_key = Some(profile_key(&profile));
                state.tool_profile = Some(profile);
            }
        } else {
            state.tool_profile_key = state.tool_profile.as_ref().map(profile_key);
        }
        Self {
            model: ModelSlot::Given(services.model),
            desktop: services.desktop,
            judge: services.judge,
            reflector: services.reflector,
            executor: services.executor,
            own_executor: None,
            planner: services.planner,
            launcher: services.launcher,
            live_jobs: Vec::new(),
            job_news: false,
            stop: services.stop,
            pending_images: Vec::new(),
            prefetched: HashMap::new(),
            refused_handoff: None,
            tree_at: None,
            step_screen: None,
            tools: services.tools,
            ctx: services.ctx,
            log: services.log,
            tasks: services.tasks,
            memory: services.memory,
            run_id: run_id.to_string(),
            scope,
            platform,
            card,
            base_prompt,
            stages_for,
            contract,
            settings,
            state,
            messages: vec![system.clone()],
            runtime_messages: Vec::new(),
            system,
            specs,
            seen_actions: Default::default(),
            step_learned: false,
            reply_text: String::new(),
            check_reused: std::cell::Cell::new(false),
            only_unproven: false,
            steps: 0,
            tool_calls: 0,
            session_start: Instant::now(),
            prior_elapsed: Duration::ZERO,
            pending_notes: Vec::new(),
            consult: None,
            reported_tokens: 0,
            reads: HashMap::new(),
            text_only: known.no_images,
            image_limit: known.image_limit,
            image_retries: 0,
            length_retries: 0,
            quirks_dir,
            trimmed_at: 0,
            answering_person: false,
            last_answer: None,
            vague_let_through: false,
        }
    }

    fn event(&mut self, kind: EventKind, data: Value) -> Result<u64, SupervisorError> {
        Ok(self.log.append(kind, data)?)
    }

    /// Logs the memory events capture returned.
    fn memory_events(&mut self, events: Vec<Value>) -> Result<(), SupervisorError> {
        for data in events {
            self.event(EventKind::Memory, data)?;
        }
        Ok(())
    }

    /// The project id behind this run's scope, None for a global scope.
    fn project_key(&self) -> Option<String> {
        match &self.scope {
            Scope::Project(id) => Some(id.clone()),
            Scope::Global | Scope::Game(_) => None,
        }
    }

    /// The description of the run's most recent actions, oldest first.
    fn recent_descriptions(&self) -> Vec<String> {
        self.state
            .recent
            .iter()
            .map(|a| a.description.clone())
            .collect()
    }

    fn run_evidence(&self, seq: u64) -> Vec<Evidence> {
        let mut evidence = vec![Evidence::Event(seq), Evidence::Run(self.run_id.clone())];
        if let Some(hash) = &self.step_screen {
            evidence.push(Evidence::ScreenshotHash(hash.clone()));
        }
        evidence
    }

    fn stop_requested(&self) -> bool {
        self.stop.as_ref().is_some_and(StopSignal::is_stopped)
            || self
                .desktop
                .as_deref()
                .is_some_and(|d| d.stop_signal().is_stopped())
    }

    fn elapsed(&self) -> Duration {
        self.prior_elapsed + self.session_start.elapsed()
    }

    fn max_wall(&self) -> Duration {
        Duration::from_secs(self.contract.max_wall_secs)
    }

    /// Where the person's messages to this run wait. An executor inside the planner's
    /// process shares its run folder, so it has a box of its own there; the planner's
    /// messages stay the planner's.
    fn message_box(&self) -> Option<PathBuf> {
        let dir = self.settings.run_dir.clone()?;
        match &self.settings.executor_of {
            Some(of)
                if dir
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy() == of.run) =>
            {
                Some(inbox::executor_box(&dir, of.number))
            }
            _ => Some(dir),
        }
    }

    /// Adds a user message from the runtime, logged first so a resume sees it too.
    fn say(&mut self, from: &str, text: String) -> Result<(), SupervisorError> {
        self.event(EventKind::UserMessage, json!({"from": from, "text": text}))?;
        if from == "runtime" {
            self.runtime_messages.push(self.messages.len());
        }
        self.messages.push(Message::user(text));
        Ok(())
    }

    /// Brings the messages the person queued into the conversation. Each is logged
    /// first, so a resume sees it too.
    fn take_messages(&mut self) -> Result<(), SupervisorError> {
        let Some(dir) = self.message_box() else {
            return Ok(());
        };
        let queued = inbox::take(&dir);
        if queued.is_empty() {
            return Ok(());
        }
        for message in queued {
            let text = format!(
                "The person sent you a message:\n\n{}\n\nRead it and change course if it asks you to. If it is a question, answer in a short plain reply, then carry on with the goal.",
                message.text
            );
            let seq = self.event(
                EventKind::UserMessage,
                json!({
                    "from": "user",
                    "text": text,
                    "say": message.text,
                    "inbox_id": message.id,
                    "sent_ms": message.at_ms,
                }),
            )?;
            self.messages.push(Message::user(text));
            self.state
                .person_messages
                .push(flatten(&message.text, PERSON_MESSAGE_CHARS));
            let extra = self
                .state
                .person_messages
                .len()
                .saturating_sub(PERSON_MESSAGES_KEPT);
            self.state.person_messages.drain(..extra);
            let project = self.project_key();
            let last_action = self.state.recent.back().map(|a| a.description.clone());
            let shown = self.state.shown.clone();
            let mut ctx = Ctx {
                store: &mut *self.memory,
                run_id: &self.run_id,
                project_id: project.as_deref(),
                game_id: self.state.game_id.as_deref(),
                target_hash: self.state.target_hash.as_deref(),
                step: self.steps,
                seq,
                switches: self.settings.memory,
            };
            let (events, helped) = self.state.capture.on_person_message(
                &mut ctx,
                &message.text,
                last_action.as_deref(),
                &shown,
            )?;
            apply_feedback(&mut self.state.feedback, &helped, true, true);
            self.memory_events(events)?;
        }
        self.stage_follow_up();
        self.answering_person = true;
        // The goal has moved, so the audit's patience starts over.
        self.state.audit_rejections = 0;
        self.state.early_audits = 0;
        self.save()
    }

    fn flush_notes(&mut self) -> Result<(), SupervisorError> {
        if self.pending_notes.is_empty() && self.pending_images.is_empty() {
            return Ok(());
        }
        let mut text = std::mem::take(&mut self.pending_notes).join("\n\n");
        let images = std::mem::take(&mut self.pending_images);
        if images.is_empty() {
            return self.say("runtime", text);
        }
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        let files: Vec<String> = images
            .iter()
            .map(|i| i.path.display().to_string())
            .collect();
        text.push_str(&format!(
            "{SCREENSHOT_MARK} {} from this step: {}",
            if images.len() == 1 {
                "Screenshot"
            } else {
                "Screenshots"
            },
            files.join(", ")
        ));
        self.event(
            EventKind::UserMessage,
            json!({"from": "runtime", "text": text, "image_files": files}),
        )?;
        self.runtime_messages.push(self.messages.len());
        self.messages.push(Message::user_with_images(
            text,
            images.iter().map(ScreenImage::data_url).collect(),
        ));
        Ok(())
    }

    /// Logs a tool result and adds it to the conversation. Returns its log sequence.
    fn answer(
        &mut self,
        step: u32,
        call: &ToolCall,
        ok: bool,
        content: &str,
        extra: Value,
    ) -> Result<u64, SupervisorError> {
        let mut data = json!({
            "step": step, "id": call.id, "name": call.name, "ok": ok, "content": content,
        });
        if let (Some(map), Value::Object(more)) = (data.as_object_mut(), extra) {
            map.extend(more);
        }
        let seq = self.event(EventKind::ToolResult, data)?;
        self.messages
            .push(Message::tool_outcome(&call.id, content, ok));
        self.tool_calls += 1;
        self.last_answer = Some((call.id.clone(), ok));
        Ok(seq)
    }

    /// Whether the last call answered is `id` and it failed.
    fn answered_badly(&self, id: &str) -> bool {
        self.last_answer
            .as_ref()
            .is_some_and(|(last, ok)| last == id && !ok)
    }

    fn log_call(&mut self, step: u32, call: &ToolCall) -> Result<u64, SupervisorError> {
        self.event(
            EventKind::ToolCall,
            json!({"step": step, "id": call.id, "name": call.name, "arguments": call.arguments}),
        )
    }

    /// Takes a change of the run's own model the person asked for (`makingrest
    /// set-planner` or the app) while the run went. The conversation carries on with the
    /// new model from this step, and a resume keeps it.
    fn take_planner_change(&mut self) -> Result<(), SupervisorError> {
        if self.settings.executor_of.is_some() {
            return Ok(());
        }
        let Some(spec) = self
            .settings
            .run_dir
            .as_deref()
            .and_then(inbox::take_planner_model)
        else {
            return Ok(());
        };
        let made = match self.launcher {
            Some(launcher) => launcher.planner_model(&spec),
            None => Err("this run cannot change its model while it goes".into()),
        };
        let role = if self.executor.is_some() {
            "planner"
        } else {
            "model"
        };
        match made {
            Ok(changed) => {
                let old = self.model.name().to_string();
                let name = changed.model.name().to_string();
                self.model = ModelSlot::Changed(changed.model);
                self.settings.model_spec = Some(spec.clone());
                self.settings.context_window = changed.context_window;
                let known = self
                    .settings
                    .run_dir
                    .as_deref()
                    .and_then(crate::quirks::state_dir_of)
                    .map(|dir| crate::quirks::load(dir, &name))
                    .unwrap_or_default();
                self.settings.compact_at_tokens = match known.context_window {
                    Some(window) => {
                        compaction_threshold(changed.compact_at_tokens, Some(window as usize))
                    }
                    None => changed.compact_at_tokens,
                };
                self.text_only = known.no_images;
                self.image_limit = known.image_limit;
                if self.text_only {
                    strip_images(&mut self.messages, 0);
                }
                let stored = serde_json::to_value(&self.settings)
                    .map_err(|e| SupervisorError::Setup(e.to_string()))?;
                self.tasks.save_settings(&self.run_id, &stored)?;
                self.event(
                    EventKind::Settings,
                    json!({
                        "planner": spec,
                        "model": name,
                        "role": role,
                        "compact_at_tokens": self.settings.compact_at_tokens,
                        "context_window": self.settings.context_window,
                        "step": self.steps,
                    }),
                )?;
                if name != old {
                    self.pending_notes.push(format!(
                        "The person changed the model that runs this conversation from {old} to {name}. Carry on from where the run is."
                    ));
                }
            }
            Err(error) => {
                // The request already stored the new spec; put back the one in use.
                let stored = serde_json::to_value(&self.settings)
                    .map_err(|e| SupervisorError::Setup(e.to_string()))?;
                self.tasks.save_settings(&self.run_id, &stored)?;
                self.event(
                    EventKind::Settings,
                    json!({"planner": spec, "role": role, "error": error, "step": self.steps}),
                )?;
            }
        }
        Ok(())
    }

    /// Takes a change of executor model the person asked for (`makingrest set-executor`
    /// or the app) while the run went. Executors started from now on run on it, in this
    /// process and side by side, and a resume keeps it.
    fn take_executor_change(&mut self) -> Result<(), SupervisorError> {
        if self.settings.executor_of.is_some() || self.executor.is_none() {
            return Ok(());
        }
        let Some(spec) = self
            .settings
            .run_dir
            .as_deref()
            .and_then(inbox::take_executor_model)
        else {
            return Ok(());
        };
        // Already the one in use, as after a resume that read the stored settings the
        // request had already changed: nothing to do, and nothing to tell.
        if self.settings.executor_spec.as_deref() == Some(spec.as_str()) {
            return Ok(());
        }
        let made = match self.launcher {
            Some(launcher) => launcher.executor_model(&spec),
            None => Err("this run cannot change its executor while it goes".into()),
        };
        match made {
            Ok(model) => {
                let name = model.name().to_string();
                let guarded = model.capabilities().guarded;
                self.own_executor = Some(model);
                self.settings.executor_spec = Some(spec.clone());
                let stored = serde_json::to_value(&self.settings)
                    .map_err(|e| SupervisorError::Setup(e.to_string()))?;
                self.tasks.save_settings(&self.run_id, &stored)?;
                self.event(
                    EventKind::Settings,
                    json!({"executor": spec, "model": name, "step": self.steps}),
                )?;
                self.pending_notes.push(format!(
                    "The person changed the executor model to {name}. Executors you hand work to from now on run on it; one already working keeps its model."
                ));
                self.brief_for_executor(guarded);
            }
            Err(error) => {
                // The request already stored the new spec; put back the one in use.
                let stored = serde_json::to_value(&self.settings)
                    .map_err(|e| SupervisorError::Setup(e.to_string()))?;
                self.tasks.save_settings(&self.run_id, &stored)?;
                self.event(
                    EventKind::Settings,
                    json!({"executor": spec, "error": error, "step": self.steps}),
                )?;
            }
        }
        Ok(())
    }

    /// Makes the system prompt fit an executor that is `guarded` or not, and tells the
    /// planner when that changed. The note is what it goes by for now: the conversation
    /// keeps its first message until it is compacted, so the provider's cache still holds.
    fn brief_for_executor(&mut self, guarded: bool) {
        let section = guarded_section();
        let base = match self.base_prompt.strip_suffix(&section) {
            Some(base) if !guarded => base.to_string(),
            None if guarded => format!("{}{section}", self.base_prompt),
            _ => return,
        };
        self.base_prompt = base;
        self.system = Message::system(self.prompt_with_card(&self.card));
        self.pending_notes
            .push(delegate::guarded_change_note(guarded));
    }

    /// Adds the visual stages once the goal and the person's messages together call for more
    /// of them than the run has. A message never takes stages away. As in
    /// `brief_for_executor`, the note is what the model goes by until the conversation is
    /// compacted, and what it was told so far stays as it was.
    fn stage_follow_up(&mut self) {
        let Some(reader) = self.stages_for else {
            return;
        };
        let had = delegate::visual_stages_of(&self.contract.goal).max(self.state.visual_follow_up);
        let asked = format!(
            "{}\n{}",
            self.contract.goal,
            self.state.person_messages.join("\n")
        );
        let stages = delegate::visual_stages_of(&asked).max(had);
        let Some(visibility) = stages.filter(|_| stages > had) else {
            return;
        };
        let guarded = guarded_section();
        let (base, tail) = match self.base_prompt.strip_suffix(&guarded) {
            Some(base) => (base, guarded.as_str()),
            None => (self.base_prompt.as_str(), ""),
        };
        let base = base
            .strip_suffix(&stages_section(reader, had))
            .unwrap_or(base);
        self.base_prompt = format!("{base}{}{tail}", stages_section(reader, stages));
        self.system = Message::system(self.prompt_with_card(&self.card));
        self.state.visual_follow_up = stages;
        self.pending_notes.push(delegate::visual_follow_up_note(
            &delegate::visual_stages_prompt(reader, visibility),
            had.is_some(),
        ));
    }

    /// The system prompt with `card` after it.
    fn prompt_with_card(&self, card: &Card) -> String {
        let mut prompt = self.base_prompt.clone();
        if !card.text.is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(&card.text);
        }
        prompt
    }

    fn save(&mut self) -> Result<(), SupervisorError> {
        let state = serde_json::to_value(&self.state)
            .map_err(|e| SupervisorError::Setup(format!("could not save run state: {e}")))?;
        self.tasks.save_state(&self.run_id, &state)?;
        Ok(())
    }

    fn goal_message(&self) -> Result<String, SupervisorError> {
        let tasks = self.tasks.tasks(&self.run_id)?;
        let mut text = format!("Goal: {}\n\n", self.contract.goal);
        if tasks.is_empty() && self.contract.requirements.is_empty() {
            text.push_str(
                "There are no automatic checks for this goal, so the run ends when you call finish.",
            );
        } else if tasks.is_empty() {
            text.push_str(
                "There are no automatic checks for this goal, so the person reviews the result after you call finish.",
            );
        } else {
            text.push_str("Checks. The run ends only when every one of these passes:");
            for task in tasks {
                let status = match task.status {
                    TaskStatus::Open => "open",
                    TaskStatus::Verified => "passed",
                };
                text.push_str(&format!("\n{}. {} [{status}]", task.id, task.description));
            }
        }
        let ledger = self.tasks.requirements(&self.run_id)?;
        if !ledger.is_empty() {
            text.push_str("\n\nWhat the goal asks for, and what shows that each is met:");
            for item in ledger {
                text.push_str(&format!(
                    "\n- {} [{}, needs {}]",
                    item.requirement.text,
                    item.status.as_str(),
                    item.requirement.proof.describe()
                ));
            }
        }
        Ok(text)
    }

    /// The first check that has not passed, or 0 when there is none.
    fn current_criterion(&self) -> Result<u32, SupervisorError> {
        Ok(self
            .tasks
            .tasks(&self.run_id)?
            .into_iter()
            .find(|t| t.status == TaskStatus::Open)
            .map_or(0, |t| t.id))
    }

    /// A briefing for the goal as a whole: what memory knows that matches the goal, the
    /// open criterion, the latest failure, and the paths touched lately, within
    /// `max_tokens` and `max_records` and the run cap.
    fn goal_briefing(
        &mut self,
        max_tokens: usize,
        max_records: usize,
    ) -> Result<Rendered, SupervisorError> {
        let open = self.state.open_failures.last().cloned();
        let criterion = self.current_criterion()?;
        let mut text = self.memory_focus().to_string();
        if let Some(task) = self
            .tasks
            .tasks(&self.run_id)?
            .into_iter()
            .find(|t| t.id == criterion)
        {
            text.push(' ');
            text.push_str(&task.description);
        }
        if let Some(open) = &open {
            text.push(' ');
            text.push_str(&open.key);
        }
        let query = self.memory_query(
            text,
            open.map(|o| Fingerprint::from_normalized(o.fingerprint)),
        );
        let briefing = self.memory.briefing(&query)?;
        Ok(self.render_fresh(&briefing, BRIEFING_HEADER, max_tokens, max_records))
    }

    /// A retrieval query for this run: its scope, platform, the paths touched lately, the
    /// active game and target, and for an executor with an area, the files it owns.
    fn memory_query(&self, mut text: String, fingerprint: Option<Fingerprint>) -> Query {
        let step = self.steps;
        let mut paths: Vec<String> = self
            .state
            .touched
            .iter()
            .filter(|(_, s)| step.saturating_sub(*s) < TOUCHED_STEPS)
            .map(|(p, _)| p.clone())
            .collect();
        for owned in goal_area(&self.contract.goal) {
            if !paths.contains(&owned) {
                paths.push(owned);
            }
        }
        if let Some(name) = &self.state.game_name
            && !text.to_lowercase().contains(&name.to_lowercase())
        {
            text.push_str(&format!(" game {name}"));
        }
        let mode = self.workbench_mode();
        if let Some(mode) = &mode {
            text.push_str(&format!(" {mode}"));
        }
        Query {
            text,
            fingerprint,
            scope: Some(self.scope.clone()),
            platform: Some(self.platform),
            paths,
            game_id: self.state.game_id.clone(),
            target_hash: self.state.target_hash.clone(),
            mode,
            ..Query::default()
        }
    }

    /// The workbench mode of this run, such as external, internal, or dma.
    fn workbench_mode(&self) -> Option<String> {
        self.settings
            .workbench
            .as_ref()
            .map(|w| w.mode.as_str().to_string())
    }

    /// Where binary.db lives for the target memory read model.
    fn binary_db_path(&self) -> Option<PathBuf> {
        self.settings.binary_db.clone().or_else(|| {
            self.memory
                .path()
                .and_then(|p| p.parent().map(|dir| dir.join("binary.db")))
        })
    }

    /// Reads the run's session.json binary, if the workbench wrote one.
    fn session_target(&self) -> Option<ReTarget> {
        let dir = self.settings.workbench.as_ref()?.workbench_dir.clone()?;
        let path = dir.join("session.json");
        let session = makingrest_wbcore::WorkbenchSession::load(&path)
            .ok()
            .flatten()?;
        let binary = session.binary?;
        if binary.sha256.trim().is_empty() {
            return None;
        }
        if let Ok(Some(existing)) = self.memory.re_target(&binary.sha256) {
            return Some(existing);
        }
        let lower = binary.path.to_ascii_lowercase();
        let kind = if lower.ends_with(".exe") || lower.ends_with(".dll") {
            "pe"
        } else if lower.ends_with(".so") {
            "elf"
        } else {
            "binary"
        };
        Some(ReTarget {
            hash: binary.sha256,
            path: binary.path,
            kind: kind.into(),
            arch: binary.arch,
            size: binary.size,
        })
    }

    /// Establishes the active game and target from what this run probed or its workbench
    /// session recorded. Never guesses from the working folder.
    fn update_active_target(&mut self) -> Result<(), SupervisorError> {
        let mut targets = Vec::new();
        if let Some(target) = self.memory.re_latest_target_for_run(&self.run_id)? {
            targets.push(target);
        }
        if let Some(target) = self.session_target()
            && !targets.iter().any(|t| t.hash == target.hash)
        {
            targets.push(target);
        }
        let game_disabled = self.settings.game_id.as_deref() == Some("none");
        for target in targets {
            let link = self
                .memory
                .re_upsert_target_linked(&target, Some(&self.run_id))?;
            if game_disabled {
                continue;
            }
            let game_id = link.game_id.or_else(|| {
                self.memory
                    .game_for_target(&target.hash)
                    .ok()
                    .flatten()
                    .map(|g| g.id)
            });
            let name = game_id
                .as_deref()
                .and_then(|id| self.memory.game_profile(id).ok().flatten())
                .map(|g| g.name);
            if let Some(game_id) = game_id {
                if self.state.game_id.as_deref() != Some(game_id.as_str())
                    || self.state.target_hash.as_deref() != Some(target.hash.as_str())
                {
                    self.state.game_id = Some(game_id);
                    self.state.game_name = name;
                    self.state.target_hash = Some(target.hash);
                }
            } else if self.state.target_hash.as_deref() != Some(target.hash.as_str()) {
                self.state.target_hash = Some(target.hash);
            }
        }
        self.state.bind_visual_target();
        self.refresh_profile()?;
        Ok(())
    }

    /// Recomputes the tool profile from the game profile, workbench session, and probed
    /// target. When it changes, injects a short deterministic note and logs a profile
    /// event; the system message is not rewritten, keeping the prompt cache stable.
    fn refresh_profile(&mut self) -> Result<(), SupervisorError> {
        let Some(wb) = self.settings.workbench.as_ref() else {
            return Ok(());
        };
        if !wb.enabled {
            return Ok(());
        }
        let visual_goal = self
            .contract
            .criteria
            .iter()
            .any(|c| matches!(c.verifier, Verifier::Visual { .. }));
        let mut inputs = profile_inputs(
            self.memory,
            wb.mode,
            self.state.game_id.as_deref(),
            wb.menu_template.is_some(),
            visual_goal,
            self.settings
                .desktop
                .as_ref()
                .is_some_and(|d| d.scope.allow_control),
        );
        if let Some(dir) = wb.workbench_dir.as_deref()
            && let Ok(Some(session)) =
                makingrest_wbcore::WorkbenchSession::load(&dir.join("session.json"))
        {
            if inputs.engine.is_none()
                && session.engine.value != makingrest_wbcore::EngineFamily::Unknown
            {
                inputs.engine = Some(session.engine.value.clone());
            }
            if inputs.anti_cheat.is_none()
                && session.anti_cheat.value != makingrest_wbcore::AntiCheatClass::Unknown
            {
                inputs.anti_cheat = Some(session.anti_cheat.value);
            }
        }
        if let Ok(Some(target)) = self.memory.re_latest_target_for_run(&self.run_id) {
            inputs.target_kind = makingrest_wbcore::TargetKindHint::parse(&target.kind);
        }
        let profile = makingrest_wbcore::resolve(&inputs);
        let key = profile_key(&profile);
        if self.state.tool_profile.as_ref() == Some(&profile)
            && self.state.tool_profile_key.as_deref() == Some(key.as_str())
        {
            return Ok(());
        }
        self.state.tool_profile = Some(profile.clone());
        self.state.tool_profile_key = Some(key);
        let note = makingrest_wbcore::update_note(&profile);
        self.state.profile_note = Some(note.clone());
        let step = self.steps;
        let tokens = makingrest_memory::estimate_tokens(&note);
        self.memory
            .log_injection(&self.run_id, step, InjectionPhase::Profile, &[])?;
        let mut data = profile_event(&profile);
        data["step"] = json!(step);
        data["action"] = json!("profile");
        data["phase"] = json!("profile");
        data["tokens"] = json!(tokens);
        data["note"] = json!(note);
        self.event(EventKind::Memory, data)?;
        if !note.is_empty() {
            self.pending_notes.push(note);
        }
        Ok(())
    }

    /// Picks up a change of the active game or target and shows the game brief for it with
    /// the next request. A brief for the one before is taken out of the conversation, since
    /// its offsets are for another game, or put another module first.
    fn follow_target(&mut self) -> Result<(), SupervisorError> {
        self.update_active_target()?;
        let key = self
            .state
            .game_id
            .as_deref()
            .map(|id| self.game_brief_key(id));
        if self.state.game_brief.is_some() && self.state.game_brief_key != key {
            return self.refresh_game_memory();
        }
        self.maybe_inject_game_brief(GAME_BRIEF_TOKENS)?;
        Ok(())
    }

    /// Renders and injects the first game brief of a run, or the first one that could be
    /// rendered. Returns it, or None when one was shown or there is no game.
    fn maybe_inject_game_brief(
        &mut self,
        budget: usize,
    ) -> Result<Option<GameBrief>, SupervisorError> {
        let Some(game_id) = self.state.game_id.clone() else {
            return Ok(None);
        };
        if budget == 0 {
            return Ok(None);
        }
        let key = self.game_brief_key(&game_id);
        if self.state.game_brief_key.as_deref() == Some(key.as_str()) {
            return Ok(None);
        }
        let full = match self.render_game_brief(&game_id, GAME_BRIEF_TOKENS) {
            Ok(full) => full,
            Err(error) => {
                // Such as a corrupt binary.db. Remembered, so it is reported once.
                self.state.game_brief_key = Some(key);
                self.game_brief_failed(&game_id, &error)?;
                return Ok(None);
            }
        };
        let full_text = full.text.clone();
        // Each render reads the whole game from both databases, so the full brief is only
        // rendered again, shorter, when it does not fit.
        let brief = if full.tokens <= budget {
            full
        } else {
            self.render_game_brief(&game_id, budget)?
        };
        self.log_game_brief(&brief)?;
        self.state.game_brief = Some(full_text);
        self.state.game_brief_key = Some(key);
        if !brief.text.is_empty() {
            self.pending_notes.push(brief.text.clone());
        }
        Ok(Some(brief))
    }

    fn game_brief_key(&self, game_id: &str) -> String {
        format!(
            "{game_id}:{}",
            self.state.target_hash.as_deref().unwrap_or("")
        )
    }

    /// The game brief as the store has it now.
    fn render_game_brief(&self, game_id: &str, budget: usize) -> Result<GameBrief, MemoryError> {
        #[cfg(test)]
        tests::BRIEF_RENDERS.with(|n| n.set(n.get() + 1));
        let memory = TargetMemory::new(&*self.memory, self.binary_db_path().as_deref());
        memory.game_brief(
            game_id,
            self.state.target_hash.as_deref(),
            Some(self.memory_focus()),
            self.workbench_mode().as_deref(),
            budget,
        )
    }

    /// The game brief for a reset, a resume, or a new target, from the store and never from
    /// an earlier copy. When it can not be rendered the run goes on without one: an old copy may
    /// state facts that no longer hold.
    fn live_game_brief(&mut self) -> Result<Option<GameBrief>, SupervisorError> {
        let Some(game_id) = self.state.game_id.clone() else {
            return Ok(None);
        };
        match self.render_game_brief(&game_id, GAME_BRIEF_TOKENS) {
            Ok(brief) => Ok(Some(brief)),
            Err(error) => {
                self.game_brief_failed(&game_id, &error)?;
                Ok(None)
            }
        }
    }

    /// Logs that the game brief could not be rendered. The run goes on without it.
    fn game_brief_failed(
        &mut self,
        game_id: &str,
        error: &MemoryError,
    ) -> Result<(), SupervisorError> {
        self.event(
            EventKind::Memory,
            json!({"step": self.steps, "action": "game_brief_failed", "game_id": game_id, "error": error.to_string()}),
        )?;
        Ok(())
    }

    /// Makes the game memory in the conversation what the store has now, for the game and
    /// target active now: on a resume, and when either of those changed. Old game briefs
    /// are taken out of the runtime's messages, whichever session, target, or reset they
    /// are from, and the block a reset carried over is built again. The current brief is
    /// then shown, unless a copy of it is still there. Every other message stays as it was,
    /// replies with their reasoning included, and so does the log. A provider that ties
    /// reasoning to what came before it and refuses the request gets it again without
    /// reasoning, as after a trim (see `trim_output`).
    fn refresh_game_memory(&mut self) -> Result<(), SupervisorError> {
        // One of a target that was active for part of a step has not been sent yet.
        self.pending_notes.retain(|note| !is_game_brief(note));
        let live = self.live_game_brief()?.filter(|b| !b.text.is_empty());
        let current = live.as_ref().map(|brief| brief.text.clone());
        let shown = std::mem::replace(&mut self.state.game_brief, current.clone());
        // Kept when it could not be rendered too, so that is reported once.
        self.state.game_brief_key = self
            .state
            .game_id
            .as_deref()
            .map(|id| self.game_brief_key(id));
        let mut in_view = false;
        let budgets = self.settings.memory.budgets;
        let carried = self.live_carry(budgets.compaction.max(budgets.stuck))?;

        let mut dropped = 0;
        let mut carry_rebuilt = false;
        // Newest first, so of several current copies the last one stays.
        for &index in self.runtime_messages.iter().rev() {
            let Some(ContentPart::Text(text)) = self.messages[index].content.first_mut() else {
                continue;
            };
            if text.starts_with(CARRY_HEADER) {
                in_view |= shown == current;
                let now = if carried.is_empty() {
                    CARRY_HEADER_EMPTY
                } else {
                    carried.text.as_str()
                };
                if text != now {
                    *text = now.to_string();
                    carry_rebuilt = true;
                }
                continue;
            }
            let keep = current.as_deref().filter(|_| !in_view);
            let (gone, stayed) = drop_game_briefs(text, keep);
            dropped += gone;
            in_view |= stayed;
        }
        if dropped > 0 || carry_rebuilt {
            self.event(
                EventKind::Memory,
                json!({"step": self.steps, "action": "game_brief_refreshed", "dropped": dropped, "carry_rebuilt": carry_rebuilt}),
            )?;
        }
        match live {
            Some(brief) if !in_view && shown.is_none() => {
                self.log_game_brief(&brief)?;
                self.pending_notes.push(brief.text);
                Ok(())
            }
            Some(brief) if !in_view => self.show_game_brief_again(brief),
            _ => Ok(()),
        }
    }

    /// Shows the current game brief in place of the copies that were taken out.
    fn show_game_brief_again(&mut self, brief: GameBrief) -> Result<(), SupervisorError> {
        let mut note =
            format!("{GAME_BRIEF_AGAIN} It takes the place of what this run was shown before.");
        if let Some(refuted) =
            memory_glue::refuted_line(&*self.memory, &self.run_id, self.state.game_id.as_deref())?
        {
            note.push_str(&format!("\n{refuted}"));
        }
        note.push_str(&format!("\n{}", brief.text));
        self.log_game_brief(&brief)?;
        self.pending_notes.push(note);
        Ok(())
    }

    /// Logs a game brief on its way to the model and counts its tokens.
    fn log_game_brief(&mut self, brief: &GameBrief) -> Result<(), SupervisorError> {
        let step = self.steps;
        let rows: Vec<(RecordId, usize)> = brief
            .record_ids
            .iter()
            .map(|id| (RecordId(*id), 0))
            .collect();
        if !rows.is_empty() {
            self.memory
                .log_injection(&self.run_id, step, InjectionPhase::Game, &rows)?;
        }
        self.event(
            EventKind::Memory,
            json!({
                "step": step,
                "action": "injected",
                "phase": "game",
                "game": brief.game,
                "game_id": brief.game_id,
                "target_hash": brief.target_hash,
                "tokens": brief.tokens,
                "records": brief.record_ids,
                "facts": brief.facts_included,
                "facts_omitted": brief.facts_omitted,
                "stale": brief.stale_included,
                "crashes": brief.crashes_included,
                "notes": brief.records_included,
            }),
        )?;
        self.state.budget.used += brief.tokens;
        Ok(())
    }

    /// What memory is about in this run: the goal, or for an executor its own task,
    /// without the project brief, team news, and plan the runtime added to it. Those are
    /// the same for every executor and would drown the task in retrieval and in notes.
    fn memory_focus(&self) -> &str {
        if self.settings.executor_of.is_some() {
            bare_task(&self.contract.goal)
        } else {
            &self.contract.goal
        }
    }

    /// Keeps what a side by side merge showed: the files an executor had to change
    /// outside its area change together with its area. Recorded once per pair, so later
    /// plans keep them in one step.
    fn remember_coupling(
        &mut self,
        owns: &[String],
        strays: &[String],
    ) -> Result<(), SupervisorError> {
        if owns.is_empty() || strays.is_empty() {
            return Ok(());
        }
        let context = format!("{COUPLED} {} | {}", owns.join(", "), strays.join(", "));
        if self
            .coupled_files()?
            .iter()
            .any(|(a, b)| a.join(", ") == owns.join(", ") && b.join(", ") == strays.join(", "))
        {
            return Ok(());
        }
        let body = RecordBody {
            kind: RecordKind::Fact,
            source: Source::Runtime,
            scope: self.scope.clone(),
            platforms: Vec::new(),
            fingerprint: None,
            context,
            error: None,
            note: format!(
                "Changing {} also needed changes to {}. Give them to the same plan step, or make one step need the other; do not split them across executors working at the same time.",
                owns.join(", "),
                strays.join(", ")
            ),
            attempted_fix: None,
            outcome: FixOutcome::Untried,
            evidence: vec![Evidence::Run(self.run_id.clone())],
            linked: Vec::new(),
            meta: RecordMeta::new(Origin::RuntimeFailure),
        };
        let id = self.memory.record(body)?;
        self.event(
            EventKind::Memory,
            json!({"step": self.steps, "action": "coupling_recorded", "record": id.0, "owns": owns, "also": strays}),
        )?;
        Ok(())
    }

    /// Files earlier runs found change together, from memory: pairs of path lists.
    fn coupled_files(&self) -> Result<CoupledPairs, SupervisorError> {
        let query = Query {
            text: COUPLED.to_string(),
            scope: Some(self.scope.clone()),
            kinds: vec![RecordKind::Fact],
            max_records: 50,
            max_tokens: 20_000,
            ..Query::default()
        };
        let split = |s: &str| -> Vec<String> {
            s.split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect()
        };
        Ok(self
            .memory
            .query(&query)?
            .into_iter()
            .filter_map(|r| {
                let rest = r.body.context.strip_prefix(COUPLED)?;
                let (a, b) = rest.split_once(" | ")?;
                Some((split(a), split(b)))
            })
            .collect())
    }

    /// Warnings for a plan that hands files known to change together to steps that would
    /// run at the same time.
    fn coupling_warnings(&self, plan: &[delegate::PlanStep]) -> Vec<String> {
        let together = parallel::independent_steps(plan);
        if together.len() < 2 {
            return Vec::new();
        }
        let Ok(pairs) = self.coupled_files() else {
            return Vec::new();
        };
        let covers = |step: u32, paths: &[String]| -> bool {
            let owns: Vec<String> = plan[step as usize - 1]
                .owns
                .iter()
                .filter_map(|p| parallel::claim_key(p))
                .collect();
            paths
                .iter()
                .filter_map(|p| parallel::claim_key(p))
                .any(|k| owns.iter().any(|o| parallel::claims_overlap(o, &k)))
        };
        let mut out = Vec::new();
        for (a, b) in pairs {
            for &x in &together {
                for &y in &together {
                    if x != y && covers(x, &a) && covers(y, &b) {
                        out.push(format!(
                            "memory says {} and {} change together, but steps {x} and {y} would split them across executors working at the same time; put them in one step, or make one need the other",
                            a.join(", "),
                            b.join(", ")
                        ));
                    }
                }
            }
        }
        out
    }

    /// Whether the model followed a record often enough in this run to have learned it.
    fn learned(&self, id: RecordId) -> bool {
        self.state
            .feedback
            .get(&id.0)
            .is_some_and(|f| f.helped + f.misled >= LEARNED_AFTER)
    }

    /// Renders the records of a briefing the model does not already have: not on the
    /// card, not shown in the last few steps, and not learned in this run. Lines that
    /// forbid an approach skip the card and learned checks, not the repeat rule. What is rendered is counted against the
    /// run cap and marked as shown.
    fn render_fresh(
        &mut self,
        briefing: &Briefing,
        heading: &str,
        max_tokens: usize,
        max_records: usize,
    ) -> Rendered {
        let step = self.steps;
        let fresh = Briefing {
            items: briefing
                .items
                .iter()
                .filter(|item| {
                    let id = item.record.id;
                    // A forbid line skips the card and learned checks, but not the repeat
                    // rule: the runtime refuses the forbidden action anyway, with the
                    // record named, so showing the line every step only costs tokens.
                    // Phase 7 found it shown three steps running in the config key
                    // scenario.
                    !self.recently_shown(id, step)
                        && !self.state.briefed.contains(&id.0)
                        && !restates_own_failure(&item.record.body, &self.run_id)
                        && (item.stance == Stance::ForbidsApproach
                            || !(self.state.in_card.contains(&id.0) || self.learned(id)))
                })
                .cloned()
                .collect(),
        };
        let rendered = self
            .state
            .budget
            .render(&fresh, heading, max_tokens, max_records);
        self.state
            .briefed
            .extend(rendered.rows.iter().map(|(id, _)| id.0));
        self.state
            .shown
            .retain(|(_, s)| step.saturating_sub(*s) < BRIEFING_REPEAT_STEPS);
        self.state
            .shown
            .extend(rendered.rows.iter().map(|(id, _)| (id.0, step)));
        rendered
    }

    /// Logs memory text that is about to reach the model: one row per record in the
    /// store's injection log and one `Memory` event with the cost of the whole text.
    fn note_injection(
        &mut self,
        phase: InjectionPhase,
        text: &str,
        rows: &[(RecordId, usize)],
    ) -> Result<(), SupervisorError> {
        if text.is_empty() {
            return Ok(());
        }
        let step = self.steps;
        self.memory.log_injection(&self.run_id, step, phase, rows)?;
        self.event(EventKind::Memory, injected_event(step, phase, text, rows))?;
        Ok(())
    }

    fn finish(mut self, early: Option<Outcome>) -> Result<SupervisedReport, SupervisorError> {
        let mut outcome = match early {
            Some(outcome) => outcome,
            None => self.drive()?,
        };
        self.close_jobs()?;
        // The person sees which checks are not the ones the run started with. An
        // executor's planner is told in its report.
        if self.audited()
            && let Outcome::Verified { summary: text } | Outcome::NeedsReview { report: text } =
                &mut outcome
        {
            let changes = self.tasks.check_updates(&self.run_id)?;
            if !changes.is_empty() {
                text.push_str("\n\nChecks changed during the run:");
                for change in &changes {
                    text.push_str(&format!("\n- {}", change.describe()));
                }
            }
        }
        // An executor's run borrows the planner's desktop, which stays open for it.
        if self.settings.executor_of.is_none()
            && let Some(desktop) = self.desktop.as_deref_mut()
        {
            desktop.shutdown();
        }
        self.debrief()?;
        self.settle_plan(&outcome)?;
        self.capture_at_end(&outcome)?;
        self.save()?;
        let elapsed = self.elapsed();
        self.event(
            EventKind::RunEnded,
            json!({
                "end": outcome.label(),
                "detail": outcome.detail(),
                "steps": self.steps,
                "tool_calls": self.tool_calls,
                "elapsed_ms": elapsed.as_millis() as u64,
            }),
        )?;
        self.tasks
            .set_run_status(&self.run_id, outcome.run_status(), outcome.detail())?;
        Ok(SupervisedReport {
            outcome,
            steps: self.steps,
            tool_calls: self.tool_calls,
            elapsed,
        })
    }

    /// Run end capture: confirms that each pending win's check still holds, stages the
    /// wins that did, distills the scratch block, and promotes the run's candidates.
    fn capture_at_end(&mut self, outcome: &Outcome) -> Result<(), SupervisorError> {
        let mut holds = BTreeMap::new();
        let tasks = self.tasks.tasks(&self.run_id)?;
        let timeout = Duration::from_secs(self.settings.verify_timeout_secs);
        for criterion in self.state.capture.criteria_to_confirm() {
            if criterion == 0 {
                let done = matches!(
                    outcome,
                    Outcome::Verified { .. }
                        | Outcome::Finished { .. }
                        | Outcome::NeedsReview { .. }
                );
                holds.insert(0, done);
                continue;
            }
            let Some(task) = tasks.iter().find(|t| t.id == criterion) else {
                holds.insert(criterion, false);
                continue;
            };
            let (held, how) = if task.status != TaskStatus::Verified {
                (false, "open")
            } else if self.state.capture.held_since_verified(criterion) {
                (true, "nothing changed since it passed")
            } else if let Verifier::Command { .. } = &task.verifier {
                let passed = self
                    .run_check(&task.verifier, timeout)
                    .map(|v| v.passed)
                    .unwrap_or(false);
                (passed, "ran again at run end")
            } else {
                (true, "passed earlier and cannot be rerun cheaply")
            };
            self.event(
                EventKind::Memory,
                json!({"step": self.steps, "action": "win_check_confirmed", "task": criterion, "held": held, "how": how}),
            )?;
            holds.insert(criterion, held);
        }
        self.update_active_target()?;
        let project = self.project_key();
        let seq = self.log.len().saturating_sub(1);
        let game_id = self.state.game_id.clone();
        let target_hash = self.state.target_hash.clone();
        let menu_template = self
            .settings
            .workbench
            .as_ref()
            .and_then(|w| w.menu_template.clone());
        let events = {
            let mut ctx = Ctx {
                store: &mut *self.memory,
                run_id: &self.run_id,
                project_id: project.as_deref(),
                game_id: game_id.as_deref(),
                target_hash: target_hash.as_deref(),
                step: self.steps,
                seq,
                switches: self.settings.memory,
            };
            let mut events = Vec::new();
            if let Some(template) = menu_template {
                events.extend(self.state.capture.on_menu_template(&mut ctx, &template)?);
            }
            events.extend(self.state.capture.finish(&mut ctx, &holds)?);
            events
        };
        self.memory_events(events)?;

        let verified = matches!(outcome, Outcome::Verified { .. });
        let level = self.settings.memory.curate;
        let root = self.project_root();
        let model: &mut dyn ModelProvider = match self.reflector.as_mut() {
            Some(reflector) => &mut **reflector,
            None => &mut *self.model,
        };
        let mut reflector = ModelReflector(model);
        // An executor's run skips the model reflection: it would cost a model call for
        // every handoff, and the planner's run reflects at its own end.
        let child = self.settings.executor_of.is_some();
        let reflector: Option<&mut dyn makingrest_memory::Reflector> = match level {
            makingrest_memory::CurateLevel::Balanced | makingrest_memory::CurateLevel::Model
                if !child =>
            {
                Some(&mut reflector)
            }
            _ => None,
        };
        let events = curate_run_end(
            &mut *self.memory,
            &self.run_id,
            project.as_deref(),
            self.steps,
            verified,
            level,
            reflector,
            root.as_deref(),
        )?;
        self.memory_events(events)?;
        if let Some(game_id) = &game_id {
            self.memory
                .link_run_records_to_game(&self.run_id, game_id, target_hash.as_deref())?;
        }
        Ok(())
    }

    /// The project folder, for re checking facts, when the run has a project id.
    fn project_root(&self) -> Option<PathBuf> {
        self.settings
            .project_id
            .as_ref()
            .map(|_| makingrest_memory::ProjectIdentity::resolve(&self.ctx.workdir).root)
    }

    /// The tier 1 candidate pass during the run.
    fn curate_now(&mut self, why: &str) -> Result<(), SupervisorError> {
        if let Some(data) = curate_checkpoint(&mut *self.memory, &self.run_id, self.steps, why)? {
            self.event(EventKind::Memory, data)?;
        }
        Ok(())
    }

    /// Writes what this run learned back into memory, so the next run starts higher up,
    /// and logs the insights and any change it suggests for a person to review.
    ///
    /// A run that learned nothing new writes nothing. The proposals are advice, never
    /// applied: the runtime does not edit the project or its checks on its own.
    fn debrief(&mut self) -> Result<(), SupervisorError> {
        let checks: Vec<(u32, String, bool, u32)> = self
            .tasks
            .tasks(&self.run_id)?
            .into_iter()
            .map(|t| {
                (
                    t.id,
                    t.description,
                    t.status == TaskStatus::Verified,
                    t.attempts,
                )
            })
            .collect();
        let records: Vec<makingrest_memory::MemoryRecord> = self
            .state
            .feedback
            .keys()
            .filter_map(|id| self.memory.get(RecordId(*id)).ok())
            .collect();
        let input = DebriefInput {
            run_id: &self.run_id,
            goal: &self.contract.goal,
            scope: self.scope.clone(),
            checks: &checks,
            ledger: &self.state.ledger,
            feedback: &self.state.feedback,
            records: &records,
        };
        let mut debrief = makingrest_memory::analyse(&input);
        if debrief.is_empty() {
            return Ok(());
        }
        makingrest_memory::write_back(&mut *self.memory, &input, &mut debrief)?;
        let insights: Vec<Value> = debrief
            .insights
            .iter()
            .map(|i| json!({"kind": i.label(), "summary": i.summary()}))
            .collect();
        let proposals: Vec<Value> = debrief
            .proposals
            .iter()
            .map(|p| json!({"title": p.title, "reason": p.reason, "change": p.change}))
            .collect();
        self.event(
            EventKind::Memory,
            json!({
                "step": self.steps,
                "action": "debrief",
                "insights": insights,
                "proposals": proposals,
                "written": debrief.written,
            }),
        )?;
        Ok(())
    }

    fn stopped() -> Outcome {
        Outcome::Stopped {
            reason: "the person asked the run to stop. Continue it with makingrest resume".into(),
        }
    }

    fn drive(&mut self) -> Result<Outcome, SupervisorError> {
        // Set when the provider refused a request and the same step goes again.
        let mut same_step_retry = false;
        // Replies in a row cut off at the output token limit. Not saved, so a resumed run
        // gets its one adjusted try again.
        let mut truncated_replies = 0u32;
        loop {
            if self.stop_requested() {
                return Ok(Self::stopped());
            }
            if self.steps >= self.contract.max_steps && !self.check_in()? {
                return Ok(Outcome::StepBudgetExhausted);
            }
            if self.elapsed() >= self.max_wall() {
                return Ok(Outcome::WallClockExhausted);
            }
            self.poll_jobs()?;
            // Compact first, so a message taken now goes into the new conversation rather
            // than being dropped with the old one.
            let mode = if take_manual_compaction(
                self.settings.run_dir.as_deref(),
                &self.messages,
                std::mem::take(&mut same_step_retry),
            ) {
                CompactMode::Requested
            } else {
                CompactMode::Automatic
            };
            if let Some(end) = self.maybe_compact(mode)? {
                return Ok(end);
            }
            self.announce_ended_jobs();
            self.take_messages()?;
            self.take_planner_change()?;
            self.take_executor_change()?;
            self.steps += 1;
            let step = self.steps;
            self.step_screen = None;
            self.trim_old_output()?;
            if let Some(end) = self.check_disk()? {
                return Ok(end);
            }
            self.warn_budget();
            // Notes from before the request, such as a budget warning, go with it.
            self.flush_notes()?;
            self.fit_images_to_model();

            // Every reply should be a tool call, since `finish` is one. A plain answer is
            // only right when the person has just said something.
            self.model.require_tool_calls(!self.answering_person);
            let request = ModelRequest {
                messages: self.messages.clone(),
                tools: self.specs.clone(),
            };
            let budget = Budget {
                max_steps: self.contract.max_steps,
                max_wall: self.max_wall(),
            };
            let signals: Vec<StopSignal> = self
                .stop
                .iter()
                .cloned()
                .chain(self.desktop.as_deref().map(|d| d.stop_signal().clone()))
                .collect();
            let stop = move || signals.iter().any(StopSignal::is_stopped);
            let mut draft = Draft::new(self.settings.run_dir.as_deref(), step)
                .for_executor(self.settings.executor_of.as_ref().map(|e| e.number));
            let asked_at = self.log.len();
            let response = complete_with_retry(
                &mut *self.model,
                &request,
                &mut *self.log,
                step,
                self.session_start,
                budget,
                &stop,
                Some(&mut draft),
            )?;
            drop(draft);
            let response = match response {
                Ok(response) => {
                    self.image_retries = 0;
                    self.length_retries = 0;
                    response
                }
                Err(_) if self.stop_requested() => return Ok(Self::stopped()),
                Err(error) => {
                    let message = error.to_string();
                    if self.recover_from_images(&message)? {
                        // The same step again, with pictures the model takes.
                        self.steps -= 1;
                        same_step_retry = true;
                        continue;
                    }
                    if crate::quirks::too_long(&message) && self.length_retries == 0 {
                        self.length_retries += 1;
                        if let Some(end) = self.shrink_to_window(&message)? {
                            return Ok(end);
                        }
                        self.steps -= 1;
                        same_step_retry = true;
                        continue;
                    }
                    return Ok(Outcome::ModelFailed { message });
                }
            };
            let price = self.model.capabilities().price;
            let cost = response.usage.and_then(|u| u.cost_at(price));
            if let Some(usage) = response.usage {
                self.reported_tokens = (usage.prompt_tokens + usage.completion_tokens) as usize;
                self.state.tokens.add(
                    usage.prompt_tokens,
                    usage.completion_tokens,
                    usage.cached_tokens,
                );
                self.state.tokens.add_cost(cost);
            }
            let context_tokens = self.estimate_tokens();
            let truncated = response.truncated();
            let refused = response.refused();
            let reply = response.message;
            let text = reply.text();
            let message_seq = self.event(
                EventKind::ModelMessage,
                json!({
                    "step": step,
                    "text": text,
                    "tool_calls": reply.tool_calls.iter().map(|c| json!({
                        "id": c.id, "name": c.name, "arguments": c.arguments,
                    })).collect::<Vec<Value>>(),
                    "reasoning": reply.reasoning,
                    "finish_reason": response.finish_reason,
                    "usage": response.usage.map(|u| json!({
                        "prompt_tokens": u.prompt_tokens,
                        "completion_tokens": u.completion_tokens,
                        "cached_tokens": u.cached_tokens,
                        "cost_micros": cost,
                    })),
                    "context": {
                        "tokens": context_tokens,
                        "limit": self.settings.context_window,
                        "compact_at": self.settings.compact_at_tokens,
                    },
                    "totals": self.state.tokens,
                }),
            )?;
            let reasoning = reply.reasoning.as_ref().and_then(|r| r.text.clone());
            let calls = reply.tool_calls.clone();
            self.messages.push(reply);
            if refused {
                // Every call still gets an answer, so the conversation stays valid if the
                // person resumes the run with another model.
                for call in &calls {
                    self.answer(
                        step,
                        call,
                        false,
                        "not run: the provider declined the reply",
                        json!({}),
                    )?;
                }
                return Ok(Outcome::ModelFailed {
                    message: format!(
                        "{} ({}). Change the goal or try another model, then continue with makingrest resume",
                        delegate::DECLINED,
                        response.finish_reason.as_deref().unwrap_or("refusal")
                    ),
                });
            }
            if truncated {
                for call in &calls {
                    self.answer(
                        step,
                        call,
                        false,
                        NOT_RUN_TRUNCATED,
                        json!({"truncated": true}),
                    )?;
                }
                // A reply that was all thinking had its adjusted try inside
                // `complete_with_retry`, which logs the reply it dropped.
                let dropped = self
                    .log
                    .read_from(asked_at)?
                    .iter()
                    .filter(|e| e.kind == EventKind::ModelError && e.data["truncated"] == true)
                    .count() as u32;
                truncated_replies += 1 + dropped;
                let give_up = truncated_replies >= MAX_TRUNCATED_REPLIES;
                self.event(
                    EventKind::ModelError,
                    json!({"step": step, "message": "the reply hit the output token limit", "truncated": true, "retrying": !give_up}),
                )?;
                if give_up {
                    return Ok(Outcome::ModelFailed {
                        message: format!(
                            "{truncated_replies} replies in a row were cut off at the output token limit, so the run stopped rather than keep asking. Raise max_output_tokens for this model, lower its effort, or try another model, then continue with makingrest resume"
                        ),
                    });
                }
                self.say("runtime", TRUNCATED.into())?;
                self.save()?;
                continue;
            }
            truncated_replies = 0;
            let recent = self.recent_descriptions();
            let project = self.project_key();
            let mut ctx = Ctx {
                store: &mut *self.memory,
                run_id: &self.run_id,
                project_id: project.as_deref(),
                game_id: self.state.game_id.as_deref(),
                target_hash: self.state.target_hash.as_deref(),
                step,
                seq: message_seq,
                switches: self.settings.memory,
            };
            let events =
                self.state
                    .capture
                    .on_model_text(&mut ctx, &text, reasoning.as_deref(), &recent)?;
            self.memory_events(events)?;

            if calls.is_empty() {
                if std::mem::take(&mut self.answering_person) && !text.trim().is_empty() {
                    // A plain answer to the person. It is not a missed tool call.
                    self.say("runtime", CHAT_NUDGE.into())?;
                    self.save()?;
                    continue;
                }
                self.state.idle_replies += 1;
                if self.state.idle_replies >= MAX_IDLE_REPLIES {
                    return Ok(Outcome::ModelStopped { last_text: text });
                }
                self.say("runtime", nudge(&text))?;
                self.save()?;
                continue;
            }
            self.state.idle_replies = 0;
            self.answering_person = false;

            let mut claim: Option<(u64, String)> = None;
            let mut ended: Option<Outcome> = None;
            // A handoff in this reply that did not go out or did not get its work done.
            // A finish in the same reply would claim work that was never done.
            let mut handoff_failed: Option<String> = None;
            // Several delegate calls in one reply are work to run at once: they go out
            // side by side as one handoff, in place of the first of them.
            let together = self.delegates_together(&calls);
            self.reply_text.clone_from(&text);
            self.prefetch(&calls);
            for call in &calls {
                if let Some(merged) = &together
                    && call.name == DELEGATE_TOOL
                    && call.id != merged.id
                    && ended.is_none()
                {
                    self.log_call(step, call)?;
                    if handoff_failed.as_deref() == Some(merged.id.as_str()) {
                        self.answer(
                            step,
                            call,
                            false,
                            &format!(
                                "not done: the delegate calls in this reply went out as one handoff, and the result of call {} says why it did not get the work done. Hand this work out again once that is fixed.",
                                merged.id
                            ),
                            json!({"together_with": merged.id}),
                        )?;
                    } else {
                        self.answer(
                            step,
                            call,
                            true,
                            &format!(
                                "handed out side by side with the other delegate calls in this reply: the result of call {} covers this one",
                                merged.id
                            ),
                            json!({"together_with": merged.id}),
                        )?;
                    }
                    continue;
                }
                if call.name == "finish"
                    && claim.is_none()
                    && ended.is_none()
                    && let Some(failed) = &handoff_failed
                {
                    self.log_call(step, call)?;
                    self.answer(
                        step,
                        call,
                        false,
                        &format!(
                            "not checked: the handoff in call {failed} earlier in this reply did not get its work done, so the goal is not met yet. Read that result, hand the work out again, and finish once it is done."
                        ),
                        json!({}),
                    )?;
                    continue;
                }
                if claim.is_some() || ended.is_some() {
                    self.answer(
                        step,
                        call,
                        false,
                        "skipped: an earlier call in this reply ended the step",
                        json!({}),
                    )?;
                    continue;
                }
                if self.stop_requested() {
                    self.answer(
                        step,
                        call,
                        false,
                        "skipped: the run was asked to stop before this call ran",
                        json!({"stopped": true}),
                    )?;
                    ended = Some(Self::stopped());
                    continue;
                }
                match call.name.as_str() {
                    "finish" => claim = self.take_claim(step, call)?,
                    VERIFY_TOOL if !self.contract.criteria.is_empty() => {
                        ended = self.verify_tool(step, call)?;
                    }
                    UPDATE_CHECK_TOOL if !self.contract.criteria.is_empty() => {
                        self.update_check_tool(step, call)?;
                    }
                    NOTE_TOOL => self.note_tool(step, call)?,
                    SEARCH_TOOL => self.search_tool(step, call)?,
                    PLAN_TOOL if self.executor.is_some() => self.plan_tool(step, call)?,
                    DELEGATE_TOOL if self.executor.is_some() => {
                        let handoff = together.as_ref().unwrap_or(call);
                        ended = match &together {
                            Some(merged) => self.delegate_parallel_tool(step, merged)?,
                            None => self.delegate_tool(step, call)?,
                        };
                        if self.answered_badly(&handoff.id) {
                            handoff_failed = Some(handoff.id.clone());
                        }
                    }
                    ASK_TOOL if self.planner.is_some() => self.ask_tool(step, call)?,
                    delegate::MARK_TOOL if self.settings.executor_of.is_some() => {
                        self.mark_tool(step, call)?;
                    }
                    PARALLEL_TOOL if self.executor.is_some() && self.launcher.is_some() => {
                        ended = self.delegate_parallel_tool(step, call)?;
                        if self.answered_badly(&call.id) {
                            handoff_failed = Some(call.id.clone());
                        }
                    }
                    STATUS_TOOL if self.executor.is_some() && self.launcher.is_some() => {
                        self.job_status_tool(step, call)?;
                    }
                    COLLECT_TOOL if self.executor.is_some() && self.launcher.is_some() => {
                        ended = self.collect_tool(step, call)?;
                        if self.answered_badly(&call.id) {
                            handoff_failed = Some(call.id.clone());
                        }
                    }
                    _ => self.run_tool(step, call)?,
                }
            }
            if ended.is_none()
                && let Some((claim_id, summary)) = claim
            {
                ended = self.check_claim(claim_id, summary)?;
            }
            if let Some(outcome) = ended {
                self.flush_notes()?;
                return Ok(outcome);
            }
            self.remind_to_mark(calls.iter().any(|c| c.name == delegate::MARK_TOOL));
            // An executor may have opened another target in the workbench session.
            if self
                .session_target()
                .is_some_and(|t| self.state.target_hash.as_ref() != Some(&t.hash))
            {
                self.follow_target()?;
            }
            self.flush_notes()?;
            prune_screenshots(&mut self.messages);
            if let Some(outcome) = self.after_step(step)? {
                return Ok(outcome);
            }
            self.flush_notes()?;
            self.save()?;
        }
    }

    /// Handles `update_plan`: replaces the plan and logs it.
    fn plan_tool(&mut self, step: u32, call: &ToolCall) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        match delegate::parse_plan(&args) {
            Ok(plan) => {
                let side_by_side = self.specs.iter().any(|s| s.name == PARALLEL_TOOL);
                let brief = args
                    .get("brief")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|b| !b.is_empty())
                    .map_or_else(|| self.state.plan_brief.clone(), str::to_string);
                let mut content = format!("The plan has {} phases.", plan.len());
                for warning in self.coupling_warnings(&plan) {
                    content.push_str(&format!(" Warning: {warning}."));
                }
                let lone = Self::lone_plan(&plan);
                if !lone && brief.chars().count() < delegate::MIN_PLAN_BRIEF_CHARS {
                    content.push_str(" Add `brief` before you hand out work: what every executor is told first about the project, its layout, its conventions, and what the areas share.");
                }
                content.push_str(if lone {
                    " Hand it out with delegate, with its own `owns`, `detail`, `actions`, and checks."
                } else if side_by_side {
                    " Carry out a phase by splitting it into pieces that own separate files and handing them all out in one delegate_parallel call, each with its own `owns`, `detail`, `actions`, and checks."
                } else {
                    " Carry out a phase by handing it out with its own `owns`, `detail`, `actions`, and checks."
                });
                if delegate::visual_goal(&self.contract.goal) {
                    for added in added_steps(&self.state.plan, &plan) {
                        let body = format!("{}\n{}", added.detail, added.actions.join("\n"));
                        self.state.stuck.visual.replanned(&added.title, &body);
                    }
                }
                self.state.plan = plan;
                self.state.plan_brief = brief.chars().take(PLAN_BRIEF_CHARS).collect();
                self.event(
                    EventKind::Plan,
                    delegate::plan_event(&self.state.plan, "planner"),
                )?;
                self.answer(step, call, true, &content, json!({}))?;
            }
            Err(message) => {
                self.answer(step, call, false, &message, json!({}))?;
            }
        }
        Ok(())
    }

    /// Ticks an executor's plan off as it works, so the person sees it move even when the
    /// executor does not mark it: a step whose named files have all been changed is
    /// done, and the first step not settled is the one running. The executor's own marks
    /// win: a step it marked is not touched again here.
    /// The files the open steps of an executor's plan name, with a hash of each as it is
    /// now ("missing" when it does not exist), so a command's changes to them can be seen.
    fn plan_file_hashes(&self) -> Vec<(String, String)> {
        if self.settings.executor_of.is_none() {
            return Vec::new();
        }
        let mut out: Vec<(String, String)> = Vec::new();
        for step in &self.state.plan {
            if !matches!(step.status, StepStatus::Pending | StepStatus::Running) {
                continue;
            }
            for file in delegate::action_files(&step.title) {
                if out.len() >= PLAN_FILES_WATCHED || out.iter().any(|(f, _)| *f == file) {
                    continue;
                }
                let Ok(path) = resolve_in_workdir(&self.ctx.workdir, &file) else {
                    continue;
                };
                if path.is_dir() {
                    continue;
                }
                out.push((file, file_hash(&path).unwrap_or_else(|| "missing".into())));
            }
        }
        out
    }

    /// Ticks the plan for the files in `before` that a command changed.
    fn tick_plan_files(&mut self, before: &[(String, String)]) -> Result<(), SupervisorError> {
        let changed: Vec<&String> = before
            .iter()
            .filter(|(file, hash)| {
                let now = resolve_in_workdir(&self.ctx.workdir, file)
                    .ok()
                    .and_then(|p| file_hash(&p))
                    .unwrap_or_else(|| "missing".into());
                now != *hash
            })
            .map(|(file, _)| file)
            .collect();
        let Some((last, rest)) = changed.split_last() else {
            return Ok(());
        };
        for file in rest {
            let file = delegate::norm_path(file);
            if !self.state.plan_changed.contains(&file) {
                self.state.plan_changed.push(file);
            }
        }
        let last = (*last).clone();
        self.tick_plan(&last)
    }

    fn tick_plan(&mut self, path: &str) -> Result<(), SupervisorError> {
        if self.settings.executor_of.is_none() || self.state.plan.is_empty() {
            return Ok(());
        }
        let changed = delegate::norm_path(path);
        if !self.state.plan_changed.contains(&changed) {
            self.state.plan_changed.push(changed);
        }
        let before = self.state.plan.clone();
        for step in &mut self.state.plan {
            if !matches!(step.status, StepStatus::Pending | StepStatus::Running) {
                continue;
            }
            let files = delegate::action_files(&step.title);
            if !files.is_empty()
                && files.iter().all(|f| {
                    self.state
                        .plan_changed
                        .iter()
                        .any(|c| delegate::same_file(c, f))
                })
            {
                step.status = StepStatus::Done;
            }
        }
        self.point_plan();
        if self.state.plan != before {
            self.event(
                EventKind::Plan,
                delegate::plan_event(&self.state.plan, "progress"),
            )?;
        }
        Ok(())
    }

    /// Keeps an executor's plan true to where it is: after a few replies with no mark, it
    /// is shown its plan as the person sees it and asked to mark the step it is on.
    fn remind_to_mark(&mut self, marked: bool) {
        if self.settings.executor_of.is_none() || self.state.plan.is_empty() {
            return;
        }
        if marked || self.state.plan.iter().all(|s| s.settled()) {
            self.state.replies_since_mark = 0;
            return;
        }
        self.state.replies_since_mark += 1;
        if self.state.replies_since_mark < MARK_REMINDER {
            return;
        }
        self.state.replies_since_mark = 0;
        let mut text = String::from("Your plan, as the person watching sees it now:");
        for (index, step) in self.state.plan.iter().enumerate() {
            text.push_str(&format!(
                "\n{}. {} [{}]",
                index + 1,
                step.title,
                step.status.as_str()
            ));
        }
        text.push_str(&format!(
            "\nIf that is not where you are, call {} alongside your next call: the steps you finished as done, and the step you are on as running. Marking a later step settles the ones before it as done.",
            delegate::MARK_TOOL
        ));
        self.pending_notes.push(text);
    }

    /// Marks the first step that is not settled as the one running, and no other.
    fn point_plan(&mut self) {
        let mut first = true;
        for step in &mut self.state.plan {
            match step.status {
                StepStatus::Pending | StepStatus::Running if first => {
                    step.status = StepStatus::Running;
                    first = false;
                }
                StepStatus::Running => step.status = StepStatus::Pending,
                _ => {}
            }
        }
    }

    /// At the end of an executor's run, its plan shows how it ended: all done when the
    /// run finished or passed its checks, and the step it was on failed otherwise.
    fn settle_plan(&mut self, outcome: &Outcome) -> Result<(), SupervisorError> {
        if self.settings.executor_of.is_none() || self.state.plan.is_empty() {
            return Ok(());
        }
        let done = matches!(outcome, Outcome::Verified { .. } | Outcome::Finished { .. });
        let before = self.state.plan.clone();
        for step in &mut self.state.plan {
            match step.status {
                StepStatus::Pending | StepStatus::Running if done => step.status = StepStatus::Done,
                StepStatus::Running => step.status = StepStatus::Failed,
                _ => {}
            }
        }
        if self.state.plan != before {
            self.event(
                EventKind::Plan,
                delegate::plan_event(&self.state.plan, "ended"),
            )?;
        }
        Ok(())
    }

    /// Handles `mark_step`: an executor marks steps of its own plan.
    fn mark_tool(&mut self, step: u32, call: &ToolCall) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let status = match args.get("status").and_then(Value::as_str) {
            None => Some(StepStatus::Done),
            Some(text) => StepStatus::parse(text),
        };
        let mut numbers: Vec<u32> = args
            .get("steps")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_u64)
                    .map(|n| n as u32)
                    .collect()
            })
            .unwrap_or_default();
        numbers.extend(args.get("step").and_then(Value::as_u64).map(|n| n as u32));
        let len = self.state.plan.len();
        let problem = if len == 0 {
            Some("you have no plan to mark: your task came without one".to_string())
        } else if status.is_none() {
            Some("status is one of done, failed, skipped, running, or pending".to_string())
        } else if numbers.is_empty() {
            Some("give `steps`, the step numbers to mark".to_string())
        } else {
            numbers
                .iter()
                .find(|&&n| n == 0 || n as usize > len)
                .map(|n| format!("your plan has steps 1 to {len}, not {n}"))
        };
        if let Some(problem) = problem {
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(());
        }
        let status = status.unwrap_or(StepStatus::Done);
        // The plan is worked in order, so a step marked as reached settles the earlier
        // ones still open as done: an executor that marks only where it is keeps the
        // whole plan right.
        let forward = matches!(
            status,
            StepStatus::Done | StepStatus::Running | StepStatus::Skipped
        );
        let first = numbers.iter().copied().min().unwrap_or(1) as usize - 1;
        for (index, step) in self.state.plan.iter_mut().enumerate() {
            if numbers.contains(&(index as u32 + 1)) {
                step.status = status;
            } else if forward
                && index < first
                && matches!(step.status, StepStatus::Pending | StepStatus::Running)
            {
                step.status = StepStatus::Done;
            } else if status == StepStatus::Running && step.status == StepStatus::Running {
                step.status = StepStatus::Pending;
            }
        }
        if status != StepStatus::Running {
            self.point_plan();
        }
        self.event(
            EventKind::Plan,
            delegate::plan_event(&self.state.plan, "executor"),
        )?;
        let done = self.state.plan.iter().filter(|s| s.settled()).count();
        let content = format!("Marked. {done} of {len} steps of your plan are settled.");
        self.answer(step, call, true, &content, json!({}))?;
        Ok(())
    }

    fn set_step_status(
        &mut self,
        number: Option<u32>,
        status: StepStatus,
        why: &str,
    ) -> Result<(), SupervisorError> {
        let Some(index) = number.map(|n| n as usize - 1) else {
            return Ok(());
        };
        let Some(step) = self.state.plan.get_mut(index) else {
            return Ok(());
        };
        step.status = status;
        self.event(EventKind::Plan, delegate::plan_event(&self.state.plan, why))?;
        Ok(())
    }

    /// Handles `delegate`: runs the piece of work as an executor run of its own and
    /// answers with its report. Returns an outcome when the person stopped the run.
    fn delegate_tool(
        &mut self,
        step: u32,
        call: &ToolCall,
    ) -> Result<Option<Outcome>, SupervisorError> {
        self.log_call(step, call)?;
        self.take_executor_change()?;
        let mut args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        self.fill_from_refused(DELEGATE_TOOL, &mut args);
        let unpacked = delegate::unpack_task_fields(&mut args);
        self.note_unpacked(&unpacked);
        self.fill_task_from_step(&mut args);
        let mut ask = match delegate::parse_delegate(&args, self.state.plan.len()) {
            Ok(ask) => ask,
            Err(message) => {
                self.keep_refused(DELEGATE_TOOL, args);
                self.answer(step, call, false, &message, json!({}))?;
                return Ok(None);
            }
        };
        self.complete_handoff(&mut ask);
        // With files found for it, one that only reports would be taken for an edit.
        if !reads_only(&ask)
            && let Some(owns) = Self::better_owns(&ask.owns, &ask.task, &ask.actions)
        {
            ask.owns = owns;
        }
        let background = parallel::in_background(&args);
        self.vague_let_through = false;
        if let Some(problem) = self.vague_handoffs(std::slice::from_ref(&ask))
            && let Some(problem) = self.refuse_vague(problem)
        {
            self.keep_refused(DELEGATE_TOOL, args);
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(None);
        }
        self.refused_handoff = None;
        self.state.vague_streak = 0;
        let remaining = self.max_wall().saturating_sub(self.elapsed());
        if remaining.is_zero() {
            self.answer(
                step,
                call,
                false,
                "not run: the run's time budget is used up",
                json!({}),
            )?;
            return Ok(None);
        }
        if background {
            let problem = if self.launcher.is_none() {
                Some("not handed out: this run cannot work in the background. Leave `background` out and wait for the report.".to_string())
            } else if ask.owns.is_empty() && !reads_only(&ask) {
                // Its changes are merged by what it owns.
                self.keep_refused(DELEGATE_TOOL, args);
                Some("not handed out: work in the background that changes files needs `owns`, the files or folders only it changes. When it should only find something out and report, set `kind` to \"outcome\". Send the call again with only that field: the runtime keeps the rest.".to_string())
            } else {
                None
            };
            if let Some(problem) = problem {
                self.answer(step, call, false, &problem, json!({}))?;
                return Ok(None);
            }
            return self.hand_out_batch(step, call, vec![ask], true);
        }
        if let Some(problem) = self.clash_with_jobs(std::slice::from_ref(&ask)) {
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(None);
        }
        // The executor works in the planner's own folder, so its checks are tested there.
        if let Some(problem) = self
            .checks_written_wrong(&ask.checks)
            .or_else(|| self.baseline_problem(&ask.checks, self.ctx, "the working directory"))
        {
            let content = format!("not handed out: {problem} {HAND_OUT_AGAIN}");
            self.answer(step, call, false, &content, json!({}))?;
            return Ok(None);
        }
        if let Some(problem) = self.repeats_a_failure(std::slice::from_ref(&ask)) {
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(None);
        }
        // A handoff the runtime just let through as it was is not sent back again to be
        // split: that only starts the planner's refusals over.
        if !self.vague_let_through
            && let Some(problem) = self.could_go_side_by_side(&ask)
        {
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(None);
        }
        if let Some(plan) = self.executor_plan(&ask) {
            ask.task = format!("{}\n\n{plan}", ask.task);
        }
        let beside = self.job_areas();
        if let Some(brief) = self.team_brief(&beside) {
            ask.task = format!("{}\n\n{brief}", ask.task);
        }
        // Its own files keep the executor in its area.
        if !ask.owns.is_empty() {
            ask.task = format!(
                "{}\n\nYour area is: {}. Keep your changes inside it; if the task needs a change elsewhere, make only that one and say so in your report.",
                ask.task,
                ask.owns.join(", ")
            );
        }
        let mut number = self.state.delegations.len() as u32 + 1;
        let mut child_id = format!("{}-x{number}", self.run_id);
        while self.tasks.run(&child_id)?.is_some() {
            number += 1;
            child_id = format!("{}-x{number}", self.run_id);
        }
        let max_steps = self.handoff_budget(ask.max_steps, ask.probe);
        let mut contract = GoalContract::new(
            delegate::executor_goal(&ask.task, &self.contract.goal, ask.probe),
            max_steps,
            remaining.as_secs().max(1),
        );
        for check in &ask.checks {
            contract.add_command(check.clone(), 0);
        }
        self.state.delegations.push(Delegation {
            number,
            run_id: child_id.clone(),
            task: ask.task.clone(),
            step: ask.step,
            owns: ask.owns.clone(),
            executor: self.settings.executor_spec.clone(),
            ..Delegation::default()
        });
        self.state.hands_on_refused = 0;
        self.set_step_status(ask.step, StepStatus::Running, "delegated")?;
        self.save()?;

        // The tracked changes before the handoff, so its report shows only its own.
        let diff_before = if is_git_repo(&self.ctx.workdir) {
            git_diff(&self.ctx.workdir).ok()
        } else {
            None
        };
        let executor: &mut dyn ModelProvider = match self.own_executor.as_deref_mut() {
            Some(own) => own,
            None => match self.executor.as_deref_mut() {
                Some(e) => e,
                None => return Ok(None),
            },
        };
        let window = executor.capabilities().context_window as usize;
        let window = (window > 0).then_some(window);
        let mut settings = self.settings.clone();
        if ask.probe {
            // A probe is read-only even when the planner uses git checkpoints for builds.
            settings.git_checkpoints = false;
        }
        settings.model_spec = self.settings.executor_spec.clone();
        settings.executor_spec = None;
        settings.judge_spec = None;
        settings.context_window = window;
        settings.compact_at_tokens = compaction_threshold(self.settings.compact_at_tokens, window);
        settings.executor_of = Some(crate::supervisor::ExecutorOf {
            run: self.run_id.clone(),
            number,
            planner: self.settings.model_spec.clone(),
        });
        // Its own stop switch, in its box in the run folder, so the person can stop this
        // executor and leave the planner going. Stopping the run stops it too.
        let own_stop = self.settings.run_dir.as_deref().map(|dir| {
            let file = inbox::executor_box(dir, number).join(crate::paths::STOP_FILE);
            let _ = std::fs::remove_file(&file);
            file
        });
        let child_stop = match (&self.stop, &own_stop) {
            (Some(stop), Some(file)) => Some(stop.child(file)),
            (None, Some(file)) => Some(StopSignal::new().with_file(file)),
            (stop, None) => stop.clone(),
        };
        // A command it runs is cut short by its own stop as well as the run's.
        let mut child_ctx = self.ctx.clone();
        child_ctx
            .keep_out
            .extend(beside.into_iter().flat_map(|(_, owns)| owns));
        if let Some(stop) = child_stop.clone() {
            child_ctx.cancel = Some(makingrest_tools::Cancel::new(move || stop.is_stopped()));
        }
        let mut log = ExecutorLog::new(&mut *self.log, number);
        let services = Services {
            model: executor,
            tools: self.tools,
            ctx: &child_ctx,
            log: &mut log,
            tasks: &mut *self.tasks,
            memory: &mut *self.memory,
            desktop: self.desktop.as_deref_mut(),
            judge: None,
            reflector: None,
            stop: child_stop,
            executor: None,
            planner: Some(&mut *self.model),
            launcher: None,
        };
        let result = start_run(services, &child_id, contract, &[], settings);
        // Stopped by its own switch while the run goes on: the person stopped this one.
        let person_stopped = matches!(&result, Ok(r) if matches!(r.outcome, Outcome::Stopped { .. }))
            && !self.stop_requested();
        if let Some(file) = &own_stop {
            let _ = std::fs::remove_file(file);
        }
        let report = match result {
            Ok(report) => report,
            Err(SupervisorError::Setup(message)) => {
                let content = format!("not run: {message}");
                self.finish_delegation(number, "not_run", 0, TokenTotals::default())?;
                self.set_step_status(ask.step, StepStatus::Failed, "delegate failed")?;
                self.answer(step, call, false, &content, json!({"executor": number}))?;
                return Ok(None);
            }
            Err(other) => return Err(other),
        };

        let child_state: RunState = self
            .tasks
            .run(&child_id)?
            .and_then(|r| serde_json::from_value(r.state).ok())
            .unwrap_or_default();
        let checks: Vec<delegate::CheckLine> = self
            .tasks
            .tasks(&child_id)?
            .into_iter()
            .map(|t| delegate::CheckLine {
                passed: t.status == TaskStatus::Verified,
                description: t.description,
                output: t.last_output,
            })
            .collect();
        let changed_checks: Vec<String> = self
            .tasks
            .check_updates(&child_id)?
            .iter()
            .map(CheckUpdate::describe)
            .collect();
        let (changed, diff) = if is_git_repo(&self.ctx.workdir) {
            (
                changed_files(&self.ctx.workdir).ok(),
                git_diff(&self.ctx.workdir)
                    .ok()
                    .map(|after| delegate::diff_since(diff_before.as_deref(), &after)),
            )
        } else {
            (None, None)
        };
        let label = report.outcome.label();
        let done = matches!(
            report.outcome,
            Outcome::Verified { .. } | Outcome::Finished { .. }
        );
        let mut content = Report {
            number,
            outcome: label,
            detail: report.outcome.detail(),
            steps: report.steps,
            checks: &checks,
            changed_checks: &changed_checks,
            changed: changed.as_deref(),
            diff: diff.as_deref(),
            asked: child_state.planner_questions,
            person: &child_state.person_messages,
        }
        .text();
        if person_stopped {
            content.push_str(PERSON_STOPPED);
        }
        for said in &child_state.person_messages {
            self.state.person_messages.push(said.clone());
        }
        let extra = self
            .state
            .person_messages
            .len()
            .saturating_sub(PERSON_MESSAGES_KEPT);
        self.state.person_messages.drain(..extra);
        // What the person told the executor is part of what they want from the whole run.
        if !child_state.person_messages.is_empty() {
            self.stage_follow_up();
        }
        let declined = delegate::declined(label, report.outcome.detail());
        self.note_declined(number, declined);
        self.finish_delegation(number, label, report.steps, child_state.tokens)?;
        self.note_summary(number, report.outcome.detail());
        let status = if done {
            StepStatus::Done
        } else {
            StepStatus::Failed
        };
        self.set_step_status(ask.step, status, label)?;
        // A declined task is not one to look into and split; its report says what to do.
        if !done && !declined && !matches!(report.outcome, Outcome::Stopped { .. }) {
            self.after_failed_handoff(label);
        }
        self.answer(
            step,
            call,
            done,
            &content,
            json!({
                "executor": number,
                "executor_run": child_id,
                "outcome": label,
                "executor_steps": report.steps,
                "tokens": child_state.tokens,
            }),
        )?;
        if self.stop_requested() {
            return Ok(Some(Self::stopped()));
        }
        Ok(None)
    }

    /// The delegate calls of one reply as one side by side handoff, when the reply has two
    /// or more and side by side work is offered. It carries the first call's id. On a run
    /// with the desktop they stay apart and run one after another: only an executor that
    /// `delegate` runs gets the screen, so only one ever has the mouse and keyboard.
    fn delegates_together(&self, calls: &[ToolCall]) -> Option<ToolCall> {
        // One for the background is a job of its own, so the calls go out as they come.
        let background = |c: &ToolCall| {
            serde_json::from_str(&c.arguments)
                .is_ok_and(|args: Value| parallel::in_background(&args))
        };
        if self.executor.is_none()
            || self.launcher.is_none()
            || calls
                .iter()
                .any(|c| c.name == DELEGATE_TOOL && background(c))
            || self.desktop.is_some()
            || !is_git_repo(&self.ctx.workdir)
            || !self.specs.iter().any(|s| s.name == PARALLEL_TOOL)
        {
            return None;
        }
        let delegates: Vec<&ToolCall> = calls.iter().filter(|c| c.name == DELEGATE_TOOL).collect();
        if delegates.len() < 2 {
            return None;
        }
        let tasks: Vec<Value> = delegates
            .iter()
            .map(|c| {
                serde_json::from_str::<Value>(&c.arguments)
                    .ok()
                    .filter(Value::is_object)
            })
            .collect::<Option<_>>()?;
        Some(ToolCall {
            id: delegates[0].id.clone(),
            name: PARALLEL_TOOL.into(),
            arguments: json!({ "tasks": tasks }).to_string(),
        })
    }

    /// `delegate_parallel`: two or more executor runs at once, each in its own worktree
    /// and process, merged back into the working tree when all have ended.
    fn delegate_parallel_tool(
        &mut self,
        step: u32,
        call: &ToolCall,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let mut args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        self.fill_from_refused(PARALLEL_TOOL, &mut args);
        // A handoff split over several entries is put back together, rather than sent
        // back: a model that split it once tends to send the same split again.
        let mut folded = Vec::new();
        if let Some(tasks) = args.get_mut("tasks").and_then(Value::as_array_mut) {
            folded = delegate::merge_split_tasks(tasks);
        }
        // One task, as sent or once put back together, is a plain handoff. Refusing it
        // sent one model round the same call twenty times.
        if let Some([only]) = args
            .get("tasks")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            && only.is_object()
        {
            if !folded.is_empty() {
                self.pending_notes.push(format!(
                    "The runtime put the entries of your {PARALLEL_TOOL} tasks back together into one handoff and gave it to one executor with delegate. Next time give a handoff its task, owns, detail, actions, and checks in one entry."
                ));
            }
            // The planner chose to hand it out, so it is not sent back to be split.
            let phase = only.get("step").and_then(Value::as_u64).unwrap_or(0) as u32;
            if !self.state.lone_refused.contains(&phase) {
                self.state.lone_refused.push(phase);
            }
            let mut only = only.clone();
            if args["background"] == true {
                only["background"] = json!(true);
            }
            let lone = ToolCall {
                id: call.id.clone(),
                name: DELEGATE_TOOL.into(),
                arguments: only.to_string(),
            };
            return self.delegate_tool(step, &lone);
        }
        self.log_call(step, call)?;
        self.take_executor_change()?;
        if !folded.is_empty() {
            let list: Vec<String> = folded
                .iter()
                .map(|(from, into)| format!("{from} into {into}"))
                .collect();
            self.pending_notes.push(format!(
                "The runtime put entries of your {PARALLEL_TOOL} tasks together that were one handoff split apart ({}). Next time give each handoff its task, owns, detail, actions, and checks in one entry.",
                list.join(", ")
            ));
        }
        // A task for a plan step that does not say what it owns owns the step's area.
        if let Some(tasks) = args.get_mut("tasks").and_then(Value::as_array_mut) {
            let mut unpacked = Vec::new();
            for task in tasks.iter_mut() {
                for key in delegate::unpack_task_fields(task) {
                    if !unpacked.contains(&key) {
                        unpacked.push(key);
                    }
                }
            }
            self.note_unpacked(&unpacked);
            for task in tasks {
                self.fill_task_from_step(task);
                let given = match &task["owns"] {
                    Value::String(text) => !text.trim().is_empty(),
                    Value::Array(items) => !items.is_empty(),
                    _ => false,
                };
                // One that only reports has no files, and none are found for it: with
                // some it would be taken for work that changes them.
                let outcome = task["kind"]
                    .as_str()
                    .is_some_and(|kind| kind.trim() == "outcome");
                if (outcome && !given) || (given && task["owns"].is_string()) {
                    continue;
                }
                let plan_owns = task
                    .get("step")
                    .and_then(Value::as_u64)
                    .and_then(|n| self.state.plan.get((n as usize).wrapping_sub(1)))
                    .map(|s| s.owns.clone())
                    .filter(|o| !o.is_empty());
                if !given && let (Some(owns), Some(task)) = (plan_owns, task.as_object_mut()) {
                    task.insert("owns".into(), json!(owns));
                }
                // Still none, or the whole project: the files the task names. Each task
                // names its file far more often than it gives a usable `owns`.
                let strings = |key: &str| -> Vec<String> {
                    task.get(key)
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                };
                let text = task
                    .get("task")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let (Some(owns), Some(task)) = (
                    Self::better_owns(&strings("owns"), &text, &strings("actions")),
                    task.as_object_mut(),
                ) {
                    task.insert("owns".into(), json!(owns));
                }
            }
        }
        let mut asks = match parallel::parse_parallel(&args, self.state.plan.len()) {
            Ok(asks) => asks,
            Err(mut message) => {
                if (2..=MAX_PARALLEL).contains(&args["tasks"].as_array().map_or(0, Vec::len)) {
                    message.push_str(" Each task's fields go in its place in `tasks`, with {} for a task that needs none: the runtime keeps the rest of this handoff.");
                    self.keep_refused(PARALLEL_TOOL, args);
                }
                self.answer(step, call, false, &message, json!({}))?;
                return Ok(None);
            }
        };
        for ask in &mut asks {
            self.complete_handoff(ask);
        }
        if let Some(problem) = self.vague_handoffs(&asks)
            && let Some(problem) = self.refuse_vague(problem)
        {
            self.keep_refused(PARALLEL_TOOL, args);
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(None);
        }
        self.refused_handoff = None;
        self.state.vague_streak = 0;
        let background = parallel::in_background(&args);
        self.hand_out_batch(step, call, asks, background)
    }

    /// Hands `asks` to executors in their own processes. In the background it answers once
    /// they have started. Otherwise it waits for them, merges what they did, and answers
    /// with their reports.
    fn hand_out_batch(
        &mut self,
        step: u32,
        call: &ToolCall,
        asks: Vec<delegate::DelegateArgs>,
        background: bool,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let mut batch = match self.hand_out(step, call, asks)? {
            HandOut::Out(batch) => batch,
            HandOut::Refused => return Ok(None),
            HandOut::Stopped => return Ok(Some(Self::stopped())),
        };
        // When none could start there is nothing to come back for.
        if background && batch.followers.iter().any(|f| f.error.is_none()) {
            self.start_job(step, call, batch)?;
            return Ok(None);
        }
        self.follow(&mut batch.followers, false)?;
        let settled = self.settle_batch(&batch.base, &batch.followers)?;
        self.remove_trees(step, &settled.numbers)?;
        if let Some(failed) = &settled.failed {
            self.after_failed_handoff(failed);
        }
        self.answer(
            step,
            call,
            settled.all_done,
            &settled.report,
            json!({"executors": settled.numbers, "outcomes": settled.outcomes}),
        )?;
        // Stopped for going over time, the run loop ends the run on its time limit.
        if self.stop_requested() {
            return Ok(Some(Self::stopped()));
        }
        Ok(None)
    }

    /// Gives each of `asks` its own copy of the repository and starts its executor there.
    fn hand_out(
        &mut self,
        step: u32,
        call: &ToolCall,
        asks: Vec<delegate::DelegateArgs>,
    ) -> Result<HandOut, SupervisorError> {
        let Some(launcher) = self.launcher else {
            let content = "not available in this run: use delegate";
            self.answer(step, call, false, content, json!({}))?;
            return Ok(HandOut::Refused);
        };
        let lone = asks.len() == 1;
        let whose = |i: usize| {
            if lone {
                String::new()
            } else {
                format!("Task {}: ", i + 1)
            }
        };
        // What is plainly wrong is told before any copy of the repository is made.
        let wrong: Vec<String> = asks
            .iter()
            .enumerate()
            .filter_map(|(i, ask)| {
                let problem = self.checks_written_wrong(&ask.checks)?;
                Some(format!("{}{problem}", whose(i)))
            })
            .collect();
        if !wrong.is_empty() {
            let content = format!("not handed out: {}\n{HAND_OUT_AGAIN}", wrong.join("\n"));
            self.answer(step, call, false, &content, json!({}))?;
            return Ok(HandOut::Refused);
        }
        if let Some(problem) = self.clash_with_jobs(&asks) {
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(HandOut::Refused);
        }
        if let Some(problem) = self.repeats_a_failure(&asks) {
            self.answer(step, call, false, &problem, json!({}))?;
            return Ok(HandOut::Refused);
        }
        if self.elapsed() >= self.max_wall() {
            let content = "not run: the run's time budget is used up";
            self.answer(step, call, false, content, json!({}))?;
            return Ok(HandOut::Refused);
        }
        let workdir = self.ctx.workdir.clone();
        // Without a repository there are no copies, and executors would share a tree that
        // their shell commands write to.
        if !is_git_repo(&workdir)
            && let Err(e) = init_repo(&workdir)
        {
            let content = format!(
                "not run: could not initialize a git repository for isolated parallel work: {e}"
            );
            let why = json!({"reason": "git_init_failed"});
            self.answer(step, call, false, &content, why)?;
            return Ok(HandOut::Refused);
        }
        let started_ms = crate::eventlog::now_ms();
        let prepared = repo_root(&workdir).and_then(|(top, prefix)| {
            let base = snapshot(&workdir, "MakingRest: the tree before parallel handoffs")?;
            Ok((top, prefix, base))
        });
        let (top, prefix, base) = match prepared {
            Ok(prepared) => prepared,
            Err(e) => {
                let content = format!(
                    "not run: {e}. Hand the work out one piece at a time with delegate, without `background`."
                );
                self.answer(step, call, false, &content, json!({}))?;
                return Ok(HandOut::Refused);
            }
        };
        // Absolute, because git makes the worktrees from inside the repository.
        let trees = match &self.settings.run_dir {
            Some(dir) => dir.join("worktrees"),
            None => std::env::temp_dir().join(format!(
                "makingrest-{}-{}-worktrees",
                self.run_id,
                std::process::id()
            )),
        };
        let trees = std::path::absolute(&trees).unwrap_or(trees);
        // Worktrees an earlier session of this run left when it was killed take room
        // and would collide with the new ones.
        self.clear_trees(&top, &trees);

        /// Where one task's executor will work.
        struct Place {
            number: u32,
            run_id: String,
            /// Its worktree.
            tree: PathBuf,
            workdir: PathBuf,
            copied: Result<(), String>,
        }
        let mut places: Vec<Place> = Vec::new();
        for _ in &asks {
            let mut number = (self.state.delegations.len() + places.len()) as u32 + 1;
            let mut run_id = format!("{}-x{number}", self.run_id);
            while self.tasks.run(&run_id)?.is_some()
                || self.state.delegations.iter().any(|d| d.run_id == run_id)
                || places.iter().any(|p| p.run_id == run_id)
            {
                number += 1;
                run_id = format!("{}-x{number}", self.run_id);
            }
            let tree = trees.join(format!("x{number}"));
            places.push(Place {
                number,
                run_id,
                workdir: parallel::workdir_in(&tree, &prefix),
                copied: add_worktree(&top, &tree, &base).map_err(|e| e.to_string()),
                tree,
            });
        }
        // Each task's checks are tested in the copy its executor gets: what passes or runs
        // in the planner's folder may not there, and the other way round.
        let mut wrong = Vec::new();
        for (i, (ask, place)) in asks.iter().zip(&places).enumerate() {
            if self.stop_requested() {
                self.clear_trees(&top, &trees);
                let content = "not run: the run was asked to stop";
                self.answer(step, call, false, content, json!({"stopped": true}))?;
                return Ok(HandOut::Stopped);
            }
            if place.copied.is_err() {
                continue;
            }
            let mut ctx = self.ctx.clone();
            ctx.workdir = place.workdir.clone();
            let copy =
                "this executor's own copy of the repository, which leaves out files git ignores";
            if let Some(problem) = self.baseline_problem(&ask.checks, &ctx, copy) {
                wrong.push(format!("{}{problem}", whose(i)));
            }
        }
        if !wrong.is_empty() {
            self.clear_trees(&top, &trees);
            let content = format!(
                "{}: {}\n{HAND_OUT_AGAIN}",
                if lone {
                    "not handed out"
                } else {
                    "none of the tasks was handed out"
                },
                wrong.join("\n")
            );
            self.answer(step, call, false, &content, json!({}))?;
            return Ok(HandOut::Refused);
        }
        // Testing the checks took some of the time that was left.
        let remaining = self.max_wall().saturating_sub(self.elapsed());

        let mut followers = Vec::new();
        let areas: Vec<(String, Vec<String>)> = asks
            .iter()
            .map(|a| (clip_line(bare_task(&a.task), 80), a.owns.clone()))
            .collect();
        let others = self.job_areas();
        for (index, (mut ask, place)) in asks.into_iter().zip(places).enumerate() {
            let beside: Vec<(String, Vec<String>)> = areas
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != index)
                .map(|(_, a)| a)
                .chain(&others)
                .cloned()
                .collect();
            if let Some(plan) = self.executor_plan(&ask) {
                ask.task = format!("{}\n\n{plan}", ask.task);
            }
            if let Some(brief) = self.team_brief(&beside) {
                ask.task = format!("{}\n\n{brief}", ask.task);
            }
            ask.task = format!("{}\n\n{}", ask.task, parallel::area_text(&ask.owns));
            // The others' areas, which its file tools leave alone: told to keep to its
            // own, executors still redid the others' work.
            let mut keep_out: Vec<String> = Vec::new();
            for path in beside.iter().flat_map(|(_, owns)| owns) {
                if !ask.owns.contains(path) && !keep_out.contains(path) {
                    keep_out.push(path.clone());
                }
            }
            self.state.delegations.push(Delegation {
                number: place.number,
                run_id: place.run_id.clone(),
                task: ask.task.clone(),
                step: ask.step,
                worktree: Some(place.tree.to_string_lossy().into_owned()),
                owns: ask.owns.clone(),
                executor: self.settings.executor_spec.clone(),
                ..Delegation::default()
            });
            self.state.hands_on_refused = 0;
            self.set_step_status(ask.step, StepStatus::Running, "delegated side by side")?;
            // Saved before it starts, so a resume knows of every run that may be going.
            self.save()?;
            let started = place.copied.and_then(|()| {
                launcher.launch(&ExecutorLaunch {
                    run_id: place.run_id,
                    number: place.number,
                    parent_run: self.run_id.clone(),
                    goal: delegate::executor_goal(&ask.task, &self.contract.goal, ask.probe),
                    checks: ask.checks.clone(),
                    max_steps: self.handoff_budget(ask.max_steps, ask.probe),
                    max_secs: remaining.as_secs().max(1),
                    workdir: place.workdir,
                    executor_spec: self.settings.executor_spec.clone(),
                    planner_spec: self.settings.model_spec.clone(),
                    project: self.settings.project.clone(),
                    workbench_mode: self.settings.workbench.as_ref().map(|w| w.mode),
                    game_id: executor_game_id(
                        self.settings.game_id.as_deref(),
                        self.state.game_id.clone(),
                    ),
                    game_dir: self.settings.game_dir.clone(),
                    menu_template: self
                        .settings
                        .workbench
                        .as_ref()
                        .and_then(|w| w.menu_template.clone()),
                    menu_template_snapshot: self
                        .settings
                        .workbench
                        .as_ref()
                        .filter(|w| w.menu_template.is_some())
                        .and(self.settings.run_dir.as_ref())
                        .map(|dir| dir.join("workbench").join("menu.json")),
                    profile: self.state.tool_profile.clone(),
                    compact_at: self.settings.compact_at_tokens,
                    keep_out,
                    owns: ask.owns.clone(),
                })
            });
            followers.push(Follower::new(place.number, started));
        }
        Ok(HandOut::Out(Batch {
            base,
            started_ms,
            followers,
        }))
    }

    /// Follows executors, copying their events in as they come, until all have ended. When
    /// the run is stopped or well over its time they are asked to stop. `may_leave` comes
    /// back before that instead, when something else needs the planner. Returns whether
    /// all have ended.
    fn follow(
        &mut self,
        followers: &mut [Follower],
        may_leave: bool,
    ) -> Result<bool, SupervisorError> {
        loop {
            for follower in followers.iter_mut() {
                follower.poll(&mut *self.log)?;
            }
            self.poll_jobs()?;
            if followers.iter().all(Follower::ended) {
                return Ok(true);
            }
            if may_leave
                && (self.stop_requested()
                    || self.elapsed() >= self.max_wall()
                    || self.person_waits())
            {
                return Ok(false);
            }
            // Each executor has the time left as its own limit. A minute past the
            // planner's budget, one that is still going is stuck.
            let overdue = self.elapsed() > self.max_wall() + Duration::from_secs(60);
            if overdue || self.stop_requested() {
                followers.iter_mut().for_each(Follower::stop);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Whether the person sent a message the planner has not read.
    fn person_waits(&self) -> bool {
        self.message_box()
            .is_some_and(|dir| !inbox::pending(&dir).is_empty())
    }

    /// Merges what executors that have ended did, the finished ones first, settles their
    /// handoffs, and writes their report in task order.
    fn settle_batch(
        &mut self,
        base: &str,
        followers: &[Follower],
    ) -> Result<Settled, SupervisorError> {
        let workdir = self.ctx.workdir.clone();
        let repo = repo_root(&workdir).map_err(|e| e.to_string());
        let prefix = repo.as_ref().map(|r| r.1.clone()).unwrap_or_default();
        let run_dir = self
            .settings
            .run_dir
            .clone()
            .unwrap_or_else(std::env::temp_dir);
        let runs: Vec<Delegation> = followers
            .iter()
            .map(|f| {
                let known = self.state.delegations.iter().find(|d| d.number == f.number);
                known.cloned().unwrap_or_default()
            })
            .collect();
        let mut order: Vec<usize> = (0..followers.len()).collect();
        order.sort_by_key(|&i| !followers[i].summary.done());
        let mut merges: Vec<(String, String)> =
            vec![(String::new(), String::new()); followers.len()];
        // Changes each one made outside its own files, left out of the working tree, and
        // where their patch was saved.
        let mut left_out: Vec<(Vec<String>, Option<PathBuf>)> =
            vec![(Vec::new(), None); followers.len()];
        for &i in &order {
            let run = &runs[i];
            if followers[i].error.is_some() {
                merges[i].1 = "It did not start, so there is nothing to merge.".into();
                continue;
            }
            let patch = repo.as_ref().map_err(String::clone).and_then(|(top, _)| {
                let tree = Path::new(run.worktree.as_deref().unwrap_or_default());
                snapshot(
                    &parallel::workdir_in(tree, &prefix),
                    "MakingRest: an executor's work",
                )
                .and_then(|done| diff_commits(top, base, &done))
                .map_err(|e| e.to_string())
            });
            // Only its own files go into the working tree: a change to another's files
            // would clash with theirs, and one to files nobody owns was nobody's task.
            // One that owns none was only to report, so nothing of its copy goes in.
            let patch = patch.map(|full| {
                let (mine, rest, strays) = if run.owns.is_empty() {
                    let files = delegate::patch_files(&full)
                        .into_iter()
                        .map(|f| f.strip_prefix(&prefix).map(str::to_string).unwrap_or(f))
                        .collect();
                    (String::new(), full, files)
                } else {
                    delegate::split_patch(&full, &run.owns, &prefix)
                };
                if !strays.is_empty() {
                    let saved = run_dir.join(format!("{}-outside.patch", run.run_id));
                    let kept = std::fs::write(&saved, &rest).is_ok().then_some(saved);
                    left_out[i] = (strays, kept);
                }
                mine
            });
            merges[i] = match patch {
                Err(e) => (
                    String::new(),
                    format!("Its changes could not be read: {e}."),
                ),
                Ok(patch) if patch.trim().is_empty() => {
                    let note = if run.owns.is_empty() && !left_out[i].0.is_empty() {
                        "Nothing was merged."
                    } else {
                        "It changed no files."
                    };
                    (patch, note.into())
                }
                Ok(patch) => {
                    crate::checkmemo::something_changed();
                    let applied = apply_patch(&workdir, &patch);
                    match applied {
                        Ok(()) => (
                            patch,
                            "Its changes were applied to the working tree.".into(),
                        ),
                        // Another executor made the same changes and they were applied first.
                        Err(_) if patch_is_applied(&workdir, &patch) => (
                            patch,
                            "Its changes were already in the working tree: an executor before it in this list made the same ones. Nothing more to apply, and nothing to hand out again.".into(),
                        ),
                        Err(e) => {
                            let saved = run_dir.join(format!("{}.patch", run.run_id));
                            let note = match std::fs::write(&saved, &patch) {
                                Ok(()) => format!("The patch is saved at {}.", saved.display()),
                                Err(_) => "The patch could not be saved.".to_string(),
                            };
                            (
                                patch,
                                format!(
                                    "Its changes could NOT be applied, because the working tree changed under them ({e}). Nothing of it was applied. {note} Hand out a task that makes these changes again on top of the current files."
                                ),
                            )
                        }
                    }
                }
            };
        }

        let lone = followers.len() == 1;
        let mut reports = Vec::new();
        let mut numbers = Vec::new();
        let mut outcomes = Vec::new();
        let mut failed_phases: Vec<u32> = Vec::new();
        for (i, (follower, run)) in followers.iter().zip(&runs).enumerate() {
            let summary = &follower.summary;
            let label = follower.outcome();
            let detail = follower.error.clone().or_else(|| summary.detail.clone());
            let checks: Vec<delegate::CheckLine> =
                summary.checks.iter().map(|(_, c)| c.clone()).collect();
            let (patch, merge) = &merges[i];
            let text = Report {
                number: follower.number,
                outcome: label,
                detail: detail.as_deref(),
                steps: summary.steps,
                checks: &checks,
                changed_checks: &summary.changed_checks,
                changed: None,
                diff: Some(patch.as_str()),
                asked: summary.asked,
                person: &[],
            }
            .text();
            let (strays, saved) = &left_out[i];
            let saved = saved
                .as_ref()
                .map(|p| format!("; their patch is saved at {}", p.display()))
                .unwrap_or_default();
            let crosswork = if strays.is_empty() {
                String::new()
            } else if run.owns.is_empty() {
                format!(
                    "\nNOT MERGED: it was only to report, but its copy has changed files: {}. They were left out of the working tree{saved}.",
                    strays.join(", ")
                )
            } else {
                self.remember_coupling(&run.owns, strays)?;
                format!(
                    "\nCROSSWORK, NOT MERGED: it changed files outside its area ({}): {}. Those changes were left out of the working tree{saved}. If they are needed, hand them to the executor that owns those files, or in a later handoff that owns them.",
                    run.owns.join(", "),
                    strays.join(", ")
                )
            };
            reports.push(format!(
                "Task{}: {}\n{text}\n{merge}{crosswork}{}",
                if lone {
                    String::new()
                } else {
                    format!(" {}", i + 1)
                },
                clip_line(&run.task, 120),
                if follower.person_stopped {
                    PERSON_STOPPED
                } else {
                    ""
                }
            ));
            numbers.push(follower.number);
            outcomes.push(label.to_string());
            if label == "not_ended" {
                // Should it be going after all, it is not to go on alone.
                if let Some(launcher) = self.launcher {
                    launcher.stop_run(&run.run_id);
                }
                if self.tasks.run(&run.run_id)?.is_some() {
                    self.tasks.set_run_status(
                        &run.run_id,
                        RunStatus::Stopped,
                        Some("its process ended without finishing the run"),
                    )?;
                }
            }
            self.note_declined(
                follower.number,
                delegate::declined(label, detail.as_deref()),
            );
            self.finish_delegation(follower.number, label, summary.steps, summary.tokens)?;
            self.note_summary(follower.number, summary.detail.as_deref());
            // Several executors may share a phase: it is done only when none failed.
            let status = if summary.done() {
                StepStatus::Done
            } else {
                failed_phases.extend(run.step);
                StepStatus::Failed
            };
            if status == StepStatus::Failed || !run.step.is_some_and(|n| failed_phases.contains(&n))
            {
                self.set_step_status(run.step, status, label)?;
            }
        }
        // One the person stopped is not a failure to look into, nor is a declined one.
        let declined = |f: &Follower| {
            self.state
                .delegations
                .iter()
                .any(|d| d.number == f.number && d.declined)
        };
        let failed = followers
            .iter()
            .find(|f| {
                !f.person_stopped && !matches!(f.outcome(), "verified" | "finished") && !declined(f)
            })
            .map(|f| f.outcome().to_string());
        let reports = reports.join("\n\n---\n\n");
        let report = if lone {
            format!(
                "The executor worked in its own copy of the repository, made when you handed the work out.\n\n{reports}\n\nIt worked and was checked in that copy, without what changed since. Look at the working tree and run the checks before you finish."
            )
        } else {
            format!(
                "{} executor runs worked side by side, each in its own copy of the repository.\n\n{reports}\n\nEach piece was checked in its own copy, not together with the others. Look at the working tree and run the checks before you finish.",
                followers.len()
            )
        };
        Ok(Settled {
            report,
            all_done: followers
                .iter()
                .all(|f| f.error.is_none() && f.summary.done()),
            numbers,
            outcomes,
            failed,
        })
    }

    /// Removes the worktrees in `trees`, but not those background jobs still need.
    fn clear_trees(&self, top: &Path, trees: &Path) {
        let Ok(entries) = std::fs::read_dir(trees) else {
            return;
        };
        for path in entries.filter_map(Result::ok).map(|e| e.path()) {
            let needed = self.unsettled_jobs().any(|job| {
                job.executors.iter().any(|e| {
                    path.file_name()
                        .is_some_and(|name| name.to_string_lossy() == format!("x{}", e.number))
                })
            });
            if !needed && remove_worktree(top, &path).is_err() {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }

    /// Removes the worktrees of executors whose changes were merged.
    fn remove_trees(&mut self, step: u32, numbers: &[u32]) -> Result<(), SupervisorError> {
        let trees: Vec<String> = self
            .state
            .delegations
            .iter()
            .filter(|d| numbers.contains(&d.number))
            .filter_map(|d| d.worktree.clone())
            .filter(|tree| Path::new(tree).exists())
            .collect();
        let Ok((top, _)) = repo_root(&self.ctx.workdir) else {
            return Ok(());
        };
        for tree in trees {
            if let Err(e) = remove_worktree(&top, Path::new(&tree)) {
                self.event(
                    EventKind::Memory,
                    json!({"step": step, "action": "worktree_left", "path": tree, "error": e.to_string()}),
                )?;
            }
        }
        Ok(())
    }

    /// The background jobs whose changes are not in the working tree yet.
    fn unsettled_jobs(&self) -> impl Iterator<Item = &Job> {
        self.state.jobs.iter().filter(|j| j.ended_seq.is_none())
    }

    /// What the executors of unsettled jobs do, and the files each owns.
    fn job_areas(&self) -> Vec<(String, Vec<String>)> {
        self.unsettled_jobs()
            .flat_map(|job| &job.executors)
            .filter_map(|e| self.state.delegations.iter().find(|d| d.number == e.number))
            .map(|d| (clip_line(bare_task(&d.task), 80), d.owns.clone()))
            .collect()
    }

    /// Why `asks` cannot go out beside the background jobs: one of them has a file they
    /// need, or there would be too many executors at once.
    fn clash_with_jobs(&self, asks: &[delegate::DelegateArgs]) -> Option<String> {
        for job in self.unsettled_jobs() {
            for held in self
                .state
                .delegations
                .iter()
                .filter(|d| job.has(d.number))
                .flat_map(|d| &d.owns)
            {
                let key = parallel::claim_key(held);
                let wanted = asks.iter().flat_map(|a| &a.owns).find(|path| {
                    parallel::claim_key(path)
                        .zip(key.as_deref())
                        .is_some_and(|(a, b)| parallel::claims_overlap(&a, b))
                });
                if let Some(wanted) = wanted {
                    return Some(format!(
                        "not handed out: `{wanted}` belongs to background job {} (`{held}`) until you collect it, and its changes are not in the working tree before that. Collect it first with {COLLECT_TOOL}, or hand out work on other files.",
                        job.id
                    ));
                }
            }
        }
        let busy = self
            .live_jobs
            .iter()
            .flat_map(|j| &j.followers)
            .filter(|f| !f.ended())
            .count();
        (busy > 0 && busy + asks.len() > MAX_PARALLEL).then(|| {
            format!(
                "not handed out: {busy} executors are working in the background and at most {MAX_PARALLEL} work at once. Collect a job first with {COLLECT_TOOL}, or hand out fewer pieces."
            )
        })
    }

    /// Records a batch as a background job and tells the planner how to come back to it.
    fn start_job(
        &mut self,
        step: u32,
        call: &ToolCall,
        batch: Batch,
    ) -> Result<(), SupervisorError> {
        let numbers: Vec<u32> = batch.followers.iter().map(|f| f.number).collect();
        let job = Job {
            id: format!("job-{}", numbers[0]),
            step,
            started_ms: batch.started_ms,
            base: batch.base,
            executors: batch
                .followers
                .iter()
                .map(|f| JobExecutor {
                    number: f.number,
                    events: f.events.clone(),
                    error: f.error.clone(),
                })
                .collect(),
            ended_seq: None,
            collected: false,
        };
        let runs = self.runs_of(&job);
        self.event(
            EventKind::Memory,
            json!({"step": step, "action": parallel::JOB_STARTED, "job": job, "delegations": runs}),
        )?;
        let id = job.id.clone();
        self.state.jobs.push(job);
        self.live_jobs.push(LiveJob {
            id: id.clone(),
            followers: batch.followers,
            told: false,
        });
        self.save()?;
        self.step_learned = true;
        let at_work: Vec<String> = runs
            .iter()
            .map(|d| {
                let task = clip_line(bare_task(&d.task), 80);
                format!("executor run {}, {task}", d.number)
            })
            .collect();
        let mut content = format!(
            "{id} is at work in the background: {}. Go on with something else that is useful now. {STATUS_TOOL} shows how it is doing, and {COLLECT_TOOL} gets its report and its changes, waiting for them with `wait: true`. Until then its changes are not in the working tree, and you cannot finish.",
            at_work.join("; ")
        );
        if self.desktop.is_some() {
            content.push_str(" It has no screen: work that needs one goes out with delegate, without `background`.");
        }
        let data = json!({"job": id, "executors": numbers, "background": true});
        self.answer(step, call, true, &content, data)?;
        Ok(())
    }

    fn runs_of(&self, job: &Job) -> Vec<Delegation> {
        let runs = self.state.delegations.iter();
        runs.filter(|d| job.has(d.number)).cloned().collect()
    }

    /// Copies in what the executors of background jobs did since the last look.
    fn poll_jobs(&mut self) -> Result<(), SupervisorError> {
        for follower in self.live_jobs.iter_mut().flat_map(|j| &mut j.followers) {
            self.job_news |= follower.poll(&mut *self.log)?;
        }
        Ok(())
    }

    /// Tells the planner, once each, of background jobs that have ended.
    fn announce_ended_jobs(&mut self) {
        for job in &mut self.live_jobs {
            if job.ended() && !std::mem::replace(&mut job.told, true) {
                self.pending_notes.push(format!(
                    "Background job {} has ended. Get its report and its changes with {COLLECT_TOOL}.",
                    job.id
                ));
            }
        }
    }

    /// The background job a call names, by its place in the list. A call that names none
    /// means the only one not collected yet.
    fn named_job(&self, args: &Value) -> Result<usize, String> {
        let jobs = &self.state.jobs;
        let list = |all: Vec<&Job>| {
            let ids: Vec<&str> = all.iter().map(|j| j.id.as_str()).collect();
            ids.join(", ")
        };
        let named = match [&args["job"], &args["id"]]
            .into_iter()
            .find(|v| !v.is_null())
        {
            Some(Value::String(text)) => text.trim().to_string(),
            Some(other) => other.to_string(),
            None => {
                let open: Vec<&Job> = jobs.iter().filter(|j| !j.collected).collect();
                return match open.as_slice() {
                    [only] => Ok(jobs.iter().position(|j| j.id == only.id).unwrap_or(0)),
                    [] => Err("no background job is waiting to be collected".into()),
                    _ => Err(format!("name the `job`: one of {}", list(open))),
                };
            }
        };
        jobs.iter()
            .position(|j| j.id == named || j.id == format!("job-{named}"))
            .ok_or_else(|| {
                if jobs.is_empty() {
                    format!("there is no job `{named}`: nothing was handed out in the background")
                } else {
                    format!(
                        "there is no job `{named}`; the jobs of this run are {}",
                        list(jobs.iter().collect())
                    )
                }
            })
    }

    /// How a job stands, with a line for each of its executors.
    fn job_text(&self, job: &Job) -> String {
        let live = self.live_jobs.iter().find(|l| l.id == job.id);
        let state = if job.collected {
            "collected"
        } else if live.is_some_and(|l| !l.ended()) {
            "still working"
        } else {
            "ended, waiting to be collected"
        };
        let minutes = crate::eventlog::now_ms().saturating_sub(job.started_ms) / 60_000;
        let mut text = format!(
            "- {}: {state}. Handed out at step {}, {minutes} min ago.",
            job.id, job.step
        );
        for run in self.runs_of(job) {
            let task = clip_line(bare_task(&run.task), 80);
            let follower = live.and_then(|l| l.followers.iter().find(|f| f.number == run.number));
            let how = match (&run.outcome, follower) {
                (Some(outcome), _) => format!("ended as {outcome}"),
                (None, Some(f)) if f.ended() => format!("ended as {}", f.outcome()),
                (None, Some(f)) => {
                    let last = f.summary.last_call.as_deref();
                    format!(
                        "working, replies so far: {}{}",
                        f.summary.replies,
                        last.map(|call| format!(", last call: {}", clip_line(call, 160)))
                            .unwrap_or_default()
                    )
                }
                (None, None) => "not followed".into(),
            };
            text.push_str(&format!("\n  - executor run {}, {task}: {how}", run.number));
        }
        text
    }

    /// Handles `delegate_status`. It never waits.
    fn job_status_tool(&mut self, step: u32, call: &ToolCall) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        self.poll_jobs()?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let shown: Vec<Job> = if args["job"].is_null() && args["id"].is_null() {
            let open = self.state.jobs.iter().filter(|j| !j.collected);
            open.cloned().collect()
        } else {
            match self.named_job(&args) {
                Ok(index) => vec![self.state.jobs[index].clone()],
                Err(problem) => {
                    self.answer(step, call, false, &problem, json!({}))?;
                    return Ok(());
                }
            }
        };
        let mut content = if shown.is_empty() {
            "No background job is waiting to be collected.".to_string()
        } else {
            let lines: Vec<String> = shown.iter().map(|job| self.job_text(job)).collect();
            lines.join("\n")
        };
        let ids: Vec<String> = shown.into_iter().map(|j| j.id).collect();
        if self.live_jobs.iter().any(|l| !l.ended()) {
            content.push_str(&format!(
                "\nWith nothing else to do, call {COLLECT_TOOL} with `wait: true` rather than looking again."
            ));
        }
        for job in &mut self.live_jobs {
            job.told |= job.ended() && ids.contains(&job.id);
        }
        // Looking again at work that did nothing since is no progress.
        self.step_learned |= std::mem::take(&mut self.job_news);
        self.answer(step, call, true, &content, json!({"jobs": ids}))?;
        Ok(())
    }

    /// Handles `delegate_collect`: gives a background job's report, merging its changes the
    /// first time. Returns an outcome when the person stopped the run meanwhile.
    fn collect_tool(
        &mut self,
        step: u32,
        call: &ToolCall,
    ) -> Result<Option<Outcome>, SupervisorError> {
        self.log_call(step, call)?;
        self.poll_jobs()?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let index = match self.named_job(&args) {
            Ok(index) => index,
            Err(problem) => {
                self.answer(step, call, false, &problem, json!({}))?;
                return Ok(None);
            }
        };
        let id = self.state.jobs[index].id.clone();
        if let Some(at) = self.live_jobs.iter().position(|l| l.id == id) {
            let mut live = self.live_jobs.remove(at);
            let stop = args["stop"] == true;
            if stop {
                live.followers.iter_mut().for_each(Follower::stop);
            }
            let ended = if stop || args["wait"] == true {
                self.follow(&mut live.followers, !stop)?
            } else {
                live.ended()
            };
            if !ended {
                self.live_jobs.insert(at, live);
                self.step_learned |= std::mem::take(&mut self.job_news);
                let stopped = self.stop_requested();
                let why = if args["wait"] != true {
                    "It has no report yet. Go on with something else, or collect it with `wait: true` when nothing else is left to do."
                } else if stopped {
                    "The run was asked to stop, so the wait ended."
                } else if self.person_waits() {
                    "The wait ended early because the person sent you a message."
                } else {
                    "The wait ended because the run's time is used up."
                };
                let content = format!("{}\n{why}", self.job_text(&self.state.jobs[index]));
                let data = json!({"job": id, "ended": false});
                self.answer(step, call, true, &content, data)?;
                return Ok(stopped.then(Self::stopped));
            }
            let failed = self.settle_job(index, &live.followers)?;
            // What the planner stopped itself is not a failure to look into.
            if let Some(failed) = failed.filter(|_| !stop) {
                self.after_failed_handoff(&failed);
            }
        }
        let job = self.state.jobs[index].clone();
        let (ok, report) = self.job_report(&job)?;
        let content = if job.collected {
            format!("You collected {id} before, so nothing was merged now. Its report:\n\n{report}")
        } else {
            report
        };
        let numbers: Vec<u32> = job.executors.iter().map(|e| e.number).collect();
        let data = json!({"job": id, "ended": true, "executors": numbers});
        self.answer(step, call, ok, &content, data)?;
        if !job.collected {
            self.step_learned = true;
            self.mark_collected(index)?;
        }
        Ok(self.stop_requested().then(Self::stopped))
    }

    /// Merges the changes of a job whose executors have ended and keeps its report in the
    /// log. Returns how the first that failed on its own ended.
    fn settle_job(
        &mut self,
        index: usize,
        followers: &[Follower],
    ) -> Result<Option<String>, SupervisorError> {
        let step = self.steps;
        let job = self.state.jobs[index].clone();
        let settled = self.settle_batch(&job.base, followers)?;
        let runs = self.runs_of(&job);
        let seq = self.event(
            EventKind::Memory,
            json!({
                "step": step,
                "action": parallel::JOB_ENDED,
                "job": job.id,
                "ok": settled.all_done,
                "outcomes": settled.outcomes,
                "report": settled.report,
                "delegations": runs,
            }),
        )?;
        self.state.jobs[index].ended_seq = Some(seq);
        self.save()?;
        // Last, so a kill before the report is kept can merge from them again.
        self.remove_trees(step, &settled.numbers)?;
        Ok(settled.failed)
    }

    /// The report of a settled job, from the log, and whether all of its work was done.
    fn job_report(&self, job: &Job) -> Result<(bool, String), SupervisorError> {
        let kept = match job.ended_seq {
            Some(seq) => self.log.first_from(seq)?,
            None => None,
        };
        let kept = kept.filter(|e| {
            e.data["action"] == parallel::JOB_ENDED && e.data["job"] == job.id.as_str()
        });
        Ok(match kept {
            Some(event) => (
                event.data["ok"] == true,
                event.data["report"].as_str().unwrap_or_default().into(),
            ),
            None => (
                false,
                "Its report is not in the run's log any more. Look at the working tree for what it changed.".into(),
            ),
        })
    }

    fn mark_collected(&mut self, index: usize) -> Result<(), SupervisorError> {
        let id = self.state.jobs[index].id.clone();
        self.event(
            EventKind::Memory,
            json!({"step": self.steps, "action": parallel::JOB_COLLECTED, "job": id}),
        )?;
        self.state.jobs[index].collected = true;
        self.save()
    }

    /// Why the run cannot end as done yet: background work the planner has not seen the
    /// result of.
    fn uncollected(&self) -> Option<String> {
        let open: Vec<String> = self
            .state
            .jobs
            .iter()
            .filter(|j| !j.collected)
            .map(|job| {
                let live = self.live_jobs.iter().find(|l| l.id == job.id);
                if live.is_some_and(|l| !l.ended()) {
                    format!("{} is still working", job.id)
                } else {
                    format!("{} has ended", job.id)
                }
            })
            .collect();
        (!open.is_empty()).then(|| {
            format!(
                "you have background work you have not collected ({}). Get each report with {COLLECT_TOOL}, with `wait: true` for one still working or `stop: true` for one no longer needed, look at what it did, and then finish.",
                open.join(", ")
            )
        })
    }

    /// Stops the background jobs still to settle, as the run ends, and settles them. What
    /// they did is merged, and their reports wait for a resume to collect them.
    fn close_jobs(&mut self) -> Result<(), SupervisorError> {
        let mut live = std::mem::take(&mut self.live_jobs);
        for follower in live.iter_mut().flat_map(|l| &mut l.followers) {
            follower.stop();
        }
        for mut job in live {
            self.follow(&mut job.followers, false)?;
            if let Some(index) = self.state.jobs.iter().position(|j| j.id == job.id) {
                self.settle_job(index, &job.followers)?;
            }
        }
        Ok(())
    }

    /// Takes up the background jobs of an earlier session again: executors that outlived
    /// it are followed as before, and those that ended meanwhile are read to their end.
    fn follow_jobs_again(&mut self, events: &[Event]) -> Result<(), SupervisorError> {
        let copied = |number: u32| {
            events
                .iter()
                .filter(|e| e.kind == EventKind::Executor && e.data["executor"] == number)
                .count()
        };
        let live: Vec<LiveJob> = self
            .unsettled_jobs()
            .map(|job| LiveJob {
                id: job.id.clone(),
                followers: job
                    .executors
                    .iter()
                    .map(|e| Follower::resumed(e, copied(e.number)))
                    .collect(),
                told: false,
            })
            .collect();
        self.live_jobs = live;
        self.poll_jobs()?;
        if self.executor.is_some() && self.launcher.is_some() {
            return Ok(());
        }
        // Resumed without executors, the run has no tool to collect with.
        self.close_jobs()?;
        for index in 0..self.state.jobs.len() {
            let job = self.state.jobs[index].clone();
            if !job.collected {
                let (_, report) = self.job_report(&job)?;
                self.pending_notes.push(format!(
                    "This run was resumed without executors, so its background job {} was ended. Its report:\n\n{report}",
                    job.id
                ));
                self.mark_collected(index)?;
            }
        }
        Ok(())
    }

    /// Tells the planner how to follow up an executor run that ended as `outcome` without
    /// finishing the work: look into it by reading, then hand out a narrower plan. The
    /// planner never takes the work over.
    fn after_failed_handoff(&mut self, outcome: &str) {
        self.pending_notes.push(format!(
            "The executor run ended as {outcome} without finishing. {} Read the files it touched and run commands that only read to find out why, then hand out a narrower plan that says what you found and what to fix. You do not write files or run commands that change anything; executors do.",
            split_hint(outcome)
        ));
    }

    /// What is wrong with how a check is written, seen without running it.
    fn written_wrong(&self, verifier: &Verifier) -> Option<String> {
        let Verifier::Command { command, .. } = verifier else {
            return None;
        };
        delegate::check_pitfall(command)
            .or_else(|| self.ctx.check_command(command).err())
            .or_else(|| {
                makingrest_goal::syntax_problem(verifier)
                    .map(|why| format!("the shell cannot read it: {}", tail(&why, 400)))
            })
    }

    /// The first of a handoff's checks that is written wrong, and why.
    fn checks_written_wrong(&self, checks: &[String]) -> Option<String> {
        checks.iter().find_map(|command| {
            let why = self.written_wrong(&exits_well(command))?;
            Some(format!(
                "the check `{command}` cannot pass as written, because {why}. Fix the check."
            ))
        })
    }

    /// Runs a handoff's checks before the work, in the folder its executor will work in,
    /// and says what is wrong with them.
    ///
    /// A check that cannot pass whatever the executor does (a program or module that is not
    /// installed, a syntax error in its own code) would only burn the executor's steps. One
    /// that passes already shows nothing, however often it passes afterwards, so it has to
    /// be changed: the same check is refused again.
    fn baseline_problem(
        &self,
        checks: &[String],
        ctx: &ToolContext,
        place: &str,
    ) -> Option<String> {
        let timeout = Duration::from_secs(self.settings.verify_timeout_secs.clamp(1, 60));
        let mut passing = Vec::new();
        for command in checks {
            let verdict = self.run_check_in(ctx, &exits_well(command), timeout);
            // This verdict is not logged, so neither is that it was reused.
            self.check_reused.set(false);
            let Ok(verdict) = verdict else {
                continue;
            };
            if verdict.passed {
                passing.push(format!("`{command}`"));
                continue;
            }
            let output = redact(&verdict.output).as_str().to_string();
            if let Some(why) = delegate::broken_check(command, &output) {
                return Some(format!(
                    "the check `{command}` cannot pass as written, because {why}. It ran in {place} and printed:\n```\n{}\n```\nWrite a check that works there (how the project runs its tests; delegate a short task to find out if you do not know).",
                    tail(&output, 800)
                ));
            }
        }
        (!passing.is_empty()).then(|| {
            format!(
                "before any work, {} already passes in {place}. A check that passes now cannot show that the work was done, so it has to be changed. Write one that fails now and passes only once the work is done (for example a test of the new behaviour, or a search for the new code), or leave it out. To also guard something that works today, put both in one check.",
                passing.join(" and ")
            )
        })
    }

    /// Handles `update_check`: changes a check that is written wrong or that no longer
    /// tests the work. The change is logged with its reason before it is made, what the
    /// check was stays in the run's history, and the new one is open until it passes.
    fn update_check_tool(&mut self, step: u32, call: &ToolCall) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let (mut update, verdict) = match self.read_check_update(step, &args) {
            Ok(read) => read,
            Err(message) => {
                let content = format!("the check was not changed: {message}");
                return self
                    .answer(step, call, false, &content, json!({}))
                    .map(|_| ());
            }
        };
        let mut data =
            serde_json::to_value(&update).map_err(|e| SupervisorError::Setup(e.to_string()))?;
        data["problem"] = args["problem"].clone();
        data["passes_now"] = json!(verdict.passed);
        update.event_seq = self.event(EventKind::CheckUpdated, data)?;
        update.at_ms = UNIX_EPOCH
            .elapsed()
            .map_or(0, |since| since.as_millis() as u64);
        self.tasks.update_check(&self.run_id, &update)?;
        if let Some(criterion) = self
            .contract
            .criteria
            .iter_mut()
            .find(|c| c.id == update.task)
        {
            criterion.replace(update.new.clone());
        }
        self.state.passed_at_start.retain(|id| *id != update.task);
        // How the old check failed is no longer something to fix.
        let old_key = check_key(update.task, &update.old);
        self.state.open_failures.retain(|f| f.key != old_key);
        self.save()?;
        let now = if verdict.passed {
            "It passes as things stand.".to_string()
        } else {
            format!(
                "It does not pass yet:\n{}",
                tail(redact(&verdict.output).as_str(), CHECK_OUTPUT_SHOWN)
            )
        };
        self.answer(
            step,
            call,
            true,
            &format!(
                "Check #{} is now {}. {now}\nThe change and your reason are in the run's history. The runtime runs the check again before the run can end.",
                update.task,
                update.new.describe()
            ),
            json!({"check": update.task}),
        )?;
        Ok(())
    }

    /// Reads an `update_check` call and tries the new check. An error says why the check
    /// stays as it is.
    fn read_check_update(&self, step: u32, args: &Value) -> Result<(CheckUpdate, Verdict), String> {
        let criteria = &self.contract.criteria;
        let number = match &args["check"] {
            Value::String(text) => text.trim().trim_start_matches('#').parse().ok(),
            other => other.as_u64(),
        };
        let Some(criterion) = criteria.iter().find(|c| Some(c.id as u64) == number) else {
            let have: Vec<String> = criteria
                .iter()
                .map(|c| format!("#{} {}", c.id, c.verifier.describe()))
                .collect();
            return Err(format!(
                "`check` must be the number of one of the run's checks: {}",
                have.join("; ")
            ));
        };
        if !matches!(str_arg(args, "problem"), "malformed" | "stale") {
            return Err("`problem` must be `malformed` or `stale`. A check that fails because the work is not done stays".into());
        }
        let reason = str_arg(args, "reason").trim();
        if reason.is_empty() {
            return Err("give `reason`: what is wrong with the check as it is, and why the new one shows the same thing".into());
        }
        let Verifier::Command { expect_exit, .. } = &criterion.verifier else {
            return Err("only a check that runs a command can be changed".into());
        };
        let command = delegate::plain_check(str_arg(args, "command").trim());
        if command.is_empty() {
            return Err("give `command`: the new command".into());
        }
        let expect_exit = match &args["expect_exit"] {
            Value::Null => *expect_exit,
            given => given
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or("`expect_exit` must be an exit code")?,
        };
        let new = Verifier::Command {
            command: command.clone(),
            expect_exit,
        };
        if new == criterion.verifier {
            return Err("the new check is the same as the old one".into());
        }
        if let Some(why) = self.written_wrong(&new) {
            return Err(format!("`{command}` cannot pass as written, because {why}"));
        }
        let timeout = Duration::from_secs(self.settings.verify_timeout_secs);
        let verdict = self
            .run_check(&new, timeout)
            .map_err(|e| format!("`{command}` could not be run: {e}"))?;
        self.check_reused.set(false);
        if !verdict.passed
            && let Some(why) = delegate::broken_check(&command, &verdict.output)
        {
            return Err(format!(
                "`{command}` cannot pass as written, because {why}. It printed:\n{}",
                tail(redact(&verdict.output).as_str(), 800)
            ));
        }
        if verdict.passed && !self.audited() && self.state.last_progress == 0 {
            return Err(format!(
                "`{command}` passes already and you have changed nothing yet, so it could not show that the work was done. Write one that fails until it is"
            ));
        }
        Ok((
            CheckUpdate {
                task: criterion.id,
                step,
                old: criterion.verifier.clone(),
                new,
                reason: redact(reason).as_str().to_string(),
                event_seq: 0,
                at_ms: 0,
            },
            verdict,
        ))
    }

    fn note_declined(&mut self, number: u32, declined: bool) {
        if let Some(d) = self
            .state
            .delegations
            .iter_mut()
            .find(|d| d.number == number)
        {
            d.declined = declined;
        }
    }

    fn finish_delegation(
        &mut self,
        number: u32,
        outcome: &str,
        steps: u32,
        tokens: TokenTotals,
    ) -> Result<(), SupervisorError> {
        if let Some(d) = self
            .state
            .delegations
            .iter_mut()
            .find(|d| d.number == number)
        {
            if d.outcome.is_none()
                && let Some(child) = self.tasks.run(&d.run_id)?
                && let Ok(child) = serde_json::from_value::<RunState>(child.state)
                && let Some(seed) = &child.visual_seed
            {
                self.state.stuck.visual.absorb(seed, &child.stuck.visual);
            }
            d.outcome = Some(outcome.to_string());
            d.steps = steps;
            d.tokens = tokens;
        }
        self.save()
    }

    /// After a kill during a `delegate` call: the executor's run is marked stopped, its
    /// step goes back to pending, and its tokens are counted from the log. The runs of
    /// background jobs are left to `follow_jobs_again`.
    fn settle_interrupted_delegation(&mut self) -> Result<(), SupervisorError> {
        let open: Vec<Delegation> = self
            .state
            .delegations
            .iter()
            .filter(|d| d.outcome.is_none())
            .filter(|d| !self.state.jobs.iter().any(|j| j.has(d.number)))
            .cloned()
            .collect();
        for open in open {
            self.settle_one(open)?;
        }
        Ok(())
    }

    fn settle_one(&mut self, open: Delegation) -> Result<(), SupervisorError> {
        if let Some(tree) = &open.worktree {
            // A side by side run is another process, which may outlive the planner's.
            if let Some(launcher) = self.launcher {
                launcher.stop_run(&open.run_id);
            }
            if let Ok((top, _)) = repo_root(&self.ctx.workdir) {
                let _ = remove_worktree(&top, Path::new(tree));
            }
        }
        // One that had already ended keeps its outcome: the kill came after it.
        if self
            .tasks
            .run(&open.run_id)?
            .is_some_and(|r| r.status == RunStatus::Running)
        {
            self.tasks.set_run_status(
                &open.run_id,
                RunStatus::Stopped,
                Some("the planner's run was stopped while this ran"),
            )?;
        }
        let tokens = self
            .tasks
            .run(&open.run_id)?
            .and_then(|r| serde_json::from_value::<RunState>(r.state).ok())
            .map(|s| s.tokens)
            .unwrap_or_default();
        self.finish_delegation(open.number, "interrupted", 0, tokens)?;
        self.set_step_status(open.step, StepStatus::Pending, "interrupted")?;
        Ok(())
    }

    /// Handles `finish`. Returns the claim to check once the rest of the reply has run.
    fn take_claim(
        &mut self,
        step: u32,
        call: &ToolCall,
    ) -> Result<Option<(u64, String)>, SupervisorError> {
        self.log_call(step, call)?;
        if let Some(open) = self.uncollected() {
            let content = format!("not checked: {open}");
            self.answer(step, call, false, &content, json!({}))?;
            return Ok(None);
        }
        let result = self.tools.call(self.ctx, "finish", &call.arguments);
        let Some(summary) = result.finish_summary else {
            self.answer(step, call, false, &result.content, json!({}))?;
            return Ok(None);
        };
        let content = if !self.contract.criteria.is_empty() {
            "claim received. The runtime is running the checks now.".to_string()
        } else if self.audited() {
            "claim received. The runtime is matching it to the run's results now.".to_string()
        } else {
            format!("finished: {summary}")
        };
        let seq = self.answer(step, call, true, &content, json!({"claim": true}))?;
        let claim_id = self.tasks.record_claim(&self.run_id, step, seq, &summary)?;
        Ok(Some((claim_id, summary)))
    }

    /// Settles a `finish` claim. Every check runs again, and once they all pass the finish
    /// audit decides. With neither checks nor an audit it is accepted as is.
    fn check_claim(
        &mut self,
        claim_id: u64,
        summary: String,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let (changed_at, round) = self.before_checks();
        if self.contract.criteria.is_empty() {
            return self.settle_by_audit(claim_id, summary, changed_at, round);
        }
        let (all, report) = self.verify("claim", true)?;
        if all {
            return self.settle_by_audit(claim_id, summary, changed_at, round);
        }
        // Only checks that passed before the work are in the way. The executor is asked to
        // change them, and if it does not, its planner decides: the work is not verified.
        if self.only_unproven {
            if self.state.audit_rejections >= AUDIT_REJECTIONS {
                self.tasks.settle_claim(claim_id, "needs_review")?;
                return Ok(Some(Outcome::NeedsReview {
                    report: format!("{summary}\n\nNot verified:\n{report}"),
                }));
            }
            self.state.audit_rejections += 1;
        }
        self.tasks.settle_claim(claim_id, "rejected")?;
        self.pending_notes.push(format!(
            "You called finish, but not every check passes, so the run goes on.\n{report}"
        ));
        Ok(None)
    }

    fn verify_tool(
        &mut self,
        step: u32,
        call: &ToolCall,
    ) -> Result<Option<Outcome>, SupervisorError> {
        self.log_call(step, call)?;
        let (changed_at, round) = self.before_checks();
        let (all, report) = self.verify("tool", true)?;
        self.answer(step, call, true, &report, json!({}))?;
        if !all {
            return Ok(None);
        }
        self.end_if_proven(
            "verify",
            "Every check passed when the model ran verify.",
            changed_at,
            round,
        )
    }

    /// Whether this run's end is held to the requirement ledger. An executor's is not: it
    /// does one piece of the goal, and its planner looks at the work.
    fn audited(&self) -> bool {
        self.settings.executor_of.is_none()
    }

    /// When the files last changed and where the log stands, taken before the checks run,
    /// since a check may write files of its own.
    fn before_checks(&self) -> (u64, u64) {
        let changed_at = if self.audited() {
            newest_change(&self.ctx.workdir, self.settings.run_dir.as_deref())
        } else {
            0
        };
        (changed_at, self.log.len())
    }

    /// Settles a claim whose checks, if there are any, all passed. This is the only way a
    /// claim ends a run.
    fn settle_by_audit(
        &mut self,
        claim_id: u64,
        summary: String,
        changed_at: u64,
        round: u64,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let has_checks = !self.contract.criteria.is_empty();
        if !self.audited() {
            self.tasks.settle_claim(claim_id, "accepted")?;
            return Ok(Some(if has_checks {
                Outcome::Verified { summary }
            } else {
                Outcome::Finished { summary }
            }));
        }
        let why = match self.audit_finish("claim", Some(&summary), changed_at, round)? {
            // The claim stays open, so a resume settles it.
            Gate::Stopped => return Ok(Some(Self::stopped())),
            Gate::Proven => {
                self.tasks.settle_claim(claim_id, "accepted")?;
                return Ok(Some(Outcome::Verified { summary }));
            }
            Gate::Unmet(why) if self.state.audit_rejections < AUDIT_REJECTIONS => {
                self.state.audit_rejections += 1;
                self.tasks.settle_claim(claim_id, "rejected")?;
                self.pending_notes.push(format!(
                    "You called finish, but the run's results do not show all of what the goal asks for, so the run goes on.\n{why}\n\n{SHOW_IT}"
                ));
                return Ok(None);
            }
            Gate::Unmet(why) | Gate::Review(why) => why,
        };
        self.tasks.settle_claim(claim_id, "needs_review")?;
        Ok(Some(Outcome::NeedsReview {
            report: format!("{summary}\n\nNot proven, so this needs your review:\n{why}"),
        }))
    }

    /// Ends the run, without a claim, when every check passed and the audit finds the rest
    /// of the goal shown too. Otherwise the model is told what is not and goes on.
    fn end_if_proven(
        &mut self,
        trigger: &str,
        summary: &str,
        changed_at: u64,
        round: u64,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let verified = Outcome::Verified {
            summary: summary.to_string(),
        };
        if !self.audited() {
            return Ok(Some(verified));
        }
        if let Some(open) = self.uncollected() {
            self.pending_notes
                .push(format!("Every check passes, but the run goes on: {open}"));
            return Ok(None);
        }
        let waits = self
            .contract
            .requirements
            .iter()
            .any(|r| r.proof == Proof::UserConfirmation);
        if waits || self.state.early_audits >= EARLY_AUDITS {
            self.pending_notes.push(
                "Every check passes. Call finish once everything the goal asks for is done and shown by a result from after your last file change.".into(),
            );
            return Ok(None);
        }
        self.state.early_audits += 1;
        match self.audit_finish(trigger, None, changed_at, round)? {
            Gate::Stopped => Ok(Some(Self::stopped())),
            Gate::Proven => Ok(Some(verified)),
            Gate::Unmet(why) | Gate::Review(why) => {
                self.pending_notes.push(format!(
                    "Every check passes, but the run's results do not show all of what the goal asks for.\n{why}\n\n{SHOW_IT}"
                ));
                Ok(None)
            }
        }
    }

    /// Matches every requirement to a result of the run, in a fresh context, and records
    /// where each stands. Every audit judges all of them again.
    fn audit_finish(
        &mut self,
        trigger: &str,
        claim: Option<&str>,
        changed_at: u64,
        round: u64,
    ) -> Result<Gate, SupervisorError> {
        let requirements = self.contract.requirements.clone();
        let mut catalog = Catalog::new(changed_at, round);
        // A background executor worked on a copy made when it was handed out. What it
        // showed counts by that time, not by when it was logged here.
        let stale: Vec<u32> = self
            .state
            .jobs
            .iter()
            .filter(|job| job.started_ms < changed_at)
            .flat_map(|job| job.executors.iter().map(|e| e.number))
            .collect();
        self.log.scan_from(0, &mut |mut event| {
            let from = event.data["executor"].as_u64();
            if event.kind != EventKind::Executor
                || !from.is_some_and(|n| stale.contains(&(n as u32)))
            {
                // A recording of another machine than the one the overlay is drawn on
                // is no timed tracking evidence, whatever its log line says.
                if event.kind == EventKind::ToolResult {
                    crate::desktop::drop_off_machine_timing(&mut event.data);
                } else if event.kind == EventKind::Executor
                    && event.data["kind"] == json!(EventKind::ToolResult)
                {
                    crate::desktop::drop_off_machine_timing(&mut event.data["data"]);
                }
                catalog.note(event);
            }
            true
        })?;
        let window = self
            .settings
            .context_window
            .unwrap_or_else(|| self.model.capabilities().context_window as usize);
        // Half the window, at four characters a token.
        catalog.trim(window.saturating_mul(2).min(AUDIT_CHARS));

        let mut data = json!({"step": self.steps, "action": "audit", "trigger": trigger});
        let mut problem = None;
        let provable = requirements
            .iter()
            .any(|r| r.proof != Proof::UserConfirmation);
        let nothing_to_show = catalog.is_empty();
        let audit = if !provable || nothing_to_show {
            finish_audit::all_open(
                &requirements,
                "the run has no result from after the last file change that could show it",
            )
        } else {
            let Some((reply, usage)) = self.ask_audit(claim, &requirements, &catalog)? else {
                return Ok(Gate::Stopped);
            };
            data["replied"] = json!(reply.is_ok());
            data["usage"] = usage;
            reply
                .and_then(|text| finish_audit::judge(&text, &requirements, &catalog))
                .unwrap_or_else(|error| {
                    data["error"] = json!(error);
                    problem = Some(format!("The finish audit did not work: {error}"));
                    finish_audit::all_open(&requirements, "the finish audit did not work")
                })
        };
        data["items"] = audit
            .findings
            .iter()
            .map(|f| {
                json!({
                    "id": f.id,
                    "status": f.status.as_str(),
                    "note": f.note,
                    "evidence_event": f.event,
                })
            })
            .collect();
        data["missing"] = json!(audit.missing);
        data["totals"] = json!(self.state.tokens);
        self.event(EventKind::Requirements, data)?;
        for f in &audit.findings {
            self.tasks
                .set_requirement(&self.run_id, f.id, f.status, Some(&f.note), f.event)?;
        }
        self.state.audit_missing = audit.missing.clone();

        if let Some(problem) = problem {
            return Ok(Gate::Review(problem));
        }
        let Audit { findings, missing } = audit;
        let mut lines = Vec::new();
        let mut unmet = !missing.is_empty();
        for (finding, requirement) in findings.iter().zip(&requirements) {
            if finding.status == RequirementStatus::Open {
                unmet |= finding.note != NEEDS_PERSON;
                lines.push(format!("- {}: {}", requirement.text, finding.note));
            }
        }
        lines.extend(
            missing
                .iter()
                .map(|m| format!("- {m}: asked for, and nothing shows it")),
        );
        let has_checks = !self.contract.criteria.is_empty();
        if !has_checks {
            lines.push("- The goal has no automatic checks.".into());
        }
        let why = lines.join("\n");
        Ok(if unmet && !nothing_to_show {
            Gate::Unmet(why)
        } else if lines.is_empty() && !requirements.is_empty() {
            Gate::Proven
        } else {
            Gate::Review(why)
        })
    }

    /// The audit's one model call: the run's own model, with no tools and none of the
    /// conversation. Gives the reply or why there is none, with the usage to log, or None
    /// when the person stopped the run meanwhile.
    #[allow(clippy::type_complexity)]
    fn ask_audit(
        &mut self,
        claim: Option<&str>,
        requirements: &[Requirement],
        catalog: &Catalog,
    ) -> Result<Option<(Result<String, String>, Value)>, SupervisorError> {
        let mut message = Message::user(finish_audit::prompt(
            &self.contract.goal,
            &self.state.person_messages,
            requirements,
            claim,
            catalog,
        ));
        if self.model.capabilities().images
            && !self.text_only
            && requirements.iter().any(|r| r.proof.shown_in_pictures())
        {
            for (label, file) in catalog.pictures(AUDIT_PICTURES) {
                if let Ok(bytes) = std::fs::read(&file) {
                    message
                        .content
                        .push(ContentPart::Text(format!("The picture of [{label}]:")));
                    message
                        .content
                        .push(ContentPart::ImageUrl(png_data_url(&bytes)));
                }
            }
        }
        let mut messages = vec![message];
        if let Some(limit) = self.image_limit {
            fit_images(&mut messages, limit);
        }
        let request = ModelRequest {
            messages,
            tools: Vec::new(),
        };
        let budget = Budget {
            max_steps: self.contract.max_steps,
            max_wall: self.max_wall(),
        };
        let signals: Vec<StopSignal> = self
            .stop
            .iter()
            .cloned()
            .chain(self.desktop.as_deref().map(|d| d.stop_signal().clone()))
            .collect();
        let stop = move || signals.iter().any(StopSignal::is_stopped);
        self.model.require_tool_calls(false);
        // Streamed, so a slow reply is not cut off as a quiet connection, but not shown:
        // it is not a step of the run.
        let mut draft = Draft::new(None, self.steps);
        let reply = complete_with_retry(
            &mut *self.model,
            &request,
            &mut *self.log,
            self.steps,
            self.session_start,
            budget,
            &stop,
            Some(&mut draft),
        )?;
        let response = match reply {
            Ok(response) => response,
            Err(_) if self.stop_requested() => return Ok(None),
            Err(error) => return Ok(Some((Err(error.to_string()), Value::Null))),
        };
        let cost = response
            .usage
            .and_then(|u| u.cost_at(self.model.capabilities().price));
        let usage = response.usage.map_or(Value::Null, |u| {
            self.state
                .tokens
                .add(u.prompt_tokens, u.completion_tokens, u.cached_tokens);
            self.state.tokens.add_cost(cost);
            json!({
                "prompt_tokens": u.prompt_tokens,
                "completion_tokens": u.completion_tokens,
                "cached_tokens": u.cached_tokens,
                "cost_micros": cost,
            })
        });
        Ok(Some((Ok(response.message.text()), usage)))
    }

    /// Runs the checks. Checks that already passed are skipped unless `include_verified`
    /// is set. Returns whether every check now passes and a report for the model.
    ///
    /// The run before the first step (`trigger` "start") is the baseline: a check is meant
    /// to fail then, since the work is what makes it pass, so that failure is reported as
    /// not passing yet, not as a failure. It is still kept, so memory learns what made the
    /// check pass and which attempts did not.
    fn verify(
        &mut self,
        trigger: &str,
        include_verified: bool,
    ) -> Result<(bool, String), SupervisorError> {
        let step = self.steps;
        let timeout = Duration::from_secs(self.settings.verify_timeout_secs);
        let mut lines = Vec::new();
        let mut all = true;
        let baseline = trigger == "start";
        let (mut failed, mut unproven) = (false, false);
        for task in self.tasks.tasks(&self.run_id)? {
            if task.status == TaskStatus::Verified && !include_verified {
                lines.push(format!("#{} {}: passed earlier", task.id, task.description));
                continue;
            }
            let key = check_key(task.id, &task.verifier);
            let visual = matches!(task.verifier, Verifier::Visual { .. });
            let (verdict, visual_detail) = if visual {
                self.run_visual(&task.verifier)
            } else {
                let verdict = self
                    .run_check(&task.verifier, timeout)
                    .unwrap_or_else(|e| Verdict {
                        passed: false,
                        exit_code: None,
                        timed_out: false,
                        output: e.to_string(),
                        elapsed: Duration::ZERO,
                    });
                (verdict, Value::Null)
            };
            let output = redact(&verdict.output).as_str().to_string();
            let mut data = json!({
                "step": step,
                "task": task.id,
                "trigger": trigger,
                "check": task.verifier.describe(),
                "passed": verdict.passed,
                "exit_code": verdict.exit_code,
                "timed_out": verdict.timed_out,
                "elapsed_ms": verdict.elapsed.as_millis() as u64,
                "output": tail(&output, CHECK_OUTPUT_LOGGED),
            });
            if self.check_reused.take() {
                data["reused"] = json!(true);
            }
            if visual {
                data["visual"] = visual_detail;
            }
            // An executor's check that passed before the work says nothing about it.
            if baseline && verdict.passed && !self.audited() {
                self.state.passed_at_start.push(task.id);
            }
            let already = verdict.passed && self.state.passed_at_start.contains(&task.id);
            if already {
                data["already_passing"] = json!(true);
            }
            let seq = self.event(EventKind::Verification, data)?;
            if already {
                all = false;
                unproven = true;
                lines.push(format!(
                    "#{} {}: passes, but it passed before any work was done, so it does not show the work. Change it with {UPDATE_CHECK_TOOL} to one that does",
                    task.id, task.description
                ));
                continue;
            }
            let observed = (!verdict.passed).then(|| match &task.verifier {
                // A visual verdict's wording changes from run to run, so its fingerprint
                // is the check itself: the same check failing again is the same failure.
                Verifier::Visual { .. } => fingerprint(
                    ActionKind::Verifier,
                    "visual",
                    None,
                    &task.verifier.describe(),
                ),
                Verifier::Command { command, .. } => fingerprint(
                    ActionKind::Verifier,
                    &program_of(command),
                    verdict.exit_code,
                    &error_signature(&output),
                ),
                Verifier::Manual => fingerprint(ActionKind::Verifier, "manual", None, ""),
            });
            let checked = self.settle_consult(&key, verdict.passed, observed.clone(), seq)?;
            match observed {
                None => {
                    let was_open = task.status == TaskStatus::Open;
                    if was_open {
                        self.state.last_progress = self.steps;
                        self.tasks.set_task_status(
                            &self.run_id,
                            task.id,
                            TaskStatus::Verified,
                            Some(seq),
                        )?;
                    }
                    self.resolve_failure(&key, seq)?;
                    if was_open || include_verified {
                        self.state.capture.on_check_passed(
                            step,
                            seq,
                            task.id,
                            &task.description,
                            &self.state.ledger,
                        );
                    }
                    if was_open {
                        self.criterion_verified(task.id, seq)?;
                    }
                    lines.push(format!("#{} {}: passed", task.id, task.description));
                }
                Some(fp) => {
                    all = false;
                    failed = true;
                    self.state.capture.on_check_failed(step, task.id);
                    if task.status == TaskStatus::Verified {
                        self.tasks.set_task_status(
                            &self.run_id,
                            task.id,
                            TaskStatus::Open,
                            None,
                        )?;
                    }
                    self.tasks.note_failed_check(
                        &self.run_id,
                        task.id,
                        &tail(&output, CHECK_OUTPUT_LOGGED),
                    )?;
                    let how = if visual {
                        "visual check".to_string()
                    } else if verdict.timed_out {
                        "timed out".to_string()
                    } else {
                        verdict
                            .exit_code
                            .map_or("did not run".to_string(), |c| format!("exit code {c}"))
                    };
                    let id =
                        self.record_failure(&key, task.id, fp, &output, seq, &checked, baseline)?;
                    if baseline {
                        lines.push(format!(
                            "#{} {}: not passing yet ({how}), expected before the work\n{}",
                            task.id,
                            task.description,
                            tail(&output, CHECK_OUTPUT_SHOWN)
                        ));
                        continue;
                    }
                    lines.push(format!(
                        "#{} {}: FAILED ({how}, memory {id})\n{}",
                        task.id,
                        task.description,
                        tail(&output, CHECK_OUTPUT_SHOWN)
                    ));
                }
            }
        }
        self.only_unproven = unproven && !failed;
        self.criterion_changed()?;
        Ok((all, lines.join("\n")))
    }

    /// Runs a visual check: gets the frame, loads the reference, and asks the judge.
    /// Problems such as a missing file or no screen access fail the check with a reason.
    /// Runs a command check once it is this run's turn. Executors working side by side
    /// share one turn, so their builds and test runs do not all go at once.
    fn run_check(
        &self,
        verifier: &Verifier,
        timeout: Duration,
    ) -> Result<Verdict, makingrest_goal::VerifyError> {
        self.run_check_in(self.ctx, verifier, timeout)
    }

    /// [`run_check`](Self::run_check) in the folder of `ctx`, which is another one for an
    /// executor that will work in its own copy.
    fn run_check_in(
        &self,
        ctx: &ToolContext,
        verifier: &Verifier,
        timeout: Duration,
    ) -> Result<Verdict, makingrest_goal::VerifyError> {
        // A check runs without the shell tool, so what that refuses is refused here: no
        // check may change goals.db or any other of MakingRest's own data.
        if let Verifier::Command { command, .. } = verifier
            && let Err(why) = ctx.check_command(command)
        {
            return Ok(Verdict {
                passed: false,
                exit_code: None,
                timed_out: false,
                output: format!("the check was not run: {why}"),
                elapsed: Duration::ZERO,
            });
        }
        let _turn = self.settings.run_dir.as_ref().map(|dir| {
            let planner = self.settings.executor_of.as_ref().map(|e| e.run.as_str());
            // Waiting longer than one check may take means something is wrong with the
            // other run, and this one goes ahead.
            crate::checkturn::take(
                &crate::checkturn::lock_path(dir, planner),
                timeout + Duration::from_secs(30),
            )
        });
        // The same check on the same, unchanged folder gives the same verdict: reuse it
        // rather than run a build or a test suite again. See checkmemo. Workbench numeric
        // verification is dynamic (it polls the screen), so it is never memoized.
        let dynamic = self.settings.workbench.is_some()
            && matches!(
                verifier,
                Verifier::Command { command, .. }
                    if command.contains("makingrest-wb verify")
                        || (command.contains("MAKINGREST_WB") && command.contains("verify"))
            );
        if dynamic {
            return run_verifier(verifier, &ctx.workdir, timeout);
        }
        let key = match verifier {
            Verifier::Command { .. } => Some(verifier.describe()),
            _ => None,
        };
        let Some(key) = key else {
            return run_verifier(verifier, &ctx.workdir, timeout);
        };
        let tree = crate::checkmemo::fingerprint(&ctx.workdir);
        if let Some(verdict) = crate::checkmemo::reuse(&ctx.workdir, &key, &tree) {
            self.check_reused.set(true);
            return Ok(verdict);
        }
        let generation = crate::checkmemo::generation();
        let result = run_verifier(verifier, &ctx.workdir, timeout);
        if let Ok(verdict) = &result {
            crate::checkmemo::keep(&ctx.workdir, &key, tree, generation, verdict);
        }
        result
    }

    fn run_visual(&mut self, verifier: &Verifier) -> (Verdict, Value) {
        let start = Instant::now();
        let result = self.visual_outcome(verifier);
        let (passed, output, detail) = match result {
            Ok((outcome, detail)) => (outcome.passed, outcome.summary, detail),
            Err(reason) => (false, format!("failed: {reason}"), json!({"error": reason})),
        };
        (
            Verdict {
                passed,
                exit_code: None,
                timed_out: false,
                output,
                elapsed: start.elapsed(),
            },
            detail,
        )
    }

    fn visual_outcome(
        &mut self,
        verifier: &Verifier,
    ) -> Result<(makingrest_perception::VisualOutcome, Value), String> {
        let Verifier::Visual {
            description,
            reference_image,
            window,
            image,
            threshold,
            judge,
            pixel_compare,
        } = verifier
        else {
            return Err("not a visual check".into());
        };
        let workdir = self.ctx.workdir.clone();
        let load = |path: &str| -> Result<Frame, String> {
            let resolved = resolve_in_workdir(&workdir, path)?;
            Frame::load(&resolved).map_err(|e| e.to_string())
        };
        // Goal images are kept in the run's folder, outside the working directory.
        let load_reference = |path: &str| -> Result<Frame, String> {
            let candidate = Path::new(path);
            if candidate.is_absolute()
                && let Some(run_dir) = &self.settings.run_dir
                && candidate.starts_with(run_dir)
                && !path.contains("..")
            {
                return Frame::load(candidate).map_err(|e| e.to_string());
            }
            load(path)
        };
        let (frame, source) = match image {
            Some(path) => (load(path)?, path.clone()),
            None => {
                let Some(desktop) = self.desktop.as_deref_mut() else {
                    return Err("this check looks at the screen, and the run has no desktop access. Start it with --window <title> or --full-screen".into());
                };
                let (frame, saved, label) = desktop.capture_for_check(window.as_deref())?;
                self.step_screen = desktop.last_hash().map(str::to_string);
                (frame, format!("{label}, saved as {}", saved.display()))
            }
        };
        let reference = match reference_image {
            Some(path) => Some(load_reference(path)?),
            None => None,
        };
        let check = VisualCheck {
            description,
            reference: reference.as_ref(),
            threshold: threshold.unwrap_or(DEFAULT_THRESHOLD),
            use_judge: judge.unwrap_or(reference.is_none()),
            pixel_compare: pixel_compare.unwrap_or(true),
        };
        let outcome = run_visual_check(&frame, &check, self.judge.as_deref_mut())
            .map_err(|e| e.to_string())?;
        let detail = json!({
            "source": source,
            "screen_hash": frame.screen_hash(),
            "diff": outcome.diff,
            "judge": outcome.judge.as_ref().map(|v| json!({"pass": v.passed, "reason": v.reason})),
        });
        Ok((outcome, detail))
    }

    fn note_tool(&mut self, step: u32, call: &ToolCall) -> Result<(), SupervisorError> {
        let seq = self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let project = self.project_key();
        let mut ctx = Ctx {
            store: &mut *self.memory,
            run_id: &self.run_id,
            project_id: project.as_deref(),
            game_id: self.state.game_id.as_deref(),
            target_hash: self.state.target_hash.as_deref(),
            step,
            seq,
            switches: self.settings.memory,
        };
        let (ok, reply, data) = memory_note(&mut self.state.capture, &mut ctx, &args)?;
        if let Some(Value::Number(id)) = data.get("about")
            && let Some(id) = id.as_u64()
        {
            let helped = data["verdict"] == "helped";
            apply_feedback(&mut self.state.feedback, &[RecordId(id)], true, helped);
        }
        let candidate = data.get("candidate").cloned().unwrap_or(Value::Null);
        self.event(EventKind::Memory, data)?;
        self.answer(step, call, ok, &reply, json!({"candidate": candidate}))?;
        Ok(())
    }

    /// The failure an action is expected to produce, if it failed before: an open
    /// failure in this run, or the newest record in memory for the same action.
    fn predicted_fingerprint(
        &self,
        description: &str,
    ) -> Result<Option<Fingerprint>, SupervisorError> {
        if let Some(open) = self
            .state
            .open_failures
            .iter()
            .find(|f| f.key == description)
        {
            return Ok(Some(Fingerprint::from_normalized(open.fingerprint.clone())));
        }
        Ok(self
            .memory
            .latest_failure_for_context(description, &self.scope, self.platform)?
            .and_then(|r| r.body.fingerprint))
    }

    /// The working folder's hash. Reading every file is the costly part of a step in a
    /// large project, so the last hash is used again while no tool that changes things
    /// has run since (the counter `checkmemo` keeps), for up to `TREE_KEPT`, after which
    /// changes a program in the background made are picked up.
    fn workdir_tree(&mut self) -> String {
        let generation = crate::checkmemo::generation();
        if let Some((kept, at, hash)) = &self.tree_at
            && *kept == generation
            && at.elapsed() < TREE_KEPT
        {
            return hash.clone();
        }
        let hash = tree_hash(&self.ctx.workdir);
        self.tree_at = Some((generation, Instant::now(), hash.clone()));
        hash
    }

    /// Hash of what an action can change: the file for edits, the whole tree for shell
    /// commands. None for anything else.
    fn probe(&mut self, name: &str, args: &Value, kind: Option<ActionKind>) -> Option<String> {
        match kind {
            Some(ActionKind::Edit) => {
                let path = resolve_in_workdir(&self.ctx.workdir, str_arg(args, "path")).ok()?;
                Some(file_hash(&path).unwrap_or_else(|| "missing".into()))
            }
            Some(ActionKind::Command) if name == "shell" => Some(self.workdir_tree()),
            Some(ActionKind::Desktop) => self.desktop.as_deref_mut()?.probe_call(name, args),
            _ => None,
        }
    }

    fn recently_shown(&self, id: RecordId, step: u32) -> bool {
        self.state
            .shown
            .iter()
            .any(|(r, s)| *r == id.0 && step.saturating_sub(*s) < BRIEFING_REPEAT_STEPS)
    }

    /// Queues the parts of a briefing the model has not seen in the last few steps,
    /// within the step budget.
    fn show_briefing(&mut self, briefing: &Briefing, heading: &str) -> Result<(), SupervisorError> {
        let step = self.steps;
        let budget = self.settings.memory.budgets.step;
        let rendered = self.render_fresh(briefing, heading, budget, STEP_RECORDS);
        if rendered.is_empty() {
            return Ok(());
        }
        let ids: Vec<u64> = rendered.rows.iter().map(|(id, _)| id.0).collect();
        self.event(
            EventKind::Memory,
            json!({"step": step, "action": "briefing", "records": ids, "about": heading}),
        )?;
        self.note_injection(InjectionPhase::Step, &rendered.text, &rendered.rows)?;
        self.pending_notes.push(rendered.text);
        Ok(())
    }

    /// Notes a path a tool touched. Returns true on the first touch of a path that has
    /// path scoped records in memory.
    fn touch_path(&mut self, path: &str) -> Result<bool, SupervisorError> {
        let step = self.steps;
        if let Some(entry) = self.state.touched.iter_mut().find(|(p, _)| p == path) {
            entry.1 = step;
            return Ok(false);
        }
        self.state.touched.push((path.to_string(), step));
        if self.state.touched.len() > TOUCHED_MAX {
            self.state.touched.remove(0);
        }
        Ok(self.memory.has_path_records(&self.scope, path)?)
    }

    /// When the open criterion changes to a new one after the first check run, shows
    /// what memory knows about the new one.
    fn criterion_changed(&mut self) -> Result<(), SupervisorError> {
        let current = self.current_criterion()?;
        if current == 0 || current == self.state.criterion {
            return Ok(());
        }
        let first = self.state.criterion == 0;
        self.state.criterion = current;
        if first {
            return Ok(());
        }
        let Some(task) = self
            .tasks
            .tasks(&self.run_id)?
            .into_iter()
            .find(|t| t.id == current)
        else {
            return Ok(());
        };
        let query = self.memory_query(task.description.clone(), None);
        let briefing = self.memory.briefing(&query)?;
        self.show_briefing(
            &briefing,
            &format!(
                "Memory briefing for the next check, `{}`:",
                flatten(&task.description, HEADING_CHARS)
            ),
        )
    }

    /// The `memory_search` tool: a few records that match the model's query, within the
    /// pull budget.
    fn search_tool(&mut self, step: u32, call: &ToolCall) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let text = args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if text.trim().is_empty() {
            self.answer(
                step,
                call,
                false,
                "memory_search needs a query: a few words about what to look for.",
                json!({}),
            )?;
            return Ok(());
        }
        // Game facts and crashes first when the run has a game or target. The search covers
        // every current module of the game; the active target only breaks ties.
        let mut target_text = String::new();
        let mut target_lines_count = 0usize;
        if self.state.game_id.is_some() || self.state.target_hash.is_some() {
            let lines = {
                let memory = TargetMemory::new(&*self.memory, self.binary_db_path().as_deref());
                memory.search_targets(
                    &text,
                    self.state.game_id.as_deref(),
                    self.state.target_hash.as_deref(),
                    PULL_RECORDS,
                )
            };
            // Notes can still answer when target facts can not be read, but not finding
            // any must not look like there are none.
            let lines = lines.unwrap_or_else(|error| {
                let error = flatten(&error.to_string(), HEADING_CHARS);
                vec![format!("target facts could not be read: {error}")]
            });
            for line in lines {
                let add = if target_text.is_empty() {
                    format!("Memory search results:\n- {line}")
                } else {
                    format!("\n- {line}")
                };
                if makingrest_memory::estimate_tokens(&target_text)
                    + makingrest_memory::estimate_tokens(&add)
                    > PULL_TOKENS
                {
                    break;
                }
                target_text.push_str(&add);
                target_lines_count += 1;
            }
        }
        let target_tokens = makingrest_memory::estimate_tokens(&target_text);
        let kinds = args
            .get("kind")
            .and_then(Value::as_str)
            .and_then(RecordKind::parse)
            .into_iter()
            .collect();
        let query = Query {
            kinds,
            max_records: PULL_RECORDS,
            max_tokens: PULL_TOKENS,
            ..self.memory_query(text, None)
        };
        let items = self
            .memory
            .retrieve(&query)?
            .into_iter()
            .map(|scored| BriefingItem {
                stance: stance_for(&scored.record),
                exact: scored.exact,
                record: scored.record,
            })
            .collect();
        let remaining = PULL_TOKENS.saturating_sub(target_tokens);
        let heading = if target_text.is_empty() {
            "Memory search results:"
        } else {
            "Related memory notes:"
        };
        let rendered = if remaining > 4 {
            self.state
                .budget
                .render(&Briefing { items }, heading, remaining, PULL_RECORDS)
        } else {
            Rendered::default()
        };
        let ids: Vec<u64> = rendered.rows.iter().map(|(id, _)| id.0).collect();
        let mut combined = target_text;
        if !rendered.text.is_empty() {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(&rendered.text);
        }
        if !combined.is_empty() {
            self.state.budget.used += target_tokens;
            self.state
                .shown
                .extend(rendered.rows.iter().map(|(id, _)| (id.0, step)));
            if !rendered.rows.is_empty() {
                self.memory.log_injection(
                    &self.run_id,
                    step,
                    InjectionPhase::Pull,
                    &rendered.rows,
                )?;
            }
            self.event(
                EventKind::Memory,
                json!({
                    "step": step,
                    "action": "injected",
                    "phase": "pull",
                    "records": ids,
                    "tokens": makingrest_memory::estimate_tokens(&combined),
                    "target_facts": target_lines_count,
                }),
            )?;
        }
        let reply = if combined.is_empty() {
            "Memory has nothing that matches.".to_string()
        } else {
            combined
        };
        self.answer(step, call, true, &reply, json!({"records": ids}))?;
        Ok(())
    }

    /// Compares what happened with a briefing's predictions and updates the records.
    /// Returns the records it judged.
    ///
    /// `fixed_since` says the action failed earlier in this run and files changed since
    /// then. A pass in that case is explained by the change, which fix linking records,
    /// so it does not count against the records that predicted the failure. Only a pass
    /// with nothing changed in between contradicts them.
    fn cross_check(
        &mut self,
        briefing: &Briefing,
        succeeded: bool,
        had_effect: bool,
        observed: Option<Fingerprint>,
        seq: u64,
        fixed_since: bool,
    ) -> Result<Vec<RecordId>, SupervisorError> {
        let mut briefing = briefing.clone();
        if succeeded && fixed_since {
            briefing.items.retain(|item| {
                !matches!(
                    item.stance,
                    Stance::WarnsOfFailure | Stance::ForbidsApproach
                )
            });
        }
        if briefing.is_empty() {
            return Ok(Vec::new());
        }
        let outcome = ObservedOutcome {
            succeeded,
            had_effect,
            fingerprint: observed,
            evidence: self.run_evidence(seq),
        };
        let results = self.memory.after_action(&briefing, &outcome)?;
        let judged: Vec<_> = results
            .iter()
            .filter(|r| r.outcome != PredictionOutcome::Inconclusive)
            .collect();
        if !judged.is_empty() {
            let shown: Vec<Value> = judged
                .iter()
                .map(|r| {
                    json!({
                        "record": r.record.0,
                        "outcome": r.outcome.as_str(),
                        "status": r.status_after.as_str(),
                    })
                })
                .collect();
            self.event(
                EventKind::Memory,
                json!({"step": self.steps, "action": "cross_check", "results": shown}),
            )?;
        }
        Ok(judged.iter().map(|r| r.record).collect())
    }

    /// True when `key` failed earlier in this run and something changed since.
    fn fixed_since(&self, key: &str) -> bool {
        self.state
            .open_failures
            .iter()
            .any(|f| f.key == key && !f.attempts.is_empty())
    }

    /// Cross checks the briefing from the Consult rung once the action it was about runs.
    fn settle_consult(
        &mut self,
        key: &str,
        succeeded: bool,
        observed: Option<Fingerprint>,
        seq: u64,
    ) -> Result<Vec<RecordId>, SupervisorError> {
        if self.consult.as_ref().is_none_or(|(k, _)| k != key) {
            return Ok(Vec::new());
        }
        let Some((_, briefing)) = self.consult.take() else {
            return Ok(Vec::new());
        };
        let fixed_since = self.fixed_since(key);
        self.cross_check(&briefing, succeeded, true, observed, seq, fixed_since)
    }

    /// Runs the calls at the start of a reply that only read (files, git, the web) at
    /// the same time, so a model that asks for several at once waits for the slowest
    /// rather than for all of them in turn. Their results are handed out in order as the
    /// calls are handled, with every check and record as before. Only the calls before
    /// the first one that may change something are run early, so none of them reads
    /// what an earlier call in the reply was meant to change.
    fn prefetch(&mut self, calls: &[ToolCall]) {
        self.prefetched.clear();
        let reads: Vec<&ToolCall> = calls
            .iter()
            .take_while(|c| {
                PREFETCH_TOOLS.contains(&c.name.as_str())
                    && self.specs.iter().any(|s| s.name == c.name)
                    && !self.desktop.as_deref().is_some_and(|d| d.handles(&c.name))
            })
            .collect();
        if reads.len() < 2 {
            return;
        }
        let (tools, ctx) = (self.tools, self.ctx);
        let results: Vec<(String, makingrest_tools::ToolResult)> = std::thread::scope(|scope| {
            let running: Vec<_> = reads
                .iter()
                .map(|call| {
                    scope.spawn(move || {
                        (
                            call.id.clone(),
                            tools.call(ctx, &call.name, &call.arguments),
                        )
                    })
                })
                .collect();
            running.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        self.prefetched.extend(results);
    }

    fn run_tool(&mut self, step: u32, call: &ToolCall) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let key = approach_key(&call.name, &args);
        let description = describe_call(&call.name, &args);
        let criterion = self.current_criterion()?;

        // The planner never does hands-on work: it may call only the tools it was offered,
        // and the shell only for commands that only read. Everything else, including the
        // file and desktop tools it was not given, is refused.
        let writing_shell =
            call.name == "shell" && !is_read_only_command(str_arg(&args, "command"));
        let writing_workbench = call.name == "workbench" && !planner_workbench_read_only(&args);
        let offered = self.specs.iter().any(|s| s.name == call.name);
        if self.executor.is_some() && (!offered || writing_shell || writing_workbench) {
            self.state.hands_on_refused += 1;
            let what = if writing_shell || writing_workbench {
                "that command changes things or runs the project".to_string()
            } else {
                format!("`{}` is not one of your tools", call.name)
            };
            let inspect = if self.specs.iter().any(|s| s.name == "workbench") {
                " the read-only `workbench` commands and re_* tools,"
            } else {
                ""
            };
            let content = format!(
                "refused: {what}. You are the planner and never do hands-on work; every such call is refused. Hand it to an executor: {}. Your own tools only plan, read, and check: update_plan, read_file, the shell for commands that only read (Get-Content, Select-String, git status, git diff, git log),{inspect} verify, memory, web research, and finish.",
                self.handoff_tools()
            );
            if self.state.hands_on_refused >= HANDS_ON_REMINDER {
                self.state.hands_on_refused = 0;
                self.pending_notes.push(format!(
                    "Stop trying to do the work yourself: your last {HANDS_ON_REMINDER} hands-on calls were refused, and every one will be. Your next call should hand that work out: {}. Give each executor `task`, `owns`, `detail`, `actions`, and `checks`; then read its report and check its work.",
                    self.handoff_tools()
                ));
            }
            self.answer(step, call, false, &content, json!({"refused": true}))?;
            return Ok(());
        }

        // The screen is reached through the desktop tools, which act only inside the
        // windows the person approved. A command that drives the mouse, keyboard, or
        // windows itself, or runs a script that does, is refused before it runs.
        if call.name == "shell" {
            let command = str_arg(&args, "command");
            let git = command
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("git ");
            if !git
                && !is_read_only_command(command)
                && let Some(why) = crate::desktop::drives_the_screen(command, &self.ctx.workdir)
            {
                let content = self.screen_script_refusal(&why);
                self.answer(
                    step,
                    call,
                    false,
                    &content,
                    json!({"refused": true, "screen_script": why}),
                )?;
                self.remember(step, key, description, false);
                return Ok(());
            }
        }

        // Another heap offset guess for a visual input whose guesses keep failing is
        // refused, though it is a different command each time.
        let visual_probe = if delegate::visual_goal(&self.contract.goal) {
            crate::stuck::VisualProbe::of(&call.name, &args, &self.reply_text)
        } else {
            None
        };
        if let Some(probe) = &visual_probe
            && let Some(content) = self.state.stuck.visual.refusal(probe)
        {
            self.event(
                EventKind::Memory,
                json!({
                    "step": step,
                    "action": "visual_probe_refused",
                    "reason": "DATA_MISSING",
                    "context": description,
                }),
            )?;
            self.answer(
                step,
                call,
                false,
                &content,
                json!({"refused": true, "visual_probe": true}),
            )?;
            self.state.stuck.note_repeat(step, criterion);
            self.remember(step, key, description, false);
            return Ok(());
        }

        // An identical repeat of an action this run has already tried twice without it
        // working is refused here, before it costs a step. This is the loop breaker: it
        // does not wait for the stuck signals, which need several steps to notice.
        if let Some(refusal) = self.state.ledger.refusal(&key) {
            let content = refusal.message(&description);
            self.event(
                EventKind::Memory,
                json!({
                    "step": step,
                    "action": "repeat_refused",
                    "reason": refusal.kind.as_str(),
                    "tries": refusal.tries,
                    "record": refusal.record,
                    "context": description,
                }),
            )?;
            self.answer(
                step,
                call,
                false,
                &content,
                json!({"refused": true, "repeat": true, "record": refusal.record}),
            )?;
            self.state.ledger.note(
                &key,
                &description,
                criterion,
                step,
                AttemptVerdict::Failed,
                refusal.fingerprint.as_deref(),
                refusal.record,
                None,
            );
            self.state.stuck.note_repeat(step, criterion);
            self.remember(step, key, description, false);
            return Ok(());
        }

        if let Some(f) = self.state.forbidden.iter().find(|f| f.key == key).cloned() {
            let content = format!(
                "refused: memory record #{} is confident that `{}` does not fix this. Try a clearly different approach.",
                f.record, f.description
            );
            self.answer(
                step,
                call,
                false,
                &content,
                json!({"refused": true, "record": f.record}),
            )?;
            self.remember(step, key, description, false);
            return Ok(());
        }

        let on_desktop = self
            .desktop
            .as_deref()
            .is_some_and(|d| d.handles(&call.name));
        let kind = if on_desktop {
            DesktopSession::is_action(&call.name).then_some(ActionKind::Desktop)
        } else {
            classify(&call.name, &args)
        };
        let repeated = self.state.recent.iter().any(|a| a.key == key);
        // A command that only reads changes nothing, so there is nothing to warn about.
        let reads_only = call.name == "shell" && is_read_only_command(str_arg(&args, "command"));
        let risky = !reads_only
            && matches!(
                kind,
                Some(ActionKind::Edit | ActionKind::Command | ActionKind::Desktop)
            );
        let first_touch = match args.get("path").and_then(Value::as_str) {
            Some(path) if !path.trim().is_empty() => self.touch_path(path)?,
            _ => false,
        };
        let mut briefing = Briefing::default();
        if kind.is_some() && (risky || repeated) {
            let query = self.memory_query(
                description.clone(),
                self.predicted_fingerprint(&description)?,
            );
            briefing = memory_glue::without_echoes(
                self.memory.briefing(&query)?,
                &self.done_actions(&description),
            );
            briefing.items.retain(|item| bears_on(item, &description));
            self.show_briefing(
                &briefing,
                &format!(
                    "Memory briefing for `{}`:",
                    flatten(&description, HEADING_CHARS)
                ),
            )?;
        } else if first_touch {
            let mut query = self.memory_query(description.clone(), None);
            query.paths_alone = true;
            let shown = memory_glue::without_echoes(
                self.memory.briefing(&query)?,
                &self.done_actions(&description),
            );
            self.show_briefing(
                &shown,
                &format!(
                    "Memory briefing for `{}`:",
                    flatten(&description, HEADING_CHARS)
                ),
            )?;
        }

        // A command that only reads cannot change the folder, so it is not walked.
        let before = if reads_only {
            None
        } else {
            self.probe(&call.name, &args, kind)
        };
        // A command can change the files an executor's plan names as well as an edit can:
        // a formatter, a generator, a script. Their state before it runs tells afterwards
        // which steps it moved on.
        let plan_files = if kind == Some(ActionKind::Command) && !reads_only {
            self.plan_file_hashes()
        } else {
            Vec::new()
        };
        // Anything but a look moves the check verdicts kept so far out of date.
        if crate::checkmemo::changes_state(&call.name, reads_only) {
            crate::checkmemo::something_changed();
        }
        let (result, image, extra) = if on_desktop {
            let object = if args.is_object() {
                args.clone()
            } else {
                json!({})
            };
            let desktop = self.desktop.as_deref_mut().expect("checked above");
            let reply = desktop.call(&call.name, &object);
            let result = if reply.ok {
                makingrest_tools::ToolResult::ok(reply.content.clone())
            } else {
                makingrest_tools::ToolResult::error(reply.content.clone())
            };
            (result, reply.image, reply.extra)
        } else {
            let result = match self.prefetched.remove(&call.id) {
                Some(result) => result,
                None => self.tools.call(self.ctx, &call.name, &call.arguments),
            };
            (result, None, json!({}))
        };
        if !result.ok && !on_desktop && self.stop_requested() {
            // The stop cut the call short. That says nothing about the action, so it is
            // not written to memory or the ledger as a failure.
            self.answer(step, call, false, &result.content, json!({"stopped": true}))?;
            return Ok(());
        }
        // A probe or workbench session call may have established the game target. Pick it
        // up before this action is captured so recipe commands are linked to the game.
        self.follow_target()?;
        if crate::checkmemo::changes_state(&call.name, reads_only) {
            crate::checkmemo::something_changed();
        }
        let after = if reads_only {
            None
        } else {
            self.probe(&call.name, &args, kind)
        };
        let changed = matches!((&before, &after), (Some(a), Some(b)) if a != b);
        if result.ok && changed {
            self.state.last_progress = step;
            if let Some(path) = args.get("path").and_then(Value::as_str) {
                self.tick_plan(path)?;
            }
        }
        self.tick_plan_files(&plan_files)?;
        if let Some(hash) = extra["screen_hash"].as_str() {
            self.step_screen = Some(hash.to_string());
        } else if kind == Some(ActionKind::Desktop) && after.is_some() {
            self.step_screen = after.clone();
        }
        // What went wrong, for memory and the ledger, without the window shown after it.
        let said = if on_desktop {
            crate::desktop::error_part(&result.content)
        } else {
            &result.content
        };
        let refused = extra["refused"] == true;
        let unchanged = self.unchanged_read(step, call, &result);
        let shown = unchanged.as_deref().unwrap_or(&result.content);
        let seq = self.answer(step, call, result.ok, shown, extra.clone())?;
        // A successful action the run has not taken before brings new information, which
        // is progress even when nothing on disk or on screen changes (reading, surveying).
        // Waiting on a job repeats one call, so a read of a job is judged by what it
        // returned: once the job has ended and its output is read, more reads are not news.
        if result.ok {
            self.step_learned |= if call.name == "job_output" {
                job_moved(&result.content)
                    || self
                        .seen_actions
                        .insert(format!("job_output: {}", result.content))
            } else {
                self.seen_actions.insert(key.clone())
            };
        }
        if kind == Some(ActionKind::Desktop) || refused || extra["stopped"] == true {
            self.event(
                EventKind::Desktop,
                json!({
                    "step": step,
                    "tool": call.name,
                    "action": description,
                    "ok": result.ok,
                    "refused": refused,
                    "stopped": extra["stopped"] == true,
                    "reason": extra["reason"],
                    "screen_changed": match (&before, &after) {
                        (Some(a), Some(b)) => json!(a != b),
                        _ => Value::Null,
                    },
                }),
            )?;
        }
        if let Some(image) = image {
            self.pending_images.push(image);
        }

        let failed = !result.ok && kind.is_some();
        // An edit that left the file as it was, or a desktop action after which the
        // window looks the same, had no effect.
        let no_effect = result.ok
            && match kind {
                Some(ActionKind::Edit) => !changed,
                Some(ActionKind::Desktop) => before.is_some() && after.is_some() && !changed,
                _ => false,
            };
        let observed = if failed {
            let program = if call.name == "shell" {
                program_of(str_arg(&args, "command"))
            } else {
                call.name.clone()
            };
            let exit = if call.name == "shell" {
                exit_code_of(&result.content)
            } else {
                None
            };
            let signature = error_signature(&what_failed(said));
            kind.map(|k| fingerprint(k, &program, exit, &signature))
        } else if no_effect {
            kind.map(|k| no_effect_fingerprint(k, &description))
        } else {
            None
        };
        let succeeded = observed.is_none();
        // A job that started says nothing yet about how its command goes, so it neither
        // confirms nor contradicts what memory predicts of the command.
        let job_started = result.ok && starts_job(&call.name, &args);
        let mut checked = Vec::new();
        if !job_started {
            let fixed_since = self.fixed_since(&description);
            checked = self.cross_check(
                &briefing,
                succeeded,
                !no_effect,
                observed.clone(),
                seq,
                fixed_since,
            )?;
            checked.extend(self.settle_consult(&description, succeeded, observed.clone(), seq)?);
        }

        // Whether memory's advice helped, measured from what just happened. This is only
        // counted for actions memory was consulted about, which is what the briefing was.
        if !briefing.is_empty() && !job_started {
            let records = briefing.record_ids();
            let followed = briefing
                .items
                .iter()
                .any(|item| item.exact || advice_matches(&item.record, &description));
            apply_feedback(&mut self.state.feedback, &records, followed, succeeded);
            for id in &records {
                let _ = self.memory.note_feedback(*id, followed, succeeded);
            }
        }

        let failing = self.state.open_failures.first().map(|f| f.key.clone());
        let project = self.project_key();
        let mut ctx = Ctx {
            store: &mut *self.memory,
            run_id: &self.run_id,
            project_id: project.as_deref(),
            game_id: self.state.game_id.as_deref(),
            target_hash: self.state.target_hash.as_deref(),
            step,
            seq,
            switches: self.settings.memory,
        };
        // Memory learns from commands that worked. It is not shown the one a job started,
        // only whether files changed.
        let no_command = Value::Null;
        let events = self.state.capture.on_action(
            &mut ctx,
            &call.name,
            if job_started { &no_command } else { &args },
            &description,
            result.ok && !no_effect,
            said,
            (before.as_deref(), after.as_deref()),
            failing.as_deref(),
        )?;
        self.memory_events(events)?;

        let mut failure_record = None;
        if let Some(fp) = observed.clone() {
            let text = if no_effect && kind == Some(ActionKind::Desktop) {
                format!("{description} ran but the window looked the same afterwards")
            } else if no_effect {
                format!("{description} ran but left the file unchanged")
            } else {
                what_failed(said).into_owned()
            };
            if own_slip(&text) {
                // A slip in how the tool was called teaches nothing about the project, so
                // memory keeps none, but the stuck detector still counts it.
                self.state.stuck.note_failure(step, criterion, fp.as_str());
            } else {
                failure_record = Some(self.record_failure(
                    &description,
                    criterion,
                    fp,
                    &text,
                    seq,
                    &checked,
                    false,
                )?);
            }
        } else if kind.is_some() {
            self.resolve_failure(&description, seq)?;
        }

        // What this action did, in the ledger that stops loops. A refusal is a failure
        // too: an action that keeps being refused must not be retried forever either.
        let verdict = if failed || refused {
            AttemptVerdict::Failed
        } else if no_effect {
            AttemptVerdict::NoEffect
        } else {
            AttemptVerdict::Worked
        };
        self.state.ledger.note(
            &key,
            &description,
            criterion,
            step,
            verdict,
            observed.as_ref().map(Fingerprint::as_str),
            failure_record.map(|id| id.0),
            (!succeeded).then_some(said),
        );
        if let Some(probe) = &visual_probe {
            self.state.stuck.visual.note(step, probe, result.ok, said);
        }
        if changed && !failed && !job_started {
            for open in &mut self.state.open_failures {
                if open.key != description {
                    open.attempts.push(TriedAction {
                        key: key.clone(),
                        description: description.clone(),
                    });
                    let extra = open.attempts.len().saturating_sub(10);
                    open.attempts.drain(..extra);
                }
            }
        }
        self.remember(step, key, description, succeeded);
        Ok(())
    }

    /// The action about to run and the ones that worked in recent steps, for
    /// `memory_glue::without_echoes`.
    fn done_actions(&self, current: &str) -> Vec<String> {
        std::iter::once(current.to_string())
            .chain(
                self.state
                    .recent
                    .iter()
                    .filter(|a| a.ok)
                    .map(|a| a.description.clone()),
            )
            .collect()
    }

    fn remember(&mut self, step: u32, key: String, description: String, ok: bool) {
        self.state.recent.push_back(RecentAction {
            step,
            key,
            description,
            ok,
        });
        while self.state.recent.len() > RECENT_ACTIONS {
            self.state.recent.pop_front();
        }
    }

    /// Writes a failure to memory in the step that saw it, links what was tried since the
    /// same action last failed, and feeds the stuck detector.
    #[allow(clippy::too_many_arguments)]
    fn record_failure(
        &mut self,
        key: &str,
        criterion: u32,
        fp: Fingerprint,
        error: &str,
        seq: u64,
        checked: &[RecordId],
        baseline: bool,
    ) -> Result<RecordId, SupervisorError> {
        let step = self.steps;
        let signature = error_signature(error);
        let capture = FailureCapture {
            scope: self.scope.clone(),
            platform: self.platform,
            fingerprint: fp.clone(),
            context: key.to_string(),
            error: tail(error, 2_000),
            note: format!("`{key}` failed: {}", flatten(&signature, 200)),
            evidence: self.run_evidence(seq),
        };
        let captured = capture_failure(&mut *self.memory, capture, checked)?;
        let id = captured.id();
        if let Some(game_id) = self.state.game_id.clone() {
            let _ =
                self.memory
                    .link_record_game(id, Some(&game_id), self.state.target_hash.as_deref());
        }
        self.event(
            EventKind::Memory,
            json!({
                "step": step,
                "action": match captured {
                    _ if baseline => "check_not_passing_yet",
                    Captured::New(_) => "failure_recorded",
                    Captured::Repeat(_) => "failure_repeated",
                },
                "record": id.0,
                "fingerprint": fp.as_str(),
                "context": key,
            }),
        )?;

        let evidence = self.run_evidence(seq);
        let mut linked = None;
        match self.state.open_failures.iter_mut().find(|f| f.key == key) {
            Some(open) => {
                // The same failure again after changes: those changes did not fix it. A
                // different failure means the changes did something, so they are not
                // marked as failed, and the new failure takes over.
                if open.fingerprint == fp.as_str() && !open.attempts.is_empty() {
                    let tried: Vec<Attempt> = open.attempts.iter().map(to_attempt).collect();
                    self.memory.link_outcome(
                        RecordId(open.record),
                        format_attempts(&tried),
                        FixOutcome::Failed,
                        evidence,
                    )?;
                    linked = Some((open.record, tried.len()));
                }
                open.attempts.clear();
                open.record = id.0;
                open.fingerprint = fp.as_str().to_string();
                open.seq = seq;
            }
            None => {
                self.state.open_failures.push(OpenFailure {
                    key: key.to_string(),
                    record: id.0,
                    fingerprint: fp.as_str().to_string(),
                    seq,
                    attempts: Vec::new(),
                });
                let extra = self
                    .state
                    .open_failures
                    .len()
                    .saturating_sub(MAX_OPEN_FAILURES);
                self.state.open_failures.drain(..extra);
            }
        }
        if let Some((record, count)) = linked {
            self.event(
                EventKind::Memory,
                json!({"step": step, "action": "attempts_failed", "record": record, "attempts": count}),
            )?;
        }
        self.state.stuck.note_failure(step, criterion, fp.as_str());

        // Anything memory already knows about this exact failure, such as a lesson from
        // an earlier run, is worth showing now. The record just written is not.
        self.state.shown.push((id.0, step));
        let action = ActionDescriptor {
            kind: ActionKind::Verifier,
            summary: key.to_string(),
            fingerprint: Some(fp),
            scope: self.scope.clone(),
            platform: self.platform,
            repeated: false,
        };
        let mut briefing = self.memory.before_action(&action)?;
        briefing.items.retain(|item| item.exact);
        self.show_briefing(
            &briefing,
            &format!(
                "Memory has seen this failure of `{}` before:",
                flatten(key, HEADING_CHARS)
            ),
        )?;
        Ok(id)
    }

    /// An action that had failed now worked. If anything changed in between, the changes
    /// are linked to the failure as what worked and a lesson is written.
    fn resolve_failure(&mut self, key: &str, seq: u64) -> Result<(), SupervisorError> {
        let Some(pos) = self.state.open_failures.iter().position(|f| f.key == key) else {
            return Ok(());
        };
        let open = self.state.open_failures.remove(pos);
        let failure_id = RecordId(open.record);
        if open.attempts.is_empty() {
            // Nothing the runtime saw changed in between, so there is no fix to learn.
            // The failure may be flaky or depend on something outside the working folder.
            self.event(
                EventKind::Memory,
                json!({"step": self.steps, "action": "failure_cleared", "record": failure_id.0, "context": key}),
            )?;
            return Ok(());
        }
        let worked: Vec<Attempt> = open.attempts.iter().map(to_attempt).collect();
        self.memory.link_outcome(
            failure_id,
            format_attempts(&worked),
            FixOutcome::Worked,
            self.run_evidence(seq),
        )?;
        let failure = self.memory.get(failure_id)?;
        let criterion = match key
            .strip_prefix("verify #")
            .and_then(|rest| rest.split(':').next())
            .and_then(|n| n.parse().ok())
        {
            Some(n) => n,
            None => self.current_criterion()?,
        };
        let signature = failure
            .body
            .error
            .as_ref()
            .map(|e| flatten(&error_signature(e.as_str()), 120))
            .unwrap_or_default();
        let what = if signature.is_empty() {
            format!("`{key}` fails")
        } else {
            format!("`{key}` fails with {signature}")
        };
        let descriptions: Vec<String> = worked.iter().map(|a| a.description.clone()).collect();
        self.state
            .capture
            .on_fixed(self.steps, seq, criterion, &what, &descriptions);
        let evidence = self.run_evidence(seq);
        let lesson = write_lesson(&mut *self.memory, &failure, &worked, evidence)?;
        if let Some(game_id) = self.state.game_id.clone() {
            let _ = self.memory.link_record_game(
                lesson,
                Some(&game_id),
                self.state.target_hash.as_deref(),
            );
        }
        self.event(
            EventKind::Memory,
            json!({"step": self.steps, "action": "lesson_recorded", "record": lesson.0, "failure": failure_id.0}),
        )?;
        Ok(())
    }

    fn consolidate(&mut self) -> Result<(), SupervisorError> {
        let report = self.memory.consolidate()?;
        if !report.is_empty() {
            self.event(
                EventKind::Memory,
                json!({"step": self.steps, "action": "consolidated", "report": format!("{report:?}")}),
            )?;
        }
        Ok(())
    }

    fn criterion_verified(&mut self, task_id: u32, seq: u64) -> Result<(), SupervisorError> {
        self.state.ladder.reset();
        self.state.forbidden.clear();
        self.state.stuck.criterion_verified();
        self.consolidate()?;
        self.curate_now("a check passed")?;
        self.checkpoint(Some(task_id), seq)
    }

    /// With git checkpoints on, a folder that is not a git repository becomes one, so the
    /// checkpoints and side by side copies have one to use. A drive's top folder is left
    /// alone.
    fn make_repo_for_checkpoints(&mut self) -> Result<(), SupervisorError> {
        let workdir = self.ctx.workdir.clone();
        if !self.settings.git_checkpoints || is_git_repo(&workdir) {
            return Ok(());
        }
        let at_top = std::path::absolute(&workdir)
            .unwrap_or_else(|_| workdir.clone())
            .parent()
            .is_none();
        let result = if at_top {
            Err("it is the top folder of a drive".to_string())
        } else {
            init_repo(&workdir).map_err(|e| e.to_string())
        };
        let data = match &result {
            Ok(()) => json!({"action": "git_init", "path": workdir}),
            Err(e) => json!({"action": "git_init", "path": workdir, "error": e}),
        };
        self.event(EventKind::Memory, data)?;
        Ok(())
    }

    /// Records the state of the run, plus a git commit when that is turned on.
    fn checkpoint(&mut self, task: Option<u32>, seq: u64) -> Result<(), SupervisorError> {
        let workdir = self.ctx.workdir.clone();
        let tree = tree_hash(&workdir);
        let mut commit = None;
        let mut git_error = None;
        if self.settings.git_checkpoints {
            if is_git_repo(&workdir) {
                let message = match task {
                    Some(id) => format!("makingrest {}: check #{id} passed", self.run_id),
                    None => format!("makingrest {}: start", self.run_id),
                };
                match commit_checkpoint(&workdir, &message) {
                    Ok(hash) => commit = Some(hash),
                    Err(e) => git_error = Some(e.to_string()),
                }
            } else {
                git_error = Some("the working directory is not a git repository".into());
            }
        }
        let tasks: Vec<Value> = self
            .tasks
            .tasks(&self.run_id)?
            .iter()
            .map(|t| json!({"id": t.id, "status": t.status.as_str()}))
            .collect();
        let snapshot = json!({
            "step": self.steps,
            "tree_hash": tree,
            "tasks": tasks,
            "state": serde_json::to_value(&self.state).unwrap_or(Value::Null),
        });
        let id =
            self.tasks
                .add_checkpoint(&self.run_id, task, seq, &snapshot, commit.as_deref())?;
        self.event(
            EventKind::Checkpoint,
            json!({
                "step": self.steps,
                "checkpoint": id,
                "task": task,
                "tree_hash": tree,
                "git_commit": commit,
                "git_error": git_error,
            }),
        )?;
        Ok(())
    }

    fn after_step(&mut self, step: u32) -> Result<Option<Outcome>, SupervisorError> {
        if step.is_multiple_of(CONSOLIDATE_EVERY) {
            self.consolidate()?;
        }
        if self.memory.uncurated_weight(&self.run_id)? >= makingrest_memory::EARLY_CURATION_WEIGHT {
            self.curate_now("the candidates weigh enough")?;
        }
        if self.contract.criteria.is_empty() {
            return Ok(None);
        }
        let tree = self.workdir_tree();
        let screen = self
            .desktop
            .as_deref_mut()
            .and_then(DesktopSession::probe_hash);
        let learned = std::mem::take(&mut self.step_learned);
        self.state
            .stuck
            .note_step(&tree, screen.as_deref(), learned);
        let criterion = self.current_criterion()?;
        match self
            .state
            .stuck
            .check(step, criterion, &self.settings.stuck)
        {
            // An executor's steps are bounded by its budget, and its planner checks in when
            // they are used. The cap on steps per check is set for whole runs (25 when stuck
            // early), so it only ended executors long before their budget.
            Some(StuckSignal::TooManySteps { .. }) if self.settings.executor_of.is_some() => {
                Ok(None)
            }
            Some(signal) => self.climb(step, signal),
            None => Ok(None),
        }
    }

    /// Takes the next rung of the escalation ladder.
    fn climb(
        &mut self,
        step: u32,
        signal: StuckSignal,
    ) -> Result<Option<Outcome>, SupervisorError> {
        let criterion = self.current_criterion()?;
        if self.state.ladder.fresh_context_open {
            // Stuck again after a fresh start: starting over did not help, which is worth
            // remembering as a failed path.
            self.state.ladder.fresh_context_open = false;
            self.record_path_failure(criterion, "a fresh context restart")?;
        }
        let rung = if self.planner.is_some() {
            self.state.ladder.climb_on(&EXECUTOR_LADDER)
        } else {
            self.state.ladder.climb()
        };
        let number = self.state.ladder.taken;
        self.state.stuck.cool_down(step, &self.settings.stuck);
        // An executor is not ended by the runtime alone: its planner checks in first.
        if rung == Rung::Stop
            && self.settings.executor_of.is_some()
            && let Some(detail) = self.stuck_check_in(step, &signal)?
        {
            self.event(
                EventKind::Stuck,
                json!({
                    "step": step,
                    "signal": signal.label(),
                    "description": signal.to_string(),
                    "rung": "planner_check_in",
                    "rung_number": number,
                    "detail": detail,
                }),
            )?;
            return Ok(None);
        }
        let detail = match rung {
            Rung::Consult => self.rung_consult(&signal)?,
            Rung::Forbid => self.rung_forbid(&signal)?,
            Rung::TryAnother => {
                let tried: Vec<String> = self
                    .state
                    .recent
                    .iter()
                    .rev()
                    .take(6)
                    .map(|a| format!("- {}", a.description))
                    .collect();
                self.pending_notes.push(format!(
                    "The run still looks stuck: {signal}. Stop repeating what you have been doing. Say in one sentence why the last attempts did not work, then try a clearly different approach.\nRecent actions, newest first:\n{}",
                    tried.join("\n")
                ));
                "asked for a different approach".to_string()
            }
            Rung::FreshContext => {
                self.fresh_context(&format!("the run was stuck: {signal}"))?;
                "cleared the conversation and restarted from a short brief".to_string()
            }
            Rung::Rollback => self.rung_rollback(&signal)?,
            Rung::AskPlanner => self.rung_ask_planner(step, &signal)?,
            Rung::Stop => self.stuck_report(&signal)?,
        };
        // What the ledger shows about the shape of the loop, which is more useful than the
        // signal alone: it says which way out applies to this particular loop.
        let patterns = self.loop_patterns(criterion);
        if !patterns.is_empty() && rung != Rung::Stop {
            self.pending_notes.push(format!(
                "What the runtime can see about this loop:\n{}",
                pattern_advice(&patterns)
            ));
            let names: Vec<&str> = patterns.iter().map(Pattern::label).collect();
            self.event(
                EventKind::Memory,
                json!({"step": step, "action": "loop_patterns", "patterns": names}),
            )?;
        }
        self.event(
            EventKind::Stuck,
            json!({
                "step": step,
                "signal": signal.label(),
                "description": signal.to_string(),
                "rung": rung.label(),
                "rung_number": number,
                "detail": detail,
            }),
        )?;
        if rung == Rung::Stop {
            return Ok(Some(Outcome::Stuck { report: detail }));
        }
        Ok(None)
    }

    /// The loop shapes the ledger shows for the check the run is on.
    fn loop_patterns(&self, criterion: u32) -> Vec<Pattern> {
        detect_patterns(
            &self.state.ledger,
            criterion,
            self.state.stuck.unchanged_steps(),
        )
    }

    /// Asks the planner model for help with one call and no tools, so everything it needs
    /// goes in the question: the task, recent actions, open failures, and the diff.
    /// Returns its answer, or `None` when the call failed or came back empty. Either way
    /// an `Advice` event records it.
    fn consult_planner(
        &mut self,
        step: u32,
        why: &str,
        question: Option<&str>,
        purpose: &str,
    ) -> Result<Option<String>, SupervisorError> {
        if self.planner.is_none() {
            return Ok(None);
        }
        let recent: Vec<String> = self
            .state
            .recent
            .iter()
            .rev()
            .take(8)
            .map(|a| {
                let how = if a.ok { "ok" } else { "failed" };
                format!("{} ({how})", a.description)
            })
            .collect();
        let mut failures = Vec::new();
        let open: Vec<(String, u64)> = self
            .state
            .open_failures
            .iter()
            .rev()
            .take(3)
            .map(|f| (f.key.clone(), f.seq))
            .collect();
        for (key, seq) in open {
            let error = self
                .log
                .first_from(seq)?
                .and_then(|e| {
                    ["content", "output"]
                        .iter()
                        .find_map(|k| e.data[*k].as_str().map(str::to_string))
                })
                .unwrap_or_default();
            let error = error.split_whitespace().collect::<Vec<_>>().join(" ");
            failures.push(format!("{key}: {}", tail(&error, 600)));
        }
        let (changed, diff) = if is_git_repo(&self.ctx.workdir) {
            (
                changed_files(&self.ctx.workdir).ok(),
                git_diff(&self.ctx.workdir).ok(),
            )
        } else {
            (None, None)
        };
        let plan: Vec<String> = self
            .state
            .plan
            .iter()
            .enumerate()
            .map(|(index, s)| format!("{}. {} [{}]", index + 1, s.title, s.status.as_str()))
            .collect();
        let prompt = delegate::Consult {
            goal: &self.contract.goal,
            why,
            question,
            plan: &plan,
            recent: &recent,
            failures: &failures,
            changed: changed.as_deref(),
            diff: diff.as_deref(),
        }
        .prompt();
        let request = ModelRequest {
            messages: vec![Message::user(prompt)],
            tools: Vec::new(),
        };
        let budget = Budget {
            max_steps: self.contract.max_steps,
            max_wall: self.max_wall(),
        };
        let signals: Vec<StopSignal> = self
            .stop
            .iter()
            .cloned()
            .chain(self.desktop.as_deref().map(|d| d.stop_signal().clone()))
            .collect();
        let stop = move || signals.iter().any(StopSignal::is_stopped);
        let model = self
            .settings
            .executor_of
            .as_ref()
            .and_then(|e| e.planner.clone());
        let Some(planner) = self.planner.as_deref_mut() else {
            return Ok(None);
        };
        let price = planner.capabilities().price;
        // Streamed like every other model call. A reply sent whole goes quiet while the
        // planner thinks, and a long quiet is what providers and proxies cut off as a
        // timeout. Streaming also shows the answer being written.
        let mut draft = Draft::new(self.settings.run_dir.as_deref(), step)
            .for_executor(self.settings.executor_of.as_ref().map(|e| e.number))
            .consulting();
        let reply = complete_with_retry(
            planner,
            &request,
            &mut *self.log,
            step,
            self.session_start,
            budget,
            &stop,
            Some(&mut draft),
        )?;
        drop(draft);
        match reply {
            Ok(response) => {
                let answer = response.message.text().trim().to_string();
                self.event(
                    EventKind::Advice,
                    json!({
                        "step": step,
                        "why": why,
                        "purpose": purpose,
                        "question": question,
                        "answer": answer,
                        "model": model,
                        "usage": response.usage.map(|u| json!({
                            "prompt_tokens": u.prompt_tokens,
                            "completion_tokens": u.completion_tokens,
                            "cached_tokens": u.cached_tokens,
                            "cost_micros": u.cost_at(price),
                        })),
                    }),
                )?;
                Ok((!answer.is_empty()).then_some(answer))
            }
            Err(error) => {
                self.event(
                    EventKind::Advice,
                    json!({
                        "step": step,
                        "why": why,
                        "purpose": purpose,
                        "question": question,
                        "model": model,
                        "error": error.to_string(),
                    }),
                )?;
                Ok(None)
            }
        }
    }

    /// The executor's `ask_planner` tool.
    fn ask_tool(&mut self, step: u32, call: &ToolCall) -> Result<(), SupervisorError> {
        self.log_call(step, call)?;
        let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        let question = args["question"].as_str().map(str::trim).unwrap_or("");
        if question.is_empty() {
            self.answer(
                step,
                call,
                false,
                "ask_planner needs a question.",
                json!({}),
            )?;
            return Ok(());
        }
        if self.state.planner_questions >= PLANNER_QUESTIONS {
            let content = format!(
                "You have asked the planner {PLANNER_QUESTIONS} questions, the most for this task. Decide for yourself, and say in your summary what you were unsure of: the planner reads it."
            );
            self.answer(step, call, false, &content, json!({}))?;
            return Ok(());
        }
        let question = question.to_string();
        match self.consult_planner(
            step,
            "the executor asked a question",
            Some(&question),
            "question",
        )? {
            Some(answer) => {
                self.state.planner_questions += 1;
                let content = delegate::advice_note("your question", &answer);
                let asked = self.state.planner_questions;
                self.answer(step, call, true, &content, json!({"asked": asked}))?;
            }
            None => {
                self.answer(
                    step,
                    call,
                    false,
                    "The planner could not answer just now. Decide for yourself, and say in your summary what you were unsure of.",
                    json!({}),
                )?;
            }
        }
        Ok(())
    }

    /// The executor's ladder asks the planner before trying another way on its own.
    fn rung_ask_planner(
        &mut self,
        step: u32,
        signal: &StuckSignal,
    ) -> Result<String, SupervisorError> {
        // Memory first: it is free, and its note goes to the executor with the advice.
        let consulted = self.rung_consult(signal)?;
        let why = format!("the executor looks stuck: {signal}");
        match self.consult_planner(step, &why, None, "stuck")? {
            Some(answer) => {
                self.pending_notes.push(format!(
                    "The runtime also asked the planner, which knows the whole goal. Follow its advice unless what you see says it is wrong.\n{}",
                    delegate::advice_note("you looked stuck", &answer)
                ));
                Ok(format!("{consulted}, then asked the planner"))
            }
            None => {
                self.pending_notes.push(
                    "Stop repeating what you have been doing. Say in one sentence why the last attempts did not work, then try a clearly different approach.".to_string()
                );
                Ok(format!(
                    "{consulted}; the planner could not answer, so asked for a different approach"
                ))
            }
        }
    }

    /// Before the stuck ladder ends an executor's run, its planner checks in, as it does at
    /// the end of the step budget. It may let the executor go on with its word on what to
    /// do differently, up to `STUCK_CHECK_INS` times; the next time the executor looks
    /// stuck it is asked again. Returns what happened when the run goes on.
    fn stuck_check_in(
        &mut self,
        step: u32,
        signal: &StuckSignal,
    ) -> Result<Option<String>, SupervisorError> {
        if self.planner.is_none() {
            return Ok(None);
        }
        if self.state.stuck_check_ins >= STUCK_CHECK_INS {
            self.event(
                EventKind::Memory,
                json!({
                    "step": step,
                    "action": "stuck_check_in",
                    "go_on": false,
                    "by_planner": false,
                    "detail": format!("The planner already let it go on {STUCK_CHECK_INS} times after it looked stuck, and it is stuck again, so its run ends."),
                }),
            )?;
            return Ok(None);
        }
        let why = format!(
            "The executor looks stuck: {signal}. It has had memory's notes, your advice, and a push to try another way, and its run is about to end. Check in on it: decide whether it can still finish this task. Start your reply with CONTINUE or STOP. With CONTINUE, say in a sentence or two exactly what it should do differently; you may also give it a number of steps, such as CONTINUE 10. With STOP, say why: its run ends, and you get its report to hand out the rest as narrower work."
        );
        let answer = self.consult_planner(step, &why, None, "stuck_check_in")?;
        let (verdict, named, guidance) =
            answer.as_deref().map_or((None, None, None), read_check_in);
        let go_on = verdict == Some(true);
        let detail = match verdict {
            Some(true) => {
                "The planner checked in and let it go on with new directions.".to_string()
            }
            Some(false) => "The planner checked in and stopped it.".to_string(),
            None if answer.is_some() => {
                "The planner's answer said neither CONTINUE nor STOP, so its run ends.".to_string()
            }
            None => "The planner could not answer, so its run ends.".to_string(),
        };
        let mut steps = 0;
        if go_on && let Some(named) = named {
            let named = named.clamp(delegate::MIN_CHECK_IN_STEPS, delegate::MAX_HANDOFF_STEPS);
            steps = named.saturating_sub(self.steps_left());
            self.contract.max_steps += steps;
            let stored = serde_json::to_value(&self.contract)
                .map_err(|e| SupervisorError::Setup(e.to_string()))?;
            self.tasks.save_contract(&self.run_id, &stored)?;
        }
        self.event(
            EventKind::Memory,
            json!({
                "step": step,
                "action": "stuck_check_in",
                "go_on": go_on,
                "by_planner": verdict.is_some(),
                "steps": steps,
                "limit": self.contract.max_steps,
                "detail": detail,
            }),
        )?;
        if !go_on {
            return Ok(None);
        }
        self.state.stuck_check_ins += 1;
        // The next time it looks stuck, the ladder comes back here.
        self.state.ladder.taken = self.state.ladder.taken.saturating_sub(1);
        self.pending_notes.push(match guidance {
            Some(g) => format!(
                "Your planner checked in because you looked stuck ({signal}) and lets you go on. Stop what you have been doing and do this instead: {g}"
            ),
            None => format!(
                "Your planner checked in because you looked stuck ({signal}) and lets you go on. Stop repeating what you have been doing; say in one sentence why it did not work, then take a clearly different approach."
            ),
        });
        Ok(Some(detail))
    }

    fn rung_consult(&mut self, signal: &StuckSignal) -> Result<String, SupervisorError> {
        let open = signal
            .fingerprint()
            .and_then(|fp| {
                self.state
                    .open_failures
                    .iter()
                    .find(|f| f.fingerprint == fp)
            })
            .or(self.state.open_failures.last())
            .cloned();
        let action = ActionDescriptor {
            kind: ActionKind::Verifier,
            summary: match &open {
                Some(o) => format!("{} {}", self.memory_focus(), o.key),
                None => self.memory_focus().to_string(),
            },
            fingerprint: open
                .as_ref()
                .map(|o| Fingerprint::from_normalized(o.fingerprint.clone())),
            scope: self.scope.clone(),
            platform: self.platform,
            repeated: true,
        };
        let briefing = self.memory.before_action(&action)?;
        let found = briefing.items.len();
        let budget = self.settings.memory.budgets.stuck;
        let rendered = self
            .state
            .budget
            .render(&briefing, BRIEFING_HEADER, budget, BRIEF_RECORDS);
        let text = if rendered.is_empty() {
            "Memory has nothing on this beyond what you have already seen."
        } else {
            rendered.text.as_str()
        };
        let note = format!(
            "The run looks stuck: {signal}. The runtime checked memory for anything that helps.\n{text}"
        );
        self.note_injection(InjectionPhase::Stuck, &note, &rendered.rows)?;
        self.pending_notes.push(note);
        let step = self.steps;
        self.state
            .shown
            .extend(rendered.rows.iter().map(|(id, _)| (id.0, step)));
        if let Some(open) = open
            && !briefing.is_empty()
        {
            self.consult = Some((open.key, briefing));
        }
        Ok(format!("consulted memory and found {found} records"))
    }

    fn rung_forbid(&mut self, signal: &StuckSignal) -> Result<String, SupervisorError> {
        for record in self.memory.forbidding_records(&self.scope, self.platform)? {
            let Some(fix) = &record.body.attempted_fix else {
                continue;
            };
            for attempt in parse_attempts(fix) {
                if let Some(key) = attempt.key
                    && !self.state.forbidden.iter().any(|f| f.key == key)
                {
                    self.state.forbidden.push(Forbidden {
                        key,
                        description: attempt.description,
                        record: record.id.0,
                    });
                }
            }
        }
        if self.state.forbidden.is_empty() {
            self.pending_notes.push(format!(
                "The run still looks stuck: {signal}. Memory is not yet confident that any approach tried so far fails, so nothing is refused. Look at the failure output again before the next change."
            ));
            return Ok("nothing confident enough to forbid".into());
        }
        let list: Vec<String> = self
            .state
            .forbidden
            .iter()
            .map(|f| format!("- {} (memory #{})", f.description, f.record))
            .collect();
        self.pending_notes.push(format!(
            "The run still looks stuck: {signal}. Memory is confident these approaches do not work, so the runtime will refuse exact repeats of them:\n{}",
            list.join("\n")
        ));
        Ok(format!("forbade {} approaches", self.state.forbidden.len()))
    }

    fn rung_rollback(&mut self, signal: &StuckSignal) -> Result<String, SupervisorError> {
        let workdir = self.ctx.workdir.clone();
        let commit = if self.settings.git_checkpoints && is_git_repo(&workdir) {
            self.tasks
                .checkpoints(&self.run_id)?
                .into_iter()
                .rev()
                .find_map(|c| c.git_commit)
        } else {
            None
        };
        let Some(commit) = commit else {
            self.pending_notes.push(format!(
                "The run still looks stuck: {signal}. Rolling back needs git checkpoints, which are off for this run, so the working directory was left as it is."
            ));
            return Ok("skipped: no git checkpoint to roll back to".into());
        };
        crate::checkmemo::something_changed();
        if let Err(e) = rollback_to(&workdir, &commit) {
            self.pending_notes.push(format!(
                "The run still looks stuck: {signal}. Rolling back to the last checkpoint failed: {e}"
            ));
            return Ok(format!("rollback failed: {e}"));
        }
        let criterion = self.current_criterion()?;
        self.record_path_failure(criterion, "the changes since the last checkpoint")?;
        for open in &mut self.state.open_failures {
            open.attempts.clear();
        }
        let short: String = commit.chars().take(10).collect();
        self.fresh_context(&format!(
            "the run was stuck ({signal}), so the working directory was rolled back to checkpoint commit {short}"
        ))?;
        Ok(format!("rolled back to {short}"))
    }

    /// Remembers that a whole line of work did not get a check to pass.
    fn record_path_failure(&mut self, criterion: u32, path: &str) -> Result<(), SupervisorError> {
        let tried: Vec<Attempt> = self
            .state
            .open_failures
            .iter()
            .flat_map(|f| f.attempts.iter().map(to_attempt))
            .collect();
        let target = format!("check #{criterion} after {path}");
        let seq = self.log.len().saturating_sub(1);
        let body = RecordBody {
            kind: RecordKind::Failure,
            source: Source::Runtime,
            scope: self.scope.clone(),
            platforms: vec![self.platform],
            fingerprint: Some(no_effect_fingerprint(ActionKind::Verifier, &target)),
            context: target,
            error: None,
            note: redact(&format!(
                "Working on \"{}\", {path} did not get check #{criterion} to pass.",
                clip_line(self.memory_focus(), 200)
            ))
            .as_str()
            .to_string(),
            attempted_fix: (!tried.is_empty()).then(|| format_attempts(&tried)),
            outcome: if tried.is_empty() {
                FixOutcome::Untried
            } else {
                FixOutcome::Failed
            },
            evidence: self.run_evidence(seq),
            linked: self
                .state
                .open_failures
                .iter()
                .map(|f| RecordId(f.record))
                .collect(),
            meta: RecordMeta::new(Origin::NoEffect),
        };
        let id = self.memory.record(body)?;
        self.event(
            EventKind::Memory,
            json!({"step": self.steps, "action": "path_failed", "record": id.0, "path": path}),
        )?;
        Ok(())
    }

    fn stuck_report(&self, signal: &StuckSignal) -> Result<String, SupervisorError> {
        let mut report = format!(
            "Stopped because the run is stuck: {signal}.\nGoal: {}\n",
            self.contract.goal
        );
        for task in self.tasks.tasks(&self.run_id)? {
            if task.status == TaskStatus::Open {
                report.push_str(&format!(
                    "Check #{} still fails: {} (failed {} times)\n",
                    task.id, task.description, task.attempts
                ));
                if let Some(out) = &task.last_output {
                    report.push_str(&format!("Last output:\n{}\n", tail(out, 800)));
                }
            }
        }
        let records: Vec<String> = self
            .state
            .open_failures
            .iter()
            .map(|f| format!("#{} ({})", f.record, f.key))
            .collect();
        if !records.is_empty() {
            report.push_str(&format!("Memory records: {}\n", records.join(", ")));
        }
        if let Some(desktop) = self.desktop.as_deref() {
            match (desktop.last_hash(), desktop.last_file()) {
                (Some(hash), Some(file)) => report.push_str(&format!(
                    "Screen: last capture {} (hash {hash}).\n",
                    file.display()
                )),
                (Some(hash), None) => report.push_str(&format!("Screen hash: {hash}.\n")),
                _ => {}
            }
        }
        report.push_str(&format!(
            "See them with `makingrest memory --run {0}`. Fix the cause or change the checks, then continue with `makingrest resume --run {0}`.",
            self.run_id
        ));
        Ok(report)
    }

    fn estimate_tokens(&self) -> usize {
        estimate_request(&self.messages, &self.specs).max(self.reported_tokens)
    }

    /// Sets the desktop's image switch for this run's model and keeps the conversation's
    /// pictures within what the model takes: none for a text only model, and the newest
    /// few, shrunk, for one with limits.
    fn fit_images_to_model(&mut self) {
        let takes = self.model.capabilities().images && !self.text_only;
        if let Some(desktop) = self.desktop.as_deref_mut() {
            desktop.set_images(takes);
        }
        if !takes {
            strip_images(&mut self.messages, 0);
        } else if let Some(limit) = self.image_limit {
            fit_images(&mut self.messages, limit);
        }
    }

    /// After a provider refused a request because of its images: the first time, with the
    /// limits the refusal names, the pictures are cut down to them; otherwise, or if that
    /// is refused too, the run goes on without images. What was learned is kept for the
    /// next run of the same model. True when the request should be sent again.
    fn recover_from_images(&mut self, message: &str) -> Result<bool, SupervisorError> {
        let has_images = self.messages.iter().any(Message::has_images);
        if !has_images || !crate::quirks::refused_images(message) || self.image_retries >= 2 {
            return Ok(false);
        }
        self.image_retries += 1;
        let model = self.model.name().to_string();
        let limit = crate::quirks::image_limit_in(message);
        let (what, learned) = match limit {
            Some(limit) if self.image_retries == 1 && self.image_limit.is_none() => {
                self.image_limit = Some(limit);
                fit_images(&mut self.messages, limit);
                (
                    format!(
                        "kept to {} pictures of at most {} pixels and {} KB",
                        limit.max_images,
                        limit.max_side,
                        limit.max_bytes / 1024
                    ),
                    crate::quirks::ModelQuirks {
                        image_limit: Some(limit),
                        ..Default::default()
                    },
                )
            }
            _ => {
                self.text_only = true;
                strip_images(&mut self.messages, 0);
                if let Some(desktop) = self.desktop.as_deref_mut() {
                    desktop.set_images(false);
                }
                self.pending_notes.push(
                    "This model does not take the pictures sent so far, so screenshots are saved but no longer shown to you. Read windows with ui_tree instead.".into(),
                );
                (
                    "dropped: the model takes none".to_string(),
                    crate::quirks::ModelQuirks {
                        no_images: true,
                        ..Default::default()
                    },
                )
            }
        };
        if let Some(dir) = self.quirks_dir.as_deref() {
            crate::quirks::update(dir, &model, |q| {
                q.no_images |= learned.no_images;
                if learned.image_limit.is_some() {
                    q.image_limit = learned.image_limit;
                }
            });
        }
        self.event(
            EventKind::ModelError,
            json!({"step": self.steps, "message": flatten(message, 300), "retrying": true, "images": what}),
        )?;
        Ok(true)
    }

    /// After a provider said a request was longer than the model takes: the window it
    /// names, or three quarters of what was sent, becomes the compaction limit for this
    /// run and is kept for the next, and the conversation is compacted now.
    fn shrink_to_window(&mut self, message: &str) -> Result<Option<Outcome>, SupervisorError> {
        let sent = self.estimate_tokens();
        let window = crate::quirks::window_in(message)
            .map(|w| w as usize)
            .unwrap_or(sent * 3 / 4)
            .max(1_000);
        self.settings.compact_at_tokens =
            compaction_threshold(self.settings.compact_at_tokens, Some(window));
        if let Some(dir) = self.quirks_dir.as_deref() {
            let model = self.model.name().to_string();
            crate::quirks::update(dir, &model, |q| {
                let known = q.context_window.unwrap_or(u32::MAX);
                q.context_window = Some(known.min(window as u32));
            });
        }
        self.event(
            EventKind::ModelError,
            json!({"step": self.steps, "message": flatten(message, 300), "retrying": true, "window": window}),
        )?;
        self.maybe_compact(CompactMode::TooLong)
    }

    /// A handoff that is nearly the same task as one that failed in this run is refused
    /// once with what happened then, so the planner changes something before trying again.
    /// When the retry that warning let through failed too, it is refused every time. One
    /// such task holds back all of `asks`, so the planner sends a whole batch again.
    ///
    /// A task an earlier executor declined does not count once the person has changed to
    /// one that is not guarded: that is no failure of the task, and the new one never saw it.
    fn repeats_a_failure(&mut self, asks: &[delegate::DelegateArgs]) -> Option<String> {
        let unguarded = self
            .own_executor
            .as_deref()
            .or(self.executor.as_deref())
            .is_some_and(|e| !e.capabilities().guarded);
        let current = &self.settings.executor_spec;
        let runs: Vec<Delegation> = self
            .state
            .delegations
            .iter()
            .filter(|d| !(unguarded && d.declined && d.executor != *current))
            .cloned()
            .collect();
        let runs = &runs;
        let mut warned = Vec::new();
        let mut problems = Vec::new();
        for (i, ask) in asks.iter().enumerate() {
            let this = (ask.task.as_str(), ask.owns.as_slice());
            let problem = match repeated_failure(runs, &self.state.repeats_refused, this.0, this.1)
            {
                Some(repeat) => {
                    let (number, steps) = (repeat.last.number, repeat.last.steps);
                    let outcome = repeat.last.outcome.as_deref().unwrap_or_default();
                    if repeat.last.declined {
                        if repeat.retried {
                            format!(
                                "the executor's model declined nearly the same task, last as executor run {number}, after it was sent once more. An equivalent task is not handed out again, though a genuinely narrower mechanical piece may still go out. Go on with the work that does not depend on it, and say when you finish that it was declined."
                            )
                        } else {
                            warned.push(number);
                            format!(
                                "the executor's model declined nearly the same task as executor run {number}. Rewrite or split it once around the stated objection into a narrow mechanical handoff with exact files and checks, correcting any wrong briefing or missing fact: it goes through once more, and not again if that fails too. Otherwise leave it, and say when you finish that it was declined."
                            )
                        }
                    } else if repeat.retried {
                        format!(
                            "nearly the same task has already failed {} times, last as executor run {number}, which ended {outcome} after {steps} steps. It is not handed out again, reworded or not. Read that report and hand out something different: a smaller piece, or another approach.",
                            repeat.failures
                        )
                    } else {
                        warned.push(number);
                        format!(
                            "executor run {number} was given nearly the same task and ended {outcome} after {steps} steps. Change something first: a smaller piece, another approach, or what it needs to know from that report. Sent again as it is, it goes through once more, and not again if that fails too."
                        )
                    }
                }
                None => {
                    // The one retry of a failed task, twice in the same batch.
                    let twin = asks[..i]
                        .iter()
                        .position(|a| same_handoff((&a.task, &a.owns), this));
                    let failed = || {
                        runs.iter()
                            .any(|d| handoff_failed(d) && same_handoff((&d.task, &d.owns), this))
                    };
                    match twin {
                        Some(twin) if failed() => format!(
                            "it is nearly the same as task {}, and a task that failed is tried once more, not twice at the same time. Leave one of them out.",
                            twin + 1
                        ),
                        _ => continue,
                    }
                }
            };
            problems.push(if asks.len() == 1 {
                problem
            } else {
                format!("Task {}: {problem}", i + 1)
            });
        }
        if problems.is_empty() {
            return None;
        }
        for number in warned {
            if !self.state.repeats_refused.contains(&number) {
                self.state.repeats_refused.push(number);
            }
        }
        Some(if asks.len() == 1 {
            format!("not handed out: {}", problems.join("\n"))
        } else {
            format!(
                "none of the tasks was handed out: {}\nTasks not named here can go out without the ones that are.",
                problems.join("\n")
            )
        })
    }

    /// Keeps what a finished handoff said it did, short, for the team brief.
    fn note_summary(&mut self, number: u32, detail: Option<&str>) {
        if let (Some(d), Some(detail)) = (
            self.state
                .delegations
                .iter_mut()
                .find(|d| d.number == number),
            detail.filter(|t| !t.trim().is_empty()),
        ) {
            d.summary = Some(clip_line(detail, TEAM_SUMMARY_CHARS));
        }
    }

    /// What every executor is told about the rest of the team: what earlier handoffs got
    /// done and where, so it builds on that instead of redoing it, and who is working on
    /// which files at the same time, so it stays out of their way.
    fn team_brief(&self, beside: &[(String, Vec<String>)]) -> Option<String> {
        let mut lines = Vec::new();
        let done: Vec<&Delegation> = self
            .state
            .delegations
            .iter()
            .filter(|d| matches!(d.outcome.as_deref(), Some("verified" | "finished")))
            .collect();
        let skip = done.len().saturating_sub(TEAM_BRIEF_DONE);
        for d in done.into_iter().skip(skip) {
            let what = clip_line(bare_task(&d.task), 80);
            let area = if d.owns.is_empty() {
                String::new()
            } else {
                format!(" in {}", d.owns.join(", "))
            };
            let said = d
                .summary
                .as_deref()
                .map(|s| format!(": {s}"))
                .unwrap_or_default();
            lines.push(format!("- Done{area}: {what}{said}"));
        }
        let mut now = Vec::new();
        for (what, owns) in beside {
            if owns.is_empty() {
                now.push(format!("- Now, at the same time: {what}"));
            } else {
                now.push(format!(
                    "- Now, at the same time: {what}, which owns {}",
                    owns.join(", ")
                ));
            }
        }
        if lines.is_empty() && now.is_empty() {
            return None;
        }
        let mut text = String::from(
            "The team: you are one of several executors on this goal. Build on what is done rather than redoing it, and leave files that others own alone.",
        );
        for line in lines.iter().chain(&now) {
            text.push('\n');
            text.push_str(line);
        }
        Some(text)
    }

    /// A delegate or side by side task that names a plan step but no task gets the
    /// step's title as its task; the actions follow from `step_plan`.
    /// Tells the planner, once it has looked at the result, that fields it wrote into its
    /// task text were taken out of it, so it gives them on their own next time.
    fn note_unpacked(&mut self, fields: &[&str]) {
        if fields.is_empty() {
            return;
        }
        let names: Vec<String> = fields.iter().map(|f| format!("`{f}`")).collect();
        self.pending_notes.push(format!(
            "The runtime took {} out of the lines of your task text and gave them to the executor as fields. Next time give each as its own argument, not inside `task`.",
            names.join(", ")
        ));
    }

    fn fill_task_from_step(&self, args: &mut Value) {
        let empty = args
            .get("task")
            .and_then(Value::as_str)
            .is_none_or(|t| t.trim().is_empty());
        let title = args
            .get("step")
            .and_then(Value::as_u64)
            .and_then(|n| self.state.plan.get((n as usize).wrapping_sub(1)))
            .map(|s| s.title.clone());
        if empty && let (Some(title), Some(object)) = (title, args.as_object_mut()) {
            object.insert("task".into(), json!(title));
        }
    }

    /// What a handoff leaves out comes from the phase it names: its briefing and actions,
    /// and, for work that changes files, its owns and checks, when the phase has them.
    fn complete_handoff(&self, ask: &mut delegate::DelegateArgs) {
        let Some(phase) = ask.step.and_then(|n| self.state.plan.get(n as usize - 1)) else {
            return;
        };
        if ask.detail.is_empty() {
            ask.detail = phase.detail.clone();
        }
        if ask.actions.is_empty() {
            ask.actions = phase.actions.clone();
        }
        // The phase's files and checks are for the work. Finding something out for it
        // changes none of them and passes no check.
        if reads_only(ask) {
            return;
        }
        if ask.owns.is_empty() {
            ask.owns = phase.owns.clone();
        }
        if ask.checks.is_empty() {
            ask.checks = phase.checks.clone();
        }
    }

    /// The files a handoff should own in place of what it gave: those its task and actions
    /// name, when it gave none or claimed the whole project (one planner gave the project
    /// folder's full path). `None` to keep what it gave.
    fn better_owns(owns: &[String], task: &str, actions: &[String]) -> Option<Vec<String>> {
        let unusable =
            owns.is_empty() || owns.iter().any(|p| crate::parallel::claim_key(p).is_none());
        if !unusable {
            return None;
        }
        let named = delegate::inferred_owns(task, actions);
        (!named.is_empty()).then_some(named)
    }

    /// What to do with handoffs found too vague: refuse them, returning the refusal, or,
    /// after `VAGUE_REFUSALS` refusals in a row, let them go as they are, with a note on
    /// what they lacked, returning `None`. The refusal is advice on briefing executors
    /// well; a planner that cannot follow it still has work to hand out.
    fn refuse_vague(&mut self, problem: String) -> Option<String> {
        if self.state.vague_streak < VAGUE_REFUSALS {
            self.state.vague_streak += 1;
            return Some(problem);
        }
        self.state.vague_streak = 0;
        self.vague_let_through = true;
        self.pending_notes.push(format!(
            "The runtime handed that work out as it was, after refusing it {VAGUE_REFUSALS} times as too vague. The executor has less to go on, so read its report closely. What it lacked: {}",
            problem
                .strip_prefix("not handed out: an executor's plan is too vague. ")
                .unwrap_or(&problem)
                .split(". Brief each executor")
                .next()
                .unwrap_or("")
        ));
        None
    }

    /// Keeps a refused handoff for `fill_from_refused`. Arguments that were not even an
    /// object hold nothing to keep, and leave an earlier one in place.
    fn keep_refused(&mut self, tool: &'static str, args: Value) {
        if args.is_object() {
            self.refused_handoff = Some((tool, args));
        }
    }

    /// Fills a handoff that corrects the one just refused from that one, so the planner
    /// can answer a refusal with only the fields to correct: those it sends replace the
    /// refused handoff's, and the rest are kept. A handoff with a `task` of its own is a
    /// new one, unless that is the same task, or the one that was missing, and it comes
    /// without the briefing and actions a whole handoff has. For `delegate_parallel` each
    /// entry of `tasks` fills the refused entry in its place.
    fn fill_from_refused(&mut self, tool: &'static str, args: &mut Value) {
        let Some((was, old)) = &self.refused_handoff else {
            return;
        };
        if *was != tool {
            return;
        }
        fn fill(new: &mut Value, old: &Value) -> bool {
            let task = |from: &Value| from["task"].as_str().unwrap_or("").trim().to_string();
            let (asked, was) = (task(new), task(old));
            let whole = !new["detail"].is_null() || !new["actions"].is_null();
            let corrects = asked.is_empty() || (!whole && (was.is_empty() || was == asked));
            let (true, Some(new), Some(old)) = (corrects, new.as_object_mut(), old.as_object())
            else {
                return false;
            };
            for (key, value) in old {
                new.entry(key.clone()).or_insert_with(|| value.clone());
            }
            true
        }
        let filled = if tool == DELEGATE_TOOL {
            fill(args, old)
        } else {
            let old_tasks = old.get("tasks").and_then(Value::as_array);
            if let Some(object) = args.as_object_mut()
                && let Some(old_tasks) = old_tasks
            {
                for (key, value) in old.as_object().into_iter().flatten() {
                    if key != "tasks" {
                        object.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                }
                let tasks = object
                    .entry("tasks")
                    .or_insert_with(|| Value::Array(Vec::new()));
                match tasks.as_array_mut() {
                    Some(tasks) if tasks.is_empty() => {
                        *tasks = old_tasks.clone();
                        true
                    }
                    Some(tasks) if tasks.len() == old_tasks.len() => {
                        let mut any = false;
                        for (new, old) in tasks.iter_mut().zip(old_tasks) {
                            any |= fill(new, old);
                        }
                        any
                    }
                    _ => false,
                }
            } else {
                false
            }
        };
        if filled {
            self.pending_notes.push(format!(
                "The runtime took the fields you left out of this {tool} call from the handoff it refused just before."
            ));
        }
    }

    /// Whether the whole job is one executor's: one handoff that owns one path, with no
    /// plan or a plan of one phase that owns one path. Such work has no team to brief and
    /// nothing to split, so asking for either only costs the planner a call.
    fn lone_work(plan: &[delegate::PlanStep], asks: &[delegate::DelegateArgs]) -> bool {
        (plan.is_empty() || Self::lone_plan(plan)) && asks.len() == 1 && asks[0].owns.len() == 1
    }

    /// Whether a plan is one phase that owns one path. A phase that names no paths may
    /// still split.
    fn lone_plan(plan: &[delegate::PlanStep]) -> bool {
        plan.len() == 1 && plan[0].owns.len() == 1
    }

    /// Why handoffs are too vague to send, when side by side work is offered: each
    /// executor must get a precise plan of its own. A look-around before any work is
    /// handed out, with no area and no actions, may go as it is.
    fn vague_handoffs(&self, asks: &[delegate::DelegateArgs]) -> Option<String> {
        if !self.specs.iter().any(|s| s.name == PARALLEL_TOOL) {
            return None;
        }
        let mut problems = Vec::new();
        for (i, ask) in asks.iter().enumerate() {
            let look_around = ask.owns.is_empty()
                && ask.actions.is_empty()
                && self.state.delegations.is_empty()
                && asks.len() == 1;
            if look_around {
                continue;
            }
            let found = delegate::vague_handoff(
                ask,
                &self.state.plan_brief,
                !Self::lone_work(&self.state.plan, asks),
                self.desktop.is_some(),
            );
            if found.is_empty() {
                continue;
            }
            let found = found.join("; ");
            problems.push(if asks.len() > 1 {
                format!("task {}: {found}", i + 1)
            } else {
                found
            });
        }
        (!problems.is_empty()).then(|| {
            format!(
                "not handed out: an executor's plan is too vague. {}. Brief each executor as you would a new colleague who knows nothing of this project: the plan's `brief` (update_plan) for all of them, and in each handoff its own `owns`, `detail`, concrete `actions`, and checks. Keep each one lean, and split work that owns much of the project into several executors side by side. Only a first look-around that changes nothing may leave these out. To fix this, send the same call again with only the fields to add or change, and no `task` (with delegate_parallel, each task's fields in its place in `tasks`): the runtime keeps the rest of this handoff, and drops a field sent as null.",
                problems.join(". ")
            )
        })
    }

    /// The plan's brief, and a handoff's briefing and actions, as its executor's own
    /// plan. The brief goes to every executor.
    fn executor_plan(&self, ask: &delegate::DelegateArgs) -> Option<String> {
        let mut text = String::new();
        if !self.state.plan_brief.is_empty() {
            text.push_str("About the project, for every executor on it:\n");
            text.push_str(&self.state.plan_brief);
            text.push_str("\n\n");
        }
        if let Some((n, phase)) = ask
            .step
            .and_then(|n| self.state.plan.get(n as usize - 1).map(|p| (n, p)))
        {
            text.push_str(&format!(
                "This is part of phase {n} of the planner's plan: {}.\n\n",
                phase.title
            ));
        }
        if ask.report_only {
            text.push_str(REPORT_ONLY);
            text.push_str("\n\n");
        }
        if !ask.detail.is_empty() {
            text.push_str("Why this work, and how it fits:\n");
            text.push_str(&ask.detail);
            text.push_str("\n\n");
        }
        if !ask.reads.is_empty() {
            text.push_str(&format!(
                "Read these first, all in one reply{}: {}\n\n",
                if reads_only(ask) {
                    ""
                } else {
                    ", and then start changing files. Read anything else only when a step cannot be done without it"
                },
                ask.reads.join(", ")
            ));
        }
        if !ask.actions.is_empty() {
            // Said here, beside the plan, as well as in the system prompt: an executor
            // reads its task more closely than its standing instructions.
            text.push_str(&format!(
                "Keep this plan marked as you work: call {} with the step you start as running and each step you finish as done, in the same reply as your next call. The person watching sees it.\n",
                delegate::MARK_TOOL
            ));
            text.push_str(delegate::PLAN_MARKER);
            for (i, action) in ask.actions.iter().enumerate() {
                text.push_str(&format!("\n{}. {action}", i + 1));
            }
        }
        let text = text.trim_end().to_string();
        (!text.is_empty()).then_some(text)
    }

    /// A lone handoff, when side by side work is offered, is sent back once per phase, so
    /// the planner splits it into pieces that run at the same time. Sent again, it goes.
    /// A first look-around goes at once.
    fn could_go_side_by_side(&mut self, ask: &delegate::DelegateArgs) -> Option<String> {
        // On a run with the desktop, delegate is how work gets the screen, one executor at
        // a time, so a lone handoff is not sent back to be split.
        if !self.specs.iter().any(|s| s.name == PARALLEL_TOOL) || self.desktop.is_some() {
            return None;
        }
        if ask.owns.is_empty() && ask.actions.is_empty() && self.state.delegations.is_empty() {
            return None;
        }
        // One file cannot be split into pieces that own separate files, and neither can
        // work that changes none.
        if ask.owns.len() == 1 || reads_only(ask) {
            return None;
        }
        let key = ask.step.unwrap_or(0);
        if self.state.lone_refused.contains(&key) {
            return None;
        }
        self.state.lone_refused.push(key);
        Some(format!(
            "not handed out yet: this is one executor alone. If the work splits into pieces that own separate files, hand them out together in one {PARALLEL_TOOL} call, each with its own small plan, so they run at the same time and each stays lean. If it truly cannot be split, needs an earlier piece's result, or needs the mouse and keyboard, call delegate again with it and it goes."
        ))
    }

    /// How this planner hands work out, for its reminders.
    /// What a model is told when it tries to drive the screen from a script: which tools
    /// do that here, or that it has no screen and must say so instead.
    fn screen_script_refusal(&self, why: &str) -> String {
        let way = match self.desktop.as_deref() {
            Some(d) if d.allow_control() => {
                "Use your desktop tools instead: screenshot and ui_tree to look; click, type_text, press_key, scroll, drag, and desktop_batch to act; focus_window and wait_for_screen; open_app to start a program you built and open_browser for a web page. They act only inside the windows the person approved."
            }
            Some(_) => {
                "Use your desktop tools to look: screenshot and ui_tree. This run may not use the mouse or keyboard, so do not try to; say in your report, or when you finish, that the work needs a run with control allowed."
            }
            None => {
                "You have no desktop tools here, and must not reach the screen another way. Do the parts that need no screen, and say in your report, or when you finish, which parts need the screen."
            }
        };
        format!(
            "refused: {why}. Scripts and commands that drive the mouse, the keyboard, windows, or the screen are never run. {way}"
        )
    }

    fn handoff_tools(&self) -> String {
        if self.specs.iter().any(|s| s.name == PARALLEL_TOOL) {
            format!(
                "{PARALLEL_TOOL} for two or more pieces at once, each to its own executor, or {DELEGATE_TOOL} for one"
            )
        } else {
            format!("{DELEGATE_TOOL}, one piece to one executor")
        }
    }

    /// The steps an executor gets before its planner checks in on it: the configured
    /// number, or more when the planner gave the handoff more. Never fewer.
    fn handoff_budget(&self, asked: Option<u32>, probe: bool) -> u32 {
        if probe {
            return asked.unwrap_or(6).clamp(1, 6);
        }
        let floor = self
            .settings
            .executor_max_steps
            .unwrap_or(DEFAULT_EXECUTOR_STEPS);
        asked
            .map_or(floor, |asked| asked.max(floor))
            .clamp(1, delegate::MAX_HANDOFF_STEPS)
    }

    /// Steps left in the whole run's budget.
    fn steps_left(&self) -> u32 {
        self.contract.max_steps.saturating_sub(self.steps)
    }

    /// Tells the model when three quarters of the step budget is used and when three
    /// steps are left, once each, so it wraps up on purpose instead of being cut off. An
    /// executor is asked for a handoff the planner can pick up from.
    fn warn_budget(&mut self) {
        let max = self.contract.max_steps;
        if max < 8 {
            return;
        }
        // The step being started counts as used.
        let left = self.steps_left() + 1;
        let quarter = max.div_ceil(4);
        let executor = self.settings.executor_of.is_some();
        let note = if left == BUDGET_LAST_STEPS {
            if executor {
                format!(
                    "Step budget: {left} steps left, this one included. Then your planner checks in on what you have done and decides whether you keep going, so keep to your plan and mark the steps you finish."
                )
            } else {
                format!(
                    "Step budget: {left} steps left, this one included. Finish now: call finish with what is done and what is left."
                )
            }
        } else if left == quarter
            && quarter > BUDGET_LAST_STEPS
            && !self.state.budget_extended
            && !executor
        {
            format!(
                "Step budget: {} of {max} steps used. Finish this piece within the {left} left; skip anything it does not need.",
                max - left
            )
        } else {
            return;
        };
        if self.state.budget_warned.contains(&left) {
            return;
        }
        self.state.budget_warned.push(left);
        self.pending_notes.push(note);
    }

    /// When an executor run reaches its step budget, its planner checks in: it reads what
    /// the executor has done and decides whether it can keep going on its own. Each yes
    /// gives it another stretch of steps with the planner's word on what to finish; a no
    /// ends the run, and the planner gets its report. Without an answer from the planner,
    /// a run still making progress gets one stretch. True when the budget grew.
    fn check_in(&mut self) -> Result<bool, SupervisorError> {
        if self.settings.executor_of.is_none() {
            return Ok(false);
        }
        if self.state.first_budget == 0 {
            self.state.first_budget = self.contract.max_steps;
        }
        let fallback = (self.state.first_budget / 2).max(delegate::MIN_CHECK_IN_STEPS);
        let used = self.steps;
        let why = format!(
            "The executor has used the {used} steps you gave it for this task{}. Check in on it: decide whether it can keep going on its own. Start your reply with CONTINUE and the number of steps it gets next, such as CONTINUE 20, or with STOP. With CONTINUE, say in a sentence or two what it should finish next; it gets at least {}, and without a number {fallback}. With STOP, say why: its run ends, and you get its report to hand out the rest as narrower work.",
            match self.state.check_ins {
                0 => String::new(),
                n => format!(
                    ", after {n} check-in{} that let it go on",
                    if n == 1 { "" } else { "s" }
                ),
            },
            delegate::MIN_CHECK_IN_STEPS
        );
        let step = self.steps;
        let answer = self.consult_planner(step, &why, None, "check_in")?;
        let (verdict, named, guidance) =
            answer.as_deref().map_or((None, None, None), read_check_in);
        let stretch = named
            .filter(|_| verdict == Some(true))
            .unwrap_or(fallback)
            .clamp(delegate::MIN_CHECK_IN_STEPS, delegate::MAX_HANDOFF_STEPS);
        let progressing = !self.state.budget_extended
            && self.state.last_progress != 0
            && self.steps.saturating_sub(self.state.last_progress) <= PROGRESS_WINDOW;
        // No clear word from the planner: a run still making progress gets one stretch.
        let go_on = verdict.unwrap_or(progressing);
        let unclear = if answer.is_some() {
            "The planner's answer said neither CONTINUE nor STOP"
        } else {
            "The planner could not answer"
        };
        let detail = match (verdict, go_on) {
            (Some(true), _) => {
                format!("After {used} steps the planner checked in and gave it {stretch} more.")
            }
            (Some(false), _) => {
                format!("After {used} steps the planner checked in and stopped it.")
            }
            (None, true) => format!(
                "After {used} steps: {unclear}, so the runtime gave it {stretch} more, since its last steps made progress."
            ),
            (None, false) => format!(
                "After {used} steps: {unclear}, and its last steps made no progress, so its run ends."
            ),
        };
        self.event(
            EventKind::Memory,
            json!({
                "step": self.steps,
                "action": "check_in",
                "go_on": go_on,
                "by_planner": verdict.is_some(),
                "steps": if go_on { stretch } else { 0 },
                "used": used,
                "limit": if go_on { self.contract.max_steps + stretch } else { self.contract.max_steps },
                "detail": detail,
            }),
        )?;
        if !go_on {
            return Ok(false);
        }
        self.contract.max_steps += stretch;
        let stored = serde_json::to_value(&self.contract)
            .map_err(|e| SupervisorError::Setup(e.to_string()))?;
        self.tasks.save_contract(&self.run_id, &stored)?;
        self.state.check_ins += 1;
        self.state.budget_extended = true;
        self.state.budget_warned.clear();
        self.pending_notes.push(match guidance {
            Some(g) => format!(
                "Step budget: your planner checked in and gives you {stretch} more steps. It says: {g}"
            ),
            None => format!(
                "Step budget: you have {stretch} more steps, since the last steps made progress. Finish your plan; do not start anything outside it."
            ),
        });
        Ok(true)
    }

    /// Measures how much the run has added to the working folder, every
    /// `DISK_CHECK_EVERY` steps. Past the warning, the model is told once, with the
    /// biggest files written since the run started; past the limit, the run is paused.
    fn check_disk(&mut self) -> Result<Option<Outcome>, SupervisorError> {
        let budget = self.settings.disk;
        if budget.warn_bytes == 0 && budget.stop_bytes == 0 {
            return Ok(None);
        }
        let workdir = self.ctx.workdir.clone();
        let Some((start, since_ms)) = self.state.disk_start else {
            let (_, bytes) = tree_size(&workdir, DISK_FILES_MAX);
            self.state.disk_start = Some((bytes, crate::eventlog::now_ms()));
            return Ok(None);
        };
        if !self.steps.is_multiple_of(DISK_CHECK_EVERY) {
            return Ok(None);
        }
        let (_, bytes) = tree_size(&workdir, DISK_FILES_MAX);
        let added = bytes.saturating_sub(start);
        let over_stop = budget.stop_bytes > 0 && added >= budget.stop_bytes;
        let over_warn = budget.warn_bytes > 0 && added >= budget.warn_bytes;
        if !over_stop && (!over_warn || self.state.disk_warned) {
            return Ok(None);
        }
        let since = UNIX_EPOCH + Duration::from_millis(since_ms);
        let biggest: Vec<String> = largest_since(&workdir, since, 5, DISK_FILES_MAX)
            .into_iter()
            .map(|(path, size)| format!("{path} ({})", human_bytes(size)))
            .collect();
        let listed = if biggest.is_empty() {
            String::new()
        } else {
            format!(
                " The biggest files written since it started: {}.",
                biggest.join(", ")
            )
        };
        self.event(
            EventKind::Memory,
            json!({"step": self.steps, "action": "disk_budget", "added_bytes": added, "stopped": over_stop}),
        )?;
        if over_stop {
            return Ok(Some(Outcome::Stopped {
                reason: format!(
                    "the run has added {} to the working folder, past the limit of {}.{listed} Make room, or raise disk_stop_gb under [run], then resume.",
                    human_bytes(added),
                    human_bytes(budget.stop_bytes)
                ),
            }));
        }
        self.state.disk_warned = true;
        self.pending_notes.push(format!(
            "Disk: this run has added {} to the working folder.{listed} Write only what the goal needs, keep big outputs small or delete them when done, and do not repeat large dumps or captures. The run is paused at {}.",
            human_bytes(added),
            human_bytes(budget.stop_bytes)
        ));
        Ok(None)
    }

    /// For a `read_file` that returns exactly what an earlier read in this conversation
    /// returned, a short note in place of the same text again. The earlier output must
    /// still be whole: nothing was trimmed or compacted since. Asked again right after
    /// the note, the read gets the whole text once more: one model read the same two
    /// files eight times running, each time told they were unchanged. From the
    /// `REREAD_NUDGE_AT`th unchanged read on, it gets only a firm note to move on, since
    /// another model then read one file twelve times, half of them in full.
    fn unchanged_read(
        &mut self,
        step: u32,
        call: &ToolCall,
        result: &makingrest_tools::ToolResult,
    ) -> Option<String> {
        if call.name != "read_file" || !result.ok {
            return None;
        }
        let short = result.content.len() < UNCHANGED_READ_MIN;
        let key = call.arguments.trim().to_string();
        let hash = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            result.content.hash(&mut h);
            h.finish()
        };
        match self.reads.get(&key) {
            Some(&(seen, at, stubbed, repeats)) if seen == hash && at > self.trimmed_at => {
                let repeats = repeats + 1;
                if repeats >= REREAD_NUDGE_AT {
                    // However short the text, reading it over and over is a loop to break.
                    self.reads.insert(key, (hash, at, true, repeats));
                    Some(format!(
                        "[you have now read this {} times and it has not changed; its whole text is in your read at step {at}. Stop rereading it: use what it says and go on with the work]",
                        repeats + 1
                    ))
                } else if !stubbed && !short {
                    self.reads.insert(key, (hash, at, true, repeats));
                    Some(format!(
                        "[unchanged since you read it at step {at}: the content shown then is still current]"
                    ))
                } else {
                    self.reads.insert(key, (hash, step, false, repeats));
                    None
                }
            }
            _ => {
                self.reads.insert(key, (hash, step, false, 0));
                None
            }
        }
    }

    /// Trims old tool output once the conversation is past `TRIM_AT_SHARE` of the
    /// compaction limit, so a run reaches a full compaction later, or never.
    fn trim_old_output(&mut self) -> Result<(), SupervisorError> {
        let limit = self.settings.compact_at_tokens;
        if limit == 0 {
            return Ok(());
        }
        let before = self.estimate_tokens();
        if (before as f64) < limit as f64 * TRIM_AT_SHARE {
            return Ok(());
        }
        // About four characters to a token, as `tokens` counts them.
        let min_chars = (limit as f64 * TRIM_MIN_SHARE * 4.0) as usize;
        let freed = trim_output(&mut self.messages, min_chars);
        if freed > 0 {
            self.trimmed_at = self.steps;
            // The provider's last count was for the longer conversation.
            self.reported_tokens = self.reported_tokens.saturating_sub(freed.div_ceil(4));
            let after = self.estimate_tokens();
            self.event(
                EventKind::Memory,
                json!({"step": self.steps, "action": "output_trimmed", "chars": freed, "tokens_before": before, "tokens_after": after}),
            )?;
        }
        Ok(())
    }

    /// A short brief that stands in for the conversation after a reset.
    fn brief(&self, header: &str, include_recent: bool) -> Result<String, SupervisorError> {
        let mut text = format!("{header}\n\n{}", self.goal_message()?);
        if !self.state.person_messages.is_empty() {
            text.push_str(
                "\n\nWhat the person told you during this run, oldest first. It still applies:",
            );
            for said in &self.state.person_messages {
                text.push_str(&format!("\n- {said}"));
            }
        }
        if !self.state.plan.is_empty() {
            text.push_str("\n\nYour plan so far:");
            for (index, step) in self.state.plan.iter().enumerate() {
                let status = serde_json::to_value(step.status)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default();
                text.push_str(&format!("\n{}. {} [{status}]", index + 1, step.title));
            }
        }
        let open: Vec<&Job> = self.state.jobs.iter().filter(|j| !j.collected).collect();
        if !open.is_empty() {
            text.push_str(&format!(
                "\n\nYour background jobs. Get the report and changes of each with {COLLECT_TOOL}:"
            ));
            for job in open {
                text.push_str(&format!("\n{}", self.job_text(job)));
            }
        }
        if !self.state.open_failures.is_empty() {
            text.push_str("\n\nStill failing, most recent last:");
            let open = &self.state.open_failures;
            let hidden = open.len().saturating_sub(BRIEF_FAILURES);
            if hidden > 0 {
                text.push_str(&format!(
                    "\n- ({hidden} older failures are not listed; they are in memory)"
                ));
            }
            for f in &open[hidden..] {
                text.push_str(&format!("\n- `{}` (memory #{})", f.key, f.record));
                if !f.attempts.is_empty() {
                    let skip = f.attempts.len().saturating_sub(BRIEF_ATTEMPTS);
                    let tried: Vec<&str> = f.attempts[skip..]
                        .iter()
                        .map(|a| a.description.as_str())
                        .collect();
                    let more = if skip > 0 {
                        format!(" ({skip} earlier not shown)")
                    } else {
                        String::new()
                    };
                    text.push_str(&format!(". Tried since{more}: {}", tried.join("; ")));
                }
            }
        }
        if !self.state.forbidden.is_empty() {
            text.push_str("\n\nApproaches the runtime will refuse:");
            for f in &self.state.forbidden {
                text.push_str(&format!("\n- {} (memory #{})", f.description, f.record));
            }
        }
        // The ledger knows more than the recent actions do: it knows which of them worked
        // and which were dead ends. A fresh context that is told both starts from the
        // useful part instead of rediscovering the rest.
        let criterion = self.current_criterion()?;
        let worked = self.state.ledger.worked_for(criterion);
        if !worked.is_empty() {
            text.push_str("\n\nWhat has worked on this check so far:");
            for entry in worked.iter().take(6) {
                text.push_str(&format!(
                    "\n- step {}: {} (worked {} of {} times)",
                    entry.last_step, entry.description, entry.effects, entry.tries
                ));
            }
        }
        let dead = self.state.ledger.dead_ends_for(criterion);
        if !dead.is_empty() {
            text.push_str("\n\nWhat has not worked on this check, do not repeat these:");
            for entry in dead.iter().take(10) {
                let tries = if entry.tries == 1 {
                    "1 try".to_string()
                } else {
                    format!("{} tries", entry.tries)
                };
                text.push_str(&format!(
                    "\n- step {}: {} ({tries}, none worked)",
                    entry.last_step, entry.description
                ));
            }
        }
        if include_recent && !self.state.recent.is_empty() {
            text.push_str("\n\nRecent actions, oldest first:");
            for a in &self.state.recent {
                let how = if a.ok { "ok" } else { "failed" };
                text.push_str(&format!("\n- step {}: {} ({how})", a.step, a.description));
            }
        }
        if let Some(reasoning) = last_reasoning(&self.messages) {
            text.push_str(&format!(
                "\n\nYour last reasoning before the reset:\n{reasoning}"
            ));
        }
        Ok(text)
    }

    /// Replaces the conversation with the system prompt and `texts`, logging the new
    /// messages so a resume rebuilds the same thing. Returns the new size in tokens.
    fn reset_conversation(
        &mut self,
        reason: &str,
        texts: Vec<String>,
        before: usize,
    ) -> Result<usize, SupervisorError> {
        let mut messages = vec![self.system.clone()];
        messages.extend(texts.iter().cloned().map(Message::user));
        let after = estimate_request(&messages, &self.specs);
        self.event(
            EventKind::Compaction,
            json!({
                "step": self.steps,
                "reason": reason,
                "before_tokens": before,
                "after_tokens": after,
                "limit_tokens": self.settings.compact_at_tokens,
                "messages": texts,
            }),
        )?;
        self.messages = messages;
        // Not the brief: it quotes the person, and game memory is never in it.
        self.runtime_messages = (2..self.messages.len()).collect();
        self.reported_tokens = 0;
        Ok(after)
    }

    /// What the last finish audit left open, and why. The goal message lists every
    /// requirement, those only the person can confirm included, but not the reasons.
    fn open_requirements(&self) -> Result<Vec<String>, SupervisorError> {
        let mut lines = Vec::new();
        for item in self.tasks.requirements(&self.run_id)? {
            let why = item.note.as_deref().map(str::trim).unwrap_or_default();
            if item.status == RequirementStatus::Open && !why.is_empty() && why != NEEDS_PERSON {
                lines.push(memory_glue::open_requirement(&item.requirement.text, why));
            }
        }
        for missing in &self.state.audit_missing {
            lines.push(memory_glue::open_requirement(
                missing,
                "asked for, and nothing shows it",
            ));
        }
        Ok(lines)
    }

    /// The carry block for a reset, within `max_tokens` and `CARRY_TOKENS`. It is
    /// counted against the run's memory total but not cut by the run cap, since the
    /// scratch notes must survive a reset. The game brief in it is rendered from the store
    /// as it is now. What it shows is logged and marked as shown.
    fn carry(
        &mut self,
        phase: InjectionPhase,
        max_tokens: usize,
    ) -> Result<Rendered, SupervisorError> {
        let brief = self.live_game_brief()?.map(|brief| brief.text);
        self.state.game_brief_key = self
            .state
            .game_id
            .as_deref()
            .filter(|_| brief.is_some())
            .map(|id| self.game_brief_key(id));
        self.state.game_brief = brief;
        let carried = self.live_carry(max_tokens)?;
        if carried.is_empty() {
            return Ok(carried);
        }
        let step = self.steps;
        self.state.budget.used += carried.tokens();
        self.state
            .shown
            .extend(carried.rows.iter().map(|(id, _)| (id.0, step)));
        self.note_injection(phase, &carried.text, &carried.rows)?;
        Ok(carried)
    }

    /// The carry block from the store and the run state as they are now, with
    /// `state.game_brief` as its brief.
    fn live_carry(&self, max_tokens: usize) -> Result<Rendered, SupervisorError> {
        let requirements = self.open_requirements()?;
        let input = CarryInput {
            run_id: &self.run_id,
            game_id: self.state.game_id.as_deref(),
            target_hash: self.state.target_hash.as_deref(),
            requirements: &requirements,
            scratch: &self.state.capture.scratch,
            feedback: &self.state.feedback,
            in_card: &self.state.in_card,
            scope: &self.scope,
            platform: self.platform,
            game_brief: self.state.game_brief.as_deref(),
            profile: self.state.profile_note.as_deref(),
        };
        Ok(carry_block(
            &*self.memory,
            &input,
            max_tokens.min(CARRY_TOKENS),
        )?)
    }

    /// Rebuilds the project card from the store, not from the conversation, and puts it
    /// in the system message again. Logged only when its text changed, since an
    /// unchanged card costs nothing new.
    fn refresh_card(&mut self) -> Result<(), SupervisorError> {
        let card = self.memory.project_card(&self.scope, self.platform)?;
        let card = if card.tokens <= self.settings.memory.budgets.start {
            card
        } else {
            Card::default()
        };
        if card.text == self.card.text {
            return Ok(());
        }
        let prompt = self.prompt_with_card(&card);
        if !card.text.is_empty() {
            self.state.budget.used += card.tokens;
            self.note_injection(InjectionPhase::Compaction, &card.text, &card.rows)?;
        }
        self.system = Message::system(prompt);
        self.state.in_card = card.rows.iter().map(|(id, _)| id.0).collect();
        self.card = card;
        Ok(())
    }

    fn fresh_context(&mut self, why: &str) -> Result<(), SupervisorError> {
        let before = self.estimate_tokens();
        let mut brief = self.brief(
            &format!("The runtime cleared the conversation because {why}. This brief replaces it. Take a fresh look rather than repeating earlier attempts."),
            false,
        )?;
        brief.push_str(&format!(
            "\n\nState now: working tree hash {}",
            tree_hash(&self.ctx.workdir)
        ));
        if let Some(desktop) = self.desktop.as_deref_mut() {
            match desktop.probe_hash() {
                Some(hash) => brief.push_str(&format!(
                    ", screen hash {hash}. Take a screenshot before acting on the screen."
                )),
                None => brief.push_str(". The approved window could not be captured just now."),
            }
        } else {
            brief.push('.');
        }
        let mut texts = vec![brief];
        // The reset drops what was shown, so nothing counts as recently shown now.
        self.state.shown.clear();
        self.reads.clear();
        self.state.briefed.clear();
        let budget = self.settings.memory.budgets.stuck;
        let carried = self.carry(InjectionPhase::Stuck, budget)?;
        let room = budget.saturating_sub(carried.tokens());
        if !carried.is_empty() {
            texts.push(carried.text);
        }
        let briefing = self.goal_briefing(room, BRIEF_RECORDS)?;
        if !briefing.is_empty() {
            self.note_injection(InjectionPhase::Stuck, &briefing.text, &briefing.rows)?;
            texts.push(briefing.text);
        }
        self.reset_conversation("fresh_context", texts, before)?;
        self.state.ladder.fresh_context_open = true;
        Ok(())
    }

    /// Compacts when the conversation reaches the token limit. Memory is written in the
    /// step that observes something, so nothing is buffered; the flush here consolidates
    /// memory and saves the run state before the transcript is dropped. The brief keeps
    /// the goal, the checks and their status, open failures with their memory ids, refused
    /// approaches, recent actions, the model's last reasoning, and a fresh memory briefing.
    ///
    /// Only an `Automatic` compaction waits for the size limit. One the person asked for
    /// does not count toward the thrash guard.
    fn maybe_compact(&mut self, mode: CompactMode) -> Result<Option<Outcome>, SupervisorError> {
        let limit = self.settings.compact_at_tokens;
        let before = self.estimate_tokens();
        if before < limit && mode == CompactMode::Automatic {
            return Ok(None);
        }
        let step = self.steps;
        self.state
            .compactions
            .retain(|s| step.saturating_sub(*s) < THRASH_WINDOW);
        let counts = mode != CompactMode::Requested;
        if counts && self.state.compactions.len() + 1 >= THRASH_LIMIT {
            return Ok(Some(Outcome::ContextExhausted {
                tokens: before,
                detail: format!(
                    "the conversation hit the compaction limit of {limit} tokens {THRASH_LIMIT} times within {THRASH_WINDOW} steps, so compacting again would not help. Raise compact_at or split the goal into smaller ones."
                ),
            }));
        }
        // The flush: everything the run has observed is already in the store or in the
        // run state, so this settles the candidates and saves before the transcript goes.
        // No model call. The summary below is never read back as memory.
        self.consolidate()?;
        self.curate_now("a compaction is coming")?;
        self.save()?;
        self.refresh_card()?;
        let mut texts = vec![self.brief(mode.header(), true)?];
        let mut notes = std::mem::take(&mut self.pending_notes);
        // The carry block has the game brief as it is now.
        notes.retain(|note| !is_game_brief(note));
        if !notes.is_empty() {
            texts.push(notes.join("\n\n"));
        }
        // The reset drops what was read and shown, so nothing counts as seen now.
        self.state.shown.clear();
        self.reads.clear();
        self.state.briefed.clear();
        let budget = self.settings.memory.budgets.compaction;
        let carried = self.carry(InjectionPhase::Compaction, budget)?;
        let room = budget.saturating_sub(carried.tokens());
        if !carried.is_empty() {
            texts.push(carried.text);
        }
        let briefing = self.goal_briefing(room, BRIEF_RECORDS)?;
        if !briefing.is_empty() {
            self.note_injection(InjectionPhase::Compaction, &briefing.text, &briefing.rows)?;
            texts.push(briefing.text);
        }
        let after = self.reset_conversation(mode.reason(), texts, before)?;
        if counts {
            self.state.compactions.push(step);
        }
        if after >= limit {
            return Ok(Some(Outcome::ContextExhausted {
                tokens: after,
                detail: format!(
                    "even the compacted brief is about {after} tokens, over the limit of {limit}. Raise compact_at or use a model with a larger context window."
                ),
            }));
        }
        // A kill before the next save must not lose what this reset showed.
        self.save()?;
        Ok(None)
    }
}

fn to_attempt(tried: &TriedAction) -> Attempt {
    Attempt {
        key: Some(tried.key.clone()),
        description: tried.description.clone(),
    }
}

/// The newest readable reasoning in the conversation, cut to its last
/// `BRIEF_REASONING_CHARS` characters, the note that says so included.
fn last_reasoning(messages: &[Message]) -> Option<String> {
    let text = messages
        .iter()
        .rev()
        .filter_map(|m| m.reasoning.as_ref()?.text.as_deref())
        .map(str::trim)
        .find(|t| !t.is_empty())?;
    let count = text.chars().count();
    if count <= BRIEF_REASONING_CHARS {
        return Some(text.to_string());
    }
    let keep = BRIEF_REASONING_CHARS - REASONING_CUT.chars().count();
    let kept: String = text.chars().skip(count - keep).collect();
    Some(format!("{REASONING_CUT}{kept}"))
}

/// True when the person asked for a compaction and the run is between steps, using the
/// request up. While a step is being sent again or a tool call has no result, the request
/// stays on disk for the next clean boundary.
fn take_manual_compaction(
    run_dir: Option<&Path>,
    messages: &[Message],
    same_step_retry: bool,
) -> bool {
    !same_step_retry
        && unanswered_calls(messages).is_empty()
        && run_dir.is_some_and(inbox::take_compact_request)
}

/// Once more than `KEEP_SCREENSHOTS + SCREENSHOT_BATCH` screenshot messages still hold
/// their images, replaces the images in all but the last `KEEP_SCREENSHOTS` with a note.
/// Changes nothing while a tool call has no result, since the reasoning behind an open
/// call has to go back as it came.
///
/// The provider signs the reasoning it sends back against everything before it, so
/// after an earlier message changes, the reasoning in later replies no longer checks
/// out and Claude refuses the request. That reasoning is dropped here. Reasoning from
/// before the first changed message stays, since what came before it is unchanged.
fn prune_screenshots(messages: &mut [Message]) {
    if !unanswered_calls(messages).is_empty() {
        return;
    }
    let is_shot =
        |m: &Message| m.role == Role::User && m.has_images() && m.text().contains(SCREENSHOT_MARK);
    let shots: Vec<usize> = (0..messages.len())
        .filter(|&i| is_shot(&messages[i]))
        .collect();
    if shots.len() <= KEEP_SCREENSHOTS + SCREENSHOT_BATCH {
        return;
    }
    let drop = &shots[..shots.len() - KEEP_SCREENSHOTS];
    for &i in drop {
        for part in &mut messages[i].content {
            if matches!(part, ContentPart::ImageUrl(_)) {
                *part = ContentPart::Text(SCREENSHOT_DROPPED.into());
            }
        }
    }
    for message in &mut messages[drop[0]..] {
        message.reasoning = None;
    }
}

/// A size such as `3.2 GB` or `640 MB`.
fn human_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB as f64 {
        format!("{:.1} GB", b / GIB as f64)
    } else {
        format!("{:.0} MB", (b / MB).max(1.0))
    }
}

const IMAGE_DROPPED: &str = "[a picture was removed: the model does not take it]";

/// Replaces every picture but the newest `keep` with a note. Reasoning from the first
/// changed message on is dropped, for the reason `prune_screenshots` gives.
fn strip_images(messages: &mut [Message], keep: usize) {
    let mut seen = 0usize;
    let mut first = None;
    for i in (0..messages.len()).rev() {
        for part in messages[i].content.iter_mut().rev() {
            if matches!(part, ContentPart::ImageUrl(_)) {
                seen += 1;
                if seen > keep {
                    *part = ContentPart::Text(IMAGE_DROPPED.into());
                    first = Some(i);
                }
            }
        }
    }
    if let Some(first) = first {
        for message in &mut messages[first..] {
            message.reasoning = None;
        }
    }
}

/// Keeps the newest `limit.max_images` pictures and shrinks each one that is bigger than
/// the limit allows, as a JPEG.
fn fit_images(messages: &mut [Message], limit: crate::quirks::ImageLimit) {
    strip_images(messages, limit.max_images);
    for message in messages.iter_mut() {
        for part in &mut message.content {
            let ContentPart::ImageUrl(url) = part else {
                continue;
            };
            if let Some(smaller) = shrink_data_url(url, limit) {
                *url = smaller;
            }
        }
    }
}

/// A data URL within the limit, or None when it already is or cannot be read.
fn shrink_data_url(url: &str, limit: crate::quirks::ImageLimit) -> Option<String> {
    use base64::Engine;
    let (_, data) = url.split_once(";base64,")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    let frame = makingrest_perception::Frame::from_image_bytes(&bytes).ok()?;
    let fits = frame.width <= limit.max_side
        && frame.height <= limit.max_side
        && bytes.len() <= limit.max_bytes;
    if fits {
        return None;
    }
    let (small, _) = frame.fit_within(limit.max_side, limit.max_side);
    let mut quality = 80u8;
    let mut encoded = small.to_jpeg(quality).ok()?;
    while encoded.len() > limit.max_bytes && quality > 30 {
        quality -= 15;
        encoded = small.to_jpeg(quality).ok()?;
    }
    Some(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&encoded)
    ))
}

/// Old output is trimmed once the conversation passes this share of the compaction limit.
const TRIM_AT_SHARE: f64 = 0.6;
/// A trim only happens when it frees at least this share of the compaction limit, so the
/// conversation changes in a few large steps and the provider's prompt cache keeps
/// hitting in between, not a little every step.
const TRIM_MIN_SHARE: f64 = 0.15;
/// The most recent messages are never trimmed.
const TRIM_KEEP_RECENT: usize = 16;
/// The most recent messages keep their reasoning through a trim, so the model does not
/// lose its train of thought in the middle of a chain of tool calls.
const TRIM_KEEP_REASONING: usize = 8;
/// Tool output up to this many characters is left alone.
const TRIM_MIN_CHARS: usize = 2_000;
const TRIM_HEAD: usize = 700;
const TRIM_TAIL: usize = 500;
/// Reads shorter than this are sent again whole, until they become a loop: the
/// "unchanged" note would save little.
const UNCHANGED_READ_MIN: usize = 400;
const BRIEFING_DROPPED: &str = "[an older memory briefing was removed to save context]";

/// What trimming would leave of one old message, or None to leave it as it is.
fn trimmed(message: &Message) -> Option<Vec<ContentPart>> {
    if message.has_images() {
        return None;
    }
    let text = message.text();
    match message.role {
        Role::User if text.starts_with("Memory briefing") => {
            Some(vec![ContentPart::Text(BRIEFING_DROPPED.into())])
        }
        Role::Tool if text.chars().count() > TRIM_MIN_CHARS => {
            let total = text.chars().count();
            let head: String = text.chars().take(TRIM_HEAD).collect();
            let tail: String = text.chars().skip(total - TRIM_TAIL).collect();
            let cut = total - TRIM_HEAD - TRIM_TAIL;
            Some(vec![ContentPart::Text(format!(
                "{head}\n[... {cut} characters of this older output were removed to save context. Run the tool again if you need them ...]\n{tail}"
            ))])
        }
        _ => None,
    }
}

/// Shortens large tool output and drops memory briefings in all but the last
/// `TRIM_KEEP_RECENT` messages, when that frees at least `min_chars` characters. Returns
/// the characters freed, 0 when nothing changed. Reasoning from the first changed message
/// on is dropped, for the reason `prune_screenshots` gives, except in the last
/// `TRIM_KEEP_REASONING` messages. A provider that refuses what is kept gets the request
/// again without it (see `thinking_mismatch` in makingrest-models).
fn trim_output(messages: &mut [Message], min_chars: usize) -> usize {
    let end = messages.len().saturating_sub(TRIM_KEEP_RECENT);
    // The system message and the goal stay as they are.
    let start = 2.min(end);
    let plan: Vec<(usize, Vec<ContentPart>)> = (start..end)
        .filter_map(|i| trimmed(&messages[i]).map(|content| (i, content)))
        .collect();
    let freed: usize = plan
        .iter()
        .map(|(i, content)| {
            let before = messages[*i].text().chars().count();
            let after: usize = content
                .iter()
                .map(|part| match part {
                    ContentPart::Text(t) => t.chars().count(),
                    ContentPart::ImageUrl(_) => 0,
                })
                .sum();
            before.saturating_sub(after)
        })
        .sum();
    if plan.is_empty() || freed < min_chars.max(1) {
        return 0;
    }
    let first = plan[0].0;
    for (i, content) in plan {
        messages[i].content = content;
    }
    // Only messages older than `TRIM_KEEP_RECENT` change, so `first` is below this.
    let keep_from = messages.len() - TRIM_KEEP_REASONING;
    for message in &mut messages[first..keep_from] {
        message.reasoning = None;
    }
    freed
}

/// Whether a record only restates a failure this run, its planner, or one of its executors
/// already saw and has not yet tried to fix, such as a check not passing before the work.
/// The model has that failure in front of it, so a briefing that shows it again only
/// costs tokens. Once a fix has been tried, the record says something new and may be shown.
fn restates_own_failure(body: &RecordBody, run_id: &str) -> bool {
    let related = |other: &str| {
        other == run_id
            || other.starts_with(&format!("{run_id}-x"))
            || run_id.starts_with(&format!("{other}-x"))
    };
    body.kind == RecordKind::Failure
        && body.outcome == FixOutcome::Untried
        && body
            .evidence
            .iter()
            .any(|e| matches!(e, Evidence::Run(r) if related(r)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eventlog::InMemoryEventLog;
    use makingrest_models::{FakeModel, FakeStep};
    use std::cell::Cell;
    use std::path::PathBuf;

    thread_local! {
        /// How often this test's thread built the stable prompt text.
        pub(super) static STABLE_BUILDS: Cell<usize> = const { Cell::new(0) };
        /// How often it read a game and rendered its brief.
        pub(super) static BRIEF_RENDERS: Cell<usize> = const { Cell::new(0) };
    }

    /// What `f` returns, and how much it added to `counter`.
    fn counted<T>(
        counter: &'static std::thread::LocalKey<Cell<usize>>,
        f: impl FnOnce() -> T,
    ) -> (T, usize) {
        let before = counter.get();
        let out = f();
        (out, counter.get() - before)
    }

    /// The choices of a run that is only constructed, never started.
    struct Setup {
        workdir: PathBuf,
        goal: String,
        settings: SupervisorSettings,
        planner: bool,
        /// The planner's executor, or the executor's own model, keeps its refusals.
        guarded: bool,
        launcher: bool,
        asks_planner: bool,
        desktop: Option<DesktopSession>,
        /// The state it starts from, as a resume or an executor's seed gives it.
        state: RunState,
    }

    impl Setup {
        fn new(workdir: &Path) -> Self {
            Self {
                workdir: workdir.to_path_buf(),
                goal: "say hello".into(),
                settings: settings(),
                planner: false,
                guarded: false,
                launcher: false,
                asks_planner: false,
                desktop: None,
                state: RunState::default(),
            }
        }

        /// Constructs the run on `h`'s stores and hands it to `f`.
        fn with<T>(mut self, h: &mut Harness, f: impl FnOnce(&mut Supervisor) -> T) -> T {
            let ctx = ToolContext::new(self.workdir);
            let launcher = FakeLauncher {
                writes: Vec::new(),
                logs: PathBuf::new(),
                launched: Default::default(),
            };
            let (mut model, mut executor, mut planner) =
                (script(json!([])), script(json!([])), script(json!([])));
            if self.guarded {
                // A guarded planner is no reason for the guidance, only its executor is.
                (model, executor) = if self.planner {
                    (model, executor.guarded())
                } else {
                    (model.guarded(), executor)
                };
            }
            let services = Services {
                model: &mut model,
                tools: &h.tools,
                ctx: &ctx,
                log: &mut h.log,
                tasks: &mut h.tasks,
                memory: &mut h.memory,
                desktop: self.desktop.as_mut(),
                judge: None,
                reflector: None,
                stop: None,
                executor: if self.planner {
                    Some(&mut executor)
                } else {
                    None
                },
                planner: if self.asks_planner {
                    Some(&mut planner)
                } else {
                    None
                },
                launcher: if self.launcher { Some(&launcher) } else { None },
            };
            f(&mut Supervisor::new(
                services,
                "run-1",
                GoalContract::new(self.goal, 5, 60),
                self.settings,
                self.state,
            ))
        }

        /// The system prompt, and how often its stable part was built for it.
        fn prompt(self, h: &mut Harness) -> (String, usize) {
            counted(&STABLE_BUILDS, || self.with(h, |sup| sup.system.text()))
        }
    }

    fn desktop_of(dir: &Path, change: impl FnOnce(&mut DesktopSettings)) -> DesktopSession {
        let mut settings = desktop_settings();
        change(&mut settings);
        DesktopSession::new(
            Box::new(makingrest_control::FakeDesktop::new(Vec::new())),
            settings,
            StopSignal::new(),
            dir.join("screens"),
            dir,
            true,
        )
    }

    /// A stored game with one confirmed fact. Returns its id and target hash.
    fn game_with_a_fact(h: &mut Harness) -> (String, String) {
        let hash = "ab".repeat(32);
        let id = h
            .memory
            .re_upsert_target_linked(
                &ReTarget {
                    hash: hash.clone(),
                    path: "C:\\Games\\Demo\\demo.exe".into(),
                    kind: "pe".into(),
                    arch: Some("x86_64".into()),
                    size: 10,
                },
                None,
            )
            .unwrap()
            .game_id
            .unwrap();
        note_offset(h, &hash, "Player.hp", "+0x10 f32");
        (id, hash)
    }

    fn note_offset(h: &mut Harness, hash: &str, key: &str, value: &str) {
        h.memory
            .re_note_fact(&makingrest_memory::NewFact {
                target_hash: hash,
                kind: makingrest_memory::ReFactKind::Offset,
                key,
                value,
                status: makingrest_memory::ReStatus::Confirmed,
                evidence_id: Some("ev_1"),
                run_id: None,
            })
            .unwrap();
    }

    #[test]
    fn constructing_the_same_run_again_reuses_its_stable_prompt_and_profile() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        for planner in [true, false] {
            let setup = |workbench_dir: &str, goal: &str| {
                let mut setup = Setup::new(&dir);
                setup.planner = planner;
                setup.launcher = planner;
                setup.asks_planner = !planner;
                setup.desktop = Some(desktop_of(&dir, |_| {}));
                setup.goal = goal.into();
                setup.settings.workbench = Some(makingrest_wbcore::WorkbenchSettings {
                    workbench_dir: Some(workbench_dir.into()),
                    ..Default::default()
                });
                setup
            };
            let read = |sup: &mut Supervisor| (sup.system.text(), sup.state.tool_profile.clone());
            let (first, built) =
                counted(&STABLE_BUILDS, || setup("run-a", "one").with(&mut h, read));
            assert_eq!(built, 1);
            assert!(first.1.is_some(), "a fresh run starts with a profile");
            // Another run has its own workbench folder and its own task, and neither is in
            // the stable text.
            let (again, built) =
                counted(&STABLE_BUILDS, || setup("run-b", "two").with(&mut h, read));
            assert_eq!(built, 0, "nothing was built or resolved again");
            assert_eq!(again, first);
        }
    }

    #[test]
    fn every_choice_a_run_is_constructed_with_changes_its_prompt() {
        use makingrest_wbcore::{Mode, WorkbenchSettings};
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let other = tempfile::tempdir().unwrap();
        let (game_id, _) = game_with_a_fact(&mut h);
        // A game's stored engine reaches the prompt through the profile.
        let mut game_profile = |engine: &str| {
            h.memory
                .game_update(
                    &game_id,
                    &makingrest_memory::GamePatch {
                        engine: Some(engine.into()),
                        ..Default::default()
                    },
                )
                .unwrap();
            makingrest_wbcore::resolve(&profile_inputs(
                &h.memory,
                Mode::External,
                Some(&game_id),
                false,
                false,
                false,
            ))
        };
        let (unity, dotnet) = (game_profile("unity_il2cpp"), game_profile("dotnet"));
        let workbench = |change: &dyn Fn(&mut WorkbenchSettings)| {
            let mut settings = WorkbenchSettings::default();
            change(&mut settings);
            Some(settings)
        };
        let plan = format!("say hello\n\n{}\n1. Say it", delegate::PLAN_MARKER);

        type Change<'a> = Box<dyn Fn(&mut Setup) + 'a>;
        let screen = |change: fn(&mut DesktopSettings), images: bool| -> Change {
            let dir = &dir;
            Box::new(move |s| {
                let mut desktop = desktop_of(dir, change);
                desktop.set_images(images);
                s.desktop = Some(desktop);
            })
        };
        let changes: Vec<(&str, Change)> = vec![
            ("nothing", Box::new(|_| {})),
            ("workdir", Box::new(|s| s.workdir = other.path().into())),
            (
                "game folder",
                Box::new(|s| s.settings.game_dir = Some("C:\\Games\\Demo".into())),
            ),
            (
                "another game folder",
                Box::new(|s| s.settings.game_dir = Some("C:\\Games\\Other".into())),
            ),
            (
                "workbench",
                Box::new(|s| s.settings.workbench = workbench(&|_| {})),
            ),
            (
                "workbench mode",
                Box::new(|s| s.settings.workbench = workbench(&|w| w.mode = Mode::Dma)),
            ),
            (
                "menu template",
                Box::new(|s| {
                    s.settings.workbench = workbench(&|w| w.menu_template = Some("classic".into()))
                }),
            ),
            (
                "overlay",
                Box::new(|s| {
                    s.settings.workbench = workbench(&|w| w.overlay_process = Some("o.exe".into()))
                }),
            ),
            (
                "a Unity game",
                Box::new(|s| {
                    s.settings.workbench = workbench(&|w| w.profile = Some(unity.clone()))
                }),
            ),
            (
                "the game's engine corrected",
                Box::new(|s| {
                    s.settings.workbench = workbench(&|w| w.profile = Some(dotnet.clone()))
                }),
            ),
            ("screen", screen(|_| {}, true)),
            ("screen, a model without images", screen(|_| {}, false)),
            (
                "screen without control",
                screen(|d| d.scope.allow_control = false, true),
            ),
            (
                "screen without control or images",
                screen(|d| d.scope.allow_control = false, false),
            ),
            (
                "another window",
                screen(
                    |d| {
                        d.scope.approvals = vec![makingrest_control::Approval::Title("mail".into())]
                    },
                    true,
                ),
            ),
            (
                "every monitor",
                screen(
                    |d| d.scope.monitor = makingrest_control::MonitorChoice::All,
                    true,
                ),
            ),
            ("planner", Box::new(|s| s.planner = true)),
            (
                "planner, side by side",
                Box::new(|s| {
                    s.planner = true;
                    s.launcher = true;
                }),
            ),
            (
                "planner, screen",
                Box::new(|s| {
                    s.planner = true;
                    s.desktop = Some(desktop_of(&dir, |_| {}));
                }),
            ),
            (
                "planner, screen without control",
                Box::new(|s| {
                    s.planner = true;
                    s.desktop = Some(desktop_of(&dir, |d| d.scope.allow_control = false));
                }),
            ),
            ("an executor's planner", Box::new(|s| s.asks_planner = true)),
            (
                "an executor's plan",
                Box::new(|s| {
                    s.goal = plan.clone();
                    s.settings.executor_of = Some(ExecutorOf {
                        run: "planner".into(),
                        number: 1,
                        planner: None,
                    });
                }),
            ),
        ];

        let mut seen: Vec<(&str, String)> = Vec::new();
        for (name, change) in &changes {
            let setup = || {
                let mut setup = Setup::new(&dir);
                change(&mut setup);
                setup
            };
            let (prompt, built) = setup().prompt(&mut h);
            assert_eq!(built, 1, "{name} is built, not taken from another run");
            if let Some((same, _)) = seen.iter().find(|(_, text)| *text == prompt) {
                panic!("{name} has the prompt of {same}");
            }
            let (again, built) = setup().prompt(&mut h);
            assert_eq!(built, 0, "{name} is kept");
            assert_eq!(again, prompt, "{name}");
            seen.push((name, prompt));
        }
    }

    #[test]
    fn a_guarded_executor_adds_its_guidance_to_the_planners_prompt_and_nothing_else() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let mut prompt = |planner: bool, asks_planner: bool, guarded: bool| {
            let mut setup = Setup::new(&dir);
            setup.planner = planner;
            setup.launcher = planner;
            setup.asks_planner = asks_planner;
            setup.guarded = guarded;
            setup.prompt(&mut h).0
        };
        let unguarded = prompt(true, false, false);
        assert_eq!(
            prompt(true, false, true),
            format!("{unguarded}\n\n{}", delegate::guarded_executor_prompt())
        );
        assert!(!unguarded.contains("may decline work"));
        // The executor's own prompt, and that of a run without one, are the same bytes.
        for asks_planner in [true, false] {
            let plain = prompt(false, asks_planner, false);
            assert_eq!(prompt(false, asks_planner, true), plain);
            assert!(!plain.contains("may decline work"));
        }
    }

    #[test]
    fn a_visual_goal_stages_the_planner_or_a_model_alone_but_no_executor() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let visual = "Draw entity boxes and a skeleton display over every enemy";
        let mut prompt = |goal: &str, planner: bool, asks_planner: bool, guarded: bool| {
            let mut setup = Setup::new(&dir);
            setup.goal = goal.into();
            setup.planner = planner;
            setup.launcher = planner;
            setup.asks_planner = asks_planner;
            setup.guarded = guarded;
            setup.prompt(&mut h).0
        };
        let stages = delegate::visual_stages_prompt(delegate::StagesFor::Planner, false);
        // A planner's prompt gains exactly the stages, before the guarded section.
        let plain = prompt("say hello", true, false, false);
        assert!(!plain.contains(delegate::VISUAL_STAGES_HEADING));
        assert_eq!(
            prompt(visual, true, false, false),
            format!("{plain}\n\n{stages}")
        );
        assert_eq!(
            prompt(visual, true, false, true),
            format!(
                "{plain}\n\n{stages}\n\n{}",
                delegate::guarded_executor_prompt()
            )
        );
        // A goal that draws nothing leaves the planner's prompt as it was.
        assert_eq!(
            prompt("Add a config loader to src/config.rs", true, false, false),
            plain
        );
        assert_eq!(
            prompt("say hello", true, false, true),
            format!("{plain}\n\n{}", delegate::guarded_executor_prompt())
        );
        // An executor is told nothing of it. A model that works alone does the stages itself.
        let alone = delegate::visual_stages_prompt(delegate::StagesFor::Alone, false);
        for guarded in [true, false] {
            let executor = prompt(visual, false, true, guarded);
            assert_eq!(executor, prompt("say hello", false, true, guarded));
            assert!(!executor.contains(delegate::VISUAL_STAGES_HEADING));
            assert!(!executor.contains("RENDER_HOST_FAILED"));
            assert_eq!(
                prompt(visual, false, false, guarded),
                format!("{}\n\n{alone}", prompt("say hello", false, false, guarded))
            );
        }
    }

    #[test]
    fn changing_the_executor_keeps_a_visual_goals_stages() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let mut setup = Setup::new(&dir);
        setup.planner = true;
        setup.goal = "Show off-screen indicators for enemies".into();
        setup.with(&mut h, |sup| {
            let plain = sup.system.text();
            assert!(plain.ends_with(&delegate::visual_stages_prompt(
                delegate::StagesFor::Planner,
                false
            )));
            sup.brief_for_executor(true);
            assert_eq!(sup.system.text(), format!("{plain}{}", guarded_section()));
            sup.brief_for_executor(false);
            assert_eq!(sup.system.text(), plain);
        });
    }

    #[test]
    fn chams_aim_and_visibility_goals_stage_the_planner_in_every_mode() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let goals = [
            "Add chams for enemy players",
            "Implement an aimbot with an aim lock key",
            "Improve aim targeting so it picks the closest enemy",
            "Add a visibility check to the ESP",
            "Fix the vis-check for the head bone",
            "Hide players that are occluded",
            "Stop it locking through walls",
        ];
        let stages = delegate::visual_stages_prompt(delegate::StagesFor::Planner, true);
        let alone = delegate::visual_stages_prompt(delegate::StagesFor::Alone, true);
        let guarded = delegate::guarded_executor_prompt();
        // No screen, a screen with control, and a screen without.
        let screens: [Option<fn(&mut DesktopSettings)>; 3] =
            [None, Some(|_| {}), Some(|d| d.scope.allow_control = false)];
        for screen in screens {
            for (planner, side_by_side, asks_planner) in [
                (true, false, false),
                (true, true, false),
                (false, false, false),
                (false, false, true),
            ] {
                for is_guarded in [false, true] {
                    let mut prompt = |goal: &str| {
                        let mut setup = Setup::new(&dir);
                        setup.goal = goal.into();
                        setup.planner = planner;
                        setup.launcher = side_by_side;
                        setup.asks_planner = asks_planner;
                        setup.guarded = is_guarded;
                        setup.desktop = screen.map(|change| desktop_of(&dir, change));
                        setup.prompt(&mut h).0
                    };
                    let plain = prompt("say hello");
                    assert!(!plain.contains("VISIBILITY_VALIDATION"));
                    for goal in goals {
                        let text = prompt(goal);
                        if asks_planner {
                            // An executor is told nothing of it.
                            assert_eq!(text, plain, "{goal}");
                        } else if !planner {
                            assert_eq!(text, format!("{plain}\n\n{alone}"), "{goal}");
                        } else if is_guarded {
                            let unguarded = plain
                                .strip_suffix(&format!("\n\n{guarded}"))
                                .unwrap_or_else(|| panic!("{plain}"));
                            assert_eq!(
                                text,
                                format!("{unguarded}\n\n{stages}\n\n{guarded}"),
                                "{goal}"
                            );
                        } else {
                            assert_eq!(text, format!("{plain}\n\n{stages}"), "{goal}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn an_esp_goal_stages_the_planner_without_visibility() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let mut prompt = |goal: &str, planner: bool, guarded: bool| {
            let mut setup = Setup::new(&dir);
            setup.goal = goal.into();
            setup.planner = planner;
            setup.launcher = planner;
            setup.asks_planner = !planner;
            setup.guarded = guarded;
            setup.prompt(&mut h).0
        };
        let bare_esp = "This is a previous cheat for my game that needs to be fixed, im having esp issues not attaching to players";
        let plain = prompt("say hello", true, false);
        let stages = delegate::visual_stages_prompt(delegate::StagesFor::Planner, false);
        let text = prompt(bare_esp, true, false);
        assert_eq!(text, format!("{plain}\n\n{stages}"));
        for part in [
            "DATA_SOURCE_UNAVAILABLE",
            "ATTACH_FAILED",
            "FRAME_STALLED",
            "record_screen",
        ] {
            assert!(text.contains(part), "{part}");
        }
        assert!(!text.contains("VISIBILITY_VALIDATION"));
        // The guarded section still comes last.
        assert_eq!(
            prompt(bare_esp, true, true),
            format!(
                "{plain}\n\n{stages}\n\n{}",
                delegate::guarded_executor_prompt()
            )
        );
        // The same ESP with chams or aim in the goal has visibility validated.
        for goal in ["Fix the ESP boxes and chams", "fix the esp and aim"] {
            assert_eq!(
                prompt(goal, true, false),
                format!(
                    "{plain}\n\n{}",
                    delegate::visual_stages_prompt(delegate::StagesFor::Planner, true)
                ),
                "{goal}"
            );
        }
        // Near misses leave the planner's prompt as it was, and no executor is told of it.
        for goal in [
            "Flash the ESP32 board",
            "Track the esp register across calls",
            "Speed up the build, esp. on Windows",
        ] {
            assert_eq!(prompt(goal, true, false), plain, "{goal}");
        }
        for guarded in [false, true] {
            assert_eq!(
                prompt(bare_esp, false, guarded),
                prompt("say hello", false, guarded)
            );
        }
    }

    #[test]
    fn a_bare_esp_goal_without_a_planner_stages_the_model_itself() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let mut prompt = |goal: &str| {
            let mut setup = Setup::new(&dir);
            setup.goal = goal.into();
            setup.prompt(&mut h).0
        };
        let plain = prompt("say hello");
        assert!(!plain.contains(delegate::VISUAL_STAGES_HEADING));
        let stages = delegate::visual_stages_prompt(delegate::StagesFor::Alone, false);
        assert_eq!(
            prompt("fix my esp not attaching to players"),
            format!("{plain}\n\n{stages}")
        );
        assert_eq!(prompt("Flash the ESP32 board"), plain);
    }

    #[test]
    fn a_visual_goal_or_follow_up_never_stages_an_executor() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        // In a process of its own an executor may have no planner to ask, only its mark.
        for asks_planner in [true, false] {
            for goal in ["say hello", "fix the esp and chams"] {
                let mut setup = Setup::new(&dir);
                setup.goal = goal.into();
                setup.asks_planner = asks_planner;
                setup.settings.executor_of = Some(ExecutorOf {
                    run: "planner".into(),
                    number: 1,
                    planner: None,
                });
                setup.with(&mut h, |sup| {
                    let before = sup.system.text();
                    assert!(!before.contains(delegate::VISUAL_STAGES_HEADING));
                    sup.state.person_messages.push("fix the esp too".into());
                    sup.stage_follow_up();
                    assert_eq!(sup.system.text(), before);
                    assert!(sup.pending_notes.is_empty());
                    assert_eq!(sup.state.visual_follow_up, None);
                });
            }
        }
    }

    #[test]
    fn follow_ups_add_stages_once_and_fit_a_change_of_executor() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let mut setup = Setup::new(&dir);
        setup.planner = true;
        setup.guarded = true;
        setup.with(&mut h, |sup| {
            let guarded = guarded_section();
            let plain = sup
                .system
                .text()
                .strip_suffix(&guarded)
                .unwrap()
                .to_string();
            let stages = |v| delegate::visual_stages_prompt(delegate::StagesFor::Planner, v);
            let say = |sup: &mut Supervisor, text: &str| {
                sup.state.person_messages.push(text.into());
                sup.stage_follow_up();
            };
            say(sup, "use tabs, not spaces");
            assert_eq!(sup.system.text(), format!("{plain}{guarded}"));
            assert!(sup.pending_notes.is_empty());

            say(sup, "now fix the esp");
            assert_eq!(
                sup.system.text(),
                format!("{plain}\n\n{}{guarded}", stages(false))
            );
            // Read with the ESP before it, this asks for visibility. Alone it would not.
            let more = "draw it only when visible";
            assert_eq!(delegate::visual_stages_of(more), None);
            say(sup, more);
            let full = format!("{plain}\n\n{}", stages(true));
            assert_eq!(sup.system.text(), format!("{full}{guarded}"));
            assert_eq!(sup.pending_notes.len(), 2);
            assert!(sup.pending_notes[1].contains("takes the place of the stages"));

            // Nothing later takes them away, not even once those messages are gone.
            sup.state.person_messages.clear();
            say(sup, "update the README");
            assert_eq!(sup.system.text(), format!("{full}{guarded}"));
            assert_eq!(sup.pending_notes.len(), 2);
            sup.brief_for_executor(false);
            assert_eq!(sup.system.text(), full);
            sup.brief_for_executor(true);
            assert_eq!(sup.system.text(), format!("{full}{guarded}"));
        });
    }

    /// The system prompt a request was sent with.
    fn system_text(model: &FakeModel, request: usize) -> String {
        model.requests()[request].messages[0].text()
    }

    #[test]
    fn an_esp_follow_up_stages_the_run_from_then_on_and_after_a_resume() {
        let mut h = Harness::new();
        let mut model = script(json!([
            person_says("0001", "also fix my esp, the boxes are off"),
            call("write_file", json!({"path": "a.txt", "content": "x"})),
        ]));
        let s = in_run_dir(&h);
        h.start(&mut model, GoalContract::new("tidy", 2, 600), s.clone());
        let stages = delegate::visual_stages_prompt(delegate::StagesFor::Alone, false);
        let plain = system_text(&model, 0);
        assert!(!plain.contains(delegate::VISUAL_STAGES_HEADING));
        assert!(!user_texts(&model, 0).iter().any(|t| t.contains(&stages)));
        // The note brings them. The prompt the conversation started with is left alone.
        assert_eq!(system_text(&model, 1), plain);
        let told = user_texts(&model, 1);
        assert_eq!(told.iter().filter(|t| t.contains(&stages)).count(), 1);

        // A resume starts from the saved state, with the stages in its system prompt.
        let mut model = script(json!([call("finish", json!({"summary": "done"}))]));
        let events = h.log.events().to_vec();
        let services = Services {
            model: &mut model,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        resume_run(services, "run-1", &events, s, Some(5), None).unwrap();
        assert_eq!(system_text(&model, 0), format!("{plain}\n\n{stages}"));
    }

    #[test]
    fn a_follow_up_about_something_else_keeps_a_visual_goals_stages() {
        let mut h = Harness::new();
        let mut model = script(json!([
            person_says("0001", "update the README as well"),
            call("finish", json!({"summary": "done"})),
        ]));
        let s = in_run_dir(&h);
        h.start(&mut model, GoalContract::new("fix my esp", 10, 600), s);
        let stages = delegate::visual_stages_prompt(delegate::StagesFor::Alone, false);
        assert!(system_text(&model, 0).contains(&stages));
        assert_eq!(system_text(&model, 1), system_text(&model, 0));
        // It has them already, so it is not told them again.
        assert!(!user_texts(&model, 1).iter().any(|t| t.contains(&stages)));
        let state = h.tasks.run("run-1").unwrap().unwrap().state;
        assert!(state["visual_follow_up"].is_null());
    }

    #[test]
    fn a_guarded_planner_with_an_unguarded_executor_gets_no_guidance() {
        let mut h = Harness::new();
        let ctx = ToolContext::new(h.dir.path().to_path_buf());
        let mut model = script(json!([])).guarded();
        let mut executor = script(json!([]));
        let services = Services {
            model: &mut model,
            tools: &h.tools,
            ctx: &ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        let sup = Supervisor::new(
            services,
            "run-1",
            GoalContract::new("g", 5, 60),
            settings(),
            RunState::default(),
        );
        assert!(!sup.system.text().contains("may decline work"));
    }

    #[test]
    fn changing_the_executor_adds_the_guidance_or_takes_it_off() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let mut setup = Setup::new(&dir);
        setup.planner = true;
        setup.with(&mut h, |sup| {
            let plain = sup.system.text();
            sup.brief_for_executor(false);
            assert_eq!(sup.system.text(), plain);
            assert!(sup.pending_notes.is_empty());
            sup.brief_for_executor(true);
            assert!(sup.system.text().contains("may decline work"));
            sup.brief_for_executor(true);
            assert_eq!(sup.pending_notes.len(), 1, "told once");
            sup.brief_for_executor(false);
            assert_eq!(sup.system.text(), plain);
            assert_eq!(sup.pending_notes.len(), 2);
            assert!(sup.pending_notes[1].contains("no longer applies"));
        });
    }

    #[test]
    fn side_by_side_analysis_is_an_input_of_a_planners_prompt() {
        let text = |parallel| {
            stable_prompt(&StableInputs {
                workdir: "w".into(),
                planner: true,
                game_dir: None,
                workbench: None,
                profile_control: false,
                screen: ScreenInput::Planner {
                    control: None,
                    side_by_side: true,
                    paired: false,
                },
                parallel,
                asks_planner: false,
                marks_plan: false,
            })
            .text
        };
        assert_ne!(text(true), text(false));
    }

    #[test]
    fn a_planner_on_a_paired_desktop_is_told_to_start_a_program_that_is_not_running() {
        let text = |screen| {
            stable_prompt(&StableInputs {
                workdir: "w".into(),
                planner: true,
                game_dir: None,
                workbench: None,
                profile_control: false,
                screen,
                parallel: false,
                asks_planner: false,
                marks_plan: false,
            })
            .text
        };
        let planner = |control, paired| ScreenInput::Planner {
            control,
            side_by_side: false,
            paired,
        };
        let with_control = text(planner(Some(true), true));
        assert!(
            with_control.contains("paired desktop on another machine")
                && with_control.contains("not a blocker")
                && with_control.contains("open_app")
                && with_control.contains("click, type_text, and press_key"),
            "{with_control}"
        );
        let look_only = text(planner(Some(false), true));
        assert!(look_only.contains("not a blocker") && look_only.contains("cannot click or type"));
        // A screen on this machine, and no screen at all, say nothing about one.
        assert!(!text(planner(Some(true), false)).contains("paired desktop"));
        assert!(!text(planner(None, true)).contains("paired desktop"));
        assert!(!text(ScreenInput::None).contains("paired desktop"));
    }

    #[test]
    fn whether_the_run_may_control_the_screen_reaches_the_profile_it_starts_with() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let mut profile = |allow_control: bool| {
            let mut setup = Setup::new(&dir);
            setup.settings.workbench = Some(Default::default());
            let mut desktop = desktop_settings();
            desktop.scope.allow_control = allow_control;
            setup.settings.desktop = Some(desktop);
            let expected = initial_profile(setup.settings.workbench.as_ref(), allow_control);
            let got = counted(&STABLE_BUILDS, || {
                setup.with(&mut h, |sup| sup.state.tool_profile.clone())
            });
            assert_eq!(got.0, expected);
            got.1
        };
        // The session is not given, so the prompts are the same and only the setting differs.
        assert_eq!((profile(true), profile(false)), (1, 1));
        assert_eq!((profile(true), profile(false)), (0, 0));
    }

    #[test]
    fn a_changed_game_fact_is_in_the_next_runs_brief() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let (game_id, hash) = game_with_a_fact(&mut h);
        let brief = |h: &mut Harness| {
            let mut setup = Setup::new(&dir);
            setup.settings.game_id = Some(game_id.clone());
            counted(&BRIEF_RENDERS, || {
                setup.with(h, |sup| {
                    assert_eq!(sup.state.target_hash.as_deref(), Some(hash.as_str()));
                    sup.maybe_inject_game_brief(GAME_BRIEF_TOKENS)
                        .unwrap()
                        .unwrap();
                    // The one shown for this game and target is not rendered again.
                    assert!(
                        sup.maybe_inject_game_brief(GAME_BRIEF_TOKENS)
                            .unwrap()
                            .is_none()
                    );
                    (sup.system.text(), sup.pending_notes.join("\n"))
                })
            })
        };
        let ((system, before), renders) = brief(&mut h);
        assert_eq!(renders, 1);
        assert!(before.contains("+0x10 f32"), "{before}");
        assert!(
            !system.contains("+0x10 f32"),
            "the brief is not kept with it"
        );

        note_offset(&mut h, &hash, "Player.hp", "+0x24 f32");
        let ((_, after), _) = brief(&mut h);
        assert!(after.contains("+0x24 f32"), "{after}");
        assert_ne!(after, before);
    }

    #[test]
    fn a_game_brief_that_fits_a_smaller_room_is_rendered_once() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let (game_id, hash) = game_with_a_fact(&mut h);
        for i in 0..6 {
            note_offset(&mut h, &hash, &format!("Player.field{i}"), "+0x40 f32");
        }
        let shown = |h: &mut Harness, room: usize| {
            let mut setup = Setup::new(&dir);
            setup.settings.game_id = Some(game_id.clone());
            counted(&BRIEF_RENDERS, || {
                setup.with(h, |sup| {
                    let brief = sup.maybe_inject_game_brief(room).unwrap().unwrap();
                    (brief, sup.state.game_brief.clone().unwrap())
                })
            })
        };
        let ((full, _), _) = shown(&mut h, GAME_BRIEF_TOKENS);
        assert!(full.tokens < GAME_BRIEF_TOKENS);

        let ((fits, kept), renders) = shown(&mut h, full.tokens);
        assert_eq!(renders, 1);
        assert_eq!((&fits.text, &kept), (&full.text, &full.text));

        let ((cut, kept), renders) = shown(&mut h, full.tokens / 2);
        assert_eq!(renders, 2);
        assert!(cut.tokens <= full.tokens / 2);
        assert_ne!(cut.text, full.text);
        assert_eq!(
            kept, full.text,
            "the full brief is what later ones are compared with"
        );
    }

    #[test]
    fn without_its_planner_an_executor_gets_one_stretch_for_progress() {
        let mut h = Harness::new();
        let mut steps = Vec::new();
        for i in 0..40 {
            steps.push(call(
                "write_file",
                json!({"path": format!("f{i}.txt"), "content": format!("{i}")}),
            ));
        }
        let mut model = script(Value::Array(steps));
        let mut s = settings();
        s.executor_of = Some(ExecutorOf {
            run: "planner".into(),
            number: 1,
            planner: None,
        });
        let report = h.start(&mut model, GoalContract::new("write files", 20, 600), s);
        assert!(
            matches!(report.outcome, Outcome::StepBudgetExhausted),
            "{report:?}"
        );
        // 20 steps, then 10 more for the progress, once.
        assert_eq!(report.steps, 30);
        // The larger limit is saved, so a later resume starts from it.
        let stored = h.tasks.run("run-1").unwrap().unwrap().contract;
        assert_eq!(stored.max_steps, 30);
        let check_ins: Vec<Value> = h
            .events(EventKind::Memory)
            .into_iter()
            .filter(|m| m["action"] == "check_in")
            .cloned()
            .collect();
        assert_eq!(check_ins.len(), 2);
        assert_eq!(check_ins[0]["go_on"], true);
        assert_eq!(check_ins[0]["by_planner"], false);
        assert_eq!(check_ins[1]["go_on"], false);
        let said = h.user_texts_all();
        // An executor is not told to wrap up early; it is told the planner checks in.
        assert!(
            !said.iter().any(|t| t.contains("15 of 20 steps used")),
            "{said:?}"
        );
        assert!(
            said.iter()
                .any(|t| t.contains("3 steps left") && t.contains("checks in"))
        );
        assert!(
            said.iter()
                .any(|t| t.contains("10 more steps, since the last steps made progress"))
        );
    }

    #[test]
    fn at_its_budget_the_planner_checks_in_and_lets_the_executor_go_on() {
        let mut h = Harness::new();
        let contract = GoalContract::new("create done.txt", 30, 600);
        let mut planner = script(json!([
            // Fewer than the configured steps: raised to them.
            call("delegate", json!({"task": "Write two notes, then done.txt.", "checks": [file_exists_check()], "max_steps": 1})),
            {"text": "CONTINUE 3: the notes are written; now write done.txt and finish."},
            call("finish", json!({"summary": "done"})),
        ]));
        let mut executor = script(json!([
            call("write_file", json!({"path": "n1.txt", "content": "1"})),
            call("write_file", json!({"path": "n2.txt", "content": "2"})),
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            call("finish", json!({"summary": "wrote done.txt"})),
        ]));
        let mut s = settings();
        s.executor_max_steps = Some(2);
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        start_run(services, "run-1", contract, &[], s).unwrap();
        let handoff = h
            .events(EventKind::ToolResult)
            .into_iter()
            .find(|r| r["name"] == "delegate")
            .unwrap()
            .clone();
        assert_eq!(handoff["ok"], true, "{handoff:?}");
        assert_eq!(handoff["executor_steps"], 4);
        let check_in = executor_events(&h, EventKind::Memory)
            .into_iter()
            .find(|m| m["action"] == "check_in")
            .unwrap();
        assert_eq!(check_in["go_on"], true);
        assert_eq!(check_in["by_planner"], true);
        // The planner named 3 more steps at its check-in, raised to the fewest it may give.
        assert_eq!(check_in["steps"], 10);
        let stored = h.tasks.run("run-1-x1").unwrap().unwrap().contract;
        assert_eq!(stored.max_steps, 12);
        let told = user_texts(&executor, 2).join("\n");
        assert!(
            told.contains("your planner checked in and gives you 10 more steps. It says: the notes are written; now write done.txt and finish."),
            "{told}"
        );
        // The planner was asked with the executor's work in front of it.
        let advice = executor_events(&h, EventKind::Advice);
        assert!(
            advice[0]["why"]
                .as_str()
                .unwrap()
                .contains("used the 2 steps you gave it")
        );
    }

    #[test]
    fn the_cap_on_steps_per_check_does_not_end_an_executor_before_its_budget() {
        let mut h = Harness::new();
        let contract = GoalContract::new("create done.txt", 40, 600);
        let mut planner = script(json!([
            call(
                "delegate",
                json!({"task": "Write six notes, then done.txt.", "checks": [file_exists_check()]})
            ),
            call("finish", json!({"summary": "done"})),
        ]));
        let mut steps: Vec<Value> = (0..6)
            .map(|i| {
                call(
                    "write_file",
                    json!({"path": format!("n{i}.txt"), "content": "x"}),
                )
            })
            .collect();
        steps.push(call(
            "write_file",
            json!({"path": "done.txt", "content": "yes"}),
        ));
        steps.push(call("finish", json!({"summary": "wrote done.txt"})));
        let mut executor = script(Value::Array(steps));
        let mut s = settings();
        // Stuck early caps a check at a few steps; the executor's budget is far more.
        s.stuck.criterion_step_cap = 3;
        s.executor_max_steps = Some(20);
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        start_run(services, "run-1", contract, &[], s).unwrap();
        assert!(executor_events(&h, EventKind::Stuck).is_empty());
        assert!(
            executor_events(&h, EventKind::Memory)
                .iter()
                .all(|m| m["action"] != "stuck_check_in")
        );
        let handoff = h
            .events(EventKind::ToolResult)
            .into_iter()
            .find(|r| r["name"] == "delegate")
            .unwrap()
            .clone();
        assert_eq!(handoff["ok"], true, "{handoff:?}");
        assert!(h.ctx.workdir.join("done.txt").exists());
    }

    #[test]
    fn a_run_without_an_executor_gets_no_extension() {
        let mut h = Harness::new();
        let steps: Vec<Value> = (0..20)
            .map(|i| {
                call(
                    "write_file",
                    json!({"path": format!("f{i}.txt"), "content": "x"}),
                )
            })
            .collect();
        let mut model = script(Value::Array(steps));
        let report = h.start(
            &mut model,
            GoalContract::new("write files", 10, 600),
            settings(),
        );
        assert!(matches!(report.outcome, Outcome::StepBudgetExhausted));
        assert_eq!(report.steps, 10);
    }

    /// A provider that refuses pictures as UncensuredAI does: more than three, or any
    /// bigger than 512 pixels, or, when `none`, any picture at all.
    struct PictureShy {
        inner: FakeModel,
        none: bool,
        refused: u32,
    }

    impl ModelProvider for PictureShy {
        fn name(&self) -> &str {
            "shy:model"
        }
        fn capabilities(&self) -> makingrest_models::Capabilities {
            makingrest_models::Capabilities {
                images: true,
                ..Default::default()
            }
        }
        fn complete(
            &mut self,
            request: &ModelRequest,
        ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
            use base64::Engine;
            let urls: Vec<&String> = request
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .filter_map(|p| match p {
                    ContentPart::ImageUrl(u) => Some(u),
                    _ => None,
                })
                .collect();
            let too_big = urls.iter().any(|u| {
                let data = u.split_once(";base64,").unwrap().1;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .unwrap();
                let f = makingrest_perception::Frame::from_image_bytes(&bytes).unwrap();
                f.width > 512 || f.height > 512
            });
            if !urls.is_empty() && (self.none || urls.len() > 3 || too_big) {
                self.refused += 1;
                let body = if self.none {
                    "This model does not support image input".to_string()
                } else {
                    "Photos require GLM 5.3 Flash: up to 3 inline JPEG or PNG images, each at most 128 KB and 512 by 512 pixels.".to_string()
                };
                return Err(makingrest_models::ModelError::Http {
                    status: 400,
                    body,
                    retry_after: None,
                });
            }
            self.inner.complete(request)
        }
    }

    fn goal_pictures(count: usize) -> Vec<crate::agent::GoalImage> {
        use base64::Engine;
        let frame =
            makingrest_perception::Frame::new(900, 700, vec![120u8; 900 * 700 * 4]).unwrap();
        let png = frame.to_png().unwrap();
        let url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&png)
        );
        (0..count)
            .map(|i| crate::agent::GoalImage {
                label: format!("p{i}.png"),
                url: url.clone(),
                file: None,
            })
            .collect()
    }

    fn run_shy(h: &mut Harness, shy: &mut PictureShy) -> SupervisedReport {
        let mut s = settings();
        s.run_dir = Some(h.path("state/runs/run-1"));
        let services = Services {
            model: shy,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        start_run(
            services,
            "run-1",
            GoalContract::new("look", 5, 600),
            &goal_pictures(5),
            s,
        )
        .unwrap()
    }

    #[test]
    fn pictures_a_provider_limits_are_cut_down_and_the_limit_is_remembered() {
        let mut h = Harness::new();
        let mut shy = PictureShy {
            inner: script(json!([call("finish", json!({"summary": "seen"}))])),
            none: false,
            refused: 0,
        };
        let report = run_shy(&mut h, &mut shy);
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{report:?}"
        );
        assert_eq!(shy.refused, 1);
        let known = crate::quirks::load(&h.path("state"), "shy:model");
        assert_eq!(
            known.image_limit,
            Some(crate::quirks::ImageLimit {
                max_images: 3,
                max_side: 512,
                max_bytes: 128 * 1024
            })
        );
        assert!(!known.no_images);
    }

    #[test]
    fn a_model_that_takes_no_pictures_goes_on_without_them_and_the_next_run_knows() {
        let mut h = Harness::new();
        let mut shy = PictureShy {
            inner: script(json!([call("finish", json!({"summary": "read it"}))])),
            none: true,
            refused: 0,
        };
        let report = run_shy(&mut h, &mut shy);
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{report:?}"
        );
        assert_eq!(shy.refused, 1);
        assert!(crate::quirks::load(&h.path("state"), "shy:model").no_images);
        // The next run of the same model sends no pictures at all.
        let mut h2 = Harness::new();
        std::fs::create_dir_all(h2.path("state")).unwrap();
        std::fs::copy(
            h.path("state").join(crate::quirks::QUIRKS_FILE),
            h2.path("state").join(crate::quirks::QUIRKS_FILE),
        )
        .unwrap();
        let mut again = PictureShy {
            inner: script(json!([call("finish", json!({"summary": "read it"}))])),
            none: true,
            refused: 0,
        };
        let report = run_shy(&mut h2, &mut again);
        assert!(matches!(report.outcome, Outcome::NeedsReview { .. }));
        assert_eq!(again.refused, 0);
    }

    #[test]
    fn reads_asked_for_together_are_answered_in_order_and_none_runs_before_a_write() {
        let mut h = Harness::new();
        for (name, text) in [("a.txt", "alpha"), ("b.txt", "bravo"), ("c.txt", "old")] {
            std::fs::write(h.path(name), text).unwrap();
        }
        let contract = GoalContract::new("look", 30, 600);
        let read = |path: &str| json!({"name": "read_file", "arguments": {"path": path}});
        let mut model = script(json!([
            {"tool_calls": [read("a.txt"), read("b.txt"), read("missing.txt")]},
            {"tool_calls": [
                read("a.txt"),
                {"name": "write_file", "arguments": {"path": "c.txt", "content": "new"}},
                read("c.txt"),
            ]},
            call("finish", json!({"summary": "read"})),
        ]));
        h.start(&mut model, contract, settings());
        let results: Vec<String> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["name"] == "read_file")
            .map(|r| r["content"].as_str().unwrap_or("").to_string())
            .collect();
        assert_eq!(results.len(), 5, "{results:?}");
        assert!(results[0].contains("alpha"), "{results:?}");
        assert!(results[1].contains("bravo"), "{results:?}");
        assert!(
            !results[2].contains("alpha") && !results[2].contains("bravo"),
            "{results:?}"
        );
        // The read after the write sees what the write put there.
        assert!(results[4].contains("new"), "{results:?}");
    }

    #[test]
    fn a_planner_reads_and_runs_read_only_commands_but_writing_commands_go_to_the_executor() {
        let mut h = Harness::new();
        std::fs::write(h.path("notes.txt"), "hello").unwrap();
        let contract = GoalContract::new("look", 30, 600);
        let mut planner = script(json!([
            call("read_file", json!({"path": "notes.txt"})),
            call("shell", json!({"command": "git status"})),
            call("shell", json!({"command": "echo x > made.txt"})),
            // Tools it was never given are refused too, not run behind its back.
            call("write_file", json!({"path": "made.txt", "content": "x"})),
            call("apply_patch", json!({"patch": "x"})),
            call("finish", json!({"summary": "looked"})),
        ]));
        let mut executor = script(json!([]));
        h.start_planning(&mut planner, &mut executor, contract);
        let results: Vec<Value> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .cloned()
            .collect();
        assert!(results[0]["content"].as_str().unwrap().contains("hello"));
        assert!(results[1]["refused"].is_null(), "{:?}", results[1]);
        for refused in &results[2..5] {
            assert_eq!(refused["refused"], true, "{refused:?}");
            let said = refused["content"].as_str().unwrap();
            assert!(
                said.contains("You are the planner and never do hands-on work"),
                "{said}"
            );
            assert!(said.contains("Hand it to an executor: delegate"), "{said}");
            assert!(
                said.contains("only read (Get-Content, Select-String, git status"),
                "{said}"
            );
            assert!(!said.contains("rg,"), "{said}");
        }
        assert!(
            results[3]["content"]
                .as_str()
                .unwrap()
                .contains("`write_file` is not one of your tools")
        );
        assert!(!h.path("made.txt").exists());
        // After two refusals it is reminded in full what it is for.
        assert!(
            h.user_texts_all()
                .iter()
                .any(|t| t.contains("Stop trying to do the work yourself")),
        );
        // It is told its role, its tools, and that its shell only reads.
        let system = planner.requests()[0].messages[0].text();
        assert!(system.contains("You are MakingRest's planner"), "{system}");
        assert!(system.contains("## Your role") && system.contains("## Rules that do not bend"));
        assert!(system.contains("- delegate: hands one piece to one executor. Your main tool."));
        let shell = &planner.requests()[0]
            .tools
            .iter()
            .find(|t| t.name == "shell")
            .unwrap()
            .description;
        assert!(
            shell.starts_with("Run a command that only reads"),
            "{shell}"
        );
        assert!(
            shell.contains("Get-Content, Select-String,") && !shell.contains("rg,"),
            "{shell}"
        );
        let names = tool_names(&planner, 0);
        assert!(
            !names.contains(&"write_file".to_string()) && !names.contains(&"edit_file".to_string())
        );
    }

    #[test]
    fn a_planner_searches_lists_compares_and_manages_its_jobs() {
        let mut h = Harness::new();
        std::fs::write(h.path("notes.txt"), "one\nneedle\n").unwrap();
        // `diff_since` finds the step it is in from the log in the run folder.
        let run = tempfile::tempdir().unwrap();
        std::fs::write(
            run.path().join("events.jsonl"),
            "{\"seq\":0,\"at_ms\":0,\"kind\":\"model_message\",\"data\":{\"step\":1}}\n",
        )
        .unwrap();
        h.ctx.run_dir = Some(run.path().to_path_buf());
        let look = if cfg!(windows) {
            "Get-Content notes.txt"
        } else {
            "cat notes.txt"
        };
        let mut planner = script(json!([
            {"tool_calls": [
                {"name": "grep", "arguments": {"pattern": "needle"}},
                {"name": "list_dir", "arguments": {}},
                {"name": "diff_since", "arguments": {"step": 1}},
            ]},
            call("shell", json!({"command": look, "background": true})),
            call("job_output", json!({"job_id": "job-1", "wait_secs": 20})),
            call("job_kill", json!({"job_id": "job-1"})),
            // The background is no way around the rule that a planner only reads.
            call("shell", json!({"command": "echo x > made.txt", "background": true})),
            call("finish", json!({"summary": "looked"})),
        ]));
        let mut executor = script(json!([]));
        h.start_planning(
            &mut planner,
            &mut executor,
            GoalContract::new("look", 30, 600),
        );
        let results = h.events(EventKind::ToolResult);
        for (result, (name, said)) in results.iter().zip([
            ("grep", "notes.txt:2: needle"),
            ("list_dir", "notes.txt"),
            ("diff_since", "no files changed since step 1"),
            ("shell", "job-1"),
            ("job_output", "needle"),
            ("job_kill", "job-1"),
        ]) {
            assert_eq!(result["name"], name);
            assert_eq!(result["ok"], true, "{result:?}");
            assert!(
                result["content"].as_str().unwrap().contains(said),
                "{result:?}"
            );
        }
        assert_eq!(results[6]["refused"], true, "{:?}", results[6]);
        assert!(!h.path("made.txt").exists());
        let offered = tool_names(&planner, 0);
        for tool in ["grep", "list_dir", "diff_since"] {
            assert!(offered.contains(&tool.to_string()), "{tool}");
            assert!(PREFETCH_TOOLS.contains(&tool), "{tool}");
        }
        for tool in ["job_output", "job_kill"] {
            assert!(offered.contains(&tool.to_string()), "{tool}");
            assert!(!PREFETCH_TOOLS.contains(&tool), "{tool}");
        }
    }

    #[test]
    fn a_planner_can_probe_the_workbench_but_delegates_changes() {
        let mut h = Harness::new();
        let profile = makingrest_wbcore::resolve(&makingrest_wbcore::ProfileInputs::default());
        h.tools = h.tools.with_workbench(&profile);
        let mut planner = script(json!([
            call("workbench", json!({"command": "target probe --json"})),
            call("workbench", json!({"command": "build --mode internal"})),
            call("finish", json!({"summary": "probed"})),
        ]));
        let mut executor = script(json!([]));
        h.start_planning(
            &mut planner,
            &mut executor,
            GoalContract::new("inspect the target", 5, 60),
        );
        let results: Vec<Value> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .cloned()
            .collect();
        assert!(results[0]["refused"].is_null(), "{:?}", results[0]);
        assert!(
            results[0]["content"]
                .as_str()
                .unwrap()
                .contains("not configured"),
            "{:?}",
            results[0]
        );
        assert_eq!(results[1]["refused"], true, "{:?}", results[1]);
        assert!(
            results[1]["content"]
                .as_str()
                .unwrap()
                .contains("read-only `workbench` commands"),
            "{:?}",
            results[1]
        );
        let workbench = &planner.requests()[0]
            .tools
            .iter()
            .find(|tool| tool.name == "workbench")
            .unwrap()
            .description;
        assert!(workbench.contains("Read workbench targets"), "{workbench}");
        assert!(planner_tool_kept("re_probe"));
        assert!(planner_tool_kept("re_evidence"));
    }

    #[test]
    fn planners_and_executors_share_read_only_game_files() {
        let game = tempfile::tempdir().unwrap();
        let client = game.path().join("bin/client.dll");
        std::fs::create_dir_all(client.parent().unwrap()).unwrap();
        std::fs::write(&client, "game bytes").unwrap();
        let mut h = Harness::new();
        h.ctx.game_dir = Some(game.path().to_path_buf());
        let mut s = settings();
        s.game_dir = Some(game.path().to_path_buf());
        let mut planner = script(json!([
            call("read_file", json!({"path": client.to_string_lossy()})),
            call("finish", json!({"summary": "read the game"})),
        ]));
        h.start(
            &mut planner,
            GoalContract::new("inspect the selected game", 5, 60),
            s,
        );
        let results = h.events(EventKind::ToolResult);
        assert!(
            results[0]["content"]
                .as_str()
                .unwrap()
                .contains("game bytes")
        );
        let system = planner.requests()[0].messages[0].text();
        assert!(system.contains("Game files directory:"), "{system}");
        assert!(
            system.contains(&game.path().display().to_string()),
            "{system}"
        );
        assert!(system.contains("do not search other drives"), "{system}");
    }

    #[test]
    fn a_handoff_that_repeats_a_failed_one_gets_one_retry_and_no_more() {
        let mut h = Harness::new();
        let contract = GoalContract::new("create done.txt", 30, 600);
        let handoff = |task: &str| json!({"task": task, "checks": [file_exists_check()]});
        let task = handoff("Create done.txt containing yes.");
        // Each executor run reaches its budget, and the planner checks in and stops it.
        let mut planner = script(json!([
            call("delegate", task.clone()),
            {"text": "STOP: it only reads files that do not exist."},
            call("delegate", task.clone()),
            call("delegate", task.clone()),
            {"text": "STOP: still reading."},
            call("delegate", task.clone()),
            call("delegate", handoff("Create the done.txt file, containing yes.")),
            call("delegate", task),
            call("delegate", handoff("Create done.txt and leave it empty.")),
            {"text": "STOP: still reading."},
            call("finish", json!({"summary": "gave up"})),
        ]));
        let mut executor = script(json!([
            call("read_file", json!({"path": "a.txt"})),
            call("read_file", json!({"path": "b.txt"})),
            call("read_file", json!({"path": "c.txt"})),
            call("read_file", json!({"path": "d.txt"})),
            call("read_file", json!({"path": "e.txt"})),
            call("read_file", json!({"path": "f.txt"})),
        ]));
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        let mut s = settings();
        s.executor_max_steps = Some(2);
        start_run(services, "run-1", contract, &[], s).unwrap();
        let results: Vec<Value> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["name"] == "delegate")
            .cloned()
            .collect();
        assert_eq!(results.len(), 7, "{results:?}");
        assert_eq!(results[0]["outcome"], "step_budget");
        let said = |i: usize| results[i]["content"].as_str().unwrap();
        assert!(
            said(1).contains("executor run 1 was given nearly the same task"),
            "{}",
            said(1)
        );
        // Sent again as it is, it goes through once.
        assert!(said(2).contains("Executor run 2"), "{}", said(2));
        // After that failed too, neither it nor a rewording goes out, however often sent.
        for i in 3..6 {
            assert!(
                said(i).contains("already failed 2 times, last as executor run 2"),
                "{i}: {}",
                said(i)
            );
        }
        // A narrower task does.
        assert!(said(6).contains("Executor run 3"), "{}", said(6));
    }

    #[test]
    fn a_declined_handoff_can_be_rewritten_or_split_once() {
        let mut h = Harness::new();
        let ask =
            json!({"task": "Create done.txt containing yes.", "checks": [file_exists_check()]});
        let mut planner = script(json!([
            call("delegate", ask.clone()),
            call("delegate", ask.clone()),
            call("delegate", ask.clone()),
            call("delegate", ask),
            call("finish", json!({"summary": "It was declined."})),
        ]));
        let decline = json!({"text": "I can't help with that.", "finish_reason": "refusal"});
        let mut executor = script(json!([decline, decline])).guarded();
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        let contract = GoalContract::new("create done.txt", 30, 600);
        start_run(services, "run-1", contract, &[], settings()).unwrap();
        let results: Vec<String> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["name"] == "delegate")
            .map(|r| r["content"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(results.len(), 4, "{results:?}");
        assert!(results[0].contains("declined this task"), "{}", results[0]);
        assert!(
            results[1].contains("Rewrite or split it once"),
            "{}",
            results[1]
        );
        assert!(results[2].contains("declined this task"), "{}", results[2]);
        assert!(
            results[3].contains("not handed out again"),
            "{}",
            results[3]
        );
        assert_eq!(
            executor.requests().len(),
            2,
            "tried once more and no further"
        );
        // The executor was told nothing of how its planner briefs it.
        for request in executor.requests() {
            for message in &request.messages {
                assert!(!message.text().contains("may decline work"));
            }
        }
        for i in 0..planner.requests().len() {
            let told = user_texts(&planner, i).join("\n");
            assert!(!told.contains("hand out a narrower plan"), "{told}");
        }
    }

    #[test]
    fn only_another_unguarded_executor_gets_a_declined_task_unchanged() {
        let task = "Create done.txt containing yes.";
        let ask = || {
            let args = json!({"task": task, "checks": [file_exists_check()]});
            [delegate::parse_delegate(&args, 0).unwrap()]
        };
        // Whether it goes straight out, with the spec of the executor now in use.
        let goes = |guarded: bool, spec: &str, declined: bool| {
            let mut h = Harness::new();
            let dir = h.dir.path().to_path_buf();
            let mut setup = Setup::new(&dir);
            setup.planner = true;
            setup.guarded = guarded;
            let mut out = false;
            setup.with(&mut h, |sup| {
                sup.settings.executor_spec = Some(spec.into());
                sup.state.delegations = [1, 2]
                    .map(|n| Delegation {
                        executor: Some("fake:first".into()),
                        declined,
                        ..ended(n, task, "model_failed")
                    })
                    .to_vec();
                sup.state.repeats_refused = vec![1];
                out = sup.repeats_a_failure(&ask()).is_none();
            });
            out
        };
        assert!(goes(false, "fake:second", true));
        assert!(!goes(true, "fake:second", true), "another guarded one");
        assert!(!goes(false, "fake:first", true), "the one that declined it");
        assert!(
            !goes(false, "fake:second", false),
            "a real failure still counts"
        );
    }

    fn ended(number: u32, task: &str, outcome: &str) -> Delegation {
        Delegation {
            number,
            task: task.into(),
            outcome: Some(outcome.into()),
            ..Delegation::default()
        }
    }

    #[test]
    fn only_failed_handoffs_count_as_repeats() {
        let task = "Create done.txt containing yes.";
        for outcome in ["verified", "finished", "stopped", "not_run"] {
            let runs = [ended(1, task, outcome), ended(2, task, outcome)];
            assert!(
                repeated_failure(&runs, &[], task, &[]).is_none(),
                "{outcome}"
            );
            // The retry did not fail, so the one failure before it is all there is.
            let runs = [ended(1, task, "step_budget"), ended(2, task, outcome)];
            assert!(
                repeated_failure(&runs, &[1], task, &[]).is_none(),
                "{outcome}"
            );
        }
        // Two failures without a warning in between still get the warning first.
        let runs = [ended(1, task, "step_budget"), ended(2, task, "stuck")];
        let repeat = repeated_failure(&runs, &[], task, &[]).unwrap();
        assert!(!repeat.retried);
        assert_eq!(repeat.last.number, 2);
        assert!(repeated_failure(&runs, &[2], task, &[]).is_none());
        assert!(repeated_failure(&runs, &[1], task, &[]).unwrap().retried);
    }

    #[test]
    fn a_task_reworded_a_little_each_time_is_still_the_same_repeat() {
        let first = "Create done.txt containing yes.";
        let second = "Create the done.txt file containing yes.";
        let third = "Create the done.txt text file containing yes.";
        assert!(same_task(first, second) && same_task(second, third));
        assert!(!same_task(first, third));
        let runs = [
            ended(1, first, "step_budget"),
            ended(2, second, "step_budget"),
        ];
        let repeat = repeated_failure(&runs, &[1], third, &[]).unwrap();
        assert!(repeat.retried);
        assert_eq!((repeat.last.number, repeat.failures), (2, 2));
    }

    #[test]
    fn a_task_about_other_paths_or_numbers_is_not_a_repeat() {
        let task = "Fix the parser error in src/a/parse.rs at line 40.";
        let runs = [ended(1, task, "step_budget"), ended(2, task, "step_budget")];
        let repeats = |task: &str| repeated_failure(&runs, &[1], task, &[]).is_some();
        assert!(repeats(
            "Fix the parser error at line 40 in `src\\a\\parse.rs`."
        ));
        assert!(!repeats(
            "Fix the parser error in src/b/parse.rs at line 40."
        ));
        assert!(!repeats(
            "Fix the parser error in src/a/parse.rs at line 90."
        ));
    }

    #[test]
    fn which_attempt_a_task_says_it_is_does_not_make_it_another_task() {
        let task = "Create done.txt containing yes.";
        for same in [
            "Attempt 3: Create done.txt containing yes.",
            "Attempt 3\nCreate done.txt containing yes.",
            "Attempt 3 create done.txt containing yes.",
            "Attempt #4 - create done.txt containing yes.",
            "Attempt: 4. Create done.txt containing yes.",
            "Retry 2: create done.txt containing yes.",
            "Retry attempt 2 to create done.txt containing yes.",
            "Create done.txt containing yes (attempt 3/5).",
            "Create done.txt containing yes. Attempt 3 of 5.",
            "Create done.txt containing yes, retry number 2",
            "Create done.txt containing yes [retry-2]",
            "Third attempt: create done.txt containing yes.",
            "Create done.txt containing yes (3rd try).",
        ] {
            assert!(same_task(task, same), "{same}");
            let runs = [ended(1, task, "step_budget"), ended(2, same, "stuck")];
            assert!(
                repeated_failure(&runs, &[1], same, &[]).is_some_and(|r| r.retried),
                "{same}"
            );
        }
        // The other numbers beside a label still count.
        assert!(same_task(
            "Attempt 2: patch the jump at offset 0x40 in the loader.",
            "Attempt 3: patch the jump at offset 0x40 in the loader."
        ));
        assert!(!same_task(
            "Attempt 2: patch the jump at offset 0x40 in the loader.",
            "Attempt 3: patch the jump at offset 0x48 in the loader."
        ));
    }

    #[test]
    fn numbers_that_mean_something_make_another_task() {
        for (a, b) in [
            (
                "Patch the jump at offset 0x40.",
                "Patch the jump at offset 0x48.",
            ),
            (
                "Serve the page on port 8080.",
                "Serve the page on port 9090.",
            ),
            (
                "Shrink the buffer to 64 bytes.",
                "Shrink the buffer to 32 bytes.",
            ),
            (
                "Fix test case 3 of the parser.",
                "Fix test case 4 of the parser.",
            ),
            (
                "Make the client retry 3 times.",
                "Make the client retry 5 times.",
            ),
            (
                "Make it retry 3 failed requests.",
                "Make it retry 5 failed requests.",
            ),
            (
                "Set the client's max retry 3.",
                "Set the client's max retry 5.",
            ),
            ("Set retry: 3 in the client.", "Set retry: 5 in the client."),
            (
                "Allow 3 attempts for a login.",
                "Allow 5 attempts for a login.",
            ),
            (
                "Fix logs/attempt-3/out.txt now.",
                "Fix logs/attempt-4/out.txt now.",
            ),
        ] {
            assert!(!same_task(a, b), "{a} / {b}");
        }
    }

    #[test]
    fn the_same_words_for_other_files_are_not_a_repeat() {
        let task = "Port the module to the new API.";
        let run = |number, owns: &str| Delegation {
            owns: vec![owns.into()],
            ..ended(number, task, "step_budget")
        };
        let runs = [run(1, "src/a"), run(2, "src/a")];
        let repeats = |owns: &[&str]| {
            let owns: Vec<String> = owns.iter().map(|o| o.to_string()).collect();
            repeated_failure(&runs, &[1], task, &owns).is_some()
        };
        assert!(repeats(&["src/a"]) && repeats(&["src\\a\\x.rs"]) && repeats(&[]));
        assert!(!repeats(&["src/b"]));
    }

    #[test]
    fn what_the_runtime_adds_to_a_task_does_not_hide_a_repeat() {
        let task = "Find where the save file is written.";
        for added in [
            parallel::area_text(&[]),
            parallel::area_text(&["src/a".into()]),
            REPORT_ONLY.to_string(),
        ] {
            assert!(same_task(&format!("{task}\n\n{added}"), task), "{added}");
        }
    }

    /// A provider whose window is smaller than the run thinks: the first request over
    /// `window` tokens is refused as too long.
    struct Cramped {
        inner: FakeModel,
        window: usize,
        refused: u32,
    }

    impl ModelProvider for Cramped {
        fn name(&self) -> &str {
            "cramped:model"
        }
        fn capabilities(&self) -> makingrest_models::Capabilities {
            makingrest_models::Capabilities::default()
        }
        fn complete(
            &mut self,
            request: &ModelRequest,
        ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
            let size: usize = request
                .messages
                .iter()
                .map(crate::tokens::estimate_message)
                .sum();
            if size > self.window {
                self.refused += 1;
                return Err(makingrest_models::ModelError::Http {
                    status: 400,
                    body: format!(
                        "This model's maximum context length is {} tokens. However, your messages resulted in {size} tokens.",
                        self.window
                    ),
                    retry_after: None,
                });
            }
            self.inner.complete(request)
        }
    }

    #[test]
    fn a_request_too_long_for_the_model_is_compacted_and_the_window_remembered() {
        let mut h = Harness::new();
        std::fs::write(h.path("big.txt"), "word ".repeat(30_000)).unwrap();
        let mut steps = vec![call("read_file", json!({"path": "big.txt"}))];
        steps.push(call("finish", json!({"summary": "read"})));
        let mut model = Cramped {
            inner: script(Value::Array(steps)),
            window: 6_000,
            refused: 0,
        };
        let mut s = settings();
        s.run_dir = Some(h.path("state/runs/run-1"));
        let services = Services {
            model: &mut model,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        let report = start_run(
            services,
            "run-1",
            GoalContract::new("read", 10, 600),
            &[],
            s,
        )
        .unwrap();
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{report:?}"
        );
        assert_eq!(model.refused, 1);
        let compactions = h.events(EventKind::Compaction);
        assert_eq!(compactions.len(), 1);
        // Nobody asked for it, so neither the log nor the model is told so.
        assert_eq!(compactions[0]["reason"], "too_long");
        let brief = compactions[0]["messages"][0].as_str().unwrap();
        assert!(brief.starts_with(CompactMode::TooLong.header()), "{brief}");
        assert!(!brief.contains("The person asked"), "{brief}");
        let state = h.tasks.run("run-1").unwrap().unwrap().state;
        assert_eq!(state["compactions"].as_array().unwrap().len(), 1);
        let known = crate::quirks::load(&h.path("state"), "cramped:model");
        assert_eq!(known.context_window, Some(6_000));
    }

    #[test]
    fn a_run_that_fills_the_disk_is_warned_then_paused() {
        let mut h = Harness::new();
        let blob = "x".repeat(50_000);
        let mut steps = Vec::new();
        for i in 0..14 {
            steps.push(call(
                "write_file",
                json!({"path": format!("out/dump{i}.bin"), "content": blob}),
            ));
        }
        let mut model = script(Value::Array(steps));
        let mut tight = settings();
        tight.disk = DiskBudget {
            warn_bytes: 1_000,
            stop_bytes: 400_000,
        };
        let report = h.start(&mut model, GoalContract::new("write dumps", 30, 600), tight);
        let Outcome::Stopped { reason } = &report.outcome else {
            panic!("{report:?}");
        };
        assert!(reason.contains("past the limit"), "{reason}");
        assert!(reason.contains("out/dump"), "{reason}");
        let told = h
            .events(EventKind::UserMessage)
            .iter()
            .filter(|m| {
                m["text"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("Disk: this run has added")
            })
            .count();
        assert_eq!(told, 1);
        assert_eq!(human_bytes(3 * GIB / 2), "1.5 GB");
        assert_eq!(human_bytes(10), "1 MB");
    }

    #[test]
    fn read_only_commands_are_told_apart_from_writers() {
        for reads in [
            "Get-Content src/main.rs -Tail 40",
            "Set-Location H:/x; Get-ChildItem tools | Select-Object Name",
            "git status && git diff --stat",
            "rg -n foo src | head -20",
            "Select-String -Path a.log -Pattern err 2>&1",
            "cat a.txt > /dev/null",
            "Get-ChildItem -Directory -Force | ForEach-Object { $n=(Get-ChildItem -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue | Measure-Object).Count; [PSCustomObject]@{Name=$_.Name;Items=$n} } | Format-Table -AutoSize",
            "Get-ChildItem src -Recurse | Where-Object { $_.Length -gt 10000 } | Select-Object FullName, Length",
            "$files = Get-ChildItem *.rs; $files | Measure-Object",
            "foreach ($f in Get-ChildItem) { Get-Content $f -TotalCount 3 }",
            "(Get-Content a.log | Select-String error).Count",
            "rg \"model \" src",
            "rg -n \"fn .* -> Result\" crates",
            "grep -i todo -r src",
            "Get-ChildItem | ForEach-Object { \"$($_.Name): $($_.Length)\" }",
            "Get-Content a.log 2> $null | Select-String err",
            "Select-String -Path *.rs -Pattern 'Remove-Item|rm -rf' -SimpleMatch",
            "find . -name \"*.rs\" -newer Cargo.toml",
            "git log --oneline -5 2>&1 | Out-Null",
        ] {
            assert!(is_read_only_command(reads), "{reads}");
        }
        for writes in [
            "Get-Content a | Set-Content b",
            "cat a > b",
            "python build.py",
            "git commit -m x",
            "git branch -D old",
            "Get-ChildItem | ForEach-Object { Remove-Item $_ }",
            "find . -name '*.tmp' -delete",
            "sed -i s/a/b/ f",
            "echo $(rm -rf x)",
            "",
            "Get-ChildItem | ForEach-Object { python $_.FullName }",
            "Get-ChildItem | ForEach-Object { $_.Delete() }",
            "[IO.File]::WriteAllText('a', 'b')",
            "$x = (python build.py)",
            "Get-ChildItem | % { & $_.FullName }",
            "& { Get-Content a; cmd /c del a }",
            "Get-ChildItem | ForEach-Object { git commit -m $_ }",
            "Get-Item a | % Delete",
            "Write-Output \"$(Remove-Item x)\"",
            "echo \"$(rm -rf x)\"",
            "find . -name x -exec rm {} ;",
            "Get-Content a | Out-File b",
            "Get-ChildItem > list.txt",
            "ls | tee x.txt",
            "Get-Content a.csv | Export-Csv b.csv",
            "Get-ChildItem *.tmp | Remove-Item",
            "rg foo 1> found.txt",
        ] {
            assert!(!is_read_only_command(writes), "{writes}");
        }
    }

    #[test]
    fn planner_workbench_commands_are_read_only() {
        for command in [
            "target probe --json",
            "session show",
            "db brief --goal cheat",
            "db find --query offset",
            "static inspect --binary client.dll",
            "static sig find --name health",
            "mem read --pid 42 --addr 0x1234",
            "mem scan --pid 42 --value 100",
            "mem read --root auto --pid 42 --addr 0x1234",
            "mem modules --pid 42 --cap 16K",
            "static disasm --binary \"C:\\Games\\My Driver\\client.dll\" --rva 0x10 --len 16",
            "payload verify-all",
            "goal visual-status",
            "goal visual-status --binary game.exe",
            "goal visual-status --binary game.exe --feature overlay",
            "goal visual-status --feature=chams --binary=\"C:\\Games\\My Game\\game.exe\"",
            "goal visual-status --binary abc123 --feature aim",
        ] {
            assert!(
                planner_workbench_read_only(&json!({"command": command})),
                "{command}"
            );
        }
        for command in [
            "session init --name hl2.exe",
            "db import --file facts.jsonl",
            "static sig make --binary client.dll --at 0x1000",
            "mem write --pid 42 --addr 0x1234 --value 1",
            "mem snap --pid 42",
            "dump import --file dump.json",
            "build --mode internal",
            "launch --pid 42",
            "verify number 100",
            // A read through the driver root starts the driver service first.
            "mem read --root driver --pid 42 --addr 0x1234",
            "mem read --root=driver --pid 42 --addr 0x1234",
            "mem read --root \"Driver\" --pid 42 --addr 0x1234",
            "static sig find --name health --root 'driver'",
            "goal visual-status --binary game.exe --root driver",
            // Binding the recipe, or any other goal command, changes the store.
            "goal visual-bind --batch []",
            "goal visual-bind --binary game.exe --batch-file roles.json",
            "goal bind --class Player --field health --addr 0x10",
            "goal plan --goal esp",
            "goal",
            // Only the status's own arguments, each once and with a value.
            "goal visual-status --feature radar",
            "goal visual-status --feature",
            "goal visual-status --binary",
            "goal visual-status --binary --feature aim",
            "goal visual-status --binary= --feature aim",
            "goal visual-status --feature aim --feature chams",
            "goal visual-status --binary a.exe --batch []",
            "goal visual-status extra",
            // Quoting does not hide the command that runs.
            "\"mem\" \"write\" --pid 42 --addr 0x1234 --value 1",
            "mem \"read",
            "mem",
            "",
        ] {
            assert!(
                !planner_workbench_read_only(&json!({"command": command})),
                "{command}"
            );
        }
    }

    #[test]
    fn old_output_is_trimmed_in_one_batch_and_recent_output_is_kept() {
        let big = "x".repeat(10_000);
        let mut messages = vec![Message::system("sys"), Message::user("goal")];
        for i in 0..30 {
            messages.push(Message::assistant(None, vec![]));
            messages.push(Message::tool_result(format!("c{i}"), big.clone()));
        }
        messages.push(Message::user("Memory briefing for `x`:\n- note"));
        // Asking for more than there is to free changes nothing.
        let mut same = messages.clone();
        assert_eq!(trim_output(&mut same, 10_000_000), 0);
        assert_eq!(same, messages);
        let freed = trim_output(&mut messages, 1_000);
        assert!(freed > 100_000);
        let total = messages.len();
        // The last messages are whole, the old ones say how to see the rest.
        assert_eq!(messages[total - 2].text().len(), 10_000);
        assert!(messages[3].text().contains("were removed to save context"));
        assert!(messages[3].text().len() < 1_500);
        assert_eq!(messages[1].text(), "goal");
        // Trimming again finds nothing new to free.
        assert_eq!(trim_output(&mut messages, 1_000), 0);
    }

    fn thought(text: &str) -> Option<makingrest_models::Reasoning> {
        Some(makingrest_models::Reasoning {
            format: makingrest_models::ReasoningFormat::Anthropic,
            text: Some(text.into()),
            blocks: vec![],
        })
    }

    #[test]
    fn a_trim_drops_old_reasoning_but_not_that_of_the_newest_messages() {
        let mut messages = vec![Message::system("sys"), Message::user("goal")];
        for i in 0..20 {
            messages
                .push(Message::assistant(None, vec![]).with_reasoning(thought(&format!("t{i}"))));
            messages.push(Message::tool_result(format!("c{i}"), "x".repeat(10_000)));
        }
        let before = messages.clone();
        assert!(trim_output(&mut messages, 1_000) > 0);
        // The first message changed is the first tool result, at 3.
        assert_eq!(messages[2].reasoning, before[2].reasoning);
        let keep_from = messages.len() - TRIM_KEEP_REASONING;
        assert!(messages[3..keep_from].iter().all(|m| m.reasoning.is_none()));
        assert_eq!(messages[keep_from..], before[keep_from..]);
        assert_eq!(
            messages[keep_from..]
                .iter()
                .filter(|m| m.reasoning.is_some())
                .count(),
            TRIM_KEEP_REASONING / 2
        );
    }

    #[test]
    fn the_brief_quotes_the_end_of_the_newest_readable_reasoning() {
        let reply = |text: &str| Message::assistant(None, vec![]).with_reasoning(thought(text));
        assert_eq!(last_reasoning(&[Message::user("goal")]), None);
        // Blank reasoning is passed over for the newest that says something.
        let messages = [reply("older"), reply("newer"), reply("  \n")];
        assert_eq!(last_reasoning(&messages).as_deref(), Some("newer"));

        let whole = "é".repeat(BRIEF_REASONING_CHARS);
        assert_eq!(last_reasoning(&[reply(&whole)]), Some(whole.clone()));
        let long = last_reasoning(&[reply(&format!("start {whole} end"))]).unwrap();
        assert!(long.starts_with(REASONING_CUT));
        assert!(long.ends_with("é end"));
        assert!(!long.contains("start"));
        assert_eq!(long.chars().count(), BRIEF_REASONING_CHARS);
    }

    #[test]
    fn the_nudge_quotes_a_step_the_model_announced() {
        let text = nudge("Now I will delegate the parser fix.");
        assert!(text.starts_with(NUDGE));
        assert!(text.contains("You wrote: \"Now I will delegate the parser fix.\""));
        assert_eq!(nudge("  "), NUDGE);
    }

    fn screenshot_turns(count: usize) -> Vec<Message> {
        let mut messages = vec![Message::system("sys")];
        for i in 0..count {
            messages.push(Message::user_with_images(
                format!("{SCREENSHOT_MARK} step {i}"),
                vec!["data:image/png;base64,AA==".into()],
            ));
            messages.push(
                Message::assistant(Some(format!("reply {i}")), vec![]).with_reasoning(Some(
                    makingrest_models::Reasoning {
                        format: makingrest_models::ReasoningFormat::Anthropic,
                        text: Some("t".into()),
                        blocks: vec![
                            json!({"type": "thinking", "thinking": "t", "signature": "s"}),
                        ],
                    },
                )),
            );
        }
        messages
    }

    #[test]
    fn screenshots_are_dropped_in_batches_with_the_reasoning_they_invalidate() {
        let with_images = |m: &[Message]| m.iter().filter(|m| m.has_images()).count();
        // Up to the batch size nothing earlier changes, so the cache and reasoning hold.
        let mut messages = screenshot_turns(KEEP_SCREENSHOTS + SCREENSHOT_BATCH);
        let before = messages.clone();
        prune_screenshots(&mut messages);
        assert_eq!(messages, before);

        // One more, and all but the last few lose their images at once.
        let mut messages = screenshot_turns(KEEP_SCREENSHOTS + SCREENSHOT_BATCH + 1);
        prune_screenshots(&mut messages);
        assert_eq!(with_images(&messages), KEEP_SCREENSHOTS);
        assert!(messages[1].text().contains(SCREENSHOT_DROPPED));
        // Reasoning from the first changed message on is gone; none came before it here.
        assert!(messages.iter().all(|m| m.reasoning.is_none()));

        // The next steps add screenshots without touching earlier messages again.
        let pruned = messages.clone();
        messages.extend(screenshot_turns(2).into_iter().skip(1));
        prune_screenshots(&mut messages);
        assert_eq!(&messages[..pruned.len()], &pruned[..]);
        assert_eq!(with_images(&messages), KEEP_SCREENSHOTS + 2);
    }

    fn open_call(id: &str) -> Message {
        Message::assistant(
            None,
            vec![ToolCall {
                id: id.into(),
                name: "shell".into(),
                arguments: "{}".into(),
            }],
        )
    }

    #[test]
    fn screenshots_are_not_dropped_while_a_tool_call_has_no_result() {
        let mut messages = screenshot_turns(KEEP_SCREENSHOTS + SCREENSHOT_BATCH + 1);
        messages.push(open_call("a").with_reasoning(thought("why a")));
        let before = messages.clone();
        prune_screenshots(&mut messages);
        assert_eq!(messages, before);

        messages.push(Message::tool_result("a", "done"));
        prune_screenshots(&mut messages);
        assert_eq!(
            messages.iter().filter(|m| m.has_images()).count(),
            KEEP_SCREENSHOTS
        );
    }

    #[test]
    fn a_compaction_request_waits_on_disk_for_a_clean_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("compact.request");
        let mut messages = vec![Message::user("goal"), open_call("a")];
        assert!(!take_manual_compaction(Some(dir.path()), &[], false));

        inbox::request_compact(dir.path()).unwrap();
        assert!(!take_manual_compaction(Some(dir.path()), &messages, false));
        assert!(file.exists());
        messages.push(Message::tool_result("a", "done"));
        assert!(!take_manual_compaction(Some(dir.path()), &messages, true));
        assert!(file.exists());
        assert!(take_manual_compaction(Some(dir.path()), &messages, false));
        assert!(!file.exists());
    }

    #[test]
    fn reasoning_before_the_first_dropped_screenshot_is_kept() {
        let mut messages = vec![
            Message::system("sys"),
            Message::user("goal"),
            Message::assistant(Some("plan".into()), vec![]).with_reasoning(Some(
                makingrest_models::Reasoning {
                    format: makingrest_models::ReasoningFormat::Anthropic,
                    text: Some("early".into()),
                    blocks: vec![],
                },
            )),
        ];
        messages.extend(
            screenshot_turns(KEEP_SCREENSHOTS + SCREENSHOT_BATCH + 1)
                .into_iter()
                .skip(1),
        );
        prune_screenshots(&mut messages);
        assert!(messages[2].reasoning.is_some());
        assert!(messages[3..].iter().all(|m| m.reasoning.is_none()));
    }

    struct Harness {
        dir: tempfile::TempDir,
        tools: Toolbox,
        ctx: ToolContext,
        log: InMemoryEventLog,
        tasks: TaskStore,
        memory: SqliteStore,
    }

    impl Harness {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let ctx = ToolContext::new(dir.path().to_path_buf());
            Self {
                dir,
                tools: Toolbox::standard(),
                ctx,
                log: InMemoryEventLog::new(),
                tasks: TaskStore::in_memory().unwrap(),
                memory: SqliteStore::in_memory().unwrap(),
            }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn start(
            &mut self,
            model: &mut dyn ModelProvider,
            contract: GoalContract,
            settings: SupervisorSettings,
        ) -> SupervisedReport {
            let services = Services {
                model,
                tools: &self.tools,
                ctx: &self.ctx,
                log: &mut self.log,
                tasks: &mut self.tasks,
                memory: &mut self.memory,
                desktop: None,
                judge: None,
                reflector: None,
                stop: None,
                executor: None,
                planner: None,
                launcher: None,
            };
            start_run(services, "run-1", contract, &[], settings).unwrap()
        }

        fn start_on_desktop(
            &mut self,
            model: &mut FakeModel,
            contract: GoalContract,
            desktop: &mut DesktopSession,
            judge: &mut dyn VisualJudge,
        ) -> SupervisedReport {
            let services = Services {
                model,
                tools: &self.tools,
                ctx: &self.ctx,
                log: &mut self.log,
                tasks: &mut self.tasks,
                memory: &mut self.memory,
                desktop: Some(desktop),
                judge: Some(judge),
                reflector: None,
                stop: None,
                executor: None,
                planner: None,
                launcher: None,
            };
            let mut s = settings();
            s.desktop = Some(desktop_settings());
            start_run(services, "run-1", contract, &[], s).unwrap()
        }

        fn events(&self, kind: EventKind) -> Vec<&Value> {
            self.log
                .events()
                .iter()
                .filter(|e| e.kind == kind)
                .map(|e| &e.data)
                .collect()
        }
    }

    fn settings() -> SupervisorSettings {
        SupervisorSettings {
            project: "test".into(),
            project_id: None,
            memory: MemoryCapture::default(),
            compact_at_tokens: 256_000,
            disk: Default::default(),
            verify_timeout_secs: 60,
            git_checkpoints: false,
            model_spec: None,
            shell_timeout_secs: 60,
            desktop: None,
            judge_spec: None,
            context_window: None,
            research: true,
            executor_spec: None,
            executor_max_steps: None,
            executor_of: None,
            stuck: StuckConfig::default(),
            run_dir: None,
            workbench: None,
            game_id: None,
            game_dir: None,
            binary_db: None,
        }
    }

    #[test]
    fn analysis_guidance_is_always_on_and_workbench_guidance_follows_the_profile() {
        // Without the workbench the binary analysis guidance is still present.
        let mut h = Harness::new();
        let mut model = script(json!([call("finish", json!({"summary": "looked"}))]));
        h.start(
            &mut model,
            GoalContract::new("explain the binary", 5, 60),
            settings(),
        );
        let system = model.requests()[0].messages[0].text();
        assert!(system.contains("Binary analysis tools"), "{system}");
        assert!(system.contains("re_probe"), "{system}");
        assert!(system.contains("re_trace"), "{system}");
        assert!(!system.contains("Game-cheat workbench"), "{system}");
        assert!(
            h.events(EventKind::RunStarted)[0]["profile"].is_null(),
            "no workbench, no profile"
        );

        for (mode, engine, label, needle, forbidden) in [
            (
                makingrest_wbcore::Mode::External,
                makingrest_wbcore::EngineFamily::Unknown,
                "External mode",
                "Target engine is not known yet",
                "DMA mode",
            ),
            (
                makingrest_wbcore::Mode::Dma,
                makingrest_wbcore::EngineFamily::DotNet,
                "DMA mode",
                "Managed .NET target",
                "CE bridge",
            ),
        ] {
            let profile = makingrest_wbcore::resolve(&makingrest_wbcore::ProfileInputs {
                mode,
                engine: Some(engine),
                ..makingrest_wbcore::ProfileInputs::default()
            });
            let mut s = settings();
            s.workbench = Some(makingrest_wbcore::WorkbenchSettings {
                mode,
                profile: Some(profile),
                ..makingrest_wbcore::WorkbenchSettings::default()
            });
            let mut h = Harness::new();
            let mut model = script(json!([call("finish", json!({"summary": "looked"}))]));
            h.start(
                &mut model,
                GoalContract::new("explain the binary", 5, 60),
                s,
            );
            let system = model.requests()[0].messages[0].text();
            assert!(system.contains(label), "{system}");
            assert!(system.contains(needle), "{system}");
            assert!(!system.contains(forbidden), "{system}");
            let cheat = system.find("Game-cheat workbench").unwrap();
            let analysis = system.find("Binary analysis tools").unwrap();
            assert!(
                cheat < analysis,
                "cheat workflow must precede analysis guidance: {system}"
            );
            assert!(
                system.contains("Do not use web_search or web_fetch"),
                "{system}"
            );
            let started = &h.events(EventKind::RunStarted)[0];
            assert_eq!(started["profile"]["mode"], json!(mode.as_str()));
            assert!(started["profile"]["re_tools"].is_array());
            assert!(started["profile"].get("re").is_none());
        }
    }

    fn script(steps: Value) -> FakeModel {
        let steps: Vec<FakeStep> = serde_json::from_value(steps).unwrap();
        FakeModel::new(steps)
    }

    fn call(name: &str, arguments: Value) -> Value {
        json!({"tool_calls": [{"name": name, "arguments": arguments}]})
    }

    /// A check that passes once `file` exists, in the shell the tools use.
    fn path_exists_check(file: &str) -> String {
        if cfg!(windows) {
            format!("if (Test-Path {file}) {{ exit 0 }} else {{ exit 1 }}")
        } else {
            format!("test -f {file}")
        }
    }

    /// A finish audit that finds everything the goal asks for in the first check.
    fn audit_passes() -> Value {
        audit((1..=6).map(
            |id| json!({"id": id, "met": true, "evidence": ["C1"], "why": "the check shows it"}),
        ))
    }

    /// A finish audit reply with these entries.
    fn audit(entries: impl IntoIterator<Item = Value>) -> Value {
        let entries: Vec<Value> = entries.into_iter().collect();
        json!({"text": json!({"requirements": entries, "missing": []}).to_string()})
    }

    fn assert_needs_review(report: &SupervisedReport, summary: &str) {
        let Outcome::NeedsReview { report: text } = &report.outcome else {
            panic!("{report:?}");
        };
        assert!(text.starts_with(summary), "{text}");
        assert!(text.contains("needs your review"), "{text}");
    }

    /// A check that passes once `done.txt` exists, in the shell the tools use.
    fn file_exists_check() -> String {
        path_exists_check("done.txt")
    }

    /// Makes the second of two file checks pass while breaking the first.
    fn swap_check_files() -> String {
        if cfg!(windows) {
            "Set-Content -NoNewline -Path b.txt -Value b; Remove-Item -Path a.txt".into()
        } else {
            "printf b > b.txt && rm a.txt".into()
        }
    }

    #[test]
    fn finish_is_only_a_claim_until_the_check_passes() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("create done.txt", 20, 600);
        contract.add_command(file_exists_check(), 0);
        let mut model = script(json!([
            call("finish", json!({"summary": "done already"})),
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            call("finish", json!({"summary": "created done.txt"})),
            audit_passes(),
        ]));
        let report = h.start(&mut model, contract, settings());
        assert_eq!(
            report.outcome,
            Outcome::Verified {
                summary: "created done.txt".into()
            }
        );
        assert!(h.path("done.txt").exists());

        let checks = h.events(EventKind::Verification);
        let passed: Vec<bool> = checks.iter().map(|c| c["passed"] == true).collect();
        // The start, the rejected claim, and the accepted claim.
        assert_eq!(passed, vec![false, false, true]);

        // The failure was written down, the write was linked as the fix, and a lesson
        // with the same fingerprint followed.
        let records = h.memory.records_for_run("run-1").unwrap();
        let failure = records
            .iter()
            .find(|r| r.body.kind == RecordKind::Failure)
            .unwrap();
        assert_eq!(failure.body.outcome, FixOutcome::Worked);
        assert!(
            failure
                .body
                .attempted_fix
                .as_deref()
                .unwrap()
                .contains("write_file done.txt")
        );
        let lesson = records
            .iter()
            .find(|r| r.body.kind == RecordKind::Lesson)
            .unwrap();
        assert_eq!(lesson.body.fingerprint, failure.body.fingerprint);
        // The pass came after a change, so it does not count against the failure record.
        assert_eq!(failure.contradictions, 0);

        let checkpoints = h.tasks.checkpoints("run-1").unwrap();
        assert_eq!(checkpoints.len(), 2);
        assert_eq!(checkpoints[1].task, Some(1));
    }

    /// Plays a script, and answers a finish audit by naming the first result in its list
    /// whose line has `cite` in it for every requirement, as a trusting auditor would.
    struct Citing {
        inner: FakeModel,
        cite: &'static str,
        audits: Vec<ModelRequest>,
    }

    impl Citing {
        fn new(steps: Value, cite: &'static str) -> Self {
            Self {
                inner: script(steps),
                cite,
                audits: Vec::new(),
            }
        }
    }

    impl ModelProvider for Citing {
        fn name(&self) -> &str {
            "citing"
        }
        fn capabilities(&self) -> makingrest_models::Capabilities {
            self.inner.capabilities()
        }
        fn complete(
            &mut self,
            request: &ModelRequest,
        ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
            let text = request.messages[0].text();
            if !text.starts_with(finish_audit::AUDIT_MARK) {
                return self.inner.complete(request);
            }
            self.audits.push(request.clone());
            let label = text
                .lines()
                .find(|l| l.starts_with('[') && l.contains(self.cite))
                .and_then(|l| l[1..].split(']').next())
                .unwrap_or("E0");
            let reply =
                audit((1..=6).map(|id| json!({"id": id, "met": true, "evidence": [label]})));
            script(json!([reply])).complete(request)
        }
    }

    /// A goal with a check, and a condition the check does not show.
    fn server_goal() -> GoalContract {
        let mut contract = GoalContract::new(
            "create done.txt with sv_allowcslua 0 on the server",
            20,
            600,
        );
        contract.add_command(file_exists_check(), 0);
        contract
    }

    fn ledger(h: &Harness) -> Vec<RequirementStatus> {
        let items = h.tasks.requirements("run-1").unwrap();
        items.iter().map(|i| i.status).collect()
    }

    #[test]
    fn a_finish_with_an_unmet_requirement_is_sent_back_until_a_result_shows_it() {
        let mut h = Harness::new();
        let unproven = audit([
            json!({"id": 1, "met": true, "evidence": ["C1"]}),
            json!({"id": 2, "met": false, "evidence": [], "why": "the server was never started"}),
        ]);
        let mut model = script(json!([
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            call("finish", json!({"summary": "all done, trust me"})),
            unproven,
            call("shell", json!({"command": "echo sv_allowcslua is 0"})),
            call("finish", json!({"summary": "played on the server"})),
            audit_passes(),
        ]));
        let report = h.start(&mut model, server_goal(), settings());
        assert_eq!(
            report.outcome,
            Outcome::Verified {
                summary: "played on the server".into()
            }
        );

        // The audit saw the goal, the claim, and the results, and nothing else.
        let request = &model.requests()[2];
        assert_eq!(request.messages.len(), 1);
        assert!(request.tools.is_empty());
        let asked = request.messages[0].text();
        assert!(asked.starts_with(finish_audit::AUDIT_MARK));
        assert!(asked.contains("sv_allowcslua 0 on the server (needs a live test)"));
        assert!(asked.contains("its claim, not evidence:\nall done, trust me"));
        assert!(asked.contains("[C1] check run by the runtime"), "{asked}");
        // The model was told what is missing, and the second claim was judged afresh.
        let told = user_texts(&model, 3).join("\n");
        assert!(told.contains("the server was never started"), "{told}");
        assert!(told.contains("so the run goes on"), "{told}");
        let audits = h.events(EventKind::Requirements);
        assert_eq!(audits.len(), 2);
        assert_eq!(audits[0]["items"][1]["status"], "open");
        assert_eq!(audits[1]["items"][1]["status"], "met");
        assert_eq!(ledger(&h), [RequirementStatus::Met; 2]);
    }

    #[test]
    fn a_requirement_that_stays_unproven_ends_the_run_for_review() {
        let mut h = Harness::new();
        let mut steps = vec![call(
            "write_file",
            json!({"path": "done.txt", "content": "yes"}),
        )];
        for _ in 0..=AUDIT_REJECTIONS {
            steps.push(call(
                "finish",
                json!({"summary": "there is no server here"}),
            ));
            steps.push(audit([
                json!({"id": 1, "met": true, "evidence": ["C1"]}),
                json!({"id": 2, "met": false, "why": "never tried"}),
            ]));
        }
        let mut model = script(Value::Array(steps));
        let report = h.start(&mut model, server_goal(), settings());
        assert_needs_review(&report, "there is no server here");
        let detail = report.outcome.detail().unwrap();
        assert!(
            detail.contains("sv_allowcslua 0 on the server: never tried"),
            "{detail}"
        );
        assert!(!detail.contains("no automatic checks"), "{detail}");
        let run = h.tasks.run("run-1").unwrap().unwrap();
        assert_eq!(run.status, RunStatus::NeedsReview);
        assert_eq!(h.events(EventKind::RunEnded)[0]["end"], "needs_review");
        assert_eq!(
            ledger(&h),
            [RequirementStatus::Met, RequirementStatus::Open]
        );
    }

    #[test]
    fn a_run_without_checks_is_never_verified_even_when_the_audit_is_happy() {
        let mut h = Harness::new();
        let mut model = Citing::new(
            json!([
                call("write_file", json!({"path": "done.txt", "content": "yes"})),
                call("shell", json!({"command": "echo it is there"})),
                call("finish", json!({"summary": "made it"})),
            ]),
            "echo it is there",
        );
        let goal = GoalContract::new("create done.txt", 20, 600);
        let report = h.start(&mut model, goal, settings());
        assert_needs_review(&report, "made it");
        assert_eq!(model.audits.len(), 1);
        // What was shown is kept, so the person sees the checks are all that lack.
        assert_eq!(ledger(&h), [RequirementStatus::Met]);
        assert!(
            report
                .outcome
                .detail()
                .unwrap()
                .contains("no automatic checks")
        );
    }

    #[test]
    fn a_result_from_before_the_last_change_is_no_evidence() {
        let run = |last: Value| {
            let mut h = Harness::new();
            let sleep = if cfg!(windows) {
                "Start-Sleep -Milliseconds 50"
            } else {
                "sleep 0.05"
            };
            let mut model = Citing::new(
                json!([
                    call("write_file", json!({"path": "done.txt", "content": "one"})),
                    call("shell", json!({"command": "echo tested on the server"})),
                    call("shell", json!({"command": sleep})),
                    last,
                    call("finish", json!({"summary": "tested"})),
                ]),
                "echo tested on the server",
            );
            let report = h.start(&mut model, server_goal(), settings());
            let listed = model.audits[0].messages[0].text();
            (
                matches!(report.outcome, Outcome::Verified { .. }),
                listed.contains("echo tested on the server"),
            )
        };
        assert_eq!(
            run(call("read_file", json!({"path": "done.txt"}))),
            (true, true)
        );
        // The same run with an edit after the test: the test has to be run again.
        let edit = call("write_file", json!({"path": "done.txt", "content": "two"}));
        assert_eq!(run(edit), (false, false));
    }

    #[test]
    fn checks_that_already_pass_do_not_end_a_run_that_was_asked_for_more() {
        let mut h = Harness::new();
        fs_write(&h.path("done.txt"), "old");
        let mut model = script(json!([
            audit([json!({"id": 1, "met": true, "evidence": ["C1"]})]),
            call("shell", json!({"command": "echo sv_allowcslua is 0"})),
            call("finish", json!({"summary": "now it is"})),
            audit_passes(),
        ]));
        let report = h.start(&mut model, server_goal(), settings());
        assert!(
            matches!(&report.outcome, Outcome::Verified { summary } if summary == "now it is"),
            "{report:?}"
        );
        let told = user_texts(&model, 1).join("\n");
        assert!(told.contains("Every check passes, but"), "{told}");
    }

    #[test]
    fn a_claim_cut_off_before_its_audit_is_audited_when_the_run_resumes() {
        let mut h = Harness::new();
        let mut model = script(json!([]));
        let goal = GoalContract::new("create done.txt", 20, 600);
        h.start(&mut model, goal, settings());
        // As if the process had died right after the model called finish.
        h.tasks.record_claim("run-1", 1, 1, "I made it").unwrap();
        let report = h.resume(&mut script(json!([])), None);
        assert_needs_review(&report, "I made it");
        assert!(h.tasks.open_claim("run-1").unwrap().is_none());
        let run = h.tasks.run("run-1").unwrap().unwrap();
        assert_eq!(run.status, RunStatus::NeedsReview);
        assert_eq!(ledger(&h), [RequirementStatus::Open]);

        // Resumed again with nothing said, it is carried on with what was left.
        let mut model = script(json!([]));
        h.resume(&mut model, None);
        let told = user_texts(&model, 0).join("\n");
        assert!(told.contains("after it ended as needs_review"), "{told}");
        assert!(told.contains("What was left for the person"), "{told}");
    }

    #[test]
    fn the_person_can_accept_a_run_without_proof_and_the_ledger_says_so() {
        let mut h = Harness::new();
        let mut model = script(json!([call("finish", json!({"summary": "looks right"}))]));
        let goal = GoalContract::new("create done.txt", 20, 600);
        let report = h.start(&mut model, goal, in_run_dir(&h));
        assert_needs_review(&report, "looks right");
        let dir = h.path("rd");
        let accept = |h: &mut Harness| crate::accept_run(&mut h.tasks, &mut h.log, "run-1", &dir);

        let live = inbox::mark_live(Some(&dir));
        let error = accept(&mut h).unwrap_err().to_string();
        assert!(error.contains("running right now"), "{error}");
        drop(live);

        let before = replay(h.log.events(), &Message::system("")).elapsed;
        let open = accept(&mut h).unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(ledger(&h), [RequirementStatus::Accepted]);
        let run = h.tasks.run("run-1").unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Finished);
        assert!(run.detail.unwrap().starts_with("Accepted by the person."));
        let ended = h.events(EventKind::RunEnded);
        assert_eq!(ended.len(), 2);
        assert_eq!(ended[1]["end"], "finished");
        assert_eq!(ended[1]["accepted_by"], "person");
        assert_eq!(ended[1]["steps"], ended[0]["steps"]);
        // Deciding later does not use up the run's time.
        assert_eq!(replay(h.log.events(), &Message::system("")).elapsed, before);
        assert!(accept(&mut h).is_err());
    }

    fn two_checks_with_one_newly_broken(final_call: &str) -> Vec<(u64, String, bool)> {
        let mut h = Harness::new();
        fs_write(&h.path("a.txt"), "a");
        let mut contract = GoalContract::new("both files must exist", 20, 600);
        contract.add_command(path_exists_check("a.txt"), 0);
        contract.add_command(path_exists_check("b.txt"), 0);
        let mut model = script(json!([
            call("shell", json!({"command": swap_check_files()})),
            call(final_call, json!({"summary": "both done"})),
        ]));
        h.start(&mut model, contract, settings());
        h.events(EventKind::Verification)
            .into_iter()
            .map(|event| {
                (
                    event["task"].as_u64().unwrap(),
                    event["trigger"].as_str().unwrap().to_string(),
                    event["passed"] == true,
                )
            })
            .collect()
    }

    #[test]
    fn finish_reruns_a_previously_verified_check() {
        let checks = two_checks_with_one_newly_broken("finish");
        assert_eq!(
            checks,
            vec![
                (1, "start".into(), true),
                (2, "start".into(), false),
                (1, "claim".into(), false),
                (2, "claim".into(), true),
            ]
        );
    }

    #[test]
    fn explicit_verify_reruns_a_previously_verified_check() {
        let checks = two_checks_with_one_newly_broken("verify");
        assert_eq!(
            checks,
            vec![
                (1, "start".into(), true),
                (2, "start".into(), false),
                (1, "tool".into(), false),
                (2, "tool".into(), true),
            ]
        );
    }

    #[test]
    fn a_check_that_could_change_goals_db_is_not_run_and_fails() {
        let mut h = Harness::new();
        for dir in ["state", "work"] {
            std::fs::create_dir(h.path(dir)).unwrap();
        }
        fs_write(&h.path("state/goals.db"), "keep");
        h.ctx.workdir = h.path("work");
        h.ctx.state_dir = Some(h.path("state"));
        let goals = h.path("state/goals.db");
        let mut contract = GoalContract::new("tamper", 1, 600);
        contract.add_command(format!("echo x > '{}'", goals.display()), 0);
        contract.add_command("echo x > ../state/goals.db", 0);
        // Looking is fine, and so is a check that has nothing to do with the state.
        let reader = if cfg!(windows) { "Get-Content" } else { "cat" };
        contract.add_command(format!("{reader} '{}'", goals.display()), 0);
        contract.add_command("exit 0", 0);
        let mut model = script(json!([call("verify", json!({}))]));
        h.start(&mut model, contract, settings());
        assert_eq!(std::fs::read_to_string(&goals).unwrap(), "keep");
        let start: Vec<bool> = h
            .events(EventKind::Verification)
            .into_iter()
            .filter(|event| event["trigger"] == "start")
            .map(|event| event["passed"] == true)
            .collect();
        assert_eq!(start, [false, false, true, true]);
    }

    fn desktop_settings() -> DesktopSettings {
        DesktopSettings::new(makingrest_control::Scope {
            approvals: vec![makingrest_control::Approval::Title("helper".into())],
            allow_control: true,
            ..Default::default()
        })
    }

    /// Passes when the helper's field holds the expected text, the way a real judge
    /// would read it off the screenshot.
    struct FieldJudge {
        fake: makingrest_control::FakeDesktop,
        want: &'static str,
    }

    impl VisualJudge for FieldJudge {
        fn name(&self) -> &str {
            "field judge"
        }

        fn judge(
            &mut self,
            _frame: &Frame,
            _description: &str,
        ) -> Result<makingrest_perception::JudgeVerdict, makingrest_perception::PerceptionError>
        {
            let text = self.fake.text_of(1);
            Ok(makingrest_perception::JudgeVerdict {
                passed: text == self.want,
                reason: format!("the field reads {text:?}"),
            })
        }
    }

    fn fake_session(dir: &Path) -> (DesktopSession, makingrest_control::FakeDesktop) {
        use makingrest_control::{FakeDesktop, FakeWindow};
        use makingrest_perception::Rect;
        let fake = FakeDesktop::new(vec![
            FakeWindow::new(1, "MakingRest Helper", Rect::new(100, 100, 400, 300)),
            FakeWindow::new(2, "Mail", Rect::new(600, 100, 400, 300)),
        ]);
        let session = DesktopSession::new(
            Box::new(fake.clone()),
            desktop_settings(),
            StopSignal::new(),
            dir.join("screens"),
            dir,
            true,
        );
        (session, fake)
    }

    #[test]
    fn a_failed_batch_shows_the_model_the_window_and_memory_keeps_only_the_error() {
        let mut h = Harness::new();
        let (mut desktop, fake) = fake_session(h.dir.path());
        let mut judge = FieldJudge {
            fake: fake.clone(),
            want: "MakingRest",
        };
        let mut contract = GoalContract::new("type MakingRest into the helper", 20, 600);
        contract.add_visual("the text field reads MakingRest");
        let mut model = script(json!([
            call(
                "desktop_batch",
                json!({"actions": [
                    {"tool": "type_text", "arguments": {"text": "Making"}},
                    {"tool": "wait_for_screen", "arguments": {"text": "ready", "timeout_ms": 300}},
                ]})
            ),
            call("type_text", json!({"text": "Rest"})),
            call("finish", json!({"summary": "typed it"})),
            audit_passes(),
        ]));
        let report = h.start_on_desktop(&mut model, contract, &mut desktop, &mut judge);
        assert!(matches!(report.outcome, Outcome::Verified { .. }));
        // The picture is in the very next request, with the error in the call's result.
        let next = &model.requests()[1];
        assert!(next.messages.last().unwrap().has_images());
        let results = h.events(EventKind::ToolResult);
        assert_eq!(results[0]["ok"], false);
        assert!(results[0]["screenshot"].is_string());
        let content = results[0]["content"].as_str().unwrap();
        let error = crate::desktop::error_part(content);
        assert!(error.contains("FAILED: timed out") && error.len() < content.len());
        // What was on the screen is no part of what went wrong.
        let records = h.memory.records_for_run("run-1").unwrap();
        let kept = format!("{records:?}");
        assert!(kept.contains("did not come within"), "{kept}");
        assert!(!kept.contains("when last captured"), "{kept}");
    }

    #[test]
    fn a_tracking_requirement_shows_the_audit_the_recording_itself() {
        const ESP: &str = "This is a previous cheat for my game that needs to be fixed, im having esp issues not attaching to players";
        for (goal, pictured) in [(ESP, true), ("create done.txt", false)] {
            let requirements = makingrest_goal::derive_requirements(goal);
            assert_eq!(
                requirements
                    .iter()
                    .any(|r| r.proof == Proof::VisualTracking),
                pictured,
                "{requirements:?}"
            );
            assert!(!requirements.iter().any(|r| r.proof == Proof::Screenshot));
            let mut h = Harness::new();
            let (mut desktop, fake) = fake_session(h.dir.path());
            let mut judge = FieldJudge { fake, want: "x" };
            let mut model = script(json!([
                call("record_screen", json!({})),
                call("screenshot", json!({})),
                call(
                    "finish",
                    json!({"summary": "the boxes keep to the players"})
                ),
                audit_passes(),
            ]));
            h.start_on_desktop(
                &mut model,
                GoalContract::new(goal, 20, 600),
                &mut desktop,
                &mut judge,
            );
            let recording = h
                .log
                .events()
                .iter()
                .find(|e| e.kind == EventKind::ToolResult && e.data["name"] == "record_screen")
                .unwrap()
                .clone();
            assert_eq!(recording.data["ok"], true, "{:?}", recording.data);
            assert_eq!(recording.data["frames_at_ms"].as_array().unwrap().len(), 4);
            let file = recording.data["screenshot"].as_str().unwrap();
            let url = png_data_url(&std::fs::read(file).unwrap());

            let audit = model
                .requests()
                .iter()
                .find(|r| r.messages[0].text().starts_with(finish_audit::AUDIT_MARK))
                .unwrap_or_else(|| panic!("{goal}: no audit"));
            let parts = &audit.messages[0].content;
            let images: Vec<&String> = parts
                .iter()
                .filter_map(|p| match p {
                    ContentPart::ImageUrl(u) => Some(u),
                    _ => None,
                })
                .collect();
            if !pictured {
                // Nothing the goal asks for is judged from a picture.
                assert!(images.is_empty(), "{goal}");
                continue;
            }
            // The recording's own picture, under its label, not only its listing.
            let label = format!("The picture of [E{}]:", recording.seq);
            let at = parts
                .iter()
                .position(|p| matches!(p, ContentPart::Text(t) if *t == label))
                .unwrap_or_else(|| panic!("{label} in {parts:?}"));
            assert!(
                matches!(&parts[at + 1], ContentPart::ImageUrl(u) if *u == url),
                "the recording's picture follows its label"
            );
            assert!(images.len() <= AUDIT_PICTURES, "{}", images.len());
        }
    }

    #[test]
    fn only_the_dma_overlay_recording_reaches_the_audit_as_tracking_proof() {
        use makingrest_control::{FakeDesktop, FakeWindow};
        use makingrest_perception::Rect;
        const ESP: &str = "This is a previous cheat for my game that needs to be fixed, im having esp issues not attaching to players";
        for (args, tracking) in [(json!({}), true), (json!({"screen": "game"}), false)] {
            let mut h = Harness::new();
            let game = FakeDesktop::new(vec![FakeWindow::new(
                1,
                "MakingRest Helper",
                Rect::new(100, 100, 400, 300),
            )])
            .paired();
            let here = FakeDesktop::new(vec![FakeWindow::new(
                5,
                "Helper overlay",
                Rect::new(100, 100, 400, 300),
            )]);
            let mut desktop = DesktopSession::new(
                Box::new(game.clone()),
                desktop_settings(),
                StopSignal::new(),
                h.dir.path().join("screens"),
                h.dir.path(),
                true,
            )
            .with_overlay_screen(Box::new(here.clone()));
            let mut judge = FieldJudge {
                fake: game.clone(),
                want: "x",
            };
            let mut model = script(json!([
                call("record_screen", args.clone()),
                call(
                    "finish",
                    json!({"summary": "the boxes keep to the players"})
                ),
                audit_passes(),
            ]));
            h.start_on_desktop(
                &mut model,
                GoalContract::new(ESP, 20, 600),
                &mut desktop,
                &mut judge,
            );
            let recording = h
                .log
                .events()
                .iter()
                .find(|e| e.kind == EventKind::ToolResult && e.data["name"] == "record_screen")
                .unwrap()
                .clone();
            assert_eq!(recording.data["ok"], true, "{:?}", recording.data);
            // Each was made on the machine it was asked of.
            let (machine, local, remote) = if tracking {
                (crate::desktop::LOCAL, 4, 0)
            } else {
                (crate::desktop::PAIRED, 0, 4)
            };
            assert_eq!(recording.data["machine"], machine, "{args}");
            assert_eq!(
                (here.captures(), game.captures()),
                (local, remote),
                "{args}"
            );
            assert_eq!(game.recordings(), u32::from(!tracking), "{args}");

            let audit = model
                .requests()
                .iter()
                .find(|r| r.messages[0].text().starts_with(finish_audit::AUDIT_MARK))
                .unwrap_or_else(|| panic!("{args}: no audit"));
            let text = audit.messages[0].text();
            let label = format!("[E{}] ", recording.seq);
            if tracking {
                assert!(
                    text.contains(&format!("{label}timed screen recording:")),
                    "{text}"
                );
            } else {
                // The game machine shows no overlay drawn on this one: a plain look at
                // the screen, never timed tracking evidence.
                assert!(text.contains(&format!("{label}screen:")), "{text}");
                assert!(!text.contains("] timed screen recording:"), "{text}");
            }
        }
    }

    #[test]
    fn a_desktop_run_types_into_the_window_and_a_visual_check_confirms_it() {
        let mut h = Harness::new();
        let (mut desktop, fake) = fake_session(h.dir.path());
        let mut judge = FieldJudge {
            fake: fake.clone(),
            want: "MakingRest",
        };
        let mut contract = GoalContract::new("type MakingRest into the helper", 20, 600);
        contract.add_visual("the text field reads MakingRest");
        let mut model = script(json!([
            call("screenshot", json!({})),
            call("ui_tree", json!({"find": "text"})),
            call("type_text", json!({"element": "e2", "text": "MakingRest"})),
            // Outside the approved window: refused, and the refusal is logged.
            call("click", json!({"x": 5000, "y": 5000})),
            call("finish", json!({"summary": "typed it"})),
            audit_passes(),
        ]));
        let report = h.start_on_desktop(&mut model, contract, &mut desktop, &mut judge);
        assert_eq!(
            report.outcome,
            Outcome::Verified {
                summary: "typed it".into()
            }
        );
        assert_eq!(fake.text_of(1), "MakingRest");
        assert_eq!(fake.text_of(2), "");

        let checks = h.events(EventKind::Verification);
        let passed: Vec<bool> = checks.iter().map(|c| c["passed"] == true).collect();
        assert_eq!(passed, vec![false, true]);
        assert!(checks[1]["visual"]["screen_hash"].is_string());

        let desktop_events = h.events(EventKind::Desktop);
        assert!(
            desktop_events
                .iter()
                .any(|e| e["tool"] == "type_text" && e["ok"] == true)
        );
        assert!(desktop_events.iter().any(|e| e["refused"] == true));

        // The screenshot went to the model in the next message, and its file was logged.
        let second = &model.requests()[1];
        assert!(second.messages.iter().any(|m| m.has_images()));
        let shown = h.events(EventKind::UserMessage);
        assert!(shown.iter().any(|e| e["image_files"].is_array()));

        // The step that typed carries the screen hash as evidence.
        let records = h.memory.records_for_run("run-1").unwrap();
        assert!(records.iter().any(|r| {
            r.body
                .evidence
                .iter()
                .any(|e| matches!(e, Evidence::ScreenshotHash(_)))
        }));
    }

    #[test]
    fn the_stop_switch_ends_the_run_before_the_next_step() {
        let mut h = Harness::new();
        let (mut desktop, fake) = fake_session(h.dir.path());
        let mut judge = FieldJudge {
            fake: fake.clone(),
            want: "never",
        };
        let mut contract = GoalContract::new("type forever", 20, 600);
        contract.add_visual("the text field reads never");
        desktop.stop_signal().request();
        let mut model = script(json!([call("type_text", json!({"text": "x"}))]));
        let report = h.start_on_desktop(&mut model, contract, &mut desktop, &mut judge);
        assert!(matches!(report.outcome, Outcome::Stopped { .. }));
        assert!(fake.actions().is_empty());
        assert!(model.requests().is_empty());
    }

    #[test]
    fn a_reply_cut_off_at_the_token_limit_does_not_run_its_calls() {
        let mut h = Harness::new();
        let mut model = script(json!([
            {
                "tool_calls": [{"name": "write_file", "arguments": {"path": "half.txt", "content": "cut"}}],
                "finish_reason": "max_tokens"
            },
            call("finish", json!({"summary": "done"})),
        ]));
        let report = h.start(&mut model, GoalContract::new("write", 5, 60), settings());
        assert!(matches!(report.outcome, Outcome::NeedsReview { .. }));
        assert!(!h.path("half.txt").exists());
        let results = h.events(EventKind::ToolResult);
        assert_eq!(results[0]["truncated"], true);
        assert!(
            user_texts(&model, 1)
                .iter()
                .any(|t| t.contains("cut off at the output token limit"))
        );
    }

    /// A scripted model that can raise its output limit, and keeps the limit each request
    /// went out with.
    struct Capped {
        inner: FakeModel,
        limit: Option<u32>,
        sent: Vec<Option<u32>>,
    }

    impl Capped {
        fn new(steps: Vec<Value>) -> Self {
            Self {
                inner: script(Value::Array(steps)),
                limit: None,
                sent: vec![],
            }
        }
    }

    impl ModelProvider for Capped {
        fn name(&self) -> &str {
            "capped"
        }
        fn capabilities(&self) -> makingrest_models::Capabilities {
            self.inner.capabilities()
        }
        fn complete(
            &mut self,
            request: &ModelRequest,
        ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
            self.sent.push(self.limit);
            self.inner.complete(request)
        }
        fn raise_output_limit(&mut self, _: &makingrest_models::ModelResponse) -> Option<u32> {
            self.limit = Some(self.limit.map_or(32_768, |limit| limit * 2));
            self.limit
        }
    }

    fn cut_off_write(file: &str) -> Value {
        json!({
            "tool_calls": [{"name": "write_file", "arguments": {"path": file, "content": "cut"}}],
            "finish_reason": "length"
        })
    }

    fn assert_repeated_truncation(report: &SupervisedReport) {
        assert!(
            matches!(&report.outcome, Outcome::ModelFailed { message }
                if message.contains("2 replies in a row were cut off at the output token limit")),
            "{report:?}"
        );
    }

    #[test]
    fn repeated_cut_off_tool_calls_get_one_adjusted_retry_and_never_run() {
        let mut h = Harness::new();
        let files = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];
        let mut model = Capped::new(files.iter().map(|f| cut_off_write(f)).collect());
        let report = h.start(&mut model, GoalContract::new("write", 50, 60), settings());

        assert_repeated_truncation(&report);
        assert_eq!(
            model.sent,
            [None, Some(32_768)],
            "one retry, with more room"
        );
        let asked = model.inner.requests();
        assert_eq!(asked.len(), 2);
        assert_ne!(asked[0], asked[1]);
        assert!(user_texts(&model.inner, 1).iter().any(|t| t == TRUNCATED));
        for file in files {
            assert!(!h.path(file).exists(), "{file} was written");
        }
        // Both calls are answered, so the conversation is valid when the run resumes.
        let results = h.events(EventKind::ToolResult);
        assert_eq!(results.len(), 2);
        assert!(
            results
                .iter()
                .all(|r| r["truncated"] == true && r["ok"] == false)
        );
        let retrying: Vec<bool> = h
            .events(EventKind::ModelError)
            .iter()
            .map(|e| e["retrying"] == true)
            .collect();
        assert_eq!(retrying, [true, false]);
    }

    #[test]
    fn repeated_replies_that_are_all_thinking_get_one_adjusted_retry() {
        let mut h = Harness::new();
        let thinking = json!({"reasoning": "Let me see.", "finish_reason": "length"});
        let mut model = Capped::new(vec![thinking; 5]);
        let report = h.start(&mut model, GoalContract::new("write", 50, 60), settings());
        assert_repeated_truncation(&report);
        assert_eq!(model.sent, [None, Some(32_768)]);
        let asked = model.inner.requests();
        assert_ne!(asked[0], asked[1]);
    }

    #[test]
    fn a_whole_reply_between_cut_off_ones_starts_the_count_again() {
        let mut h = Harness::new();
        let whole = |file: &str| call("write_file", json!({"path": file, "content": "whole"}));
        let mut model = Capped::new(vec![
            cut_off_write("cut1.txt"),
            whole("one.txt"),
            cut_off_write("cut2.txt"),
            whole("two.txt"),
            call("finish", json!({"summary": "done"})),
        ]);
        let report = h.start(&mut model, GoalContract::new("write", 50, 60), settings());
        assert_needs_review(&report, "done");
        assert!(h.path("one.txt").exists() && h.path("two.txt").exists());
        assert!(!h.path("cut1.txt").exists() && !h.path("cut2.txt").exists());
    }

    #[test]
    fn a_refused_reply_ends_the_run_without_running_its_calls() {
        let mut h = Harness::new();
        let mut model = script(json!([
            {
                "tool_calls": [{"name": "write_file", "arguments": {"path": "no.txt", "content": "x"}}],
                "finish_reason": "refusal"
            },
        ]));
        let report = h.start(&mut model, GoalContract::new("write", 5, 60), settings());
        assert!(
            matches!(&report.outcome, Outcome::ModelFailed { message } if message.contains("declined")),
            "{report:?}"
        );
        assert!(!h.path("no.txt").exists());
        assert_eq!(h.events(EventKind::ToolResult).len(), 1);
    }

    #[test]
    fn a_run_without_checks_ends_on_finish() {
        let mut h = Harness::new();
        let mut model = script(json!([call("finish", json!({"summary": "nothing to do"}))]));
        let report = h.start(&mut model, GoalContract::new("say hi", 5, 60), settings());
        assert_needs_review(&report, "nothing to do");
        assert!(h.events(EventKind::Verification).is_empty());
    }

    #[test]
    fn the_memory_note_description_lists_every_valid_kind_and_topic() {
        let specs = runtime_specs(false);
        let note = specs.iter().find(|s| s.name == NOTE_TOOL).unwrap();
        for field in ["kind", "topic"] {
            let values: Vec<&str> = note.parameters["properties"][field]["enum"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            let listed = format!("Valid `{field}` values: {}.", values.join(", "));
            assert!(note.description.contains(&listed), "{}", note.description);
        }
        let kinds = &note.parameters["properties"]["kind"];
        assert!(
            kinds["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("scratch"))
        );
        assert!(kinds["description"].as_str().unwrap().contains("scratch: "));
        let text = note.parameters["properties"]["text"]["description"].as_str();
        assert!(text.unwrap().contains("at most 240 characters"));
    }

    /// Every kind the tool offers is one it takes, and scratch notes keep their limits.
    #[test]
    fn every_offered_note_kind_is_accepted_and_long_scratch_is_refused() {
        let kinds = runtime_specs(false)[0].parameters["properties"]["kind"]["enum"].clone();
        let mut steps: Vec<Value> = kinds
            .as_array()
            .unwrap()
            .iter()
            .map(|kind| {
                let text = format!(
                    "the {} build needs the x64 toolchain",
                    kind.as_str().unwrap()
                );
                call("memory_note", json!({"kind": kind, "text": text}))
            })
            .collect();
        let offered = steps.len();
        let scratch = |text: String| call("memory_note", json!({"kind": "scratch", "text": text}));
        steps.push(scratch("x".repeat(241)));
        for i in 0..12 {
            steps.push(scratch(format!("{i:02} {}", "y".repeat(237))));
        }
        steps.push(call("finish", json!({"summary": "noted"})));
        let mut h = Harness::new();
        let mut model = script(Value::Array(steps));
        h.start(
            &mut model,
            GoalContract::new("take notes", 30, 60),
            settings(),
        );
        let results = h.events(EventKind::ToolResult);
        for result in &results[..offered] {
            assert_eq!(result["ok"], true, "{result}");
        }
        assert_eq!(results[offered]["ok"], false);
        let refused = results[offered]["content"].as_str().unwrap();
        assert!(refused.contains("at most 240 characters"), "{refused}");
        assert!(refused.contains("2 or more shorter notes"), "{refused}");
        let last = results[offered + 12]["content"].as_str().unwrap();
        assert!(last.contains("dropped to make room"), "{last}");
    }

    #[test]
    fn memory_notes_are_saved_with_the_model_as_source() {
        let mut h = Harness::new();
        let mut model = script(json!([
            call(
                "memory_note",
                json!({"kind": "fact", "text": "This project builds with make."})
            ),
            call("memory_note", json!({"kind": "rumor", "text": "x"})),
            call("finish", json!({"summary": "noted"})),
        ]));
        h.start(
            &mut model,
            GoalContract::new("take notes", 5, 60),
            settings(),
        );
        let notes = h.memory.records_for_run("run-1").unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].body.source, Source::Model);
        assert_eq!(notes[0].body.scope, Scope::Project("test".into()));
        let results = h.events(EventKind::ToolResult);
        assert_eq!(results[1]["ok"], false);
    }

    #[test]
    fn a_stuck_run_climbs_the_ladder_forbids_a_repeat_and_stops() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("make the check pass", 300, 600);
        contract.add_command("exit 1", 0);
        let mut steps = Vec::new();
        for _ in 0..100 {
            steps.push(call(
                "write_file",
                json!({"path": "flag.txt", "content": "try"}),
            ));
            steps.push(call("verify", json!({})));
        }
        let mut model = script(Value::Array(steps));
        let report = h.start(&mut model, contract, settings());
        let Outcome::Stuck { report: text } = &report.outcome else {
            panic!("expected stuck, got {:?}", report.outcome);
        };
        assert!(text.contains("makingrest resume --run run-1"), "{text}");

        let rungs: Vec<&str> = h
            .events(EventKind::Stuck)
            .iter()
            .map(|e| e["rung"].as_str().unwrap())
            .collect();
        assert_eq!(
            rungs,
            vec![
                "consult",
                "forbid",
                "try_another",
                "try_another",
                "fresh_context",
                "rollback",
                "stop"
            ]
        );
        let refused = h
            .events(EventKind::ToolResult)
            .iter()
            .filter(|r| r["refused"] == true)
            .count();
        assert!(
            refused > 0,
            "the confident failed attempt should be refused"
        );
        // The fresh start happened, and getting stuck again afterwards was recorded.
        assert!(
            h.events(EventKind::Compaction)
                .iter()
                .any(|c| c["reason"] == "fresh_context")
        );
        assert!(
            h.events(EventKind::Memory)
                .iter()
                .any(|m| m["action"] == "path_failed")
        );
    }

    #[test]
    fn compaction_keeps_the_goal_and_the_thrash_guard_stops_the_run() {
        let mut h = Harness::new();
        let filler: String = (0..800).map(|i| format!("filler line {i}\n")).collect();
        fs_write(&h.path("big.txt"), &filler);
        let goal = "read big.txt and keep this exact goal sentence";
        let mut steps = Vec::new();
        // A different window each time, so no read is answered as unchanged.
        for i in 0..10 {
            steps.push(call(
                "read_file",
                json!({"path": "big.txt", "offset": i + 1}),
            ));
        }
        let mut model = script(Value::Array(steps));
        let mut tight = settings();
        // Room for the prompt and the brief, but not for the file as well.
        let base = estimate_request(
            &[
                Message::system(supervised_system_prompt(&h.ctx.workdir)),
                Message::user(goal),
            ],
            &[h.tools.specs(), runtime_specs(false)].concat(),
        );
        tight.compact_at_tokens = base + 1_000;
        let report = h.start(&mut model, GoalContract::new(goal, 10, 600), tight);

        let compactions = h.events(EventKind::Compaction);
        assert!(compactions.len() >= 2, "{compactions:?}");
        for c in &compactions {
            assert_eq!(c["reason"], "token_limit");
            assert!(c["messages"][0].as_str().unwrap().contains(goal));
        }
        // The model saw the goal again in the first request after a compaction.
        let after = &model.requests()[2];
        assert!(after.messages[1].text().contains(goal));
        assert!(matches!(report.outcome, Outcome::ContextExhausted { .. }));
    }

    #[test]
    fn a_compaction_brief_lists_only_the_most_recent_failures() {
        let mut h = Harness::new();
        let filler: String = (0..800).map(|i| format!("filler line {i}\n")).collect();
        fs_write(&h.path("big.txt"), &filler);
        let goal = "keep going after many distinct failures";
        let mut steps = Vec::new();
        for i in 0..30 {
            steps.push(call(
                "shell",
                json!({"command": format!("echo distinct failure number {i} && exit 3")}),
            ));
        }
        for _ in 0..4 {
            steps.push(call("read_file", json!({"path": "big.txt"})));
        }
        let mut model = script(Value::Array(steps));
        let mut tight = settings();
        let base = estimate_request(
            &[
                Message::system(supervised_system_prompt(&h.ctx.workdir)),
                Message::user(goal),
            ],
            &[h.tools.specs(), runtime_specs(false)].concat(),
        );
        tight.compact_at_tokens = base + 3_000;
        h.start(&mut model, GoalContract::new(goal, 40, 600), tight);

        let compactions = h.events(EventKind::Compaction);
        let last = compactions.last().expect("a compaction happened");
        let brief = last["messages"][0].as_str().unwrap();
        let listed = brief.matches("\n- `").count();
        assert!(
            listed <= BRIEF_FAILURES,
            "{listed} failures listed:\n{brief}"
        );
        assert!(brief.contains("older failures are not listed"), "{brief}");
        assert!(brief.contains("distinct failure number 29"), "{brief}");
    }

    fn fs_write(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn a_third_identical_attempt_is_refused_before_it_runs() {
        let mut h = Harness::new();
        // No checks, so the run ends on the model's own finish and nothing else can.
        let contract = GoalContract::new("get something done", 40, 600);
        let same = call("shell", json!({"command": "exit 3"}));
        let mut steps = vec![same.clone(), same.clone(), same.clone(), same.clone()];
        steps.push(call("finish", json!({"summary": "gave up"})));
        let mut model = script(Value::Array(steps));
        let report = h.start(&mut model, contract, settings());
        assert_needs_review(&report, "gave up");

        // The third identical attempt was refused, and the fourth was too.
        let refused: Vec<&Value> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["refused"] == true && r["repeat"] == true)
            .collect();
        assert_eq!(refused.len(), 2, "{refused:?}");
        assert!(
            refused[0]["content"]
                .as_str()
                .unwrap()
                .contains("tried 2 times"),
            "{:?}",
            refused[0]
        );
        // Only the first two attempts ran, so the shell was not started a third time.
        let ran = h
            .events(EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["name"] == "shell" && r["refused"] != true)
            .count();
        assert_eq!(ran, 2);
        // The refusal is in the log, so a person can see why the run was held back.
        assert!(
            h.events(EventKind::Memory)
                .iter()
                .any(|m| m["action"] == "repeat_refused")
        );
    }

    /// A command that is a heap probe by its text and prints that the read failed.
    fn heap_probe(what: &str, addr: u32) -> Value {
        call(
            "shell",
            json!({"command": format!(
                "echo 'ReadProcessMemory {what} {addr:#x}: no candidate'; exit 3"
            )}),
        )
    }

    fn finish(summary: &str) -> Value {
        call("finish", json!({"summary": summary}))
    }

    impl Harness {
        /// The shell calls that ran, and the results of those refused as visual guesses,
        /// in the planner's log or in executor `number`'s.
        fn visual_probes(&self, number: Option<u32>) -> (usize, Vec<Value>) {
            let results: Vec<Value> = match number {
                None => self
                    .events(EventKind::ToolResult)
                    .into_iter()
                    .cloned()
                    .collect(),
                Some(number) => self
                    .log
                    .events()
                    .iter()
                    .filter_map(delegate::unwrap)
                    .filter(|(n, e)| *n == number && e.kind == EventKind::ToolResult)
                    .map(|(_, e)| e.data)
                    .collect(),
            };
            let shell = results.into_iter().filter(|r| r["name"] == "shell");
            let (refused, ran): (Vec<Value>, Vec<Value>) =
                shell.partition(|r| r["visual_probe"] == true);
            assert!(refused.iter().all(|r| r["refused"] == true));
            (ran.len(), refused)
        }
    }

    #[test]
    fn a_visual_goal_stops_guessing_camera_and_transform_offsets() {
        let mut h = Harness::new();
        let mut steps: Vec<Value> = (0x10..0x13).map(|a| heap_probe("camera", a)).collect();
        steps.push(heap_probe("transform", 0x20));
        // The camera is used up. The transform has two guesses left, then none.
        steps.push(heap_probe("camera", 0x13));
        steps.extend((0x21..0x24).map(|a| heap_probe("transform", a)));
        // Neither is a guess for a visual input.
        steps.push(call("shell", json!({"command": "echo camera"})));
        steps.push(heap_probe("health", 0x30));
        steps.push(finish("DATA_MISSING"));
        let mut model = script(Value::Array(steps));
        h.start(
            &mut model,
            GoalContract::new("draw an ESP over the enemies", 40, 600),
            settings(),
        );

        let (ran, refused) = h.visual_probes(None);
        assert_eq!((ran, refused.len()), (8, 2), "{refused:?}");
        let said = |i: usize| refused[i]["content"].as_str().unwrap();
        assert!(said(0).starts_with("refused: DATA_MISSING for camera/view/projection."));
        assert!(said(1).starts_with("refused: DATA_MISSING for transform/world position."));
        let logged = h.events(EventKind::Memory);
        let logged = logged
            .iter()
            .filter(|m| m["action"] == "visual_probe_refused");
        assert_eq!(logged.count(), 2);
    }

    #[test]
    fn what_the_model_wrote_names_a_visual_probe_whose_command_does_not() {
        let mut h = Harness::new();
        let mut steps: Vec<Value> = (0x10..0x15).map(|a| heap_probe("value", a)).collect();
        for step in &mut steps {
            step["text"] = json!("Reading the view matrix.");
        }
        steps.push(finish("DATA_MISSING"));
        let mut model = script(Value::Array(steps));
        h.start(
            &mut model,
            GoalContract::new("draw an ESP over the enemies", 40, 600),
            settings(),
        );
        let (ran, refused) = h.visual_probes(None);
        assert_eq!((ran, refused.len()), (4, 1));
    }

    #[test]
    fn a_goal_that_is_not_visual_may_probe_the_camera_as_it_likes() {
        let mut h = Harness::new();
        let mut steps: Vec<Value> = (0x10..0x16).map(|a| heap_probe("camera", a)).collect();
        steps.push(finish("gave up"));
        let mut model = script(Value::Array(steps));
        h.start(
            &mut model,
            GoalContract::new("find where the save file is kept", 40, 600),
            settings(),
        );
        let (ran, refused) = h.visual_probes(None);
        assert_eq!((ran, refused.len()), (6, 0));
    }

    #[test]
    fn executors_share_the_failed_visual_probes_until_a_step_names_another_way() {
        let mut h = Harness::new();
        let plan = |titles: &[&str]| {
            let steps: Vec<Value> = titles.iter().map(|t| json!({"title": t})).collect();
            call("update_plan", json!({"steps": steps}))
        };
        let hand_out = |task: &str| call("delegate", json!({"task": task, "step": 1}));
        const HEAP: &str = "Find the camera on the heap";
        const ENGINE: &str = "Resolve the camera through il2cpp";
        let mut planner = script(json!([
            plan(&[HEAP]),
            hand_out("Find the camera by its offsets."),
            // Neither a trivial step nor one for another area opens the camera.
            plan(&[HEAP, "Update the README"]),
            plan(&[HEAP, "Resolve the transforms through il2cpp"]),
            hand_out("Look for the view matrix once more."),
            plan(&[ENGINE]),
            hand_out("Resolve the main camera from metadata."),
        ]));
        let mut steps: Vec<Value> = (0x10..0x15).map(|a| heap_probe("camera", a)).collect();
        steps.push(finish("DATA_MISSING"));
        // A new executor starts with what the first one found.
        steps.push(heap_probe("camera", 0x20));
        steps.push(finish("DATA_MISSING"));
        // The new way gives three more guesses, and no more than that.
        steps.extend((0x30..0x35).map(|a| heap_probe("camera", a)));
        steps.push(finish("DATA_MISSING"));
        let mut executor = script(Value::Array(steps));
        // The planner's model gives out after the third handoff.
        h.start_planning(
            &mut planner,
            &mut executor,
            GoalContract::new("draw an ESP over the enemies", 40, 600),
        );

        let count = |h: &Harness, n: u32| {
            let (ran, refused) = h.visual_probes(Some(n));
            (ran, refused.len())
        };
        assert_eq!(count(&h, 1), (4, 1));
        assert_eq!(count(&h, 2), (0, 1));
        assert_eq!(count(&h, 3), (3, 2));
        // The planner's own record has all of it, for the next executor and a resume.
        let saved = h.tasks.run("run-1").unwrap().unwrap().state;
        let camera = &saved["stuck"]["visual"]["areas"]["camera"];
        assert_eq!(camera["failures"], 7, "{saved}");
        assert_eq!(camera["distinct"], 3);

        // Resumed, the same way in other words opens nothing, and another way does.
        let mut planner = script(json!([
            plan(&["Resolve the main camera from il2cpp metadata"]),
            hand_out("Read the camera from its static fields."),
            plan(&["Capture the view matrix from the constant buffer"]),
            hand_out("Capture what the renderer is given."),
            finish("DATA_MISSING"),
            audit_passes(),
        ]));
        let mut executor = script(json!([
            heap_probe("camera", 0x40),
            finish("DATA_MISSING"),
            heap_probe("camera", 0x50),
            finish("DATA_MISSING"),
        ]));
        let events = h.log.events().to_vec();
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        let mut s = settings();
        s.model_spec = Some("fake:planner.json".into());
        s.executor_spec = Some("fake:executor.json".into());
        resume_run(services, "run-1", &events, s, None, None).unwrap();
        assert_eq!(count(&h, 4), (0, 1));
        assert_eq!(count(&h, 5), (1, 0));
    }

    #[test]
    fn only_a_step_not_there_before_is_added() {
        let plan = |steps: Value| delegate::parse_plan(&json!({"steps": steps})).unwrap();
        let old = plan(json!([{"title": "Find it"}, {"title": "Draw it"}]));
        let added = |steps: Value| -> Vec<String> {
            let new = plan(steps);
            added_steps(&old, &new).map(|s| s.title.clone()).collect()
        };
        for same in [
            json!([{"title": "Find it"}, {"title": "Draw it"}]),
            json!([{"title": "Draw it"}, {"title": "Find it"}]),
            json!([{"title": "Find it", "status": "done"}, {"title": "Draw it"}]),
            json!([{"title": "Draw it", "owns": ["draw.rs"]}]),
            json!([{"title": "Resolve it", "status": "skipped"}]),
        ] {
            assert!(added(same.clone()).is_empty(), "{same}");
        }
        assert_eq!(
            added(json!([{"title": "Find it", "detail": "from metadata"}, {"title": "Draw it"}])),
            ["Find it"]
        );
        assert_eq!(
            added(json!([{"title": "Find it"}, {"title": "Resolve it"}])),
            ["Resolve it"]
        );
    }

    /// A stored game whose current target is `hash`. Returns its id.
    fn game_on(h: &mut Harness, name: &str, hash: &str) -> String {
        h.memory
            .re_upsert_target_linked(
                &ReTarget {
                    hash: hash.into(),
                    path: format!("C:\\Games\\{name}\\{name}.exe"),
                    kind: "pe".into(),
                    arch: Some("x86_64".into()),
                    size: 10,
                },
                None,
            )
            .unwrap()
            .game_id
            .unwrap()
    }

    /// A heap read of `what` at `addr`, as the guard sees it.
    fn visual_read(what: &str, addr: u32) -> crate::stuck::VisualProbe {
        let command = format!("echo 'ReadProcessMemory {what} {addr:#x}'");
        crate::stuck::VisualProbe::of("shell", &json!({ "command": command }), "").unwrap()
    }

    /// Fails reads of `what` at `addrs` in `guard`.
    fn fail_reads(guard: &mut crate::stuck::VisualGuard, what: &str, addrs: std::ops::Range<u32>) {
        for addr in addrs {
            guard.note(
                addr,
                &visual_read(what, addr),
                false,
                r#"{"code": "ReadFailed"}"#,
            );
        }
    }

    #[test]
    fn failed_visual_probes_keep_to_their_binary_across_resumes() {
        let mut h = Harness::new();
        let (a, b) = ("a1".repeat(32), "b2".repeat(32));
        let game_a = game_on(&mut h, "Alpha", &a);
        let game_b = game_on(&mut h, "Beta", &b);
        let goal = GoalContract::new("draw an ESP over the enemies", 40, 600);
        let mut steps: Vec<Value> = (0x10..0x14).map(|x| heap_probe("camera", x)).collect();
        steps.push(finish("DATA_MISSING"));
        let mut s = settings();
        s.game_id = Some(game_a.clone());
        h.start(&mut script(Value::Array(steps)), goal, s);
        let visual =
            |h: &Harness| h.tasks.run("run-1").unwrap().unwrap().state["stuck"]["visual"].clone();
        assert_eq!(visual(&h)["target"], a.as_str());
        assert_eq!(visual(&h)["areas"]["camera"]["distinct"], 4);

        // Each resume tries one more camera guess with a game selected.
        let resume = |h: &mut Harness, game: &str| {
            let mut model = script(json!([heap_probe("camera", 0x50), finish("DATA_MISSING")]));
            let events = h.log.events().to_vec();
            let services = Services {
                model: &mut model,
                tools: &h.tools,
                ctx: &h.ctx,
                log: &mut h.log,
                tasks: &mut h.tasks,
                memory: &mut h.memory,
                desktop: None,
                judge: None,
                reflector: None,
                stop: None,
                executor: None,
                planner: None,
                launcher: None,
            };
            let mut s = settings();
            s.game_id = Some(game.to_string());
            resume_run(services, "run-1", &events, s, None, None).unwrap();
            let (ran, refused) = h.visual_probes(None);
            (ran, refused.len())
        };
        // The same binary keeps what was rejected for it.
        assert_eq!(resume(&mut h, &game_a), (4, 1));
        assert_eq!(visual(&h)["target"], a.as_str());
        // Another one starts over, and the guess runs.
        assert_eq!(resume(&mut h, &game_b), (5, 1));
        assert_eq!(visual(&h)["target"], b.as_str());
        assert_eq!(visual(&h)["areas"]["camera"]["distinct"], 1);
        // What was rejected for A did not wait aside to come back with it.
        assert_eq!(resume(&mut h, &game_a), (6, 1));
        assert_eq!(visual(&h)["target"], a.as_str());
        assert_eq!(visual(&h)["areas"]["camera"]["distinct"], 1);
    }

    #[test]
    fn an_executor_keeps_its_planners_rejected_probes_only_for_the_same_binary() {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let (a, b) = ("a1".repeat(32), "b2".repeat(32));
        let game_a = game_on(&mut h, "Alpha", &a);
        let game_b = game_on(&mut h, "Beta", &b);
        const GOAL: &str = "draw an ESP over the enemies";
        // The planner's record, with the camera used up on A.
        let mut planner_guard = crate::stuck::VisualGuard::default();
        fail_reads(&mut planner_guard, "camera", 0x10..0x14);
        planner_guard.bind_target(Some(&a));
        let camera = visual_read("camera", 0x99);
        assert!(planner_guard.refusal(&camera).is_some());

        // An executor starts from it, as `start_run` seeds it, and runs on `game`.
        let executor = |h: &mut Harness, game: &str| {
            let mut setup = Setup::new(&dir);
            setup.goal = GOAL.into();
            setup.settings.game_id = Some(game.to_string());
            setup.settings.executor_of = Some(ExecutorOf {
                run: "planner".into(),
                number: 1,
                planner: None,
            });
            setup.state.stuck.visual = planner_guard.clone();
            setup.state.visual_seed = Some(planner_guard.clone());
            setup.with(h, |sup| sup.state.clone())
        };
        let same = executor(&mut h, &game_a);
        assert_eq!(same.stuck.visual, planner_guard);
        assert_eq!(same.visual_seed.as_ref(), Some(&planner_guard));
        let mut other = executor(&mut h, &game_b);
        assert_eq!(other.stuck.visual.target(), Some(b.as_str()));
        assert_eq!(other.stuck.visual.refusal(&camera), None);
        assert_eq!(other.visual_seed.as_ref(), Some(&other.stuck.visual));

        // What each found is taken in by the planner, on A, when its handoff ends.
        let contract = GoalContract::new(GOAL, 5, 60);
        for run in ["run-1", "child"] {
            h.tasks
                .create_run(run, &contract, &dir, "", "fake", &json!({}))
                .unwrap();
        }
        let absorbed = |h: &mut Harness, child: &RunState| {
            h.tasks
                .save_state("child", &serde_json::to_value(child).unwrap())
                .unwrap();
            let mut setup = Setup::new(&dir);
            setup.goal = GOAL.into();
            setup.planner = true;
            setup.settings.game_id = Some(game_a.clone());
            setup.state.stuck.visual = planner_guard.clone();
            setup.state.delegations = vec![Delegation {
                number: 1,
                run_id: "child".into(),
                ..Delegation::default()
            }];
            setup.with(h, |sup| {
                sup.finish_delegation(1, "DATA_MISSING", 3, TokenTotals::default())
                    .unwrap();
                sup.state.stuck.visual.clone()
            })
        };
        // On B, the entity list it gave up on stays out of A's record.
        fail_reads(&mut other.stuck.visual, "entity list", 0x40..0x43);
        let entities = visual_read("entity list", 0x99);
        assert_eq!(absorbed(&mut h, &other), planner_guard);
        // On A, it is added.
        let mut same = same;
        fail_reads(&mut same.stuck.visual, "entity list", 0x40..0x43);
        let merged = absorbed(&mut h, &same);
        assert_eq!(merged.target(), Some(a.as_str()));
        assert!(merged.refusal(&camera).is_some());
        assert!(merged.refusal(&entities).is_some());
    }

    #[test]
    fn a_command_refused_after_timeouts_may_still_start_in_the_background() {
        let mut h = Harness::new();
        let sleep = if cfg!(windows) {
            "Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let wait = call("shell", json!({"command": sleep, "timeout_secs": 1}));
        let mut model = script(json!([
            wait.clone(),
            wait.clone(),
            wait,
            call("shell", json!({"command": sleep, "background": true})),
            call("job_kill", json!({"job_id": "job-1"})),
            call("finish", json!({"summary": "started it"})),
        ]));
        h.start(
            &mut model,
            GoalContract::new("start the server", 20, 600),
            settings(),
        );
        let results = h.events(EventKind::ToolResult);
        for timed_out in &results[..2] {
            let said = timed_out["content"].as_str().unwrap();
            assert!(said.contains("timed out"), "{said}");
        }
        assert_eq!(results[2]["repeat"], true, "{:?}", results[2]);
        assert_eq!(results[3]["ok"], true, "{:?}", results[3]);
        assert!(results[3]["content"].as_str().unwrap().contains("job-1"));
        assert_eq!(results[4]["ok"], true, "{:?}", results[4]);
        // Neither the start nor the end of the job says the command works now.
        assert!(
            !h.events(EventKind::Memory)
                .iter()
                .any(|m| m["action"] == "failure_cleared" || m["action"] == "lesson_recorded")
        );
    }

    #[test]
    fn waiting_on_a_running_job_is_not_stuck_but_rereading_an_ended_one_is() {
        assert!(job_moved(
            "job-1 is still running after 9s\n\n(no new output)"
        ));
        assert!(job_moved(
            "job-1 ended with exit code 0\n\nstdout:\n(no new output)"
        ));
        assert!(!job_moved(
            "job-1 ended with exit code 0\n\n(no new output)"
        ));

        let mut h = Harness::new();
        let sleep = if cfg!(windows) {
            "Start-Sleep -Seconds 120"
        } else {
            "sleep 120"
        };
        let mut steps = vec![call("shell", json!({"command": sleep, "background": true}))];
        // Steps 2 to 10 wait on the running job with one repeated call.
        for _ in 2..=10 {
            steps.push(call("job_output", json!({"job_id": "job-1"})));
        }
        steps.push(call("job_kill", json!({"job_id": "job-1"})));
        // Step 12 learns that it ended. The rest learn nothing, however long they wait.
        for wait in 12..=17 {
            steps.push(call(
                "job_output",
                json!({"job_id": "job-1", "wait_secs": wait}),
            ));
        }
        let mut contract = GoalContract::new("wait for the build", 17, 600);
        contract.add_command("exit 1", 0);
        h.start(&mut script(Value::Array(steps)), contract, settings());
        let results = h.events(EventKind::ToolResult);
        for wait in &results[1..10] {
            let said = wait["content"].as_str().unwrap();
            assert!(said.contains("is still running after"), "{said}");
        }
        let stuck: Vec<(u64, String)> = h
            .events(EventKind::Stuck)
            .iter()
            .map(|e| {
                (
                    e["step"].as_u64().unwrap(),
                    e["signal"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(stuck, vec![(17, "no_progress".to_string())]);
    }

    #[test]
    fn starting_a_job_does_not_count_as_its_command_working() {
        let mut h = Harness::new();
        let command = if cfg!(windows) {
            "if (Test-Path ready.flag) { exit 0 } else { Write-Output 'ready.flag is missing'; exit 3 }"
        } else {
            "test -f ready.flag || { echo 'ready.flag is missing'; exit 3; }"
        };
        let run = call("shell", json!({"command": command}));
        let mut model = script(json!([
            run.clone(),
            call("shell", json!({"command": command, "background": true})),
            call("job_output", json!({"job_id": "job-1", "wait_secs": 20})),
            call("job_kill", json!({"job_id": "job-1"})),
            call(
                "write_file",
                json!({"path": "ready.flag", "content": "yes"})
            ),
            run,
            call("finish", json!({"summary": "ready"})),
        ]));
        h.start(
            &mut model,
            GoalContract::new("make it ready", 20, 600),
            settings(),
        );
        let results = h.events(EventKind::ToolResult);
        assert_eq!(results[0]["ok"], false, "{:?}", results[0]);
        for job in &results[1..4] {
            assert_eq!(job["ok"], true, "{job:?}");
        }
        assert!(
            results[2]["content"]
                .as_str()
                .unwrap()
                .contains("ready.flag is missing"),
            "{:?}",
            results[2]
        );
        assert_eq!(results[5]["ok"], true, "{:?}", results[5]);

        // The failure stays open through the job's whole life, and memory is not told the
        // command's outcome from it. The command itself working closes the failure.
        let learned: Vec<(u64, &str)> = h
            .events(EventKind::Memory)
            .into_iter()
            .filter_map(|m| Some((m["step"].as_u64()?, m["action"].as_str()?)))
            .filter(|(_, action)| {
                [
                    "cross_check",
                    "failure_cleared",
                    "lesson_recorded",
                    "command_found",
                ]
                .contains(action)
            })
            .collect();
        assert!(learned.iter().all(|(step, _)| *step == 6), "{learned:?}");
        assert!(learned.contains(&(6, "lesson_recorded")), "{learned:?}");
        // The start is in the ledger as a start, apart from the command's own tries.
        let run = h.tasks.run("run-1").unwrap().unwrap();
        let state: RunState = serde_json::from_value(run.state).unwrap();
        let tried = |args: Value| {
            let entry = state.ledger.get(&approach_key("shell", &args)).unwrap();
            (entry.description.clone(), entry.tries, entry.failures)
        };
        assert_eq!(
            tried(json!({"command": command})),
            (format!("shell: {command}"), 2, 1)
        );
        assert_eq!(
            tried(json!({"command": command, "background": true})),
            (format!("start background job: {command}"), 1, 0)
        );
    }

    #[test]
    fn starting_a_job_does_not_score_what_an_earlier_run_learned_of_its_command() {
        // The advice scores a second run ends with, after the first saw the command fail.
        let scored = |second: Value| {
            let mut h = Harness::new();
            let fail = call(
                "shell",
                json!({"command": "echo server port taken; exit 3"}),
            );
            let mut first = script(json!([fail, call("finish", json!({"summary": "failed"}))]));
            h.start(
                &mut first,
                GoalContract::new("start the server", 5, 600),
                settings(),
            );
            let mut model = script(json!([second, call("finish", json!({"summary": "done"}))]));
            let services = Services {
                model: &mut model,
                tools: &h.tools,
                ctx: &h.ctx,
                log: &mut h.log,
                tasks: &mut h.tasks,
                memory: &mut h.memory,
                desktop: None,
                judge: None,
                reflector: None,
                stop: None,
                executor: None,
                planner: None,
                launcher: None,
            };
            let contract = GoalContract::new("start the server", 5, 600);
            start_run(services, "run-2", contract, &[], settings()).unwrap();
            let run = h.tasks.run("run-2").unwrap().unwrap();
            let state: RunState = serde_json::from_value(run.state).unwrap();
            state.feedback.len()
        };
        let command = "echo server port taken; exit 3";
        assert_eq!(scored(call("shell", json!({"command": command}))), 1);
        let job = json!({"command": command, "background": true});
        assert_eq!(scored(call("shell", job)), 0);
    }
    #[test]
    fn an_action_that_worked_is_never_refused_however_often_it_repeats() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("write the file", 40, 600);
        contract.add_command(file_exists_check(), 0);
        let write = call("write_file", json!({"path": "done.txt", "content": "yes"}));
        let mut steps = vec![write.clone(), write.clone(), write.clone(), write.clone()];
        steps.push(call("finish", json!({"summary": "written"})));
        steps.push(audit_passes());
        let mut model = script(Value::Array(steps));
        let report = h.start(&mut model, contract, settings());
        assert!(matches!(report.outcome, Outcome::Verified { .. }));
        let refusals = h
            .events(EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["repeat"] == true)
            .count();
        assert_eq!(refusals, 0, "a write that works may be repeated");
    }

    #[test]
    fn a_loop_seen_in_the_ledger_names_the_way_out() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("make the check pass", 200, 600);
        contract.add_command("exit 1", 0);
        // Three differently worded attempts that all fail the same way, then the same
        // thing again so the stuck signal fires.
        let mut steps = Vec::new();
        for command in [
            "exit 3",
            "exit 3 # again",
            "cmd /c exit 3",
            "exit 3",
            "exit 3",
            "exit 3",
            "exit 3",
            "exit 3",
            "exit 3",
            "exit 3",
            "exit 3",
            "exit 3",
        ] {
            steps.push(call("shell", json!({"command": command})));
        }
        let mut model = script(Value::Array(steps));
        let _report = h.start(&mut model, contract, settings());

        // The ladder noticed, and the patterns it found are in the log with their names.
        let patterns = h
            .events(EventKind::Memory)
            .into_iter()
            .filter(|m| m["action"] == "loop_patterns")
            .collect::<Vec<_>>();
        assert!(!patterns.is_empty(), "the ledger should show a loop shape");
        let names: Vec<String> = patterns
            .iter()
            .flat_map(|p| p["patterns"].as_array().cloned().unwrap_or_default())
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        assert!(
            names
                .iter()
                .any(|n| n == "same_failure" || n == "same_action"),
            "{names:?}"
        );
        // The model was told something specific about this loop, not only that it is stuck.
        let notes: String = h
            .events(EventKind::UserMessage)
            .into_iter()
            .filter_map(|m| m["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            notes.contains("What the runtime can see about this loop"),
            "{notes}"
        );
    }

    #[test]
    fn a_run_that_passes_a_check_writes_down_what_worked() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("create done.txt", 20, 600);
        contract.add_command(file_exists_check(), 0);
        let mut model = script(json!([
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            call("finish", json!({"summary": "created done.txt"})),
            audit_passes(),
        ]));
        let report = h.start(&mut model, contract, settings());
        assert!(matches!(report.outcome, Outcome::Verified { .. }));

        // The debrief ran and wrote a lesson naming the change that made the check pass.
        let debrief = h
            .events(EventKind::Memory)
            .into_iter()
            .find(|m| m["action"] == "debrief")
            .expect("the run was debriefed");
        let insights = debrief["insights"].as_array().cloned().unwrap_or_default();
        assert!(
            insights.iter().any(|i| i["kind"] == "check_passed"
                && i["summary"]
                    .as_str()
                    .unwrap()
                    .contains("write_file done.txt")),
            "{insights:?}"
        );
        let records = h.memory.records_for_run("run-1").unwrap();
        assert!(
            records
                .iter()
                .any(|r| r.body.kind == RecordKind::Lesson && r.body.note.contains("passed after")),
            "{:?}",
            records
                .iter()
                .map(|r| r.body.note.clone())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_fresh_context_is_told_what_worked_and_what_did_not() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("make the check pass", 300, 600);
        contract.add_command("exit 1", 0);
        let mut steps = Vec::new();
        // Something that works, then enough failures to climb to a fresh context.
        steps.push(call(
            "write_file",
            json!({"path": "note.txt", "content": "x"}),
        ));
        for _ in 0..100 {
            steps.push(call("verify", json!({})));
        }
        let mut model = script(Value::Array(steps));
        let _report = h.start(&mut model, contract, settings());

        let briefs: Vec<String> = h
            .events(EventKind::Compaction)
            .into_iter()
            .filter_map(|c| {
                let messages = c["messages"].as_array()?;
                Some(
                    messages
                        .iter()
                        .filter_map(|m| m.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            })
            .collect();
        assert!(!briefs.is_empty(), "a fresh context happened");
        let text = briefs.join("\n");
        assert!(
            text.contains("What has worked on this check so far"),
            "{text}"
        );
        assert!(text.contains("write_file note.txt"), "{text}");
    }

    #[test]
    fn helpers_describe_and_key_actions() {
        let a = approach_key(
            "shell",
            &json!({"command": "cargo   test", "timeout_secs": 5}),
        );
        let b = approach_key("shell", &json!({"command": "cargo test"}));
        assert_eq!(a, b);
        assert_ne!(a, approach_key("shell", &json!({"command": "cargo build"})));
        // In the background it is another approach; saying it is not one changes nothing.
        let job = json!({"command": "cargo test", "background": true});
        assert_ne!(a, approach_key("shell", &job));
        assert_eq!(
            describe_call("shell", &job),
            "start background job: cargo test"
        );
        let waited = json!({"command": "cargo test", "background": false});
        assert_eq!(a, approach_key("shell", &waited));
        assert_eq!(describe_call("shell", &waited), "shell: cargo test");
        assert_eq!(
            describe_call("write_file", &json!({"path": "a.txt", "content": "abc"})),
            "write_file a.txt (3 bytes)"
        );
        assert!(is_test_command("  Cargo Test --workspace"));
        assert!(!is_test_command("cargo build"));
        assert_eq!(exit_code_of("exit code 101\nstdout:"), Some(101));
        assert_eq!(exit_code_of("timed out after 5s"), None);
        assert_eq!(tail("abcdef", 3), "[... earlier output left out ...]\ndef");
    }

    fn writes(count: usize) -> Value {
        Value::Array(
            (0..count)
                .map(|i| {
                    call(
                        "write_file",
                        json!({"path": format!("note-{i}.txt"), "content": "x"}),
                    )
                })
                .collect(),
        )
    }

    impl Harness {
        fn resume(&mut self, model: &mut FakeModel, max_steps: Option<u32>) -> SupervisedReport {
            self.resume_with_limits(model, max_steps, None)
        }

        fn resume_with_limits(
            &mut self,
            model: &mut FakeModel,
            max_steps: Option<u32>,
            max_wall_secs: Option<u64>,
        ) -> SupervisedReport {
            let events = self.log.events().to_vec();
            let services = Services {
                model,
                tools: &self.tools,
                ctx: &self.ctx,
                log: &mut self.log,
                tasks: &mut self.tasks,
                memory: &mut self.memory,
                desktop: None,
                judge: None,
                reflector: None,
                stop: None,
                executor: None,
                planner: None,
                launcher: None,
            };
            resume_run(
                services,
                "run-1",
                &events,
                settings(),
                max_steps,
                max_wall_secs,
            )
            .unwrap()
        }
    }

    #[test]
    fn repeated_resumes_keep_the_whole_run_step_budget() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("keep going", 2, 600);
        contract.add_command(file_exists_check(), 0);
        let mut model = script(writes(10));
        let first = h.start(&mut model, contract, settings());
        assert_eq!(first.outcome, Outcome::StepBudgetExhausted);
        assert_eq!(first.steps, 2);

        // Resuming at the exhausted limit does no more work.
        let mut model = script(writes(10));
        let second = h.resume(&mut model, None);
        assert_eq!(second.outcome, Outcome::StepBudgetExhausted);
        assert_eq!(second.steps, 2);

        // A larger whole-run limit allows only the one remaining step and is saved.
        let mut model = script(writes(10));
        let third = h.resume_with_limits(&mut model, Some(3), Some(700));
        assert_eq!(third.outcome, Outcome::StepBudgetExhausted);
        assert_eq!(third.steps, 3);
        let stored = h.tasks.run("run-1").unwrap().unwrap().contract;
        assert_eq!(stored.max_steps, 3);
        assert_eq!(stored.max_wall_secs, 700);

        // Another resume uses the saved, now exhausted limit again.
        let mut model = script(writes(10));
        let fourth = h.resume(&mut model, None);
        assert_eq!(fourth.outcome, Outcome::StepBudgetExhausted);
        assert_eq!(fourth.steps, 3);
    }

    #[test]
    fn a_resumed_run_keeps_its_whole_run_time_limit() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("keep going", 2, 600);
        contract.add_command(file_exists_check(), 0);
        let mut model = script(writes(10));
        let first = h.start(&mut model, contract, settings());
        assert_eq!(first.outcome, Outcome::StepBudgetExhausted);

        // As if the first session had run for longer than the whole 600 second limit.
        let mut events = h.log.events().to_vec();
        let last = events.len() - 1;
        for event in &mut events[..last] {
            event.at_ms = event.at_ms.saturating_sub(700_000);
        }
        let mut model = script(writes(10));
        let services = Services {
            model: &mut model,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        let second = resume_run(services, "run-1", &events, settings(), Some(3), None).unwrap();
        // Time already spent still counts, so the exhausted time limit ends it at once.
        assert_eq!(second.outcome, Outcome::WallClockExhausted);
        assert_eq!(second.steps, 2);
    }

    impl Harness {
        fn try_resume(
            &mut self,
            model: &mut FakeModel,
            settings: SupervisorSettings,
        ) -> Result<SupervisedReport, SupervisorError> {
            let events = self.log.events().to_vec();
            let services = Services {
                model,
                tools: &self.tools,
                ctx: &self.ctx,
                log: &mut self.log,
                tasks: &mut self.tasks,
                memory: &mut self.memory,
                desktop: None,
                judge: None,
                reflector: None,
                stop: None,
                executor: None,
                planner: None,
                launcher: None,
            };
            resume_run(services, "run-1", &events, settings, None, None)
        }
    }

    fn in_run_dir(h: &Harness) -> SupervisorSettings {
        let mut s = settings();
        s.run_dir = Some(h.path("rd"));
        s
    }

    /// A tool call that drops a message in the run's inbox, as the window would while
    /// the run is going.
    fn person_says(id: &str, text: &str) -> Value {
        call(
            "write_file",
            json!({
                "path": format!("rd/inbox/{id}.json"),
                "content": json!({"id": id, "at_ms": 1, "text": text}).to_string(),
            }),
        )
    }

    fn user_texts(model: &FakeModel, request: usize) -> Vec<String> {
        model.requests()[request]
            .messages
            .iter()
            .filter(|m| m.role == Role::User)
            .map(Message::text)
            .collect()
    }

    #[test]
    fn a_compaction_the_person_asks_for_runs_at_the_next_step() {
        let mut h = Harness::new();
        let goal = "keep this goal through a manual compaction";
        let mut model = script(json!([
            call(
                "write_file",
                json!({"path": "rd/compact.request", "content": "1"})
            ),
            call("write_file", json!({"path": "a.txt", "content": "x"})),
            call("finish", json!({"summary": "done"})),
        ]));
        let report = h.start(&mut model, GoalContract::new(goal, 10, 600), in_run_dir(&h));
        assert!(matches!(report.outcome, Outcome::NeedsReview { .. }));
        let compactions = h.events(EventKind::Compaction);
        assert_eq!(compactions.len(), 1, "{compactions:?}");
        assert_eq!(compactions[0]["reason"], "manual");
        assert!(
            compactions[0]["messages"][0]
                .as_str()
                .unwrap()
                .contains(goal)
        );
        // The request is used up, and the model saw the brief in its next request.
        assert!(!h.path("rd/compact.request").exists());
        assert!(
            user_texts(&model, 1)
                .iter()
                .any(|t| t.contains("asked for the conversation to be compacted"))
        );
    }

    /// A scripted model whose replies each carry their own reasoning: `thought-01`,
    /// `thought-02`, and so on.
    struct Thoughtful {
        inner: FakeModel,
        replies: usize,
    }

    impl Thoughtful {
        fn new(steps: Value) -> Self {
            Self {
                inner: script(steps),
                replies: 0,
            }
        }
    }

    impl ModelProvider for Thoughtful {
        fn name(&self) -> &str {
            "thoughtful"
        }
        fn capabilities(&self) -> makingrest_models::Capabilities {
            self.inner.capabilities()
        }
        fn complete(
            &mut self,
            request: &ModelRequest,
        ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
            let mut response = self.inner.complete(request)?;
            self.replies += 1;
            response.message = response
                .message
                .with_reasoning(thought(&format!("thought-{:02}", self.replies)));
            Ok(response)
        }
    }

    /// The reasoning text of each assistant message, oldest first.
    fn thoughts(messages: &[Message]) -> Vec<Option<&str>> {
        messages
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .map(|m| m.reasoning.as_ref().and_then(|r| r.text.as_deref()))
            .collect()
    }

    #[test]
    fn a_trim_in_the_middle_of_a_chain_keeps_recent_reasoning() {
        let mut h = Harness::new();
        let filler: String = (0..800).map(|i| format!("filler line {i}\n")).collect();
        fs_write(&h.path("big.txt"), &filler);
        let goal = "read big.txt in pieces";
        // A different window each time, so no read is answered as unchanged.
        let mut steps: Vec<Value> = (0..16)
            .map(|i| call("read_file", json!({"path": "big.txt", "offset": i + 1})))
            .collect();
        steps.push(call("finish", json!({"summary": "read"})));
        let mut model = Thoughtful::new(Value::Array(steps));
        let mut s = settings();
        s.compact_at_tokens = 75_000;
        let report = h.start(&mut model, GoalContract::new(goal, 30, 600), s);
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{report:?}"
        );
        assert!(h.events(EventKind::Compaction).is_empty());

        let trim = h
            .events(EventKind::Memory)
            .into_iter()
            .find(|m| m["action"] == "output_trimmed")
            .expect("old output was trimmed");
        let step = trim["step"].as_u64().unwrap() as usize;
        let sent = &model.inner.requests()[step - 1].messages;
        assert!(
            sent.iter()
                .any(|m| m.text().contains("were removed to save context"))
        );
        // The model is still going from one tool result to the next.
        assert_eq!(sent.last().unwrap().role, Role::Tool);
        let kept = thoughts(&sent[sent.len() - TRIM_KEEP_REASONING..]);
        assert!(kept.len() >= 2, "{kept:?}");
        let all = thoughts(sent);
        assert_eq!(all.len(), step - 1);
        for (i, text) in all.iter().enumerate().skip(all.len() - kept.len()) {
            assert_eq!(*text, Some(format!("thought-{:02}", i + 1).as_str()));
        }
        // Between the first trimmed result and those, it is gone.
        assert!(
            all[1..all.len() - kept.len()].iter().all(Option::is_none),
            "{all:?}"
        );
    }

    #[test]
    fn a_reset_brief_carries_the_latest_reasoning_only() {
        let mut h = Harness::new();
        let mut model = Thoughtful::new(json!([
            call("write_file", json!({"path": "a.txt", "content": "x"})),
            call(
                "write_file",
                json!({"path": "rd/compact.request", "content": "1"})
            ),
            call("finish", json!({"summary": "done"})),
        ]));
        h.start(
            &mut model,
            GoalContract::new("write", 10, 600),
            in_run_dir(&h),
        );
        let brief = h.events(EventKind::Compaction)[0]["messages"][0]
            .as_str()
            .unwrap();
        let quoted = "Your last reasoning before the reset:\nthought-02";
        assert!(brief.contains(quoted), "{brief}");
        assert!(!brief.contains("thought-01"), "{brief}");
        assert!(
            user_texts(&model.inner, 2)
                .iter()
                .any(|t| t.contains(quoted))
        );

        // A fresh context for a stuck run has it too.
        let mut h = Harness::new();
        let mut contract = GoalContract::new("make the check pass", 300, 600);
        contract.add_command("exit 1", 0);
        let steps = vec![call("verify", json!({})); 100];
        let mut model = Thoughtful::new(Value::Array(steps));
        h.start(&mut model, contract, settings());
        let fresh = h
            .events(EventKind::Compaction)
            .into_iter()
            .find(|c| c["reason"] == "fresh_context")
            .expect("a fresh context happened");
        let brief = fresh["messages"][0].as_str().unwrap();
        let last = format!("thought-{:02}", fresh["step"].as_u64().unwrap());
        assert!(
            brief.contains(&format!("Your last reasoning before the reset:\n{last}")),
            "{brief}"
        );
        assert_eq!(brief.matches("thought-").count(), 1, "{brief}");
    }

    #[test]
    fn a_resumed_run_still_has_the_reasoning_of_its_last_two_turns() {
        let mut h = Harness::new();
        let mut model = Thoughtful::new(writes(4));
        h.start(&mut model, GoalContract::new("write", 4, 600), settings());
        // As if the process had died while the fourth call ran.
        let mut events = h.log.events().to_vec();
        let last_call = events
            .iter()
            .rposition(|e| e.kind == EventKind::ToolCall)
            .unwrap();
        events.truncate(last_call + 1);

        let mut next = script(json!([call("finish", json!({"summary": "done"}))]));
        let services = Services {
            model: &mut next,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        resume_run(services, "run-1", &events, settings(), Some(10), None).unwrap();
        let sent = &next.requests()[0].messages;
        assert_eq!(
            thoughts(sent),
            [None, None, Some("thought-03"), Some("thought-04")]
        );
        assert!(sent.iter().any(|m| m.text() == INTERRUPTED));
    }

    #[test]
    fn a_resumed_run_drops_old_screenshots_before_they_can_cause_a_compaction() {
        let mut h = Harness::new();
        let mut model = script(writes(2));
        h.start(&mut model, GoalContract::new("look", 2, 600), settings());
        let first = &model.requests()[0];
        let base = estimate_request(&first.messages, &first.tools);

        // As if the process had died while the second call ran, after a step that left more
        // screenshots than a batch.
        let count = KEEP_SCREENSHOTS + SCREENSHOT_BATCH + 4;
        let png = Frame::new(2, 2, vec![120u8; 2 * 2 * 4])
            .unwrap()
            .to_png()
            .unwrap();
        let mut events = h.log.events().to_vec();
        let last_call = events
            .iter()
            .rposition(|e| e.kind == EventKind::ToolCall)
            .unwrap();
        events.truncate(last_call + 1);
        let last_reply = events
            .iter()
            .rposition(|e| e.kind == EventKind::ModelMessage)
            .unwrap();
        let (seq, at_ms) = (events[last_reply].seq, events[last_reply].at_ms);
        let shots = (0..count).map(|i| {
            let file = h.path(&format!("shot-{i}.png"));
            std::fs::write(&file, &png).unwrap();
            Event {
                seq,
                at_ms,
                kind: EventKind::UserMessage,
                data: json!({
                    "from": "runtime",
                    "text": format!("{SCREENSHOT_MARK} shot {i}"),
                    "image_files": [file],
                }),
            }
        });
        events.splice(last_reply..last_reply, shots);

        // Room for the screenshots that are kept, but not for all of them.
        let mut tight = settings();
        tight.compact_at_tokens = base + (count - 4) * crate::tokens::IMAGE_TOKENS;
        let replayed = replay(&events, &first.messages[0]);
        assert_eq!(replayed.interrupted.len(), 1);
        assert!(estimate_request(&replayed.messages, &first.tools) > tight.compact_at_tokens);

        let mut next = script(json!([call("finish", json!({"summary": "done"}))]));
        let services = Services {
            model: &mut next,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        let report = resume_run(services, "run-1", &events, tight, Some(10), None).unwrap();
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{report:?}"
        );
        assert!(h.events(EventKind::Compaction).is_empty());
        let sent = &next.requests()[0].messages;
        assert!(sent.iter().any(|m| m.text() == INTERRUPTED));
        let shown: Vec<bool> = sent
            .iter()
            .filter(|m| m.text().contains(SCREENSHOT_MARK))
            .map(Message::has_images)
            .collect();
        let mut expected = vec![false; count - KEEP_SCREENSHOTS];
        expected.extend([true; KEEP_SCREENSHOTS]);
        assert_eq!(shown, expected);
        assert_eq!(
            sent.iter()
                .filter(|m| m.text().contains(SCREENSHOT_DROPPED))
                .count(),
            count - KEEP_SCREENSHOTS
        );
    }

    /// A provider that refuses the first try of a step with `error`, `times` times over.
    /// With a run folder, the person asks for a compaction during each refused try.
    struct Refusing {
        inner: FakeModel,
        error: &'static str,
        times: u32,
        retrying: bool,
        run_dir: Option<PathBuf>,
        /// For each request answered, whether a compaction was still waiting.
        waiting: Vec<bool>,
    }

    impl ModelProvider for Refusing {
        fn name(&self) -> &str {
            "refusing:model"
        }
        fn capabilities(&self) -> makingrest_models::Capabilities {
            self.inner.capabilities()
        }
        fn complete(
            &mut self,
            request: &ModelRequest,
        ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
            if !self.retrying && self.times > 0 {
                self.retrying = true;
                self.times -= 1;
                if let Some(dir) = &self.run_dir {
                    inbox::request_compact(dir).unwrap();
                }
                return Err(makingrest_models::ModelError::Http {
                    status: 400,
                    body: self.error.into(),
                    retry_after: None,
                });
            }
            self.retrying = false;
            if let Some(dir) = &self.run_dir {
                self.waiting.push(dir.join("compact.request").exists());
            }
            self.inner.complete(request)
        }
    }

    const NO_IMAGES: &str = "This model does not support image input";
    const TOO_LONG: &str = "This model's maximum context length is 100000 tokens. However, your messages resulted in 100001 tokens.";

    fn run_refusing(h: &mut Harness, model: &mut Refusing) -> SupervisedReport {
        let mut s = settings();
        s.run_dir = Some(h.path("state/runs/run-1"));
        let services = Services {
            model,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        start_run(
            services,
            "run-1",
            GoalContract::new("look", 10, 600),
            &goal_pictures(1),
            s,
        )
        .unwrap()
    }

    #[test]
    fn a_compaction_asked_for_during_a_retry_waits_for_the_step_to_end() {
        for (error, reasons) in [
            (NO_IMAGES, vec!["manual"]),
            (TOO_LONG, vec!["too_long", "manual"]),
        ] {
            let mut h = Harness::new();
            let mut model = Refusing {
                inner: script(json!([
                    call("write_file", json!({"path": "a.txt", "content": "x"})),
                    call("finish", json!({"summary": "done"})),
                ])),
                error,
                times: 1,
                retrying: false,
                run_dir: Some(h.path("state/runs/run-1")),
                waiting: vec![],
            };
            let report = run_refusing(&mut h, &mut model);
            assert!(
                matches!(report.outcome, Outcome::NeedsReview { .. }),
                "{report:?}"
            );
            // Still on disk while the step was sent again, used up before the next one.
            assert_eq!(model.waiting, [true, false], "{error}");
            let logged: Vec<&str> = h
                .events(EventKind::Compaction)
                .iter()
                .map(|c| c["reason"].as_str().unwrap())
                .collect();
            assert_eq!(logged, reasons, "{error}");
            let asked = |request: usize| {
                user_texts(&model.inner, request)
                    .iter()
                    .any(|t| t.contains("asked for the conversation to be compacted"))
            };
            assert!(!asked(0), "{error}");
            assert!(asked(1), "{error}");
        }
    }

    #[test]
    fn requests_refused_as_too_long_over_and_over_stop_the_run() {
        let mut h = Harness::new();
        let mut model = Refusing {
            inner: script(writes(10)),
            error: TOO_LONG,
            times: 10,
            retrying: false,
            run_dir: None,
            waiting: vec![],
        };
        let report = run_refusing(&mut h, &mut model);
        assert!(
            matches!(report.outcome, Outcome::ContextExhausted { .. }),
            "{report:?}"
        );
        assert_eq!(h.events(EventKind::Compaction).len(), THRASH_LIMIT - 1);
    }

    #[test]
    fn a_compaction_forgets_what_was_read_and_briefed() {
        let mut h = Harness::new();
        let text: String = (1..=60)
            .map(|i| format!("line {i} of the pager\n"))
            .collect();
        fs_write(&h.path("pager.py"), &text);
        // Without a topic it is briefed, not put on the project card.
        let lesson = "The pager loses its last line unless the buffer is flushed.";
        h.memory
            .record(RecordBody {
                kind: RecordKind::Lesson,
                source: Source::Human,
                scope: Scope::Project("test".into()),
                platforms: vec![],
                fingerprint: None,
                context: "fix the pager".into(),
                error: None,
                note: lesson.into(),
                attempted_fix: None,
                outcome: FixOutcome::Worked,
                evidence: vec![],
                linked: vec![],
                meta: RecordMeta::new(Origin::Note),
            })
            .unwrap();
        let read = || call("read_file", json!({"path": "pager.py"}));
        let mut model = script(json!([
            read(),
            call(
                "write_file",
                json!({"path": "rd/compact.request", "content": "1"})
            ),
            read(),
            call("finish", json!({"summary": "read"})),
        ]));
        h.start(
            &mut model,
            GoalContract::new("fix the pager that loses its last line", 10, 600),
            in_run_dir(&h),
        );
        let told = |request: usize| {
            model.requests()[request]
                .messages
                .iter()
                .filter(|m| m.role == Role::User)
                .any(|m| m.text().contains(lesson))
        };
        assert!(told(0), "the lesson was briefed at the start");
        assert!(told(2), "the lesson was briefed again after the compaction");
        let reads: Vec<&str> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["name"] == "read_file")
            .map(|r| r["content"].as_str().unwrap())
            .collect();
        assert_eq!(reads.len(), 2);
        assert!(reads[1].starts_with("line 1 "), "{}", reads[1]);
    }

    #[test]
    fn a_message_sent_mid_run_reaches_the_model_at_the_next_step() {
        let mut h = Harness::new();
        let mut model = script(json!([
            person_says("0001", "use tabs, not spaces"),
            call("finish", json!({"summary": "done"})),
        ]));
        let report = h.start(
            &mut model,
            GoalContract::new("tidy", 10, 600),
            in_run_dir(&h),
        );
        assert!(matches!(report.outcome, Outcome::NeedsReview { .. }));
        // The first request could not have it. The second one did.
        assert!(!user_texts(&model, 0).iter().any(|t| t.contains("use tabs")));
        assert!(
            user_texts(&model, 1)
                .iter()
                .any(|t| t.contains("use tabs, not spaces"))
        );
        let said: Vec<&Value> = h
            .events(EventKind::UserMessage)
            .into_iter()
            .filter(|d| d["say"].is_string())
            .collect();
        assert_eq!(said.len(), 1);
        assert_eq!(said[0]["say"], "use tabs, not spaces");
        assert_eq!(said[0]["from"], "user");
        // It is out of the inbox and kept in read.
        assert!(inbox::pending(&h.path("rd")).is_empty());
        assert!(h.path("rd/inbox/read/0001.json").exists());
    }

    #[test]
    fn what_the_person_said_survives_a_compaction() {
        let mut h = Harness::new();
        let filler: String = (0..800).map(|i| format!("filler line {i}\n")).collect();
        fs_write(&h.path("big.txt"), &filler);
        let goal = "read big.txt";
        let mut steps = vec![person_says("0001", "use tabs, not spaces")];
        for _ in 0..6 {
            steps.push(call("read_file", json!({"path": "big.txt"})));
        }
        let mut model = script(Value::Array(steps));
        let mut tight = in_run_dir(&h);
        let base = estimate_request(
            &[
                Message::system(supervised_system_prompt(&h.ctx.workdir)),
                Message::user(goal),
            ],
            &[h.tools.specs(), runtime_specs(false)].concat(),
        );
        tight.compact_at_tokens = base + 1_000;
        h.start(&mut model, GoalContract::new(goal, 6, 600), tight);

        let compactions = h.events(EventKind::Compaction);
        assert!(!compactions.is_empty());
        let brief = compactions[0]["messages"][0].as_str().unwrap();
        assert!(brief.contains("use tabs, not spaces"), "{brief}");
        // Every request after the message was taken still carries it.
        for request in 1..model.requests().len() {
            assert!(
                user_texts(&model, request)
                    .iter()
                    .any(|t| t.contains("use tabs, not spaces")),
                "request {request} lost the person's message"
            );
        }
    }

    #[test]
    fn a_stop_kills_a_running_command_and_ends_the_run() {
        let mut h = Harness::new();
        let stop = StopSignal::new();
        let for_cancel = stop.clone();
        h.ctx.cancel = Some(makingrest_tools::Cancel::new(move || {
            for_cancel.is_stopped()
        }));
        let sleep = if cfg!(windows) {
            "Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let mut model = script(json!([
            call("shell", json!({"command": sleep})),
            call("finish", json!({"summary": "never"})),
        ]));
        let presser = stop.clone();
        let pressing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(700));
            presser.request();
        });
        let started = Instant::now();
        let services = Services {
            model: &mut model,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: Some(stop),
            executor: None,
            planner: None,
            launcher: None,
        };
        let report = start_run(
            services,
            "run-1",
            GoalContract::new("wait", 10, 600),
            &[],
            settings(),
        )
        .unwrap();
        pressing.join().unwrap();
        assert!(
            matches!(report.outcome, Outcome::Stopped { .. }),
            "{report:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "took {:?}",
            started.elapsed()
        );
        assert_eq!(model.requests().len(), 1);
        // Being stopped is not a failure of the command, so memory does not learn one.
        assert!(
            !h.events(EventKind::Memory)
                .iter()
                .any(|m| m["action"] == "failure_recorded")
        );
        let results = h.events(EventKind::ToolResult);
        assert_eq!(results[0]["stopped"], true);
    }

    #[test]
    fn the_person_can_stop_one_executor_and_the_planner_goes_on() {
        let mut h = Harness::new();
        let run_dir = h.path("run-1");
        let stop = StopSignal::new().with_file(run_dir.join(crate::paths::STOP_FILE));
        let for_cancel = stop.clone();
        h.ctx.cancel = Some(makingrest_tools::Cancel::new(move || {
            for_cancel.is_stopped()
        }));
        let sleep = if cfg!(windows) {
            "Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let mut planner = script(json!([
            call("delegate", json!({"task": "Write a.txt."})),
            call("finish", json!({"summary": "went on without it"})),
        ]));
        let mut executor = script(json!([
            call("shell", json!({"command": sleep})),
            call("finish", json!({"summary": "never"})),
        ]));
        let box_dir = inbox::executor_box(&run_dir, 1);
        let pressing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(900));
            std::fs::create_dir_all(&box_dir).unwrap();
            std::fs::write(box_dir.join(crate::paths::STOP_FILE), "").unwrap();
        });
        let started = Instant::now();
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: Some(stop),
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        let mut s = settings();
        s.run_dir = Some(run_dir.clone());
        let report = start_run(
            services,
            "run-1",
            GoalContract::new("a file", 30, 600),
            &[],
            s,
        )
        .unwrap();
        pressing.join().unwrap();
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{:?}",
            report.outcome
        );
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "took {:?}",
            started.elapsed()
        );
        // The executor's command was cut short, and it took one step.
        assert_eq!(executor.requests().len(), 1);
        let told = user_texts(&planner, 1).join("\n");
        let results = h.events(EventKind::ToolResult);
        let handoff = results.iter().find(|r| r["name"] == "delegate").unwrap();
        let content = handoff["content"].as_str().unwrap();
        assert!(
            content.contains("The person stopped this executor run"),
            "{content}"
        );
        assert_eq!(handoff["outcome"], "stopped");
        assert!(!told.contains("without finishing"), "{told}");
        // The run's own stop file was never written, and the executor's is cleared.
        assert!(!run_dir.join(crate::paths::STOP_FILE).exists());
        assert!(
            !inbox::executor_box(&run_dir, 1)
                .join(crate::paths::STOP_FILE)
                .exists()
        );
    }

    #[test]
    fn a_plain_answer_to_the_person_is_not_a_missed_tool_call() {
        let mut h = Harness::new();
        let mut model = script(json!([
            person_says("0001", "why tabs?"),
            {"text": "Because the project already uses them."},
            {"text": "Carrying on."},
            call("finish", json!({"summary": "done"})),
        ]));
        let report = h.start(
            &mut model,
            GoalContract::new("tidy", 10, 600),
            in_run_dir(&h),
        );
        // Two text only replies in a row would stop the run, but the first one answered
        // the person.
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{:?}",
            report.outcome
        );
    }

    #[test]
    fn an_executor_reads_its_own_messages_and_leaves_the_planner_s() {
        let mut h = Harness::new();
        let run_dir = h.path("run-1");
        inbox::push(&run_dir, "planner, check the docs too").unwrap();
        inbox::push(&inbox::executor_box(&run_dir, 1), "executor, use tabs").unwrap();
        let mut planner = script(json!([
            call("delegate", json!({"task": "Write a.txt."})),
            call("finish", json!({"summary": "done"})),
        ]));
        let mut executor = script(json!([
            call("write_file", json!({"path": "a.txt", "content": "a"})),
            call("finish", json!({"summary": "made a"})),
        ]));
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        let mut s = settings();
        s.run_dir = Some(run_dir.clone());
        start_run(
            services,
            "run-1",
            GoalContract::new("a file", 30, 600),
            &[],
            s,
        )
        .unwrap();
        let heard = |m: &FakeModel| -> String {
            (0..m.requests().len())
                .flat_map(|i| user_texts(m, i))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let executor_heard = heard(&executor);
        assert!(
            executor_heard.contains("executor, use tabs"),
            "{executor_heard}"
        );
        assert!(!executor_heard.contains("planner, check the docs"));
        let planner_heard = heard(&planner);
        assert!(planner_heard.contains("planner, check the docs too"));
        assert!(!planner_heard.contains("executor, use tabs"));
    }

    #[test]
    fn a_message_continues_a_finished_run_as_a_follow_up() {
        let mut h = Harness::new();
        let mut model = script(json!([call("finish", json!({"summary": "done"}))]));
        let first = h.start(
            &mut model,
            GoalContract::new("make a thing", 10, 600),
            in_run_dir(&h),
        );
        assert!(matches!(first.outcome, Outcome::NeedsReview { .. }));

        inbox::push(&h.path("rd"), "also write notes.txt").unwrap();
        let mut model = script(json!([
            call(
                "write_file",
                json!({"path": "notes.txt", "content": "notes"})
            ),
            call("finish", json!({"summary": "added notes"})),
        ]));
        let second = h.try_resume(&mut model, in_run_dir(&h)).unwrap();
        assert_needs_review(&second, "added notes");
        assert!(h.path("notes.txt").exists());
        assert!(
            user_texts(&model, 0)
                .iter()
                .any(|t| t.contains("also write notes.txt"))
        );
        // The whole-run step count includes the earlier session.
        assert_eq!(second.steps, 3);
    }

    #[test]
    fn a_finished_run_resumed_without_a_message_carries_on() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("make done.txt", 10, 600);
        contract.add_command(file_exists_check(), 0);
        let mut model = script(json!([
            call("write_file", json!({"path": "done.txt", "content": "x"})),
            call("finish", json!({"summary": "made it"})),
            audit_passes(),
        ]));
        let first = h.start(&mut model, contract, in_run_dir(&h));
        assert!(
            matches!(first.outcome, Outcome::Verified { .. }),
            "{:?}",
            first.outcome
        );

        // Its check passes, but a resume by the person does not end it at once.
        let mut model = script(json!([
            call("write_file", json!({"path": "more.txt", "content": "more"})),
            call("finish", json!({"summary": "and more"})),
            audit_passes(),
        ]));
        let again = h.try_resume(&mut model, in_run_dir(&h)).unwrap();
        assert!(
            matches!(again.outcome, Outcome::Verified { .. }),
            "{:?}",
            again.outcome
        );
        assert!(h.path("more.txt").exists());
        let told = user_texts(&model, 0).join("\n");
        assert!(
            told.contains("The person resumed this run after it ended as verified"),
            "{told}"
        );
        assert!(!told.contains("This run was stopped"), "{told}");
    }

    #[test]
    fn a_message_beats_an_already_passing_check_on_resume() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("make done.txt", 10, 600);
        contract.add_command(file_exists_check(), 0);
        let mut model = script(json!([
            call("write_file", json!({"path": "done.txt", "content": "x"})),
            call("finish", json!({"summary": "made it"})),
            audit_passes(),
        ]));
        let first = h.start(&mut model, contract, in_run_dir(&h));
        assert!(matches!(first.outcome, Outcome::Verified { .. }));
        inbox::push(&h.path("rd"), "now also make b.txt").unwrap();
        let mut model = script(json!([
            call("write_file", json!({"path": "b.txt", "content": "y"})),
            call("finish", json!({"summary": "made b"})),
            audit_passes(),
        ]));
        let second = h.try_resume(&mut model, in_run_dir(&h)).unwrap();
        // The check still passes, but the model got to act on the message first.
        assert!(h.path("b.txt").exists());
        assert!(matches!(second.outcome, Outcome::Verified { .. }));
    }

    #[test]
    fn a_run_that_is_running_cannot_be_resumed_again() {
        let mut h = Harness::new();
        let mut model = script(json!([call("finish", json!({"summary": "done"}))]));
        h.start(&mut model, GoalContract::new("g", 10, 600), in_run_dir(&h));
        let _alive = inbox::mark_live(Some(&h.path("rd")));
        inbox::push(&h.path("rd"), "hello").unwrap();
        let mut model = script(json!([]));
        let error = h.try_resume(&mut model, in_run_dir(&h)).unwrap_err();
        assert!(error.to_string().contains("running right now"), "{error}");
    }

    #[test]
    fn tokens_are_counted_and_survive_a_resume() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("count", 4, 600);
        contract.add_command(file_exists_check(), 0);
        let mut model = script(json!([
            {"usage": {"prompt_tokens": 1000, "completion_tokens": 50, "cached_tokens": 300},
             "tool_calls": [{"name": "write_file", "arguments": {"path": "a.txt", "content": "x"}}]},
            {"usage": {"prompt_tokens": 1200, "completion_tokens": 40},
             "tool_calls": [{"name": "write_file", "arguments": {"path": "b.txt", "content": "x"}}]},
        ]));
        let mut s = settings();
        s.context_window = Some(400_000);
        let first = h.start(&mut model, contract, s.clone());
        assert!(matches!(first.outcome, Outcome::ModelFailed { .. }));

        let stats = crate::usage::stats_from_events(h.log.events());
        assert_eq!(stats.totals.input, 2200);
        assert_eq!(stats.totals.output, 90);
        assert_eq!(stats.totals.cached, 300);
        assert_eq!(stats.totals.requests, 2);
        assert!(stats.context_tokens >= 1240, "{stats:?}");
        assert_eq!(stats.context_limit, Some(400_000));
        assert_eq!(stats.compact_at, Some(256_000));
        // The same totals are in the task store.
        let stored = h.tasks.run("run-1").unwrap().unwrap().state;
        assert_eq!(stored["tokens"]["input"], 2200);
        assert_eq!(stored["tokens"]["cached"], 300);

        // A resumed session adds to them rather than starting over.
        let mut model = script(json!([
            {"usage": {"prompt_tokens": 500, "completion_tokens": 10},
             "tool_calls": [{"name": "write_file", "arguments": {"path": "c.txt", "content": "x"}}]},
        ]));
        // One more reply is counted before the remaining whole-run step is used up.
        let second = h.try_resume(&mut model, s).unwrap();
        assert_eq!(second.outcome, Outcome::StepBudgetExhausted);
        let after = crate::usage::stats_from_events(h.log.events());
        assert_eq!(after.totals.input, 2700);
        let last = h
            .events(EventKind::ModelMessage)
            .last()
            .map(|d| d["totals"]["input"].as_u64())
            .unwrap();
        assert_eq!(last, Some(2700));
    }

    impl Harness {
        fn start_planning(
            &mut self,
            planner: &mut FakeModel,
            executor: &mut FakeModel,
            contract: GoalContract,
        ) -> SupervisedReport {
            let services = Services {
                model: planner,
                tools: &self.tools,
                ctx: &self.ctx,
                log: &mut self.log,
                tasks: &mut self.tasks,
                memory: &mut self.memory,
                desktop: None,
                judge: None,
                reflector: None,
                stop: None,
                executor: Some(executor),
                planner: None,
                launcher: None,
            };
            let mut s = settings();
            s.model_spec = Some("fake:planner.json".into());
            s.executor_spec = Some("fake:executor.json".into());
            start_run(services, "run-1", contract, &[], s).unwrap()
        }

        /// What the runtime and the person told the run, in order.
        fn user_texts_all(&self) -> Vec<String> {
            self.events(EventKind::UserMessage)
                .iter()
                .filter_map(|m| m["text"].as_str().map(str::to_string))
                .collect()
        }

        fn plan_statuses(&self) -> Vec<Vec<String>> {
            self.events(EventKind::Plan)
                .iter()
                .map(|p| {
                    p["steps"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|s| s["status"].as_str().unwrap().to_string())
                        .collect()
                })
                .collect()
        }
    }

    fn tool_names(model: &FakeModel, request: usize) -> Vec<String> {
        model.requests()[request]
            .tools
            .iter()
            .map(|t| t.name.clone())
            .collect()
    }

    fn plan_and_delegate() -> FakeModel {
        script(json!([
            call(
                "update_plan",
                json!({"steps": [
                    {"title": "Create done.txt", "checks": [file_exists_check()]}
                ]})
            ),
            call(
                "delegate",
                json!({"task": "Create done.txt containing yes.", "step": 1})
            ),
            call("finish", json!({"summary": "done.txt is in place"})),
            audit_passes(),
        ]))
    }

    #[test]
    fn a_planner_hands_the_work_to_the_executor_and_checks_the_result() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("create done.txt", 20, 600);
        contract.add_command(file_exists_check(), 0);
        let mut planner = plan_and_delegate();
        let mut executor = script(json!([
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            call("finish", json!({"summary": "wrote done.txt"})),
        ]));
        let report = h.start_planning(&mut planner, &mut executor, contract);
        assert_eq!(
            report.outcome,
            Outcome::Verified {
                summary: "done.txt is in place".into()
            }
        );
        assert!(h.path("done.txt").exists());

        // The planner plans and delegates; the executor runs the tools. While every
        // handoff succeeds the planner can read but never gets the tools that write.
        // The last request is the finish audit, which has no tools at all.
        let turns = planner.requests().len() - 1;
        assert!(tool_names(&planner, turns).is_empty());
        for request in 0..turns {
            let planner_tools = tool_names(&planner, request);
            assert!(planner_tools.contains(&"delegate".to_string()));
            assert!(planner_tools.contains(&"update_plan".to_string()));
            // Without finish a planner told to call it loops forever.
            assert!(planner_tools.contains(&"finish".to_string()));
            assert!(planner_tools.contains(&"read_file".to_string()));
            for hands_on in ["write_file", "edit_file"] {
                assert!(!planner_tools.contains(&hands_on.to_string()), "{hands_on}");
            }
        }
        let executor_tools = tool_names(&executor, 0);
        assert!(executor_tools.contains(&"write_file".to_string()));
        assert!(!executor_tools.contains(&"delegate".to_string()));
        // The executor gets the task and the larger goal, not the planner's conversation.
        let asked = user_texts(&executor, 0).join("\n");
        assert!(asked.contains("Create done.txt containing yes."));
        assert!(asked.contains("create done.txt"));
        assert!(!asked.contains("update_plan"));

        // The step's check came from the plan, and the executor's run passed it.
        let child = h.tasks.run("run-1-x1").unwrap().unwrap();
        assert_eq!(child.status, RunStatus::Verified);
        assert_eq!(child.contract.criteria.len(), 1);
        assert_eq!(
            h.plan_statuses(),
            vec![vec!["pending"], vec!["running"], vec!["done"]]
        );

        // The planner's answer is the executor's report.
        let answer = h
            .events(EventKind::ToolResult)
            .into_iter()
            .find(|r| r["name"] == "delegate")
            .unwrap()
            .clone();
        assert_eq!(answer["ok"], true);
        assert_eq!(answer["executor_run"], "run-1-x1");
        let content = answer["content"].as_str().unwrap();
        assert!(content.starts_with("Executor run 1 ended as verified"));
        assert!(content.contains("wrote done.txt"));

        // The executor's events are in the planner's log, wrapped, and replay skips them.
        let wrapped: Vec<(u32, Event)> = h
            .log
            .events()
            .iter()
            .filter_map(crate::delegate::unwrap)
            .collect();
        assert!(wrapped.iter().all(|(n, _)| *n == 1));
        assert!(
            wrapped
                .iter()
                .any(|(_, e)| e.kind == EventKind::RunEnded && e.data["end"] == "verified")
        );
        let replayed = replay(h.log.events(), &Message::system("s"));
        assert_eq!(replayed.steps, 3);
        assert!(replayed.interrupted.is_empty());
    }

    #[test]
    fn a_setup_probe_runs_without_recon_ownership_or_a_large_budget() {
        let mut h = Harness::new();
        let mut planner = script(json!([
            call(
                "delegate",
                json!({
                    "task": "Inspect the workbench and compiler environment",
                    "detail": "Discover the helper schema, target architecture, and compiler path, then report them without creating files.",
                    "actions": ["Run session init and the compiler probe"],
                    // Asking for more does not lift the cap.
                    "max_steps": 40,
                    "probe": true
                })
            ),
            call("finish", json!({"summary": "environment is ready"})),
        ]));
        let mut executor = script(json!([call(
            "finish",
            json!({"summary": "x86 target; compiler is available"})
        ),]));
        let report = h.start_planning(
            &mut planner,
            &mut executor,
            GoalContract::new("Make a cheat", 20, 600),
        );
        assert_needs_review(&report, "environment is ready");
        let child = h.tasks.run("run-1-x1").unwrap().unwrap();
        assert_eq!(child.contract.max_steps, 6);
        assert!(child.contract.criteria.is_empty());
        let asked = user_texts(&executor, 0).join("\n");
        assert!(asked.contains("short read-only probe"));
        assert!(asked.contains("Do not write a report file"));
    }

    #[test]
    fn a_failed_handoff_is_reported_and_the_step_marked_failed() {
        let mut h = Harness::new();
        let contract = GoalContract::new("create done.txt", 3, 600);
        let mut planner = plan_and_delegate();
        // The executor never makes the file and runs out of steps.
        let mut executor = script(json!([
            call("read_file", json!({"path": "missing.txt"})),
            call("read_file", json!({"path": "other.txt"})),
        ]));
        let mut s = settings();
        s.executor_max_steps = Some(2);
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        start_run(services, "run-1", contract, &[], s).unwrap();
        let answer = h
            .events(EventKind::ToolResult)
            .into_iter()
            .find(|r| r["name"] == "delegate")
            .unwrap()
            .clone();
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["outcome"], "step_budget");
        assert!(answer["content"].as_str().unwrap().contains("not passing"));
        assert_eq!(h.plan_statuses().last().unwrap(), &vec!["failed"]);
        // The planner can read from the start; the failed handoff gives it commands
        // beyond reading, says why, and asks for a smaller piece.
        assert!(tool_names(&planner, 1).contains(&"read_file".to_string()));
        let after = planner.requests().len() - 1;
        assert!(tool_names(&planner, after).contains(&"read_file".to_string()));
        assert!(!tool_names(&planner, after).contains(&"write_file".to_string()));
        let told = user_texts(&planner, after).join("\n");
        assert!(
            told.contains("ran out of steps, so the piece was too big"),
            "{told}"
        );
    }

    /// A command that passes, whatever the work.
    fn always_passes() -> &'static str {
        if cfg!(windows) { "exit 0" } else { "true" }
    }

    /// A command the shell cannot parse.
    fn unreadable() -> &'static str {
        if cfg!(windows) {
            "if (Test-Path done.txt { exit 0 }"
        } else {
            "if [ -f done.txt ; then"
        }
    }

    fn results_of(h: &Harness, tool: &str) -> Vec<(bool, String)> {
        h.events(EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["name"] == tool)
            .map(|r| {
                (
                    r["ok"] == true,
                    r["content"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }

    /// Settings of an executor's run, without its planner's.
    fn as_executor() -> SupervisorSettings {
        let mut s = settings();
        s.executor_of = Some(ExecutorOf {
            run: "plan".into(),
            number: 1,
            planner: None,
        });
        s
    }

    fn change_check(command: &str, reason: &str) -> Value {
        call(
            "update_check",
            json!({"check": 1, "command": command, "problem": "stale", "reason": reason}),
        )
    }

    #[test]
    fn a_handoff_with_a_check_that_passes_already_is_refused_until_it_is_changed() {
        let mut h = Harness::new();
        let contract = GoalContract::new("create done.txt", 30, 600);
        let task = |checks: Value| json!({"task": "Create done.txt.", "checks": checks});
        let mut planner = script(json!([
            call("delegate", task(json!([always_passes()]))),
            // The same again is no better, and nor is one that passes beside one that fails.
            call("delegate", task(json!([always_passes()]))),
            call(
                "delegate",
                task(json!([file_exists_check(), always_passes()]))
            ),
            call("delegate", task(json!([unreadable()]))),
            call("delegate", task(json!([file_exists_check()]))),
            call("finish", json!({"summary": "done"})),
        ]));
        let mut executor = script(json!([
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            call("finish", json!({"summary": "wrote it"})),
        ]));
        h.start_planning(&mut planner, &mut executor, contract);
        let results = results_of(&h, "delegate");
        assert_eq!(results.len(), 5, "{results:?}");
        for (ok, content) in &results[..3] {
            assert!(!ok, "{content}");
            assert!(content.contains("already passes"), "{content}");
            assert!(content.contains(&format!("`{}`", always_passes())));
            assert!(!content.contains(&file_exists_check()), "{content}");
        }
        assert!(
            !results[3].0 && results[3].1.contains("the shell cannot read it"),
            "{}",
            results[3].1
        );
        assert!(results[4].0, "{}", results[4].1);
        assert!(results[4].1.contains("Executor run 1 ended as verified"));
        // Only the last was handed out.
        assert_eq!(executor_events(&h, EventKind::RunStarted).len(), 1);
    }

    #[test]
    fn side_by_side_checks_are_tested_in_each_executors_own_copy() {
        let mut h = Harness::new();
        if !git_repo(&h, &[(".gitignore", "local.txt\n")]) {
            eprintln!("git is not available, skipping");
            return;
        }
        // Passes in the planner's folder only: git ignores the file, so no copy has it.
        std::fs::write(h.path("local.txt"), "x").unwrap();
        let only_here = path_exists_check("local.txt");
        // Passes in a copy only.
        let only_there = if cfg!(windows) {
            "if ((Get-Location).Path -like '*worktrees*') { exit 0 } else { exit 1 }"
        } else {
            "case \"$PWD\" in *worktrees*) exit 0;; *) exit 1;; esac"
        };
        let tasks = |second: &str| {
            let mut a = xtask("Write line A in a.txt.", "a.txt");
            let mut b = xtask("Write line B in b.txt.", "b.txt");
            a["checks"] = json!([only_here.clone()]);
            b["checks"] = json!([second]);
            call("delegate_parallel", json!({"tasks": [a, b]}))
        };
        let state = tempfile::tempdir().unwrap();
        let launcher = FakeLauncher {
            writes: vec![("a.txt", "A\n"), ("b.txt", "B\n")],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let mut planner = script(json!([
            briefed(&["Fixtures"]),
            tasks(only_there),
            tasks(only_there),
            tasks(unreadable()),
            tasks("exit 1"),
            call("finish", json!({"summary": "both done"})),
        ]));
        run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
        let results = results_of(&h, "delegate_parallel");
        assert_eq!(results.len(), 4, "{results:?}");
        for (ok, content) in &results[..2] {
            assert!(!ok, "{content}");
            assert!(content.contains("Task 2: before any work"), "{content}");
            assert!(
                content.contains("already passes in this executor's own copy"),
                "{content}"
            );
            assert!(!content.contains("Task 1"), "{content}");
        }
        assert!(
            !results[2].0 && results[2].1.contains("Task 2: the check"),
            "{}",
            results[2].1
        );
        assert!(results[3].0, "{}", results[3].1);
        // A refusal launches nothing and uses up no run number.
        let launched = launcher.launched.borrow();
        let ids: Vec<&str> = launched.iter().map(|l| l.run_id.as_str()).collect();
        assert_eq!(ids, ["run-1-x1", "run-1-x2"]);
        assert_eq!(std::fs::read_to_string(h.path("b.txt")).unwrap(), "B\n");
        // Nor does it leave a copy behind, in the folder or in git's list.
        let trees = state.path().join("run").join("worktrees");
        assert_eq!(std::fs::read_dir(&trees).map_or(0, Iterator::count), 0);
        let listed = std::process::Command::new("git")
            .args(["worktree", "list"])
            .current_dir(h.dir.path())
            .output()
            .unwrap();
        let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
        assert_eq!(listed.lines().count(), 1, "{listed}");
    }

    #[test]
    fn a_check_that_passed_before_an_executor_worked_does_not_verify_its_work() {
        let contract = || {
            let mut c = GoalContract::new("create done.txt", 20, 600);
            c.add_command(always_passes(), 0);
            c
        };
        let finish = || call("finish", json!({"summary": "wrote it"}));
        let write = || call("write_file", json!({"path": "done.txt", "content": "yes"}));

        // Left as it is, the work goes back to the planner unverified, and not in a loop.
        let mut h = Harness::new();
        let mut model = script(json!([write(), finish(), finish(), finish(), finish()]));
        let report = h.start(&mut model, contract(), as_executor());
        assert_eq!(report.steps, 4);
        let Outcome::NeedsReview { report: text } = &report.outcome else {
            panic!("{report:?}");
        };
        assert!(text.contains("passed before any work was done"), "{text}");
        assert_eq!(h.tasks.tasks("run-1").unwrap()[0].status, TaskStatus::Open);
        assert!(
            h.events(EventKind::Verification)
                .iter()
                .all(|v| v["already_passing"] == true)
        );

        // Changed to one that shows the work, it counts.
        let mut h = Harness::new();
        let mut model = script(json!([
            // Before any work, another that passes is no better.
            change_check("exit 0; exit 1", "the old one always passes"),
            write(),
            change_check(&file_exists_check(), "the old one always passes"),
            finish(),
        ]));
        let report = h.start(&mut model, contract(), as_executor());
        assert!(
            matches!(report.outcome, Outcome::Verified { .. }),
            "{report:?}"
        );
        let results = results_of(&h, "update_check");
        assert!(
            !results[0].0 && results[0].1.contains("changed nothing yet"),
            "{}",
            results[0].1
        );
        assert!(results[1].0, "{}", results[1].1);
        assert_eq!(
            h.tasks.tasks("run-1").unwrap()[0].status,
            TaskStatus::Verified
        );
    }

    #[test]
    fn an_executor_changes_a_stale_check_and_its_planner_is_told_why() {
        let mut h = Harness::new();
        let old = path_exists_check("old.txt");
        let mut planner = script(json!([
            call(
                "delegate",
                json!({"task": "Create the note.", "checks": [old.clone()]})
            ),
            call("finish", json!({"summary": "done"})),
        ]));
        let change = |args: Value| {
            let mut all = json!({"check": 1, "command": file_exists_check(), "problem": "stale", "reason": "the note is called done.txt now"});
            for (key, value) in args.as_object().unwrap() {
                all[key] = value.clone();
            }
            call("update_check", all)
        };
        let refused = [
            (json!({"command": unreadable()}), "the shell cannot read it"),
            (
                json!({"command": "nosuchprogram_mr --check"}),
                "not installed",
            ),
            (json!({"command": old.clone()}), "same as the old one"),
            (json!({"command": " "}), "give `command`"),
            (json!({"reason": " "}), "give `reason`"),
            (json!({"problem": "it fails"}), "`malformed` or `stale`"),
            (json!({"check": 7}), "#1"),
        ];
        let mut steps = vec![call(
            "write_file",
            json!({"path": "done.txt", "content": "yes"}),
        )];
        steps.extend(refused.iter().map(|(args, _)| change(args.clone())));
        // It fails its check once first, so there is a failure to put away.
        steps.push(call("finish", json!({"summary": "wrote it"})));
        steps.push(change(json!({})));
        steps.push(call("finish", json!({"summary": "wrote it"})));
        let mut executor = script(Value::Array(steps));
        h.start_planning(
            &mut planner,
            &mut executor,
            GoalContract::new("write a note", 40, 600),
        );

        let results: Vec<Value> = executor_events(&h, EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["name"] == "update_check")
            .collect();
        assert_eq!(results.len(), refused.len() + 1);
        for (result, (_, why)) in results.iter().zip(&refused) {
            let content = result["content"].as_str().unwrap();
            assert_eq!(result["ok"], false, "{content}");
            assert!(content.contains(why), "{content}");
        }
        assert_eq!(results[refused.len()]["ok"], true, "{results:?}");

        // One event, with what the check was, what it is, and why.
        let events = executor_events(&h, EventKind::CheckUpdated);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["old"]["command"], old);
        assert_eq!(events[0]["new"]["command"], file_exists_check());
        assert_eq!(events[0]["reason"], "the note is called done.txt now");
        assert_eq!(events[0]["problem"], "stale");
        assert_eq!(events[0]["passes_now"], true);
        // The store has the same, in the task, the contract, and the history.
        let run = h.tasks.run("run-1-x1").unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Verified);
        assert_eq!(
            run.contract.criteria[0].verifier,
            exits_well(&file_exists_check())
        );
        assert_eq!(run.state["open_failures"], json!([]));
        let history = h.tasks.check_updates("run-1-x1").unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].old, exits_well(&old));
        assert_eq!(
            h.tasks.tasks("run-1-x1").unwrap()[0].verifier,
            history[0].new
        );

        let told = &results_of(&h, "delegate")[0];
        assert!(told.0, "{}", told.1);
        assert!(told.1.contains("It changed its checks"), "{}", told.1);
        assert!(
            told.1.contains("the note is called done.txt now"),
            "{}",
            told.1
        );
    }

    #[test]
    fn a_run_with_a_check_the_shell_cannot_read_does_not_start() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("create done.txt", 20, 600);
        contract.add_command(unreadable(), 0);
        let mut model = script(json!([]));
        let services = Services {
            model: &mut model,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        let error = start_run(services, "run-1", contract, &[], settings()).unwrap_err();
        assert!(
            matches!(&error, SupervisorError::Setup(m) if m.contains("check #1")),
            "{error}"
        );
        assert!(h.tasks.run("run-1").unwrap().is_none());
        assert!(model.requests().is_empty());
    }

    #[test]
    fn a_changed_check_and_its_history_outlast_a_resume() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("create done.txt", 1, 600);
        contract.add_command(path_exists_check("old.txt"), 0);
        let mut model = script(json!([change_check(
            &path_exists_check("mid.txt"),
            "the first name was wrong"
        )]));
        let report = h.start(&mut model, contract, settings());
        assert_eq!(report.outcome, Outcome::StepBudgetExhausted);

        // A second change was logged, and the kill came before it was stored.
        h.log
            .append(
                EventKind::CheckUpdated,
                json!({
                    "task": 1, "step": 1, "problem": "stale", "passes_now": false,
                    "old": exits_well(&path_exists_check("mid.txt")),
                    "new": exits_well(&file_exists_check()),
                    "reason": "it is called done.txt",
                }),
            )
            .unwrap();
        let mut model = script(json!([
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            call("finish", json!({"summary": "wrote it"})),
            audit_passes(),
        ]));
        let report = h.resume(&mut model, Some(10));
        let Outcome::Verified { summary } = &report.outcome else {
            panic!("{report:?}");
        };
        // The person is told the checks are not the ones the run began with.
        assert!(summary.contains("the first name was wrong"), "{summary}");
        assert!(summary.contains("it is called done.txt"), "{summary}");
        let history = h.tasks.check_updates("run-1").unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].old, exits_well(&path_exists_check("old.txt")));
        assert_eq!(history[1].new, exits_well(&file_exists_check()));
        let run = h.tasks.run("run-1").unwrap().unwrap();
        assert_eq!(run.contract.criteria[0].verifier, history[1].new);
        assert_eq!(run.contract.max_steps, 10);
        // Every round since ran the new check.
        let checked = h.events(EventKind::Verification);
        assert_eq!(checked.last().unwrap()["check"], history[1].new.describe());
    }

    #[test]
    fn a_resumed_executor_still_knows_which_checks_passed_before_its_work() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("create done.txt", 1, 600);
        contract.add_command(always_passes(), 0);
        // Its model gives out after one step.
        let mut model = script(writes(1));
        let report = h.start(&mut model, contract, as_executor());
        assert!(
            matches!(report.outcome, Outcome::ModelFailed { .. }),
            "{report:?}"
        );
        let events = h.log.events().to_vec();
        let mut model = script(json!([
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            change_check(&file_exists_check(), "the old one always passes"),
            call("finish", json!({"summary": "wrote it"})),
        ]));
        let services = Services {
            model: &mut model,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        let report = resume_run(services, "run-1", &events, as_executor(), Some(10), None).unwrap();
        assert!(
            matches!(report.outcome, Outcome::Verified { .. }),
            "{report:?}"
        );
        // It did not end on the resume, when the old check passed again.
        assert_eq!(model.requests().len(), 3);
        let resumed = h
            .events(EventKind::Verification)
            .into_iter()
            .find(|v| v["trigger"] == "resume")
            .unwrap();
        assert_eq!(resumed["already_passing"], true);
    }

    #[test]
    fn after_a_failed_handoff_the_planner_reads_but_never_writes() {
        let mut h = Harness::new();
        let contract = GoalContract::new("create done.txt", 30, 600);
        let mut calls = vec![
            call(
                "update_plan",
                json!({"steps": [{"title": "Create done.txt", "checks": [file_exists_check()]}]}),
            ),
            call(
                "delegate",
                json!({"task": "Create done.txt containing yes.", "step": 1}),
            ),
            json!({"text": "STOP: it reads files that are not there."}),
        ];
        for n in 0..3 {
            calls.push(call(
                "shell",
                json!({"command": format!("echo x > look{n}.txt")}),
            ));
        }
        // Reading is never limited.
        for _ in 0..6 {
            calls.push(call("read_file", json!({"path": "plain.txt"})));
        }
        calls.push(call("finish", json!({"summary": "gave up"})));
        let mut planner = script(json!(calls));
        let mut executor = script(json!([
            call("read_file", json!({"path": "missing.txt"})),
            call("read_file", json!({"path": "other.txt"})),
        ]));
        std::fs::write(h.path("plain.txt"), "plain").unwrap();
        let mut s = settings();
        s.executor_max_steps = Some(2);
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        start_run(services, "run-1", contract, &[], s).unwrap();
        let results: Vec<Value> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .cloned()
            .collect();
        let writes: Vec<&Value> = results.iter().filter(|r| r["name"] == "shell").collect();
        assert_eq!(writes.len(), 3, "{writes:?}");
        assert!(writes.iter().all(|r| r["refused"] == true));
        assert!(!h.path("look0.txt").exists());
        // The executor's reads are wrapped in its own events; these are the planner's.
        let reads: Vec<&Value> = results
            .iter()
            .filter(|r| r["name"] == "read_file")
            .collect();
        assert_eq!(reads.len(), 6);
        assert!(reads.iter().all(|r| r["ok"] == true));
        let said = h.user_texts_all();
        assert!(
            said.iter().any(|t| t.contains("Read the files it touched")),
            "{said:?}"
        );
    }

    #[test]
    fn a_handoff_cut_off_by_a_kill_is_settled_when_the_planner_resumes() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("create done.txt", 2, 600);
        contract.add_command(file_exists_check(), 0);
        let mut planner = plan_and_delegate();
        let mut executor = script(json!([
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            call("finish", json!({"summary": "wrote done.txt"})),
        ]));
        // Two planner steps: the plan and the handoff, then the step budget ends it.
        let first = h.start_planning(&mut planner, &mut executor, contract);
        assert_eq!(first.outcome, Outcome::StepBudgetExhausted);
        // As if the process had died while the executor ran.
        let mut record = h.tasks.run("run-1").unwrap().unwrap();
        record.state["delegations"][0]["outcome"] = Value::Null;
        record.state["plan"][0]["status"] = json!("running");
        h.tasks.save_state("run-1", &record.state).unwrap();
        h.tasks
            .set_run_status("run-1-x1", RunStatus::Running, None)
            .unwrap();

        let mut next = script(json!([audit_passes()]));
        let resumed = h.resume(&mut next, None);
        // The executor had made the file before the kill, so the resume finds it done.
        assert!(matches!(resumed.outcome, Outcome::Verified { .. }));
        let state = h.tasks.run("run-1").unwrap().unwrap().state;
        assert_eq!(state["delegations"][0]["outcome"], "interrupted");
        assert_eq!(state["plan"][0]["status"], "pending");
        assert_eq!(
            h.tasks.run("run-1-x1").unwrap().unwrap().status,
            RunStatus::Stopped
        );
    }

    /// The executor's own events, unwrapped from the planner's log.
    /// Makes the harness folder a git repository with `files` committed.
    fn git_repo(h: &Harness, files: &[(&str, &str)]) -> bool {
        let run = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(h.dir.path())
                .output()
                .is_ok_and(|o| o.status.success())
        };
        if !run(&["init", "-q"]) {
            return false;
        }
        run(&["config", "user.name", "Parallel Test"]);
        run(&["config", "user.email", "test@example.invalid"]);
        run(&["config", "commit.gpgsign", "false"]);
        for (name, text) in files {
            std::fs::write(h.path(name), text).unwrap();
        }
        run(&["add", "-A"]) && run(&["commit", "-q", "-m", "start"])
    }

    /// Stands in for executor processes: each launch writes one file in its worktree and
    /// a log that says it finished, and the "process" has ended at once.
    struct FakeLauncher {
        writes: Vec<(&'static str, &'static str)>,
        logs: PathBuf,
        launched: std::cell::RefCell<Vec<crate::parallel::ExecutorLaunch>>,
    }

    struct Ended(PathBuf);

    impl crate::parallel::ExecutorProcess for Ended {
        fn events_path(&self) -> PathBuf {
            self.0.clone()
        }
        fn finished(&mut self) -> bool {
            true
        }
        fn stop(&mut self) {}
    }

    impl crate::parallel::Launcher for FakeLauncher {
        fn launch(
            &self,
            launch: &crate::parallel::ExecutorLaunch,
        ) -> Result<Box<dyn crate::parallel::ExecutorProcess>, String> {
            let i = self.launched.borrow().len();
            let (file, text) = self.writes[i];
            std::fs::write(launch.workdir.join(file), text).unwrap();
            let path = self.logs.join(format!("{}.jsonl", launch.run_id));
            let mut log = crate::eventlog::JsonlEventLog::create(&path).unwrap();
            log.append(EventKind::RunStarted, json!({"goal": launch.goal}))
                .unwrap();
            log.append(
                EventKind::ModelMessage,
                json!({"usage": {"prompt_tokens": 100, "completion_tokens": 5}}),
            )
            .unwrap();
            log.append(
                EventKind::RunEnded,
                json!({"end": "finished", "detail": format!("wrote {file}"), "steps": 2}),
            )
            .unwrap();
            self.launched.borrow_mut().push(launch.clone());
            Ok(Box::new(Ended(path)))
        }
        fn stop_run(&self, _run_id: &str) {}
    }

    /// Stands in for two executor processes: the first finishes, the second is stopped by
    /// the person through the stop file in its own run folder.
    struct StoppedLauncher {
        state: PathBuf,
        launched: std::cell::Cell<usize>,
    }

    impl crate::parallel::Launcher for StoppedLauncher {
        fn launch(
            &self,
            launch: &crate::parallel::ExecutorLaunch,
        ) -> Result<Box<dyn crate::parallel::ExecutorProcess>, String> {
            let i = self.launched.get();
            self.launched.set(i + 1);
            let dir = self.state.join(&launch.run_id);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("events.jsonl");
            let mut log = crate::eventlog::JsonlEventLog::create(&path).unwrap();
            log.append(EventKind::RunStarted, json!({"goal": launch.goal}))
                .unwrap();
            let end = if i == 0 {
                std::fs::write(launch.workdir.join("a.txt"), "A\n").unwrap();
                json!({"end": "finished", "detail": "wrote a.txt", "steps": 2})
            } else {
                std::fs::write(dir.join(crate::paths::STOP_FILE), "").unwrap();
                json!({"end": "stopped", "detail": "stopped", "steps": 1})
            };
            log.append(EventKind::RunEnded, end).unwrap();
            Ok(Box::new(Ended(path)))
        }
        fn stop_run(&self, _run_id: &str) {}
    }

    #[test]
    fn a_side_by_side_executor_the_person_stops_is_reported_as_theirs() {
        let mut h = Harness::new();
        if !git_repo(&h, &[]) {
            eprintln!("git is not available, skipping");
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = StoppedLauncher {
            state: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let mut executor = script(json!([]));
        let mut planner = script(json!([
            call(
                "update_plan",
                json!({"brief": "Two plain text files in a test folder. Each holds one short line ending in a newline; nothing reads them but the checks.", "steps": [
                    {"title": "Fixtures", "detail": "Write a and b, side by side."},
                ]})
            ),
            call(
                "delegate_parallel",
                json!({"tasks": [
                    {"task": "Make a.txt hold the line A.", "step": 1, "owns": ["a.txt"], "checks": ["exit 1"],
                        "detail": "a.txt is a fixture on its own; nothing else reads it, so write only a.txt.",
                        "actions": ["Create a.txt holding the single line A", "In a.txt, end the line with a newline"]},
                    {"task": "Make b.txt hold the line B.", "step": 1, "owns": ["b.txt"], "checks": ["exit 1"],
                        "detail": "b.txt is a fixture on its own; nothing else reads it, so write only b.txt.",
                        "actions": ["Create b.txt holding the single line B", "In b.txt, end the line with a newline"]},
                ]})
            ),
            call("finish", json!({"summary": "a is done"})),
        ]));
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: Some(&launcher),
        };
        let mut s = settings();
        s.model_spec = Some("fake:planner.json".into());
        s.executor_spec = Some("fake:executor.json".into());
        s.run_dir = Some(state.path().join("run-1"));
        let report = start_run(
            services,
            "run-1",
            GoalContract::new("two files", 20, 600),
            &[],
            s,
        )
        .unwrap();
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{:?}",
            report.outcome
        );
        assert_eq!(
            launcher.launched.get(),
            2,
            "{:?}",
            h.events(EventKind::ToolResult)
        );
        let results = h.events(EventKind::ToolResult);
        let together = results
            .iter()
            .find(|r| r["name"] == "delegate_parallel")
            .unwrap();
        let content = together["content"].as_str().unwrap();
        let (first, second) = content.split_once("Task 2:").unwrap();
        assert!(!first.contains("The person stopped"), "{content}");
        assert!(
            second.contains("The person stopped this executor run"),
            "{content}"
        );
        assert!(
            !user_texts(&planner, 2)
                .join("\n")
                .contains("without finishing")
        );
    }

    /// Launches nothing, and makes the executor the person changes to.
    struct SwapLauncher {
        next: std::cell::RefCell<Option<FakeModel>>,
        asked: std::cell::RefCell<Vec<String>>,
    }

    impl crate::parallel::Launcher for SwapLauncher {
        fn launch(
            &self,
            _launch: &crate::parallel::ExecutorLaunch,
        ) -> Result<Box<dyn crate::parallel::ExecutorProcess>, String> {
            Err("not in this test".into())
        }
        fn stop_run(&self, _run_id: &str) {}
        fn executor_model(&self, spec: &str) -> Result<Box<dyn ModelProvider>, String> {
            self.asked.borrow_mut().push(spec.to_string());
            match self.next.borrow_mut().take() {
                Some(model) => Ok(Box::new(model)),
                None => Err(format!("no model {spec}")),
            }
        }
    }

    /// Launches nothing, and makes the planner the person changes to.
    struct PlannerSwap {
        next: std::cell::RefCell<Option<FakeModel>>,
        asked: std::cell::RefCell<Vec<String>>,
    }

    impl crate::parallel::Launcher for PlannerSwap {
        fn launch(
            &self,
            _launch: &crate::parallel::ExecutorLaunch,
        ) -> Result<Box<dyn crate::parallel::ExecutorProcess>, String> {
            Err("not in this test".into())
        }
        fn stop_run(&self, _run_id: &str) {}
        fn planner_model(&self, spec: &str) -> Result<crate::parallel::PlannerModel, String> {
            self.asked.borrow_mut().push(spec.to_string());
            match self.next.borrow_mut().take() {
                Some(model) => Ok(crate::parallel::PlannerModel {
                    model: Box::new(model),
                    compact_at_tokens: 12_345,
                    context_window: Some(20_000),
                }),
                None => Err(format!("no model {spec}")),
            }
        }
    }

    #[test]
    fn the_person_changes_the_runs_own_model_and_its_next_step_uses_it() {
        for builds in [true, false] {
            let mut h = Harness::new();
            // The first model asks for the change, as the window would while it works.
            let mut first = script(json!([
                call(
                    "write_file",
                    json!({"path": "rd/planner_model.request", "content": "fake:second.json"})
                ),
                call("finish", json!({"summary": "the first model finished"})),
            ]));
            let second = script(json!([
                call("write_file", json!({"path": "second.txt", "content": "2"})),
                call("finish", json!({"summary": "the second model finished"})),
            ]));
            let mut s = in_run_dir(&h);
            s.model_spec = Some("fake:first.json".into());
            let launcher = PlannerSwap {
                next: std::cell::RefCell::new(builds.then_some(second)),
                asked: Default::default(),
            };
            let services = Services {
                model: &mut first,
                tools: &h.tools,
                ctx: &h.ctx,
                log: &mut h.log,
                tasks: &mut h.tasks,
                memory: &mut h.memory,
                desktop: None,
                judge: None,
                reflector: None,
                stop: None,
                executor: None,
                planner: None,
                launcher: Some(&launcher),
            };
            let report =
                start_run(services, "run-1", GoalContract::new("g", 10, 600), &[], s).unwrap();
            assert!(
                matches!(report.outcome, Outcome::NeedsReview { .. }),
                "{:?}",
                report.outcome
            );
            assert_eq!(
                *launcher.asked.borrow(),
                vec!["fake:second.json".to_string()]
            );
            assert!(!h.path("rd/planner_model.request").exists());
            let changed = h.events(EventKind::Settings);
            assert_eq!(changed.len(), 1);
            assert_eq!(changed[0]["planner"], "fake:second.json");
            let stored = h.tasks.run("run-1").unwrap().unwrap().settings;
            if builds {
                // The first model answered once; the rest of the run was the second's.
                assert_eq!(first.requests().len(), 1);
                assert!(h.path("second.txt").exists());
                assert_eq!(changed[0]["compact_at_tokens"], 12_345);
                assert_eq!(stored["model_spec"], "fake:second.json");
                assert_eq!(stored["compact_at_tokens"], 12_345);
                assert_eq!(stored["context_window"], 20_000);
            } else {
                // A model that cannot be made leaves the run on the one it had.
                assert_eq!(first.requests().len(), 2);
                assert!(!h.path("second.txt").exists());
                assert!(changed[0]["error"].as_str().unwrap().contains("no model"));
                assert_eq!(stored["model_spec"], "fake:first.json");
            }
        }
    }

    #[test]
    fn the_person_changes_the_executor_and_the_next_handoff_uses_it() {
        let mut h = Harness::new();
        let exists = |name: &str| {
            if cfg!(windows) {
                format!("if (Test-Path {name}) {{ exit 0 }} else {{ exit 1 }}")
            } else {
                format!("test -f {name}")
            }
        };
        let handoff = |name: &str, step: u32| {
            json!({
                "task": format!("Create {name}.txt containing {name}."),
                "step": step,
                "owns": [format!("{name}.txt")],
                "detail": format!("{name}.txt is one of two fixture files; only the checks read it, so write nothing else."),
                "actions": [format!("Create {name}.txt in the folder's top"), format!("In {name}.txt, write the single line {name}")],
            })
        };
        // A lone handoff is sent back once, in case it splits; sent again, it goes.
        let mut planner = script(json!([
            call(
                "update_plan",
                json!({"brief": "Two plain text files in an empty test folder. Each holds one short line; nothing reads them but the checks, and b.txt is made only after a.txt.", "steps": [
                    {"title": "Make a.txt", "checks": [exists("a.txt")]},
                    {"title": "Make b.txt", "checks": [exists("b.txt")]},
                ]})
            ),
            call("delegate", handoff("a", 1)),
            call("delegate", handoff("a", 1)),
            call("delegate", handoff("b", 2)),
            call("delegate", handoff("b", 2)),
            call("finish", json!({"summary": "done"})),
        ]));
        // The first executor writes a.txt and, as the window would while it works, asks
        // for another executor.
        let mut first = script(json!([
            call("write_file", json!({"path": "a.txt", "content": "a"})),
            call(
                "write_file",
                json!({"path": "rd/executor_model.request", "content": "fake:second.json"})
            ),
            call("finish", json!({"summary": "made a"})),
        ]));
        let second = script(json!([
            call("write_file", json!({"path": "b.txt", "content": "b"})),
            call("finish", json!({"summary": "made b"})),
        ]))
        .guarded();
        let mut s = in_run_dir(&h);
        s.executor_spec = Some("fake:first.json".into());
        let launcher = SwapLauncher {
            next: std::cell::RefCell::new(Some(second)),
            asked: Default::default(),
        };
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut first),
            planner: None,
            launcher: Some(&launcher),
        };
        let report = start_run(
            services,
            "run-1",
            GoalContract::new("two files", 30, 600),
            &[],
            s,
        )
        .unwrap();
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{:?}",
            report.outcome
        );
        assert_eq!(
            *launcher.asked.borrow(),
            vec!["fake:second.json".to_string()],
            "{:?}",
            h.events(EventKind::ToolResult)
        );
        // The first executor did only the first handoff; the second made b.txt.
        assert_eq!(first.requests().len(), 3);
        assert_eq!(
            std::fs::read_to_string(h.path("b.txt")).unwrap_or_default(),
            "b",
            "{:?}",
            h.events(EventKind::ToolResult)
        );
        let changed = h.events(EventKind::Settings);
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0]["executor"], "fake:second.json");
        // A resume builds the new one.
        let stored = h.tasks.run("run-1").unwrap().unwrap().settings;
        assert_eq!(stored["executor_spec"], "fake:second.json");
        let told = (0..planner.requests().len())
            .flat_map(|i| user_texts(&planner, i))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            told.contains("The person changed the executor model"),
            "{told}"
        );
        // The new one is guarded: the planner is told, and only it.
        let system = planner.requests()[0].messages[0].text();
        assert!(!system.contains("may decline work"));
        assert!(told.contains("may decline work"), "{told}");
        let executors = serde_json::to_string(&h.events(EventKind::Executor)).unwrap();
        assert!(!executors.contains("may decline work"));
        assert!(!h.path("rd/executor_model.request").exists());
    }

    #[test]
    fn an_executor_change_that_cannot_be_made_or_changes_nothing_leaves_the_run_as_it_was() {
        for (asked_for, builds) in [("fake:first.json", true), ("fake:broken.json", false)] {
            let mut h = Harness::new();
            std::fs::create_dir_all(h.path("rd")).unwrap();
            std::fs::write(h.path("rd/executor_model.request"), asked_for).unwrap();
            let mut planner = script(json!([call("finish", json!({"summary": "-"}))]));
            let mut first = script(json!([]));
            let mut s = in_run_dir(&h);
            s.executor_spec = Some("fake:first.json".into());
            let launcher = SwapLauncher {
                next: std::cell::RefCell::new(builds.then(|| script(json!([])))),
                asked: Default::default(),
            };
            let services = Services {
                model: &mut planner,
                tools: &h.tools,
                ctx: &h.ctx,
                log: &mut h.log,
                tasks: &mut h.tasks,
                memory: &mut h.memory,
                desktop: None,
                judge: None,
                reflector: None,
                stop: None,
                executor: Some(&mut first),
                planner: None,
                launcher: Some(&launcher),
            };
            start_run(services, "run-1", GoalContract::new("x", 5, 60), &[], s).unwrap();
            let stored = h.tasks.run("run-1").unwrap().unwrap().settings;
            assert_eq!(stored["executor_spec"], "fake:first.json", "{asked_for}");
            assert!(!h.path("rd/executor_model.request").exists());
            let changed = h.events(EventKind::Settings);
            if builds {
                // The one already in use: not built again, and nothing to tell.
                assert!(launcher.asked.borrow().is_empty());
                assert!(changed.is_empty(), "{changed:?}");
            } else {
                assert_eq!(changed.len(), 1);
                assert!(changed[0]["error"].as_str().unwrap().contains("no model"));
            }
        }
    }

    fn run_parallel(
        h: &mut Harness,
        launcher: &dyn crate::parallel::Launcher,
        planner: &mut FakeModel,
        run_dir: &Path,
    ) -> SupervisedReport {
        let mut executor = script(json!([]));
        let services = Services {
            model: planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: Some(launcher),
        };
        let mut s = settings();
        s.model_spec = Some("fake:planner.json".into());
        s.executor_spec = Some("fake:executor.json".into());
        s.run_dir = Some(run_dir.to_path_buf());
        start_run(
            services,
            "run-1",
            GoalContract::new("two files", 20, 600),
            &[],
            s,
        )
        .unwrap()
    }

    /// Stands in for executor processes that all reach their step budget.
    struct FailingLauncher {
        logs: PathBuf,
        launched: std::cell::RefCell<Vec<String>>,
    }

    impl crate::parallel::Launcher for FailingLauncher {
        fn launch(
            &self,
            launch: &crate::parallel::ExecutorLaunch,
        ) -> Result<Box<dyn crate::parallel::ExecutorProcess>, String> {
            let path = self.logs.join(format!("{}.jsonl", launch.run_id));
            let mut log = crate::eventlog::JsonlEventLog::create(&path).unwrap();
            log.append(EventKind::RunStarted, json!({"goal": launch.goal}))
                .unwrap();
            log.append(
                EventKind::RunEnded,
                json!({"end": "step_budget", "detail": "out of steps", "steps": 2}),
            )
            .unwrap();
            self.launched
                .borrow_mut()
                .push(bare_task(&launch.goal).to_string());
            Ok(Box::new(Ended(path)))
        }
        fn stop_run(&self, _run_id: &str) {}
    }

    /// Runs a planner that makes `calls` and gives up, with executors that all fail.
    /// Returns what each handoff was answered and the tasks that were started, or `None`
    /// without git.
    fn failing_handoffs(calls: Vec<Value>) -> Option<(Vec<String>, Vec<String>)> {
        let mut h = Harness::new();
        if !git_repo(&h, &[("a.txt", "a\n")]) {
            eprintln!("git is not available, skipping");
            return None;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = FailingLauncher {
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let mut replies = vec![call(
            "update_plan",
            json!({"brief": "Plain text files in a test repository. Each file holds short lines ending in a newline; nothing reads them but the checks.", "steps": [
                {"title": "Fixtures", "detail": "Write the text files, side by side."},
            ]}),
        )];
        replies.extend(calls);
        replies.push(call("finish", json!({"summary": "gave up"})));
        let mut planner = script(Value::Array(replies));
        run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
        let said = h
            .events(EventKind::ToolResult)
            .iter()
            .filter(|r| r["name"] == "delegate_parallel" || r["name"] == "delegate")
            .map(|r| r["content"].as_str().unwrap().to_string())
            .collect();
        Some((said, launcher.launched.take()))
    }

    #[test]
    fn a_batch_gives_each_failed_task_one_retry_and_no_more() {
        let write = |task: &str, file: &str| {
            json!({"task": task, "step": 1, "owns": [file], "checks": ["exit 1"],
                "detail": format!("{file} is one of the fixtures; it shares nothing with the others, so write only {file}."),
                "actions": [format!("Create {file} holding the single line yes"), format!("In {file}, end the line with a newline")]})
        };
        let batch = |a: &Value, b: &Value| call("delegate_parallel", json!({"tasks": [a, b]}));
        let done = write("Create done.txt containing yes.", "done.txt");
        let reworded = write(
            "Attempt 3: create the done.txt file, containing yes.",
            "done.txt",
        );
        let narrower = write("Create done.txt and leave it empty.", "done.txt");
        let [b, c, d] = ["b.txt", "c.txt", "d.txt"]
            .map(|f| write(&format!("Write the greeting for {f} in French."), f));
        let mut background = done.clone();
        background["background"] = json!(true);
        let Some((said, launched)) = failing_handoffs(vec![
            batch(&done, &b),
            batch(&done, &c),
            batch(&done, &c),
            batch(&done, &d),
            batch(&d, &reworded),
            call("delegate", background),
            batch(&narrower, &d),
        ]) else {
            return;
        };
        assert_eq!(said.len(), 7, "{said:#?}");
        // The first repeat is warned about, and holds back the new task beside it.
        assert!(
            said[1].starts_with(
                "none of the tasks was handed out: Task 1: executor run 1 was given nearly the same task"
            ) && !said[1].contains("Task 2:"),
            "{}",
            said[1]
        );
        // After the retry failed too, no batch and no background job takes it.
        for (i, task) in [(3, "Task 1: "), (4, "Task 2: "), (5, "not handed out: ")] {
            assert!(
                said[i].contains(&format!(
                    "{task}nearly the same task has already failed 2 times, last as executor run 3"
                )),
                "{i}: {}",
                said[i]
            );
        }
        // Only the first try, the one retry, and the narrower task were started.
        assert_eq!(launched.len(), 6, "{launched:#?}");
        assert!(launched[4].contains("leave it empty"), "{launched:#?}");
    }

    #[test]
    fn a_batch_cannot_hold_the_one_retry_twice() {
        let find = |task: &str| {
            json!({"task": task, "step": 1, "kind": "outcome",
                "detail": "The later steps need to know this before anything is changed, so only find it out and report.",
                "actions": ["Read a.txt and note what each line holds", "Report the line numbers with their text"]})
        };
        let batch = |a: &Value, b: &Value| call("delegate_parallel", json!({"tasks": [a, b]}));
        let first = find("Find which line of a.txt holds the greeting.");
        let again = find("Attempt 2: find which line of a.txt holds the greeting.");
        let other = find("Report how the fixtures are encoded.");
        let Some((said, launched)) = failing_handoffs(vec![
            batch(&first, &other),
            batch(&first, &other),
            batch(&first, &again),
            batch(&first, &other),
            batch(&first, &other),
        ]) else {
            return;
        };
        assert_eq!(said.len(), 5, "{said:#?}");
        // Every task of the batch is looked at, not only the first.
        assert!(
            said[1].contains("Task 1: executor run 1")
                && said[1].contains("Task 2: executor run 2"),
            "{}",
            said[1]
        );
        assert!(
            said[2].contains("Task 2: it is nearly the same as task 1"),
            "{}",
            said[2]
        );
        assert_eq!(
            said[4].matches("already failed 2 times").count(),
            2,
            "{}",
            said[4]
        );
        assert_eq!(launched.len(), 4, "{launched:#?}");
    }

    #[test]
    fn two_executors_work_side_by_side_and_both_changes_land() {
        let mut h = Harness::new();
        if !git_repo(&h, &[("a.txt", "one\ntwo\n"), ("b.txt", "b\n")]) {
            eprintln!("git is not available, skipping");
            return;
        }
        // Work in progress that the executors must see and that must survive.
        std::fs::write(h.path("wip.txt"), "wip\n").unwrap();
        let state = tempfile::tempdir().unwrap();
        let launcher = FakeLauncher {
            writes: vec![("a.txt", "one\nTWO\n"), ("c.txt", "c\n")],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let mut planner = script(json!([
            call(
                "update_plan",
                json!({"brief": "Two plain text files in a test repository. Each file holds short lines ending in a newline; nothing reads them but the checks.", "steps": [
                    {"title": "Fixtures", "detail": "Change a and add c, side by side."},
                ]})
            ),
            call(
                "delegate_parallel",
                json!({"tasks": [
                    {"task": "Make line two of a.txt upper case.", "step": 1, "owns": ["a.txt"], "checks": ["exit 1"],
                        "detail": "a.txt is the first fixture; the second line must read TWO for the later check.",
                        "actions": ["In a.txt, change line two from two to TWO", "In a.txt, leave line one exactly as it is"]},
                    {"task": "Create c.txt.", "step": 1, "owns": ["c.txt"], "checks": ["exit 1"],
                        "detail": "c.txt is new; it sits beside a.txt and shares nothing with it, so write only c.txt.",
                        "actions": ["Create c.txt holding the single line c", "In c.txt, end the line with a newline"]},
                ]})
            ),
            call("finish", json!({"summary": "both done"})),
        ]));
        let report = run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{:?}",
            report.outcome
        );

        // The planner was offered the tool, and nudged toward it by its plan.
        assert!(tool_names(&planner, 0).contains(&"delegate_parallel".to_string()));
        let plan_result = h
            .events(EventKind::ToolResult)
            .into_iter()
            .find(|r| r["name"] == "update_plan")
            .unwrap()
            .clone();
        assert!(
            plan_result["content"]
                .as_str()
                .unwrap()
                .contains("in one delegate_parallel call")
        );
        // Each executor got its own worktree.
        let launched = launcher.launched.borrow();
        assert_eq!(launched.len(), 2);
        assert_ne!(launched[0].workdir, launched[1].workdir);
        assert_eq!(launched[0].run_id, "run-1-x1");
        assert_eq!(launched[1].number, 2);
        assert!(launched[0].goal.contains("Make line two"));
        // Each executor is told its area and who works beside it.
        assert!(
            launched[0]
                .goal
                .contains("You own only these files and folders: a.txt.")
        );
        // And its file tools are kept out of the other's area.
        assert_eq!(launched[0].keep_out, vec!["c.txt"]);
        assert_eq!(launched[1].keep_out, vec!["a.txt"]);
        // It is told to mark its plan right above the plan, and reads the plan before its
        // area, as an executor working alone does.
        let goal = &launched[0].goal;
        let plan_at = goal
            .find("Keep this plan marked as you work: call mark_step")
            .expect(goal);
        assert!(
            goal[plan_at..].starts_with("Keep this plan marked")
                && goal
                    .contains("next call. The person watching sees it.\nYour plan, in order:\n1. "),
            "{goal}"
        );
        assert!(
            plan_at < goal.find("You own only these files").unwrap(),
            "{goal}"
        );
        // Each executor got its own plan, and both share the planner's phase.
        assert!(
            launched[0]
                .goal
                .contains("Your plan, in order:\n1. In a.txt, change line two")
        );
        assert!(
            launched[1]
                .goal
                .contains("2. In c.txt, end the line with a newline")
        );
        assert_eq!(delegate::goal_actions(&launched[1].goal).len(), 2);
        assert!(
            launched[0]
                .goal
                .contains("This is part of phase 1 of the planner's plan: Fixtures.")
        );
        // Every executor is briefed on the project and on why its work exists.
        assert!(
            launched[0]
                .goal
                .contains("About the project, for every executor on it:\nTwo plain text files")
        );
        assert!(
            launched[1]
                .goal
                .contains("Why this work, and how it fits:\nc.txt is new")
        );
        assert!(
            launched[0]
                .goal
                .contains("Now, at the same time: Create c.txt., which owns c.txt")
        );
        assert!(launched[1].goal.contains(
            "Now, at the same time: Make line two of a.txt upper case., which owns a.txt"
        ));

        // Both changes are in the working tree, the work in progress is still there, and
        // the worktrees are gone.
        assert_eq!(
            std::fs::read_to_string(h.path("a.txt")).unwrap(),
            "one\nTWO\n"
        );
        assert!(h.path("c.txt").exists());
        assert!(h.path("wip.txt").exists());
        assert!(!launched[0].workdir.exists());

        // The planner saw one report per task, and the executors' events are in its log.
        let result = h
            .events(EventKind::ToolResult)
            .into_iter()
            .find(|r| r["name"] == "delegate_parallel")
            .unwrap()
            .clone();
        assert_eq!(result["ok"], true);
        let content = result["content"].as_str().unwrap();
        assert!(content.contains("Task 1: Make line two"), "{content}");
        assert!(content.contains("Task 2: Create c.txt."));
        assert_eq!(
            content.matches("were applied to the working tree").count(),
            2
        );
        assert!(content.contains("+TWO"));
        let ended = executor_events(&h, EventKind::RunEnded);
        assert_eq!(ended.len(), 2);
        assert_eq!(h.plan_statuses().last().unwrap(), &vec!["done"]);
        let state: RunState =
            serde_json::from_value(h.tasks.run("run-1").unwrap().unwrap().state).unwrap();
        assert_eq!(state.delegations.len(), 2);
        assert!(
            state
                .delegations
                .iter()
                .all(|d| d.outcome.as_deref() == Some("finished"))
        );
        assert_eq!(state.delegations[0].tokens.input, 100);
    }

    #[test]
    fn delegate_calls_that_went_out_as_a_refused_handoff_are_told_so_and_a_finish_waits() {
        let mut h = Harness::new();
        if !git_repo(&h, &[("a.txt", "a\n"), ("b.txt", "b\n")]) {
            eprintln!("git is not available, skipping");
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = FakeLauncher {
            writes: vec![("a.txt", "A\n"), ("b.txt", "B\n")],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        // The first handoff has no `owns`, so the handoff they make together is refused.
        let mut planner = script(json!([
            {"tool_calls": [
                {"name": "delegate", "arguments": {"task": "Add power to a.txt."}},
                {"name": "delegate", "arguments": xtask("Write b.", "b.txt")},
                {"name": "finish", "arguments": {"summary": "both done"}},
            ]},
            call("finish", json!({"summary": "-"})),
        ]));
        run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
        assert!(launcher.launched.borrow().is_empty());
        let results: Vec<Value> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .cloned()
            .collect();
        let first = results
            .iter()
            .find(|r| r["name"] == "delegate_parallel")
            .unwrap();
        assert_eq!(first["ok"], false, "{first}");
        let second = results.iter().find(|r| r["name"] == "delegate").unwrap();
        assert_eq!(second["ok"], false, "{second}");
        let said = second["content"].as_str().unwrap();
        assert!(
            said.starts_with("not done:") && !said.contains("covers this one"),
            "{said}"
        );
        let finish = results.iter().find(|r| r["name"] == "finish").unwrap();
        assert_eq!(finish["ok"], false, "{finish}");
        assert!(
            finish["content"]
                .as_str()
                .unwrap()
                .starts_with("not checked:"),
            "{finish}"
        );
    }

    #[test]
    fn several_delegate_calls_in_one_reply_go_out_side_by_side() {
        let mut h = Harness::new();
        if !git_repo(&h, &[("a.txt", "a\n"), ("b.txt", "b\n")]) {
            eprintln!("git is not available, skipping");
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = FakeLauncher {
            writes: vec![("a.txt", "A\n"), ("b.txt", "B\n"), ("c.txt", "C\n")],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let handoff = |file: &str| {
            json!({"name": "delegate", "arguments": {
                "task": format!("Rewrite {file} in upper case."), "step": 1, "owns": [file], "checks": ["exit 1"],
                "detail": format!("{file} is one fixture of three; nothing else reads it, so change only {file}."),
                "actions": [format!("In {file}, turn the line upper case"), format!("In {file}, keep the newline at the end")]}})
        };
        let mut planner = script(json!([
            call(
                "update_plan",
                json!({"brief": "Three plain text files in a test repository. Each holds one short line ending in a newline; nothing reads them but the checks.", "steps": [
                    {"title": "Fixtures", "detail": "Upper case a, b, and c, side by side."},
                ]})
            ),
            {"tool_calls": [handoff("a.txt"), handoff("b.txt"), handoff("c.txt")]},
            call("finish", json!({"summary": "all three done"})),
        ]));
        let report = run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{:?}",
            report.outcome
        );

        // All three went out at once, each to its own executor.
        let launched = launcher.launched.borrow();
        assert_eq!(launched.len(), 3);
        assert!(launched[2].goal.contains("Rewrite c.txt"));
        assert!(launched[0].goal.contains("Now, at the same time:"));
        drop(launched);
        let results = h.events(EventKind::ToolResult);
        let together = results
            .iter()
            .find(|r| r["name"] == "delegate_parallel")
            .unwrap();
        assert_eq!(together["ok"], true, "{together}");
        assert!(
            together["content"]
                .as_str()
                .unwrap()
                .contains("Task 3: Rewrite c.txt")
        );
        let rest: Vec<_> = results.iter().filter(|r| r["name"] == "delegate").collect();
        assert_eq!(rest.len(), 2);
        assert!(rest.iter().all(|r| {
            r["content"]
                .as_str()
                .unwrap()
                .contains("handed out side by side")
        }));
        assert!(
            !results
                .iter()
                .any(|r| r["content"].as_str().unwrap_or("").contains("skipped"))
        );
        // Every call the planner made was answered, so its next request is well formed.
        let answered: Vec<String> = results
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect();
        for call in h.events(EventKind::ToolCall) {
            assert!(answered.contains(&call["id"].as_str().unwrap().to_string()));
        }
        assert_eq!(std::fs::read_to_string(h.path("c.txt")).unwrap(), "C\n");
    }

    #[test]
    fn changes_outside_an_executors_area_are_reported_as_crosswork() {
        let mut h = Harness::new();
        if !git_repo(&h, &[("a.txt", "a\n"), ("b.txt", "b\n")]) {
            eprintln!("git is not available, skipping");
            return;
        }
        let state = tempfile::tempdir().unwrap();
        // The first executor owns a.txt but writes b.txt.
        let launcher = FakeLauncher {
            writes: vec![("b.txt", "B\n"), ("c.txt", "c\n")],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let step = |title: &str, owns: &str| {
            json!({"title": title, "owns": [owns], "checks": ["exit 1"],
            "detail": format!("{owns} is one of the fixture files; nothing else reads it yet."),
            "actions": [
                format!("In {owns}, replace the single line with its upper case form"),
                format!("In {owns}, keep the trailing newline after the line"),
            ]})
        };
        let mut planner = script(json!([
            briefed(&["Fixtures"]),
            call(
                "delegate_parallel",
                json!({"tasks": [xtask("Change a.", "a.txt"), xtask("Add c.", "c.txt")]})
            ),
            // A later plan that splits a.txt and b.txt across side by side steps is warned.
            call(
                "update_plan",
                json!({
                    "brief": "Fixture files in a test repository, each one short line ending in a newline; only the checks read them, and no code depends on their contents.",
                    "steps": [step("Upper a", "a.txt"), step("Upper b", "b.txt")],
                })
            ),
            call("finish", json!({"summary": "done"})),
        ]));
        run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
        let result = h
            .events(EventKind::ToolResult)
            .into_iter()
            .find(|r| r["name"] == "delegate_parallel")
            .unwrap()
            .clone();
        let content = result["content"].as_str().unwrap();
        assert!(
            content.contains(
                "CROSSWORK, NOT MERGED: it changed files outside its area (a.txt): b.txt"
            ),
            "{content}"
        );
        assert_eq!(content.matches("CROSSWORK").count(), 1);
        // Its change to another's file stayed out of the working tree, saved apart; the
        // second one's own file went in.
        assert_eq!(std::fs::read_to_string(h.path("b.txt")).unwrap(), "b\n");
        assert_eq!(std::fs::read_to_string(h.path("c.txt")).unwrap(), "c\n");
        assert!(content.contains("-outside.patch"), "{content}");
        // The coupling is remembered, and the next plan that splits it is warned.
        let recorded = h
            .events(EventKind::Memory)
            .into_iter()
            .filter(|m| m["action"] == "coupling_recorded")
            .count();
        assert_eq!(recorded, 1);
        let plan = h
            .events(EventKind::ToolResult)
            .into_iter()
            .rfind(|r| r["name"] == "update_plan")
            .unwrap()
            .clone();
        let said = plan["content"].as_str().unwrap();
        assert_eq!(plan["ok"], true, "{said}");
        assert!(
            said.contains(
                "Warning: memory says a.txt and b.txt change together, but steps 1 and 2"
            ),
            "{said}"
        );
    }

    #[test]
    fn an_executor_s_memory_is_about_its_own_task_and_area() {
        let task = "Add the parser.\n\nAbout the project, for every executor on it:\nA CLI.\n\nThis step's area is: src/parser, src/lexer.rs. Keep your changes inside it.\n\nThe team: you are one of several.";
        let goal = delegate::executor_goal(task, "Build the tool", false);
        assert_eq!(bare_task(&goal), "Add the parser.");
        assert_eq!(goal_area(&goal), vec!["src/parser", "src/lexer.rs"]);
        let side = "Change a.\n\nYou own only these files and folders: a.txt. Other executors are working.";
        assert_eq!(goal_area(side), vec!["a.txt"]);
        assert!(goal_area("Build the tool").is_empty());
    }

    #[test]
    fn phases_may_be_broad_but_each_executor_plan_must_be_precise() {
        let mut h = Harness::new();
        if !git_repo(&h, &[("a.txt", "a\n")]) {
            eprintln!("git is not available, skipping");
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = FakeLauncher {
            writes: vec![("a.txt", "A\n"), ("b.txt", "b\n")],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let mut planner = script(json!([
            // Broad phases are the planner's own business.
            call(
                "update_plan",
                json!({"steps": [{"title": "Look around"}, {"title": "Build everything"}]})
            ),
            // A handoff without a plan of its own, or before the team has a brief, is refused.
            call(
                "delegate_parallel",
                json!({"tasks": [
                    {"task": "Do a", "owns": ["a.txt"]},
                    {"task": "Do b", "owns": ["b.txt"], "actions": ["do it", "In b.txt, write the second line"]},
                ]})
            ),
            briefed(&["Look around", "Build everything"]),
            // A precise plan over several files handed out alone is sent back once, to be
            // split.
            call("delegate", {
                let mut both = xtask("Write a and b.", "a.txt");
                both["owns"] = json!(["a.txt", "b.txt"]);
                both
            }),
            call(
                "delegate_parallel",
                json!({"tasks": [xtask("Write a.", "a.txt"), xtask("Write b.", "b.txt")]})
            ),
            call("finish", json!({"summary": "-"})),
        ]));
        run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
        let results: Vec<Value> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .cloned()
            .collect();
        let text = |i: usize| results[i]["content"].as_str().unwrap().to_string();
        assert_eq!(results[0]["ok"], true, "{}", text(0));
        assert!(
            text(0).contains("Add `brief` before you hand out work"),
            "{}",
            text(0)
        );
        assert_eq!(results[1]["ok"], false);
        assert!(text(1).contains("task 1: it needs `detail`"), "{}", text(1));
        assert!(text(1).contains("needs `actions`"));
        assert!(text(1).contains("\"do it\" is too vague"), "{}", text(1));
        assert!(text(1).contains("the plan needs `brief`"));
        assert_eq!(results[2]["ok"], true);
        assert!(
            text(3).contains("not handed out yet: this is one executor alone"),
            "{}",
            text(3)
        );
        assert_eq!(results[4]["ok"], true, "{}", text(4));
        assert_eq!(launcher.launched.borrow().len(), 2);
    }

    #[test]
    fn a_failure_found_by_words_alone_must_share_more_than_the_tool() {
        let item = |kind, context: &str, note: &str, stance, exact| BriefingItem {
            record: makingrest_memory::MemoryRecord {
                id: RecordId(1),
                body: RecordBody {
                    kind,
                    source: Source::Runtime,
                    scope: Scope::Global,
                    platforms: vec![],
                    fingerprint: None,
                    context: context.into(),
                    error: None,
                    note: note.into(),
                    attempted_fix: None,
                    outcome: FixOutcome::Untried,
                    evidence: vec![],
                    linked: vec![],
                    meta: RecordMeta::new(Origin::RuntimeFailure),
                },
                confidence: makingrest_memory::Confidence::new(0.5),
                confirmations: 0,
                contradictions: 0,
                feedback: Default::default(),
                status: makingrest_memory::RecordStatus::Active,
                superseded_by: None,
                created_at: std::time::SystemTime::UNIX_EPOCH,
                updated_at: std::time::SystemTime::UNIX_EPOCH,
                project_id: None,
                game_id: None,
                target_hash: None,
                ckey: None,
                pinned: false,
                distinct_runs: 1,
                last_used_at: None,
                tokens: 0,
            },
            stance,
            exact,
        };
        let action = "shell: python check.py";
        let ls = |exact| {
            item(
                RecordKind::Failure,
                "shell: ls -la",
                "`shell: ls -la` failed: Get-ChildItem : A parameter cannot be found that matches parameter name 'la'.",
                Stance::WarnsOfFailure,
                exact,
            )
        };
        assert!(!bears_on(&ls(false), action));
        // The same fingerprint always bears on it.
        assert!(bears_on(&ls(true), action));
        let check = item(
            RecordKind::Failure,
            "shell: python check.py",
            "`shell: python check.py` failed: failing tests",
            Stance::WarnsOfFailure,
            false,
        );
        assert!(bears_on(&check, action));
        let fact = item(
            RecordKind::Fact,
            "tests",
            "tests/: tests at the project root",
            Stance::Informs,
            false,
        );
        assert!(bears_on(&fact, action));
    }

    #[test]
    fn a_briefing_leaves_out_a_failure_this_run_saw_and_has_not_tried_to_fix() {
        let body = |kind, outcome, run: &str| RecordBody {
            kind,
            source: Source::Runtime,
            scope: Scope::Global,
            platforms: vec![],
            fingerprint: None,
            context: "verify #1".into(),
            error: None,
            note: "`verify #1` failed".into(),
            attempted_fix: None,
            outcome,
            evidence: vec![Evidence::Event(3), Evidence::Run(run.into())],
            linked: vec![],
            meta: RecordMeta::new(Origin::RuntimeFailure),
        };
        let open = |run| body(RecordKind::Failure, FixOutcome::Untried, run);
        // The planner's own, its executor's, and the planner's seen from the executor.
        assert!(restates_own_failure(&open("r1"), "r1"));
        assert!(restates_own_failure(&open("r1-x2"), "r1"));
        assert!(restates_own_failure(&open("r1"), "r1-x2"));
        // Another run's failure, or one with a fix tried, or a lesson, says something new.
        assert!(!restates_own_failure(&open("r0"), "r1"));
        assert!(!restates_own_failure(&open("r10"), "r1"));
        assert!(!restates_own_failure(
            &body(RecordKind::Failure, FixOutcome::Failed, "r1"),
            "r1"
        ));
        assert!(!restates_own_failure(
            &body(RecordKind::Lesson, FixOutcome::Untried, "r1"),
            "r1"
        ));
    }

    #[test]
    fn a_handoff_that_claims_the_whole_project_owns_the_files_it_names() {
        let named = |owns: &[&str]| {
            let owns: Vec<String> = owns.iter().map(|s| s.to_string()).collect();
            Supervisor::better_owns(
                &owns,
                "Add --top N to wordcount.py. Do not change test_wordcount.py.",
                &[],
            )
        };
        let want = Some(vec!["wordcount.py".to_string()]);
        assert_eq!(named(&[]), want);
        assert_eq!(named(&["C:/work/add-cli-flag/work"]), want);
        assert_eq!(named(&["."]), want);
        assert_eq!(named(&["src/cli.py"]), None);
        assert_eq!(Supervisor::better_owns(&[], "Make it faster", &[]), None);
    }

    #[test]
    fn a_read_asked_for_again_after_the_unchanged_note_gets_the_text() {
        let mut h = Harness::new();
        let text: String = (1..=60)
            .map(|i| format!("line {i} of the pager\n"))
            .collect();
        std::fs::write(h.path("pager.py"), &text).unwrap();
        let read = || call("read_file", json!({"path": "pager.py"}));
        let mut model = script(json!([
            read(),
            read(),
            read(),
            read(),
            read(),
            call("finish", json!({"summary": "-"}))
        ]));
        h.start(&mut model, GoalContract::new("read", 10, 60), settings());
        let reads: Vec<String> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["name"] == "read_file")
            .map(|r| r["content"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(reads.len(), 5);
        assert!(reads[0].starts_with("line 1"));
        assert!(
            reads[1].starts_with("[unchanged since you read it at step 1"),
            "{}",
            reads[1]
        );
        assert!(reads[2].starts_with("line 1"), "{}", reads[2]);
        // From then on the text is not sent again, only a note to move on.
        assert!(
            reads[3].starts_with("[you have now read this 4 times"),
            "{}",
            reads[3]
        );
        assert!(reads[3].contains("read at step 3"), "{}", reads[3]);
        assert!(
            reads[4].starts_with("[you have now read this 5 times"),
            "{}",
            reads[4]
        );

        // A short file is sent whole each time, until rereading it becomes a loop.
        let mut h = Harness::new();
        std::fs::write(h.path("report.py"), "from inventory import calc_total\n").unwrap();
        let read = || call("read_file", json!({"path": "report.py"}));
        let mut model = script(json!([
            read(),
            read(),
            read(),
            read(),
            call("finish", json!({"summary": "-"}))
        ]));
        h.start(&mut model, GoalContract::new("read", 10, 60), settings());
        let reads: Vec<String> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["name"] == "read_file")
            .map(|r| r["content"].as_str().unwrap().to_string())
            .collect();
        assert!(
            reads[..3].iter().all(|r| r.starts_with("from inventory")),
            "{reads:?}"
        );
        assert!(
            reads[3].starts_with("[you have now read this 4 times"),
            "{}",
            reads[3]
        );
    }

    #[test]
    fn one_task_handed_out_side_by_side_goes_to_one_executor() {
        let mut h = Harness::new();
        if !git_repo(&h, &[("wordcount.py", "x\n")]) {
            eprintln!("git is not available, skipping");
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = FakeLauncher {
            writes: vec![],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        // How one model sent it: the task in one entry, the rest in the next, with a step
        // number and no plan.
        let mut planner = script(json!([
            call(
                "delegate_parallel",
                json!({"tasks": [
                    {"task": "Add --top N to wordcount.py"},
                    {"step": 1, "owns": ["wordcount.py"], "checks": ["exit 1"],
                     "detail": "wordcount.py is the whole program; test_wordcount.py says how --top behaves.",
                     "actions": ["In wordcount.py, add a --top option to the argument parser", "In wordcount.py, print the N most common words when --top is given"]},
                ]})
            ),
            call("finish", json!({"summary": "-"})),
        ]));
        run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
        let results: Vec<Value> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .cloned()
            .collect();
        let first = &results[0];
        assert_eq!(first["name"], "delegate", "{first}");
        let said = first["content"].as_str().unwrap();
        assert!(said.starts_with("Executor run 1 ended"), "{said}");
        let calls = h.events(EventKind::ToolCall);
        assert_eq!(calls.iter().filter(|c| c["id"] == first["id"]).count(), 1);
    }

    #[test]
    fn executors_preserve_an_explicit_game_none() {
        assert_eq!(
            executor_game_id(Some("none"), Some("auto-detected".into())).as_deref(),
            Some("none")
        );
        assert_eq!(
            executor_game_id(Some("NONE"), None).as_deref(),
            Some("none")
        );
        assert_eq!(
            executor_game_id(None, Some("auto-detected".into())).as_deref(),
            Some("auto-detected")
        );
    }

    #[test]
    fn executors_receive_the_workbench_profile_game_and_menu() {
        let mut h = Harness::new();
        if !git_repo(&h, &[("a.txt", "one\ntwo\n"), ("b.txt", "b\n")]) {
            eprintln!("git is not available, skipping");
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = FakeLauncher {
            writes: vec![("a.txt", "one\nTWO\n"), ("b.txt", "B\n")],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let mut executor = script(json!([]));
        let mut planner = script(json!([
            call(
                "update_plan",
                json!({"brief": "Two plain text files in a test repository. Each file holds short lines ending in a newline; nothing reads them but the checks.", "steps": [
                    {"title": "Fixtures", "detail": "Change a and b, side by side."},
                ]})
            ),
            call(
                "delegate_parallel",
                json!({"tasks": [
                    {"task": "Make line two of a.txt upper case.", "step": 1, "owns": ["a.txt"], "checks": ["exit 1"],
                        "detail": "a.txt is the first fixture; the second line must read TWO for the later check.",
                        "actions": ["In a.txt, change line two from two to TWO", "In a.txt, leave line one exactly as it is"]},
                    {"task": "Make b.txt hold the single line B.", "step": 1, "owns": ["b.txt"], "checks": ["exit 1"],
                        "detail": "b.txt is a fixture on its own; nothing else reads it, so write only b.txt.",
                        "actions": ["Create b.txt holding the single line B", "In b.txt, end the line with a newline"]},
                ]})
            ),
            call("finish", json!({"summary": "-"})),
        ]));
        let profile = makingrest_wbcore::resolve(&makingrest_wbcore::ProfileInputs {
            mode: makingrest_wbcore::Mode::Dma,
            engine: Some(makingrest_wbcore::EngineFamily::UnityIl2Cpp),
            ..makingrest_wbcore::ProfileInputs::default()
        });
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: Some(&launcher),
        };
        let mut s = settings();
        s.model_spec = Some("fake:planner.json".into());
        s.executor_spec = Some("fake:executor.json".into());
        s.run_dir = Some(state.path().join("run"));
        s.workbench = Some(makingrest_wbcore::WorkbenchSettings {
            mode: makingrest_wbcore::Mode::Dma,
            profile: Some(profile.clone()),
            menu_template: Some("default".into()),
            ..Default::default()
        });
        s.game_id = Some("game-42".into());
        start_run(
            services,
            "run-1",
            GoalContract::new("two files", 20, 600),
            &[],
            s,
        )
        .unwrap();
        let launched = launcher.launched.borrow();
        assert_eq!(
            launched.len(),
            2,
            "two executor processes; results {:?}",
            h.events(EventKind::ToolResult)
        );
        let first = &launched[0];
        assert_eq!(first.workbench_mode, Some(makingrest_wbcore::Mode::Dma));
        assert_eq!(first.game_id.as_deref(), Some("game-42"));
        assert_eq!(first.menu_template.as_deref(), Some("default"));
        assert_eq!(
            first.menu_template_snapshot.as_deref(),
            Some(state.path().join("run/workbench/menu.json").as_path())
        );
        let passed = first.profile.as_ref().expect("profile passed to executor");
        assert_eq!(passed, &profile);
        assert_eq!(launched[1].profile.as_ref(), Some(&profile));
    }

    #[test]
    fn a_slip_in_calling_a_tool_is_not_kept_as_a_failure() {
        assert!(own_slip("missing string argument `command`"));
        assert!(own_slip(
            "exit code 1\n\nstderr:\nThe token '&&' is not a valid statement separator in this version.\n    + CategoryInfo          : ParserError: (:) [], ParentContainsErrorRecordException"
        ));
        assert!(!own_slip(
            "exit code 1\n\nstderr:\nCALC_MODE is not set. Run the tests with: python check.py"
        ));
        assert!(!own_slip(
            "could not read `a.py` as text: The system cannot find the file specified."
        ));
        // A tool's own error is judged by its message alone, not by its other fields.
        let error = |code: &str, message: &str, fix: &str| json!({"ok": false, "code": code, "message": message, "fix": fix, "retryable": false});
        let missing = "missing string argument `command`";
        assert!(own_slip(
            &error("InvalidArgument", missing, "set `command`").to_string()
        ));
        assert!(!own_slip(
            &error("FileNotFound", "could not read `a.py`", missing).to_string()
        ));
        let mut timeout = error("Timeout", "timed out after 1s", "use `background`");
        timeout["stderr"] = json!("ParserError: raised by the project's own parser");
        assert!(!own_slip(&timeout.to_string()));
        // JSON that is not a tool's error is read whole, as any other text is.
        assert!(own_slip(r#"{"message": "x", "stderr": "ParserError"}"#));

        let mut h = Harness::new();
        let mut model = script(json!([
            call("shell", json!({})),
            call("shell", json!({})),
            call("finish", json!({"summary": "-"})),
        ]));
        h.start(&mut model, GoalContract::new("slip", 10, 60), settings());
        let said = h.events(EventKind::ToolResult)[0]["content"].clone();
        let said: Value = serde_json::from_str(said.as_str().unwrap()).unwrap();
        assert_eq!(said["code"], "InvalidArgument", "{said}");
        assert_eq!(said["message"], missing, "{said}");
        assert!(
            !h.events(EventKind::Memory)
                .iter()
                .any(|m| m["action"] == "failure_recorded" || m["action"] == "failure_repeated"),
            "{:?}",
            h.events(EventKind::Memory)
        );
    }

    #[test]
    fn a_failure_signature_reads_an_envelope_s_message_and_plain_output_whole() {
        let signature = |content: &str| error_signature(&what_failed(content));
        let output = "running 3 tests\ntest adds ... FAILED\ntest subs ... ok\ntest divides ... FAILED\n\ntest result: FAILED";
        let envelope = |fix: &str| {
            json!({"ok": false, "code": "HookFailed", "message": output, "fix": fix, "retryable": false, "stdout": "test other ... FAILED"})
                .to_string()
        };
        // The message has its lines back, and no other field changes the signature.
        assert_eq!(signature(&envelope("x")), "failing tests: adds, divides");
        assert_eq!(signature(&envelope("x")), signature(&envelope("error: y")));
        // A command that ran and failed is plain text, as before.
        let plain = format!("exit code 101\n\nstdout:\n{output}");
        assert_eq!(what_failed(&plain), plain);
        assert_eq!(signature(&plain), "failing tests: adds, divides");
        // So is JSON a command printed that is not a tool's error.
        for other in [
            r#"{"ok": true, "code": "X", "message": "m"}"#,
            r#"{"ok": false, "message": "m"}"#,
            r#"{"ok": false, "code": "X"}"#,
            "[1]",
        ] {
            assert_eq!(what_failed(other), other);
        }

        // In a run: a command that fails, and one that is cut short after some output.
        let mut h = Harness::new();
        let (fails, hangs) = if cfg!(windows) {
            (
                "Write-Output 'test adds ... FAILED'; Write-Output 'test subs ... ok'; exit 3",
                "Write-Output 'one'; Write-Output 'two'; Start-Sleep -Seconds 30",
            )
        } else {
            (
                "echo 'test adds ... FAILED'; echo 'test subs ... ok'; exit 3",
                "echo one; echo two; sleep 30",
            )
        };
        let mut model = script(json!([
            call("shell", json!({"command": fails})),
            call("shell", json!({"command": hangs, "timeout_secs": 2})),
            call("finish", json!({"summary": "-"})),
        ]));
        h.start(&mut model, GoalContract::new("sign", 10, 60), settings());
        let results = h.events(EventKind::ToolResult);
        assert!(
            results[0]["content"]
                .as_str()
                .unwrap()
                .starts_with("exit code 3")
        );
        let cut: Value = serde_json::from_str(results[1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(cut["code"], "Timeout", "{cut}");
        let notes: Vec<String> = h
            .memory
            .all(true)
            .unwrap()
            .into_iter()
            .filter(|r| r.body.kind == RecordKind::Failure)
            .map(|r| r.body.note)
            .collect();
        assert!(
            notes
                .iter()
                .any(|n| n.ends_with("failed: failing tests: adds")),
            "{notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|n| n.contains("timed out") && !n.contains("\"code\"")),
            "{notes:?}"
        );
    }

    #[test]
    fn a_vague_handoff_sent_again_and_again_goes_out_on_the_third_try() {
        let mut h = Harness::new();
        if !git_repo(&h, &[("stats.py", "x\n")]) {
            eprintln!("git is not available, skipping");
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = FakeLauncher {
            writes: vec![],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let vague = || {
            call(
                "delegate",
                json!({"task": "Implement stats.py so test_stats.py passes. Do not edit test_stats.py."}),
            )
        };
        let mut planner = script(json!([
            vague(),
            vague(),
            vague(),
            call("finish", json!({"summary": "-"}))
        ]));
        run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
        let results: Vec<Value> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["name"] == "delegate")
            .cloned()
            .collect();
        let text = |i: usize| results[i]["content"].as_str().unwrap().to_string();
        assert!(text(0).starts_with("not handed out"), "{}", text(0));
        // The owns came from the file the task names, so that is not what it lacks.
        assert!(!text(0).contains("no `owns`"), "{}", text(0));
        assert!(text(1).starts_with("not handed out"), "{}", text(1));
        assert!(text(2).starts_with("Executor run 1 ended"), "{}", text(2));
        let told = h.events(EventKind::UserMessage).into_iter().any(|m| {
            m["text"]
                .as_str()
                .unwrap_or("")
                .contains("handed that work out as it was")
        });
        assert!(told);
    }

    #[test]
    fn a_refused_handoff_is_fixed_by_sending_only_what_it_lacked() {
        let mut h = Harness::new();
        if !git_repo(&h, &[("stats.py", "x\n")]) {
            eprintln!("git is not available, skipping");
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = FakeLauncher {
            writes: vec![],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let mut planner = script(json!([
            call(
                "delegate",
                json!({"task": "Implement stats.py so test_stats.py passes. Do not edit test_stats.py."})
            ),
            call(
                "delegate",
                json!({
                    "detail": "stats.py is the module under test; test_stats.py says what mean and median return.",
                    "actions": ["In stats.py, add mean(values) returning the average", "In stats.py, add median(values) returning the middle value"],
                    "checks": ["exit 1"],
                })
            ),
            call("finish", json!({"summary": "-"})),
        ]));
        run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
        let results: Vec<Value> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["name"] == "delegate")
            .cloned()
            .collect();
        let text = |i: usize| results[i]["content"].as_str().unwrap().to_string();
        assert!(text(0).starts_with("not handed out"), "{}", text(0));
        assert!(
            text(0).contains("only the fields to add or change"),
            "{}",
            text(0)
        );
        assert!(text(1).starts_with("Executor run 1 ended"), "{}", text(1));
        let started = h
            .events(EventKind::Executor)
            .into_iter()
            .find(|e| e["kind"] == "run_started")
            .cloned()
            .expect("the executor started");
        let goal = started.to_string();
        assert!(goal.contains("Implement stats.py"), "{goal}");
        assert!(goal.contains("add median(values)"), "{goal}");
    }

    #[test]
    fn one_executor_s_work_on_one_file_goes_out_without_a_brief_or_a_bounce() {
        let mut h = Harness::new();
        if !git_repo(&h, &[("a.txt", "a\n")]) {
            eprintln!("git is not available, skipping");
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = FakeLauncher {
            writes: vec![("a.txt", "A\n")],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let mut planner = script(json!([
            call(
                "update_plan",
                json!({"steps": [{"title": "Write a", "owns": ["a.txt"]}]})
            ),
            call("delegate", xtask("Write a.", "a.txt")),
            call("finish", json!({"summary": "-"})),
        ]));
        run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
        let results: Vec<Value> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .cloned()
            .collect();
        let text = |i: usize| results[i]["content"].as_str().unwrap().to_string();
        assert_eq!(results[0]["ok"], true, "{}", text(0));
        assert!(!text(0).contains("brief"), "{}", text(0));
        assert!(!text(0).contains("delegate_parallel"), "{}", text(0));
        // It went out at once: the executor ran, rather than the handoff being sent back.
        assert!(text(1).starts_with("Executor run 1 ended"), "{}", text(1));
        let planner_calls = h.events(EventKind::ModelMessage).len();
        assert_eq!(planner_calls, 3);
    }

    #[test]
    fn an_executor_plan_ticks_off_as_its_files_change_without_marks() {
        let mut h = Harness::new();
        let contract = GoalContract::new("two files", 30, 600);
        let mut planner = script(json!([
            call(
                "delegate",
                json!({"task": "Write a and b.", "actions": [
                    "In a.txt, write the first fixture line",
                    "In notes/b.txt, write the second fixture line",
                    "Report what was written in both files",
                ]})
            ),
            call(
                "delegate",
                json!({"task": "Write c.", "actions": [
                    "In c.txt, write the third fixture line",
                    "In d.txt, write the fourth fixture line",
                ]})
            ),
            call("finish", json!({"summary": "done"})),
        ]));
        let mut executor = script(json!([
            call("write_file", json!({"path": "a.txt", "content": "a"})),
            call("write_file", json!({"path": "notes/b.txt", "content": "b"})),
            call("finish", json!({"summary": "wrote a and b"})),
            // The second executor changes c.txt, then stops before d.txt.
            call("write_file", json!({"path": "c.txt", "content": "c"})),
        ]));
        h.start_planning(&mut planner, &mut executor, contract);
        let statuses: Vec<Vec<String>> = executor_events(&h, EventKind::Plan)
            .iter()
            .map(|p| {
                p["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s["status"].as_str().unwrap().to_string())
                    .collect()
            })
            .collect();
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(statuses[0], s(&["running", "pending", "pending"]));
        assert_eq!(statuses[1], s(&["done", "running", "pending"]));
        assert_eq!(statuses[2], s(&["done", "done", "running"]));
        // Finishing settles the rest.
        assert_eq!(statuses[3], s(&["done", "done", "done"]));
        // A run that ends without finishing shows the step it was on as failed.
        assert_eq!(statuses[4], s(&["running", "pending"]));
        assert_eq!(statuses[5], s(&["done", "running"]));
        assert_eq!(statuses.last().unwrap(), &s(&["done", "failed"]));
    }

    #[test]
    fn an_executor_gets_its_own_plan_and_marks_it() {
        let mut h = Harness::new();
        let contract = GoalContract::new("a file", 30, 600);
        let mut task = xtask("Create done.txt.", "done.txt");
        task["step"] = json!(1);
        task["checks"] = json!([file_exists_check()]);
        let mut planner = script(json!([
            call(
                "update_plan",
                json!({"steps": [{"title": "Write the files"}]})
            ),
            call("delegate", task),
            call("finish", json!({"summary": "done"})),
        ]));
        let mut executor = script(json!([
            call("mark_step", json!({"steps": [1], "status": "running"})),
            call(
                "write_file",
                json!({"path": "done.txt", "content": "done\n"})
            ),
            call("mark_step", json!({"steps": [1, 2]})),
            call("finish", json!({"summary": "made a"})),
        ]));
        h.start_planning(&mut planner, &mut executor, contract);
        assert!(tool_names(&executor, 0).contains(&"mark_step".to_string()));
        assert!(!tool_names(&planner, 0).contains(&"mark_step".to_string()));
        let asked = user_texts(&executor, 0).join("\n");
        assert!(
            asked.contains("This is part of phase 1 of the planner's plan: Write the files."),
            "{asked}"
        );
        assert!(
            asked.contains("Your plan, in order:\n1. In done.txt, write the change"),
            "{asked}"
        );
        // The executor's plan is shown from the handoff on, and marked as it works.
        let plans = executor_events(&h, EventKind::Plan);
        let statuses: Vec<Vec<&str>> = plans
            .iter()
            .map(|p| {
                p["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s["status"].as_str().unwrap())
                    .collect()
            })
            .collect();
        assert_eq!(plans[0]["why"], "handoff");
        assert_eq!(statuses[0], vec!["running", "pending"]);
        assert_eq!(statuses.last().unwrap(), &vec!["done", "done"]);
        // The planner's own plan is apart from it.
        assert_eq!(h.plan_statuses().last().unwrap(), &vec!["done"]);
    }

    #[test]
    fn an_executor_that_forgets_to_mark_is_reminded_and_one_mark_puts_the_plan_right() {
        let mut h = Harness::new();
        let contract = GoalContract::new("a file", 30, 600);
        let mut task = xtask("Create done.txt.", "done.txt");
        task["checks"] = json!([file_exists_check()]);
        let mut planner = script(json!([
            call("delegate", task),
            call("finish", json!({"summary": "done"})),
        ]));
        let mut executor = script(json!([
            call("write_file", json!({"path": "a.txt", "content": "a"})),
            call("write_file", json!({"path": "b.txt", "content": "b"})),
            call("write_file", json!({"path": "c.txt", "content": "c"})),
            // Says only where it is now.
            call("mark_step", json!({"steps": [2], "status": "running"})),
            call(
                "write_file",
                json!({"path": "done.txt", "content": "done\n"})
            ),
            call("finish", json!({"summary": "made done.txt"})),
        ]));
        h.start_planning(&mut planner, &mut executor, contract);
        // Three replies with no mark, then it is shown the plan and asked where it is.
        let before = user_texts(&executor, 2).join("\n");
        assert!(
            !before.contains("as the person watching sees it"),
            "{before}"
        );
        let reminded = user_texts(&executor, 3).join("\n");
        assert!(
            reminded.contains("Your plan, as the person watching sees it now:\n1. "),
            "{reminded}"
        );
        assert!(reminded.contains("[running]"), "{reminded}");
        // Marking step 2 as running settles step 1 as done, and step 2 is the one on.
        let plans = executor_events(&h, EventKind::Plan);
        let marked = plans.iter().find(|p| p["why"] == "executor").unwrap();
        let statuses: Vec<&str> = marked["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["status"].as_str().unwrap())
            .collect();
        assert_eq!(statuses, vec!["done", "running"]);
    }

    #[test]
    fn each_executor_hears_what_the_team_has_done() {
        let mut h = Harness::new();
        let contract = GoalContract::new("two files", 30, 600);
        let mut planner = script(json!([
            call(
                "update_plan",
                json!({"steps": [
                    {"title": "Write a", "owns": ["a.txt"]},
                    {"title": "Write b", "owns": ["b.txt"]},
                ]})
            ),
            call("delegate", json!({"task": "Create a.txt.", "step": 1})),
            call("delegate", json!({"task": "Create b.txt.", "step": 2})),
            call("finish", json!({"summary": "done"})),
        ]));
        let mut executor = script(json!([
            call("write_file", json!({"path": "a.txt", "content": "a"})),
            call(
                "finish",
                json!({"summary": "a.txt holds the shared name list"})
            ),
            call("write_file", json!({"path": "b.txt", "content": "b"})),
            call("finish", json!({"summary": "made b"})),
        ]));
        h.start_planning(&mut planner, &mut executor, contract);
        let first = user_texts(&executor, 0).join("\n");
        assert!(!first.contains("The team:"), "{first}");
        assert!(first.contains("Your area is: a.txt."));
        let second = user_texts(&executor, executor.requests().len() - 1).join("\n");
        assert!(
            second.contains("- Done in a.txt: Create a.txt.: a.txt holds the shared name list"),
            "{second}"
        );
    }

    /// An executor process of `HeldLauncher`.
    struct Held {
        launch: crate::parallel::ExecutorLaunch,
        events: PathBuf,
        /// Ends as finished once it was looked at this often from now.
        ends_after: Option<u32>,
        asked_to_stop: bool,
        ended: bool,
    }

    /// Stands in for executor processes that go on working until the test lets them end or
    /// the planner stops them. Each writes its result to the first file it owns, or to
    /// `stray.txt` when it owns none.
    #[derive(Clone)]
    struct HeldLauncher {
        state: PathBuf,
        runs: std::sync::Arc<std::sync::Mutex<Vec<Held>>>,
    }

    struct HeldProcess(HeldLauncher, usize);

    impl HeldLauncher {
        fn new(state: &Path) -> Self {
            Self {
                state: state.to_path_buf(),
                runs: Default::default(),
            }
        }

        fn log(&self, index: usize, kind: EventKind, data: Value) {
            let path = self.runs.lock().unwrap()[index].events.clone();
            let mut log = crate::eventlog::JsonlEventLog::open(&path).unwrap();
            log.append(kind, data).unwrap();
        }

        /// Lets a run end once it was looked at `looks` more times.
        fn let_end(&self, index: usize, looks: u32) {
            self.runs.lock().unwrap()[index].ends_after = Some(looks);
        }

        fn count(&self) -> usize {
            self.runs.lock().unwrap().len()
        }

        fn launch_of(&self, index: usize) -> crate::parallel::ExecutorLaunch {
            self.runs.lock().unwrap()[index].launch.clone()
        }

        fn end(&self, index: usize, how: &str) {
            let launch = self.launch_of(index);
            let file = launch.owns.first().map_or("stray.txt", String::as_str);
            std::fs::write(launch.workdir.join(file), format!("{how}\n")).unwrap();
            self.log(
                index,
                EventKind::RunEnded,
                json!({"end": how, "detail": format!("{how} {file}"), "steps": 2}),
            );
            self.runs.lock().unwrap()[index].ended = true;
        }
    }

    impl crate::parallel::Launcher for HeldLauncher {
        fn launch(
            &self,
            launch: &crate::parallel::ExecutorLaunch,
        ) -> Result<Box<dyn crate::parallel::ExecutorProcess>, String> {
            let dir = self.state.join(&launch.run_id);
            std::fs::create_dir_all(&dir).unwrap();
            let events = dir.join("events.jsonl");
            let mut log = crate::eventlog::JsonlEventLog::create(&events).unwrap();
            log.append(EventKind::RunStarted, json!({"goal": launch.goal}))
                .unwrap();
            log.append(
                EventKind::ModelMessage,
                json!({"usage": {"prompt_tokens": 100, "completion_tokens": 5}}),
            )
            .unwrap();
            let args = json!({"command": "run-the-live-test"}).to_string();
            log.append(
                EventKind::ToolCall,
                json!({"id": "c1", "name": "shell", "arguments": args}),
            )
            .unwrap();
            log.append(
                EventKind::ToolResult,
                json!({"id": "c1", "name": "shell", "ok": true, "content": "LIVE TEST PASSED"}),
            )
            .unwrap();
            let mut runs = self.runs.lock().unwrap();
            runs.push(Held {
                launch: launch.clone(),
                events,
                ends_after: None,
                asked_to_stop: false,
                ended: false,
            });
            Ok(Box::new(HeldProcess(self.clone(), runs.len() - 1)))
        }
        fn stop_run(&self, _run_id: &str) {}
    }

    impl crate::parallel::ExecutorProcess for HeldProcess {
        fn events_path(&self) -> PathBuf {
            self.0.runs.lock().unwrap()[self.1].events.clone()
        }
        fn finished(&mut self) -> bool {
            let how = {
                let run = &mut self.0.runs.lock().unwrap()[self.1];
                match &mut run.ends_after {
                    _ if run.ended => return true,
                    _ if run.asked_to_stop => "stopped",
                    Some(0) => "finished",
                    Some(looks) => {
                        *looks -= 1;
                        return false;
                    }
                    None => return false,
                }
            };
            self.0.end(self.1, how);
            true
        }
        fn stop(&mut self) {
            self.0.runs.lock().unwrap()[self.1].asked_to_stop = true;
        }
    }

    /// Plays a script, and does something before it answers each request, counted from 0.
    struct Acting<F> {
        inner: FakeModel,
        act: F,
    }

    impl<F: FnMut(usize)> ModelProvider for Acting<F> {
        fn name(&self) -> &str {
            "acting"
        }
        fn capabilities(&self) -> makingrest_models::Capabilities {
            self.inner.capabilities()
        }
        fn complete(
            &mut self,
            request: &ModelRequest,
        ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
            (self.act)(self.inner.requests().len());
            self.inner.complete(request)
        }
    }

    /// Starts, or with `resume` resumes, a planner whose executors run in `launcher`.
    fn plan_with(
        h: &mut Harness,
        launcher: &HeldLauncher,
        planner: &mut dyn ModelProvider,
        stop: Option<StopSignal>,
        resume: bool,
    ) -> SupervisedReport {
        let mut executor = script(json!([]));
        let events = h.log.events().to_vec();
        let services = Services {
            model: planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop,
            executor: Some(&mut executor),
            planner: None,
            launcher: Some(launcher),
        };
        let mut s = settings();
        s.run_dir = Some(launcher.state.join("run-1"));
        if resume {
            return resume_run(services, "run-1", &events, s, None, None).unwrap();
        }
        let contract = GoalContract::new("two files", 30, 600);
        start_run(services, "run-1", contract, &[], s).unwrap()
    }

    /// A handoff of `xtask` for the background.
    fn in_back(task: &str, owns: &str) -> Value {
        let mut args = xtask(task, owns);
        args["background"] = json!(true);
        args
    }

    fn collect(args: Value) -> Value {
        call("delegate_collect", args)
    }

    fn done() -> Value {
        call("finish", json!({"summary": "-"}))
    }

    fn file(h: &Harness, name: &str) -> String {
        std::fs::read_to_string(h.path(name)).unwrap()
    }

    fn two_files(h: &Harness) -> bool {
        let made = git_repo(h, &[("a.txt", "a\n"), ("b.txt", "b\n")]);
        if !made {
            eprintln!("git is not available, skipping");
        }
        made
    }

    /// The outcome of each handoff in the stored state, by number.
    fn handoff_outcomes(h: &Harness) -> Vec<Option<String>> {
        let state = h.tasks.run("run-1").unwrap().unwrap().state;
        let state: RunState = serde_json::from_value(state).unwrap();
        state.delegations.into_iter().map(|d| d.outcome).collect()
    }

    #[test]
    fn a_background_handoff_returns_at_once_and_is_collected_later() {
        let mut h = Harness::new();
        if !two_files(&h) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        let (held, a) = (launcher.clone(), h.path("a.txt"));
        let mut planner = Acting {
            inner: script(json!([
                briefed(&["Fixtures"]),
                call("delegate", in_back("Run the long test.", "a.txt")),
                // It is still at work, and the planner goes on: it reads, looks, asks for
                // the report too early, and cannot finish.
                call("read_file", json!({"path": "b.txt"})),
                call("delegate_status", json!({})),
                collect(json!({"job": "job-1"})),
                done(),
                // Its files are its own until it is collected, other files are free.
                call("delegate", xtask("Change a too.", "a.txt")),
                // It ends here.
                call("read_file", json!({"path": "a.txt"})),
                collect(json!({})),
                collect(json!({"job": "job-1"})),
                collect(json!({"job": "job-7"})),
                done(),
            ])),
            act: move |request| match request {
                7 => held.let_end(0, 0),
                // Something else changes the file after the job was collected.
                9 => std::fs::write(&a, "later\n").unwrap(),
                _ => {}
            },
        };
        let report = plan_with(&mut h, &launcher, &mut planner, None, false);
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{report:?}"
        );

        let started = &results_of(&h, "delegate")[0];
        assert!(started.0, "{}", started.1);
        assert!(started.1.contains("job-1 is at work"), "{}", started.1);
        let status = &results_of(&h, "delegate_status")[0].1;
        assert!(
            status.contains("job-1: still working") && status.contains("run-the-live-test"),
            "{status}"
        );
        let refused = &results_of(&h, "delegate")[1];
        assert!(
            !refused.0 && refused.1.contains("belongs to background job job-1"),
            "{}",
            refused.1
        );
        let finishes = results_of(&h, "finish");
        assert!(
            !finishes[0].0 && finishes[0].1.contains("job-1 is still working"),
            "{}",
            finishes[0].1
        );
        assert_eq!(finishes.len(), 2);

        let reads = results_of(&h, "read_file");
        assert_eq!(reads[1].1.trim(), "a", "nothing is merged before a collect");
        let told = h.user_texts_all().join("\n");
        assert_eq!(told.matches("Background job job-1 has ended").count(), 1);
        let collected = results_of(&h, "delegate_collect");
        assert!(collected[0].1.contains("It has no report yet"));
        assert!(collected[1].0, "{}", collected[1].1);
        assert!(collected[1].1.contains("finished a.txt"));
        assert!(collected[1].1.contains("were applied to the working tree"));
        // Collected again it is the same report, and nothing is merged over what came after.
        assert!(collected[2].0 && collected[2].1.ends_with(&collected[1].1));
        assert!(collected[2].1.starts_with("You collected job-1 before"));
        assert_eq!(file(&h, "a.txt"), "later\n");
        assert!(!collected[3].0 && collected[3].1.contains("no job `job-7`"));

        // The executor's events are in the planner's log, once each.
        assert_eq!(executor_events(&h, EventKind::RunStarted).len(), 1);
        assert_eq!(executor_events(&h, EventKind::RunEnded).len(), 1);
        assert_eq!(handoff_outcomes(&h), [Some("finished".to_string())]);
        assert!(!launcher.launch_of(0).workdir.exists());
    }

    #[test]
    fn a_side_by_side_handoff_in_the_background_is_one_job_and_can_be_waited_for() {
        let mut h = Harness::new();
        if !two_files(&h) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        let held = launcher.clone();
        let nine: Vec<Value> = (0..9)
            .map(|i| xtask(&format!("Write n{i}."), &format!("n{i}.txt")))
            .collect();
        let mut planner = Acting {
            inner: script(json!([
                briefed(&["Fixtures"]),
                call(
                    "delegate_parallel",
                    json!({"background": true, "tasks": [xtask("Change a.", "a.txt"), xtask("Change b.", "b.txt")]})
                ),
                // Two at work and nine more would be too many at once.
                call("delegate_parallel", json!({"tasks": nine})),
                call("delegate", in_back("Write c.", "c.txt")),
                collect(json!({"wait": true})),
                collect(json!({"job": 1, "wait": true})),
                collect(json!({"wait": true})),
                done(),
            ])),
            act: move |request| {
                if request == 5 {
                    held.let_end(0, 0);
                    held.let_end(1, 3);
                    held.let_end(2, 0);
                }
            },
        };
        plan_with(&mut h, &launcher, &mut planner, None, false);
        assert_eq!(launcher.count(), 3);
        let parallel = results_of(&h, "delegate_parallel");
        assert!(parallel[0].0, "{}", parallel[0].1);
        assert!(!parallel[1].0 && parallel[1].1.contains("at most 10 work at once"));
        // The third knows of the two at work, and is kept out of their files.
        let third = launcher.launch_of(2);
        assert_eq!(third.keep_out, ["a.txt", "b.txt"]);
        assert!(third.goal.contains("Now, at the same time: Change b."));

        let collected = results_of(&h, "delegate_collect");
        assert!(
            !collected[0].0 && collected[0].1.contains("one of job-1, job-3"),
            "{}",
            collected[0].1
        );
        assert!(collected[1].0, "{}", collected[1].1);
        assert!(collected[1].1.contains("Task 1: Change a."));
        assert!(collected[1].1.contains("Task 2: Change b."));
        assert!(collected[2].0, "{}", collected[2].1);
        assert_eq!(results_of(&h, "finish").len(), 1);
        for name in ["a.txt", "b.txt", "c.txt"] {
            assert_eq!(file(&h, name), "finished\n", "{name}");
        }
    }

    #[test]
    fn a_wait_ends_early_for_the_person_and_a_job_can_be_stopped() {
        let mut h = Harness::new();
        if !two_files(&h) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        let run_dir = state.path().join("run-1");
        let mut planner = Acting {
            inner: script(json!([
                briefed(&["Fixtures"]),
                call("delegate", in_back("Run the long test.", "a.txt")),
                collect(json!({"wait": true})),
                collect(json!({"stop": true})),
                done(),
            ])),
            act: move |request| {
                if request == 2 {
                    inbox::push(&run_dir, "is it going well?").unwrap();
                }
            },
        };
        plan_with(&mut h, &launcher, &mut planner, None, false);
        let collected = results_of(&h, "delegate_collect");
        assert!(
            collected[0].1.contains("the person sent you a message"),
            "{}",
            collected[0].1
        );
        let heard = user_texts(&planner.inner, 3).join("\n");
        assert!(heard.contains("is it going well?"), "{heard}");
        assert!(collected[1].1.contains("Executor run 1 ended as stopped"));
        // What it did so far is kept, and stopping it is neither the person's doing nor a
        // failure to look into.
        assert_eq!(file(&h, "a.txt"), "stopped\n");
        assert!(!collected[1].1.contains("The person stopped"));
        let told = h.user_texts_all().join("\n");
        assert!(!told.contains("without finishing"), "{told}");
        assert_eq!(results_of(&h, "finish").len(), 1);
    }

    #[test]
    fn stopping_the_run_stops_its_background_work_and_a_resume_still_has_the_report() {
        let mut h = Harness::new();
        if !two_files(&h) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        let stop = StopSignal::new();
        let person = stop.clone();
        let mut planner = Acting {
            inner: script(json!([
                briefed(&["Fixtures"]),
                call("delegate", in_back("Run the long test.", "a.txt")),
                collect(json!({"wait": true})),
            ])),
            act: move |request| {
                if request == 2 {
                    person.request();
                }
            },
        };
        let report = plan_with(&mut h, &launcher, &mut planner, Some(stop), false);
        assert!(
            matches!(report.outcome, Outcome::Stopped { .. }),
            "{report:?}"
        );
        assert!(launcher.runs.lock().unwrap()[0].asked_to_stop);
        assert_eq!(handoff_outcomes(&h), [Some("stopped".to_string())]);
        assert_eq!(
            h.log.events().last().unwrap().kind,
            EventKind::RunEnded,
            "the run ends after its executors"
        );

        let mut next = script(json!([done(), collect(json!({})), done()]));
        plan_with(&mut h, &launcher, &mut next, None, true);
        assert_eq!(launcher.count(), 1, "nothing was handed out again");
        let finishes = results_of(&h, "finish");
        assert!(
            finishes[0].1.contains("job-1 has ended"),
            "{}",
            finishes[0].1
        );
        let collected = results_of(&h, "delegate_collect");
        let collected = &collected.last().unwrap().1;
        assert!(collected.contains("ended as stopped"), "{collected}");
        assert_eq!(file(&h, "a.txt"), "stopped\n");
    }

    #[test]
    fn a_run_that_ends_by_itself_does_not_leave_background_work_behind() {
        let mut h = Harness::new();
        if !two_files(&h) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        // The planner's model gives out while the executor works.
        let mut planner = script(json!([
            briefed(&["Fixtures"]),
            call("delegate", in_back("Run the long test.", "a.txt")),
        ]));
        let report = plan_with(&mut h, &launcher, &mut planner, None, false);
        assert!(
            matches!(report.outcome, Outcome::ModelFailed { .. }),
            "{report:?}"
        );
        assert!(launcher.runs.lock().unwrap()[0].asked_to_stop);
        assert_eq!(handoff_outcomes(&h), [Some("stopped".to_string())]);
        assert_eq!(file(&h, "a.txt"), "stopped\n");
        assert!(!launcher.launch_of(0).workdir.exists());
    }

    /// Starts a run that hands two jobs out and is killed while both are at work.
    fn killed_at_work(h: &mut Harness, launcher: &HeldLauncher) {
        let mut planner = Acting {
            inner: script(json!([
                briefed(&["Fixtures"]),
                call("delegate", in_back("Change a.", "a.txt")),
                call("delegate", in_back("Change b.", "b.txt")),
                call("read_file", json!({"path": "b.txt"})),
            ])),
            act: |request| assert!(request < 4, "the test kills the planner here"),
        };
        let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            plan_with(h, launcher, &mut planner, None, false)
        }));
        assert!(killed.is_err());
        assert_eq!(handoff_outcomes(h), [None, None]);
    }

    #[test]
    fn a_killed_planner_takes_its_background_work_up_again() {
        let mut h = Harness::new();
        if !two_files(&h) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        killed_at_work(&mut h, &launcher);
        // The kill came before the state was saved: only the log knows of the second.
        let mut record = h.tasks.run("run-1").unwrap().unwrap();
        record.state["jobs"].as_array_mut().unwrap().pop();
        record.state["delegations"].as_array_mut().unwrap().pop();
        h.tasks.save_state("run-1", &record.state).unwrap();
        // The first ended while there was no planner. The second outlived it.
        launcher.end(0, "finished");
        let live = inbox::mark_live(Some(&state.path().join("run-1-x2")));

        let held = launcher.clone();
        let mut live = Some(live);
        let mut planner = Acting {
            inner: script(json!([
                call("delegate_status", json!({})),
                collect(json!({"job": "job-1"})),
                done(),
                collect(json!({"wait": true})),
                done(),
            ])),
            act: move |request| {
                if request == 3 {
                    held.end(1, "finished");
                    live.take();
                }
            },
        };
        plan_with(&mut h, &launcher, &mut planner, None, true);
        assert_eq!(launcher.count(), 2, "nothing was handed out again");
        let status = &results_of(&h, "delegate_status")[0].1;
        assert!(status.contains("job-1: ended, waiting"), "{status}");
        assert!(status.contains("job-2: still working"), "{status}");
        let finishes = results_of(&h, "finish");
        assert!(finishes[0].1.contains("job-2 is still working"));
        assert_eq!(finishes.len(), 2);
        assert_eq!(file(&h, "a.txt"), "finished\n");
        assert_eq!(file(&h, "b.txt"), "finished\n");
        assert_eq!(
            handoff_outcomes(&h),
            [Some("finished".to_string()), Some("finished".to_string())]
        );
        // What was copied before the kill was not copied again.
        assert_eq!(executor_events(&h, EventKind::RunStarted).len(), 2);
        assert_eq!(executor_events(&h, EventKind::RunEnded).len(), 2);
    }

    #[test]
    fn a_run_resumed_without_executors_ends_its_background_work_and_can_finish() {
        let mut h = Harness::new();
        if !two_files(&h) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        killed_at_work(&mut h, &launcher);
        launcher.end(0, "finished");
        let mut alone = script(json!([done()]));
        h.resume(&mut alone, None);
        let told = user_texts(&alone, 0).join("\n");
        assert!(told.contains("job-1 was ended. Its report:"), "{told}");
        assert!(told.contains("Executor run 2 ended as not_ended"), "{told}");
        assert!(!results_of(&h, "finish")[0].1.starts_with("not checked"));
        assert_eq!(file(&h, "a.txt"), "finished\n");
        assert_eq!(file(&h, "b.txt"), "b\n");
    }

    #[test]
    fn what_background_work_showed_counts_only_when_the_files_have_not_changed_since() {
        for changes in [false, true] {
            let mut h = Harness::new();
            if !two_files(&h) {
                return;
            }
            let state = tempfile::tempdir().unwrap();
            let launcher = HeldLauncher::new(state.path());
            let (held, b) = (launcher.clone(), h.path("b.txt"));
            let mut look = diagnosis();
            look["background"] = json!(true);
            let mut planner = Acting {
                inner: script(json!([
                    briefed(&["Fixtures"]),
                    call("delegate", look),
                    collect(json!({"wait": true})),
                    // So the audit has something to go by either way.
                    call("read_file", json!({"path": "b.txt"})),
                    done(),
                    audit([]),
                ])),
                act: move |request| {
                    if request == 2 {
                        if changes {
                            std::thread::sleep(Duration::from_millis(20));
                            std::fs::write(&b, "changed meanwhile\n").unwrap();
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        // Shown after the change, but by a copy from before it.
                        let shown = json!({"id": "c2", "name": "shell", "ok": true, "content": "SECOND TEST PASSED"});
                        held.log(0, EventKind::ToolResult, shown);
                        held.let_end(0, 0);
                    }
                },
            };
            plan_with(&mut h, &launcher, &mut planner, None, false);
            let asked = planner.inner.requests()[5].messages[0].text();
            assert!(asked.starts_with(finish_audit::AUDIT_MARK), "{asked}");
            for shown in ["LIVE TEST PASSED", "SECOND TEST PASSED"] {
                assert_eq!(!asked.contains(shown), changes, "{shown} in {asked}");
            }
        }
    }

    /// A handoff that only reports.
    fn diagnosis() -> Value {
        json!({
            "task": "Find out why a.txt is read twice.",
            "kind": "outcome",
            "detail": "The log shows two reads.",
            "actions": ["Name the second reader"],
        })
    }

    #[test]
    fn a_diagnosis_for_a_named_step_takes_neither_its_files_nor_its_checks() {
        for background in [false, true] {
            let mut h = Harness::new();
            if !two_files(&h) {
                return;
            }
            let state = tempfile::tempdir().unwrap();
            let launcher = HeldLauncher::new(state.path());
            let held = launcher.clone();
            let mut look = diagnosis();
            look["step"] = json!(1);
            let mut steps = vec![
                call(
                    "update_plan",
                    json!({"steps": [
                        {"title": "Read once", "owns": ["a.txt", "b.txt"], "checks": [fails_for_now()]},
                        {"title": "Report"},
                    ]}),
                ),
                call("delegate", look.clone()),
            ];
            if background {
                look["background"] = json!(true);
                steps[1] = call("delegate", look);
                steps.push(collect(json!({"wait": true})));
            }
            steps.push(done());
            let mut planner = Acting {
                inner: script(Value::Array(steps)),
                act: move |request| {
                    if request == 2 && background {
                        held.let_end(0, 0);
                    }
                },
            };
            if background {
                plan_with(&mut h, &launcher, &mut planner, None, false);
            } else {
                let mut executor = script(json!([call(
                    "finish",
                    json!({"summary": "b.txt includes it"})
                )]));
                let mut s = settings();
                s.run_dir = Some(state.path().join("run-1"));
                let services = Services {
                    model: &mut planner,
                    tools: &h.tools,
                    ctx: &h.ctx,
                    log: &mut h.log,
                    tasks: &mut h.tasks,
                    memory: &mut h.memory,
                    desktop: None,
                    judge: None,
                    reflector: None,
                    stop: None,
                    executor: Some(&mut executor),
                    planner: None,
                    launcher: Some(&launcher),
                };
                let contract = GoalContract::new("read a.txt once", 20, 600);
                start_run(services, "run-1", contract, &[], s).unwrap();
            }
            // It went out at once: not vague, nor sent back to be split.
            let results = results_of(&h, "delegate");
            assert_eq!(results.len(), 1, "{results:?}");
            assert!(results[0].0, "{}", results[0].1);
            let state = h.tasks.run("run-1").unwrap().unwrap().state;
            let state: RunState = serde_json::from_value(state).unwrap();
            let handed = &state.delegations[0];
            assert!(handed.owns.is_empty(), "{:?}", handed.owns);
            assert!(handed.task.contains(REPORT_ONLY), "{}", handed.task);
            assert!(!handed.task.contains("Your area is"), "{}", handed.task);
            assert!(
                handed
                    .task
                    .contains("This is part of phase 1 of the planner's plan: Read once.")
            );
            if background {
                let launch = launcher.launch_of(0);
                assert!(launch.checks.is_empty() && launch.owns.is_empty());
                // It wrote a file all the same, which stays out of the working tree.
                let report = &results_of(&h, "delegate_collect")[0].1;
                assert!(
                    report.contains("NOT MERGED: it was only to report")
                        && report.contains("stray.txt"),
                    "{report}"
                );
                assert!(!h.path("stray.txt").exists());
            } else {
                assert!(h.tasks.tasks("run-1-x1").unwrap().is_empty());
            }
        }
    }

    /// A check for a phase that fails until its work is done.
    fn fails_for_now() -> String {
        path_exists_check("fixed.txt")
    }

    #[test]
    fn a_diagnosis_goes_out_beside_an_edit_without_files_found_for_it() {
        let mut h = Harness::new();
        if !two_files(&h) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        let held = launcher.clone();
        let mut look = diagnosis();
        look["step"] = json!(1);
        let mut edit = xtask("Change b.", "b.txt");
        edit["step"] = json!(2);
        let mut planner = Acting {
            inner: script(json!([
                call(
                    "update_plan",
                    json!({"brief": "Fixture files in a test repository, each a few short lines ending in a newline; only the checks read them, and no code depends on their contents.",
                    "steps": [
                        {"title": "Read once", "owns": ["a.txt"], "checks": [fails_for_now()]},
                        {"title": "Change b", "owns": ["b.txt"]},
                    ]})
                ),
                call(
                    "delegate_parallel",
                    json!({"tasks": [look, edit], "background": true})
                ),
                collect(json!({"wait": true})),
                done(),
            ])),
            act: move |request| {
                if request == 2 {
                    held.let_end(0, 0);
                    held.let_end(1, 0);
                }
            },
        };
        plan_with(&mut h, &launcher, &mut planner, None, false);
        let sent = &results_of(&h, "delegate_parallel")[0];
        assert!(sent.0, "{}", sent.1);
        let look = launcher.launch_of(0);
        assert!(look.owns.is_empty() && look.checks.is_empty(), "{look:?}");
        assert!(look.goal.contains(REPORT_ONLY));
        assert!(look.goal.contains("You own no files"), "{}", look.goal);
        assert!(!look.goal.contains("start changing files"));
        assert_eq!(launcher.launch_of(1).owns, ["b.txt"]);
        assert_eq!(file(&h, "b.txt"), "finished\n");
        assert!(!h.path("stray.txt").exists());
    }

    #[test]
    fn a_handoff_that_could_not_be_read_is_corrected_by_its_wrong_fields_alone() {
        let mut h = Harness::new();
        if !two_files(&h) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        let mut wrong = in_back("Change a.", "a.txt");
        wrong["checks"] = json!({"run": "exit 1"});
        let mut nameless = in_back("", "b.txt");
        nameless.as_object_mut().unwrap().remove("task");
        let mut odd = xtask("Write d.", "d.txt");
        odd["kind"] = json!("debug");
        let mut planner = script(json!([
            briefed(&["Fixtures"]),
            call("delegate", wrong),
            call("delegate", json!({"checks": ["exit 1"]})),
            // What was missing can be the task itself.
            call("delegate", nameless),
            call("delegate", json!({"task": "Change b."})),
            call(
                "delegate_parallel",
                json!({"tasks": [xtask("Write c.", "c.txt"), odd], "background": true})
            ),
            call(
                "delegate_parallel",
                json!({"tasks": [{}, {"kind": "edit"}]})
            ),
            collect(json!({"job": "job-1", "stop": true})),
            collect(json!({"job": "job-2", "stop": true})),
            collect(json!({"job": "job-3", "stop": true})),
            done(),
        ]));
        plan_with(&mut h, &launcher, &mut planner, None, false);
        let lone = results_of(&h, "delegate");
        assert!(
            !lone[0].0 && lone[0].1.contains("`checks` must be a list"),
            "{}",
            lone[0].1
        );
        assert!(
            lone[0].1.contains("the runtime keeps the rest"),
            "{}",
            lone[0].1
        );
        assert!(lone[1].0, "{}", lone[1].1);
        assert!(!lone[2].0 && lone[2].1.contains("`task` is missing"));
        assert!(lone[3].0, "{}", lone[3].1);
        let side = results_of(&h, "delegate_parallel");
        assert!(
            !side[0].0
                && side[0].1.contains("task 2:")
                && side[0].1.contains("in its place in `tasks`"),
            "{}",
            side[0].1
        );
        assert!(side[1].0, "{}", side[1].1);
        let sent: Vec<(String, Vec<String>, Vec<String>)> = (0..launcher.count())
            .map(|i| launcher.launch_of(i))
            .map(|l| (bare_task(&l.goal).to_string(), l.owns, l.checks))
            .collect();
        let want = |task: &str, owns: &str| {
            (
                task.to_string(),
                vec![owns.to_string()],
                vec!["exit 1".to_string()],
            )
        };
        assert_eq!(
            sent,
            [
                want("Change a.", "a.txt"),
                want("Change b.", "b.txt"),
                want("Write c.", "c.txt"),
                want("Write d.", "d.txt"),
            ]
        );
    }

    #[test]
    fn a_whole_new_handoff_takes_nothing_from_a_refused_one() {
        let mut h = Harness::new();
        if !two_files(&h) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        // Refused for having no check, it is sent whole again, now only to report. The
        // files left out on purpose must not come back.
        let mut fix = diagnosis();
        fix["owns"] = json!(["a.txt"]);
        let mut look = diagnosis();
        look["background"] = json!(true);
        let mut planner = script(json!([
            briefed(&["Fixtures"]),
            call("delegate", fix),
            call("delegate", look),
            collect(json!({"stop": true})),
            done(),
        ]));
        plan_with(&mut h, &launcher, &mut planner, None, false);
        let sent = results_of(&h, "delegate");
        assert!(
            !sent[0].0 && sent[0].1.contains("no `checks`"),
            "{}",
            sent[0].1
        );
        assert!(sent[1].0, "{}", sent[1].1);
        assert!(launcher.launch_of(0).owns.is_empty());
    }

    #[test]
    fn the_background_is_offered_only_where_executors_have_processes_of_their_own() {
        let mut h = Harness::new();
        let mut planner = script(json!([
            call("delegate", in_back("Change a.", "a.txt")),
            done()
        ]));
        let mut executor = script(json!([]));
        h.start_planning(
            &mut planner,
            &mut executor,
            GoalContract::new("a file", 10, 600),
        );
        let refused = &results_of(&h, "delegate")[0];
        assert!(
            !refused.0 && refused.1.contains("cannot work in the background"),
            "{}",
            refused.1
        );
        let offered = |model: &FakeModel| {
            let request = &model.requests()[0];
            let names = tool_names(model, 0);
            let spec = request.tools.iter().find(|t| t.name == DELEGATE_TOOL);
            [
                names.contains(&STATUS_TOOL.to_string()),
                names.contains(&COLLECT_TOOL.to_string()),
                !spec.unwrap().parameters["properties"]["background"].is_null(),
                request.messages[0]
                    .text()
                    .contains("Work in the background"),
            ]
        };
        assert_eq!(offered(&planner), [false; 4]);

        let mut h = Harness::new();
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        let mut planner = script(json!([done()]));
        plan_with(&mut h, &launcher, &mut planner, None, false);
        assert_eq!(offered(&planner), [true; 4]);
    }

    #[test]
    fn a_compaction_keeps_the_open_background_jobs() {
        let mut h = Harness::new();
        if !two_files(&h) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        let run_dir = state.path().join("run-1");
        let mut planner = Acting {
            inner: script(json!([
                briefed(&["Fixtures"]),
                call("delegate", in_back("Run the long test.", "a.txt")),
                call("read_file", json!({"path": "b.txt"})),
                collect(json!({"stop": true})),
                done(),
            ])),
            act: move |request| {
                if request == 2 {
                    inbox::request_compact(&run_dir).unwrap();
                }
            },
        };
        plan_with(&mut h, &launcher, &mut planner, None, false);
        assert_eq!(h.events(EventKind::Compaction).len(), 1);
        let brief = user_texts(&planner.inner, 3).join("\n");
        assert!(
            brief.contains("Your background jobs")
                && brief.contains("job-1: still working")
                && brief.contains("Run the long test."),
            "{brief}"
        );
    }

    #[test]
    fn a_change_to_another_executors_file_is_held_back_instead_of_colliding() {
        let mut h = Harness::new();
        if !git_repo(&h, &[("a.txt", "one\ntwo\n")]) {
            eprintln!("git is not available, skipping");
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = FakeLauncher {
            writes: vec![("a.txt", "one\nTWO\n"), ("a.txt", "one\n2\n")],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let mut planner = script(json!([
            briefed(&["Fixtures"]),
            call(
                "delegate_parallel",
                // The second strays into the file the first owns.
                json!({"tasks": [xtask("Upper case it.", "a.txt"), xtask("Make it a digit.", "b.txt")]})
            ),
            call("finish", json!({"summary": "tried"})),
        ]));
        let run_dir = state.path().join("run");
        run_parallel(&mut h, &launcher, &mut planner, &run_dir);
        // The owner's change lands; the stray one is held back with its patch kept, so
        // the two never collide.
        assert_eq!(
            std::fs::read_to_string(h.path("a.txt")).unwrap(),
            "one\nTWO\n"
        );
        let result = h
            .events(EventKind::ToolResult)
            .into_iter()
            .find(|r| r["name"] == "delegate_parallel")
            .unwrap()
            .clone();
        let content = result["content"].as_str().unwrap();
        assert!(
            content.contains(
                "CROSSWORK, NOT MERGED: it changed files outside its area (b.txt): a.txt"
            ),
            "{content}"
        );
        assert!(!content.contains("could NOT be applied"), "{content}");
        assert!(run_dir.join("run-1-x2-outside.patch").exists());
    }

    #[test]
    fn on_the_desktop_two_delegate_calls_run_one_after_another_never_side_by_side() {
        let mut h = Harness::new();
        let (mut desktop, _fake) = fake_session(h.dir.path());
        let state = tempfile::tempdir().unwrap();
        let launcher = FakeLauncher {
            writes: vec![("a.txt", "A\n"), ("b.txt", "B\n")],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let mut planner = script(json!([
            briefed(&["Fill the form", "Save the record"]),
            {"tool_calls": [
                {"name": "delegate", "arguments": passing(xtask("Type the name into the helper's form.", "a.txt"), "a.txt")},
                {"name": "delegate", "arguments": passing(xtask("Press Save in the helper and note it.", "b.txt"), "b.txt")},
            ]},
            call("finish", json!({"summary": "both done"})),
        ]));
        let mut executor = script(json!([
            call("write_file", json!({"path": "a.txt", "content": "a"})),
            call("finish", json!({"summary": "typed it"})),
            call("write_file", json!({"path": "b.txt", "content": "b"})),
            call("finish", json!({"summary": "saved it"})),
        ]));
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: Some(&mut desktop),
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: Some(&launcher),
        };
        let mut s = settings();
        s.desktop = Some(desktop_settings());
        start_run(
            services,
            "run-1",
            GoalContract::new("fill and save", 30, 600),
            &[],
            s,
        )
        .unwrap();

        // No executor was started in a process of its own, where it would have no screen.
        assert!(launcher.launched.borrow().is_empty());
        let results = h.events(EventKind::ToolResult);
        assert!(!results.iter().any(|r| r["name"] == "delegate_parallel"));
        let handoffs: Vec<_> = results.iter().filter(|r| r["name"] == "delegate").collect();
        assert_eq!(handoffs.len(), 2);
        assert!(handoffs.iter().all(|r| r["ok"] == true), "{handoffs:?}");
        // The second began only after the first had ended.
        let seq_of = |number: u64, kind: &str| {
            h.log
                .events()
                .iter()
                .find(|e| {
                    e.kind == EventKind::Executor
                        && e.data["executor"] == number
                        && e.data["kind"] == kind
                })
                .map(|e| e.seq)
                .unwrap()
        };
        assert!(seq_of(1, "run_ended") < seq_of(2, "run_started"));
        assert!(h.path("a.txt").exists() && h.path("b.txt").exists());
    }

    #[test]
    fn with_checkpoints_on_a_folder_without_git_becomes_a_repository() {
        let mut h = Harness::new();
        // A temp folder may sit inside a repository on some machines.
        if is_git_repo(h.dir.path()) {
            return;
        }
        let mut model = script(json!([call("finish", json!({"summary": "done"}))]));
        let mut s = settings();
        s.git_checkpoints = true;
        h.start(&mut model, GoalContract::new("nothing much", 5, 600), s);
        let made = h
            .events(EventKind::Memory)
            .into_iter()
            .find(|e| e["action"] == "git_init")
            .cloned();
        let Some(made) = made else {
            panic!("no git_init event");
        };
        if made.get("error").is_some() {
            eprintln!("git is not available, skipping: {made}");
            return;
        }
        assert!(is_git_repo(h.dir.path()));

        // Without the setting, a folder is left as it is.
        let mut other = Harness::new();
        let mut model = script(json!([call("finish", json!({"summary": "done"}))]));
        other.start(
            &mut model,
            GoalContract::new("nothing much", 5, 600),
            settings(),
        );
        assert!(!is_git_repo(other.dir.path()));
    }

    #[test]
    fn without_git_parallel_work_initializes_a_repository_and_merges() {
        let mut h = Harness::new();
        // A temp folder may sit inside a repository on some machines.
        if is_git_repo(h.dir.path()) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = FakeLauncher {
            writes: vec![("a.txt", "A\n"), ("b.txt", "B\n")],
            logs: state.path().to_path_buf(),
            launched: Default::default(),
        };
        let mut planner = script(json!([
            briefed(&["Fixtures"]),
            call(
                "delegate_parallel",
                json!({"tasks": [
                    xtask("Write a.txt with a shell command.", "a.txt"),
                    xtask("Write b.txt with a shell command.", "b.txt"),
                ]})
            ),
            call("finish", json!({"summary": "parallel completed"})),
        ]));
        let report = run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{:?}",
            report.outcome
        );
        assert!(tool_names(&planner, 0).contains(&"delegate_parallel".to_string()));
        assert_eq!(launcher.launched.borrow().len(), 2);
        assert_eq!(std::fs::read_to_string(h.path("a.txt")).unwrap(), "A\n");
        assert_eq!(std::fs::read_to_string(h.path("b.txt")).unwrap(), "B\n");
        assert!(is_git_repo(h.dir.path()));
        let together = h
            .events(EventKind::ToolResult)
            .into_iter()
            .find(|r| r["name"] == "delegate_parallel")
            .unwrap()
            .clone();
        assert_eq!(together["ok"], true, "{together}");
    }

    /// A task whose check passes once `file` exists.
    fn passing(mut task: Value, file: &str) -> Value {
        let check = if cfg!(windows) {
            format!("if (Test-Path {file}) {{ exit 0 }} else {{ exit 1 }}")
        } else {
            format!("test -f {file}")
        };
        task["checks"] = json!([check]);
        task
    }

    /// A precise executor plan for a side by side or delegate task.
    fn xtask(task: &str, owns: &str) -> Value {
        json!({"task": task, "owns": [owns], "checks": ["exit 1"],
        "detail": format!("{owns} is one of the fixture files; nothing else reads it but the checks."),
        "actions": [
            format!("In {owns}, write the change this task names on its own line"),
            format!("In {owns}, keep the trailing newline after the last line"),
        ]})
    }

    /// The planner's phases with a brief, so its handoffs may go out.
    fn briefed(phases: &[&str]) -> Value {
        let steps: Vec<Value> = phases.iter().map(|t| json!({"title": t})).collect();
        call(
            "update_plan",
            json!({
                "brief": "Fixture files in a test repository, each a few short lines ending in a newline; only the checks read them, and no code depends on their contents.",
                "steps": steps,
            }),
        )
    }

    fn executor_events(h: &Harness, kind: EventKind) -> Vec<Value> {
        h.log
            .events()
            .iter()
            .filter_map(crate::delegate::unwrap)
            .map(|(_, e)| e)
            .filter(|e| e.kind == kind)
            .map(|e| e.data)
            .collect()
    }

    #[test]
    fn a_check_that_cannot_pass_is_sent_back_before_the_handoff() {
        let mut h = Harness::new();
        let contract = GoalContract::new("make done.txt", 20, 600);
        let mut planner = script(json!([
            call(
                "delegate",
                json!({"task": "Create done.txt.", "checks": ["nosuchprogram_mr --check"]})
            ),
            call("finish", json!({"summary": "gave up"})),
        ]));
        let mut executor = script(json!([]));
        h.start_planning(&mut planner, &mut executor, contract);
        let result = h
            .events(EventKind::ToolResult)
            .into_iter()
            .find(|r| r["name"] == "delegate")
            .unwrap()
            .clone();
        assert_eq!(result["ok"], false);
        let content = result["content"].as_str().unwrap();
        assert!(content.contains("cannot pass as written"), "{content}");
        assert!(content.contains("nosuchprogram_mr"));
        // Nothing was handed out, so the executor never ran.
        assert!(executor.requests().is_empty());
        assert!(executor_events(&h, EventKind::RunStarted).is_empty());
    }

    #[test]
    fn an_executor_asks_the_planner_a_question_and_gets_its_answer() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("create done.txt", 20, 600);
        contract.add_command(file_exists_check(), 0);
        let mut planner = script(json!([
            call("delegate", json!({"task": "Create done.txt."})),
            {"text": "Write yes into done.txt."},
            call("finish", json!({"summary": "done.txt is in place"})),
            audit_passes(),
        ]));
        let mut executor = script(json!([
            call("ask_planner", json!({"question": "What goes in done.txt?"})),
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            call("finish", json!({"summary": "wrote done.txt"})),
        ]));
        let report = h.start_planning(&mut planner, &mut executor, contract);
        assert!(
            matches!(report.outcome, Outcome::Verified { .. }),
            "{:?}",
            report.outcome
        );

        // Only the executor has the tool, and its prompt says what it is for.
        assert!(tool_names(&executor, 0).contains(&"ask_planner".to_string()));
        assert!(!tool_names(&planner, 0).contains(&"ask_planner".to_string()));
        assert!(
            executor.requests()[0].messages[0]
                .text()
                .contains("You are the executor")
        );

        // The planner was asked in one message with no tools, and it saw the task. The
        // question streamed, as every model call does, so a long think is not cut off.
        assert!(planner.streamed()[1]);
        let consult = &planner.requests()[1];
        assert!(consult.tools.is_empty());
        assert_eq!(consult.messages.len(), 1);
        let asked = consult.messages[0].text();
        assert!(asked.contains("What goes in done.txt?"));
        assert!(asked.contains("Create done.txt."));

        // The answer is the tool's result, and the log keeps it as advice.
        let result = executor_events(&h, EventKind::ToolResult)
            .into_iter()
            .find(|r| r["name"] == "ask_planner")
            .unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(result["asked"], 1);
        assert!(
            result["content"]
                .as_str()
                .unwrap()
                .contains("Write yes into done.txt.")
        );
        let advice = executor_events(&h, EventKind::Advice);
        assert_eq!(advice.len(), 1);
        assert_eq!(advice[0]["model"], "fake:planner.json");
        assert_eq!(advice[0]["question"], "What goes in done.txt?");

        // The planner's report says a question was asked.
        let answer = h
            .events(EventKind::ToolResult)
            .into_iter()
            .find(|r| r["name"] == "delegate")
            .unwrap()
            .clone();
        assert!(
            answer["content"]
                .as_str()
                .unwrap()
                .contains("asked you 1 question")
        );
    }

    #[test]
    fn an_executor_runs_out_of_questions() {
        let mut h = Harness::new();
        let contract = GoalContract::new("answer questions", 20, 600);
        let mut planner = script(json!([
            call("delegate", json!({"task": "Ask away."})),
            {"text": "one"},
            {"text": "two"},
            {"text": "three"},
            call("finish", json!({"summary": "done"})),
        ]));
        let ask = || call("ask_planner", json!({"question": "and?"}));
        let mut executor = script(json!([
            ask(),
            ask(),
            ask(),
            ask(),
            call("finish", json!({"summary": "asked enough"})),
        ]));
        let report = h.start_planning(&mut planner, &mut executor, contract);
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{:?}",
            report.outcome
        );
        let results: Vec<bool> = executor_events(&h, EventKind::ToolResult)
            .iter()
            .filter(|r| r["name"] == "ask_planner")
            .map(|r| r["ok"] == true)
            .collect();
        assert_eq!(results, vec![true, true, true, false]);
        assert_eq!(executor_events(&h, EventKind::Advice).len(), 3);
    }

    #[test]
    fn a_stuck_executor_asks_the_planner_then_hands_the_problem_back() {
        let mut h = Harness::new();
        let contract = GoalContract::new("make the check pass", 300, 600);
        let mut planner = script(json!([
            call(
                "delegate",
                json!({"task": "Make the check pass.", "checks": ["exit 1"]})
            ),
            {"text": "Stop rewriting flag.txt: that check can never pass."},
            {"text": "STOP: the check is `exit 1`, which nothing the executor does can pass."},
            call("finish", json!({"summary": "the check cannot pass"})),
        ]));
        let mut steps = Vec::new();
        for _ in 0..100 {
            steps.push(call(
                "write_file",
                json!({"path": "flag.txt", "content": "try"}),
            ));
            steps.push(call("verify", json!({})));
        }
        let mut executor = script(Value::Array(steps));
        let mut s = settings();
        s.model_spec = Some("fake:planner.json".into());
        s.executor_spec = Some("fake:executor.json".into());
        s.executor_max_steps = Some(200);
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        let report = start_run(services, "run-1", contract, &[], s).unwrap();
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{:?}",
            report.outcome
        );

        // The executor's shorter ladder asks the planner, then stops instead of restarting.
        let rungs: Vec<String> = executor_events(&h, EventKind::Stuck)
            .iter()
            .map(|e| e["rung"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(rungs, vec!["ask_planner", "forbid", "try_another", "stop"]);
        let advice = executor_events(&h, EventKind::Advice);
        assert_eq!(advice.len(), 2);
        assert!(advice[0]["question"].is_null());
        assert!(advice[0]["why"].as_str().unwrap().contains("looks stuck"));
        // The runtime did not end it alone: the planner checked in and said stop.
        assert_eq!(advice[1]["purpose"], "stuck_check_in");
        let check_in = executor_events(&h, EventKind::Memory)
            .into_iter()
            .find(|m| m["action"] == "stuck_check_in")
            .unwrap();
        assert_eq!(check_in["go_on"], false);
        assert_eq!(check_in["by_planner"], true);

        // The advice reached the executor.
        let told = executor
            .requests()
            .iter()
            .flat_map(|r| r.messages.iter())
            .any(|m| m.text().contains("Stop rewriting flag.txt"));
        assert!(told);
        assert_eq!(
            h.tasks.run("run-1-x1").unwrap().unwrap().status,
            RunStatus::Stuck
        );
        let answer = h
            .events(EventKind::ToolResult)
            .into_iter()
            .find(|r| r["name"] == "delegate")
            .unwrap()
            .clone();
        assert!(
            answer["content"]
                .as_str()
                .unwrap()
                .starts_with("Executor run 1 ended as stuck")
        );
    }

    #[test]
    fn a_stuck_executor_goes_on_when_its_planner_checks_in_and_says_so() {
        let mut h = Harness::new();
        let contract = GoalContract::new("make the check pass", 300, 600);
        let mut planner = script(json!([
            call(
                "delegate",
                json!({"task": "Make the check pass.", "checks": ["exit 1"]})
            ),
            {"text": "Look at the check before writing again."},
            {"text": "**CONTINUE 400** Write flag.txt once more with the content `ok`, then verify."},
            {"text": "STOP: it is going in circles."},
            call("finish", json!({"summary": "the check cannot pass"})),
        ]));
        let mut steps = Vec::new();
        for _ in 0..150 {
            steps.push(call(
                "write_file",
                json!({"path": "flag.txt", "content": "try"}),
            ));
            steps.push(call("verify", json!({})));
        }
        let mut executor = script(Value::Array(steps));
        let mut s = settings();
        s.model_spec = Some("fake:planner.json".into());
        s.executor_spec = Some("fake:executor.json".into());
        s.executor_max_steps = Some(300);
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        let report = start_run(services, "run-1", contract, &[], s).unwrap();
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{:?}",
            report.outcome
        );
        let rungs: Vec<String> = executor_events(&h, EventKind::Stuck)
            .iter()
            .map(|e| e["rung"].as_str().unwrap().to_string())
            .collect();
        // Where the ladder would have ended it, the planner let it go on; the next time
        // it looked stuck the planner was asked again, and stopped it.
        assert_eq!(
            rungs,
            vec![
                "ask_planner",
                "forbid",
                "try_another",
                "planner_check_in",
                "stop"
            ]
        );
        let check_ins: Vec<Value> = executor_events(&h, EventKind::Memory)
            .into_iter()
            .filter(|m| m["action"] == "stuck_check_in")
            .collect();
        assert_eq!(check_ins.len(), 2);
        assert_eq!(check_ins[0]["go_on"], true);
        assert_eq!(check_ins[0]["by_planner"], true);
        assert_eq!(check_ins[1]["go_on"], false);
        // More steps than it had left raise its limit, and the new limit is saved.
        let added = check_ins[0]["steps"].as_u64().unwrap();
        assert!(added > 0, "{check_ins:?}");
        assert_eq!(check_ins[0]["limit"], 300 + added);
        let stored = h.tasks.run("run-1-x1").unwrap().unwrap().contract;
        assert_eq!(u64::from(stored.max_steps), 300 + added);
        let told = executor
            .requests()
            .iter()
            .flat_map(|r| r.messages.iter())
            .any(|m| {
                m.text().contains("lets you go on")
                    && m.text()
                        .contains("Write flag.txt once more with the content `ok`")
            });
        assert!(told);
        assert_eq!(
            h.tasks.run("run-1-x1").unwrap().unwrap().status,
            RunStatus::Stuck
        );
    }

    #[test]
    fn a_check_in_answer_is_read_through_bold_and_casing() {
        assert_eq!(
            read_check_in("**CONTINUE 12** Finish the parser."),
            (Some(true), Some(12), Some("Finish the parser.".into()))
        );
        assert_eq!(read_check_in("## STOP\nIt cannot pass.").0, Some(false));
        assert_eq!(
            read_check_in("Continue: write the tests."),
            (Some(true), None, Some("write the tests.".into()))
        );
        let unclear = read_check_in("It has done 3 of 5 steps.");
        assert_eq!(unclear.0, None);
        assert_eq!(unclear.1, None);
        assert_eq!(unclear.2.as_deref(), Some("It has done 3 of 5 steps."));
    }

    #[test]
    fn a_script_that_drives_the_screen_is_refused_before_it_runs() {
        let mut h = Harness::new();
        std::fs::write(
            h.path("helper.py"),
            "import pyautogui\npyautogui.click(10, 10)\n",
        )
        .unwrap();
        let contract = GoalContract::new("click the button in the app", 40, 600);
        let mut model = script(json!([
            call("shell", json!({"command": "python helper.py"})),
            call(
                "shell",
                json!({"command": "python -c \"from pynput.mouse import Controller\""})
            ),
            call("finish", json!({"summary": "needs the screen"})),
        ]));
        h.start(&mut model, contract, settings());
        let system = model.requests()[0].messages[0].text();
        assert!(
            system.contains("you have no desktop tools here"),
            "{system}"
        );
        let refused: Vec<Value> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .filter(|r| r["name"] == "shell")
            .cloned()
            .collect();
        assert_eq!(refused.len(), 2, "{refused:?}");
        for r in &refused {
            assert_eq!(r["refused"], true, "{r:?}");
            assert!(r["screen_script"].is_string(), "{r:?}");
            let content = r["content"].as_str().unwrap();
            assert!(
                content.contains("never run") && content.contains("no desktop tools"),
                "{content}"
            );
        }
        assert!(
            refused[0]["content"]
                .as_str()
                .unwrap()
                .contains("helper.py")
        );
    }

    #[test]
    fn an_executor_in_a_process_of_its_own_keeps_its_plan() {
        let mut h = Harness::new();
        let task = format!(
            "Make the files.\n\n{}\n1. In a.txt, write a\n2. In b.txt, write b\n3. In c.txt, write c",
            crate::delegate::PLAN_MARKER
        );
        let contract = GoalContract::new(
            crate::delegate::executor_goal(&task, "letters", false),
            30,
            600,
        );
        let mut s = settings();
        s.executor_of = Some(ExecutorOf {
            run: "planner-run".into(),
            number: 2,
            planner: None,
        });
        let mut model = script(json!([
            call("write_file", json!({"path": "a.txt", "content": "a"})),
            call("mark_step", json!({"steps": [2], "status": "running"})),
            call("write_file", json!({"path": "b.txt", "content": "b"})),
            call("write_file", json!({"path": "c.txt", "content": "c"})),
            call("finish", json!({"summary": "made them"})),
        ]));
        h.start(&mut model, contract, s);
        let tools: Vec<String> = model.requests()[0]
            .tools
            .iter()
            .map(|t| t.name.clone())
            .collect();
        assert!(tools.contains(&"mark_step".to_string()), "{tools:?}");
        let statuses = h.plan_statuses();
        eprintln!("{statuses:?}");
        assert_eq!(
            statuses.first().unwrap(),
            &vec!["running", "pending", "pending"]
        );
        assert_eq!(statuses.last().unwrap(), &vec!["done", "done", "done"]);
    }

    #[test]
    fn a_plan_moves_on_when_a_command_changes_the_files_it_names() {
        let mut h = Harness::new();
        std::fs::write(h.path("a.txt"), "a\n").unwrap();
        let task = format!(
            "Make the files.\n\n{}\n1. In a.txt, write A\n2. In b.txt, write B",
            crate::delegate::PLAN_MARKER
        );
        let contract = GoalContract::new(
            crate::delegate::executor_goal(&task, "letters", false),
            30,
            600,
        );
        let mut s = settings();
        s.executor_of = Some(ExecutorOf {
            run: "planner-run".into(),
            number: 1,
            planner: None,
        });
        // It never marks its plan and never uses the file tools: it works in the shell.
        let mut model = script(json!([
            call("shell", json!({"command": "echo A > a.txt"})),
            call("shell", json!({"command": "echo B > b.txt"})),
            call("finish", json!({"summary": "made them"})),
        ]));
        h.start(&mut model, contract, s);
        let progress: Vec<Vec<String>> = h
            .events(EventKind::Plan)
            .iter()
            .filter(|p| p["why"] == "progress")
            .map(|p| {
                p["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s["status"].as_str().unwrap().to_string())
                    .collect()
            })
            .collect();
        assert_eq!(
            progress,
            vec![vec!["done", "running"], vec!["done", "done"]],
            "{progress:?}"
        );
    }

    #[test]
    fn a_check_failing_before_the_work_is_not_a_memory_failure() {
        let mut h = Harness::new();
        let mut contract = GoalContract::new("write the file", 40, 600);
        contract.add_command(file_exists_check(), 0);
        let mut model = script(json!([
            call("verify", json!({})),
            call(
                "write_file",
                json!({"path": "done.txt", "content": "done\n"})
            ),
            call("finish", json!({"summary": "wrote it"})),
        ]));
        h.start(&mut model, contract, settings());
        let first = user_texts(&model, 0).join("\n");
        assert!(
            first.contains("not passing yet") && first.contains("expected before the work"),
            "{first}"
        );
        assert!(!first.contains("FAILED"), "{first}");
        // Only the failure after the run started working is reported as a failure; the
        // one before is kept as the check not passing yet.
        let actions: Vec<String> = h
            .events(EventKind::Memory)
            .iter()
            .filter_map(|m| m["action"].as_str())
            .filter(|a| a.starts_with("failure_") || *a == "check_not_passing_yet")
            .map(str::to_string)
            .collect();
        assert_eq!(actions.len(), 2, "{actions:?}");
        assert_eq!(actions[0], "check_not_passing_yet");
        assert!(actions[1].starts_with("failure_"), "{actions:?}");
        let verifications = h.events(EventKind::Verification);
        assert_eq!(verifications[0]["trigger"], "start");
        assert_eq!(verifications[0]["passed"], false);
    }

    #[test]
    fn a_selected_game_injects_its_brief_and_scopes_model_notes_to_the_game() {
        let mut h = Harness::new();
        let hash = "ab".repeat(32);
        let game_id = h
            .memory
            .re_upsert_target_linked(
                &ReTarget {
                    hash: hash.clone(),
                    path: "C:\\Games\\Demo\\demo.exe".into(),
                    kind: "pe".into(),
                    arch: Some("x86_64".into()),
                    size: 10,
                },
                None,
            )
            .unwrap()
            .game_id
            .unwrap();
        h.memory
            .re_note_fact(&makingrest_memory::NewFact {
                target_hash: &hash,
                kind: makingrest_memory::ReFactKind::Offset,
                key: "Player.hp",
                value: "+0x10 f32",
                status: makingrest_memory::ReStatus::Confirmed,
                evidence_id: Some("ev_1"),
                run_id: None,
            })
            .unwrap();
        let mut s = settings();
        s.game_id = Some(game_id.clone());
        let mut model = script(json!([
            call(
                "memory_note",
                json!({"kind": "fact", "text": "Player hp is at +0x10.", "topic": "target"})
            ),
            call("finish", json!({"summary": "noted"})),
        ]));
        h.start(
            &mut model,
            GoalContract::new("make an aimbot menu", 5, 60),
            s,
        );
        let first = user_texts(&model, 0).join("\n");
        assert!(first.contains("Game memory: demo (demo.exe)"), "{first}");
        assert!(first.contains("player.hp = +0x10 f32"), "{first}");
        let started = h.events(EventKind::RunStarted);
        assert_eq!(started[0]["game_id"], game_id);
        assert_eq!(started[0]["game"], "demo");
        let injections = h.events(EventKind::Memory);
        let game = injections
            .iter()
            .find(|e| e["action"] == "injected" && e["phase"] == "game")
            .expect("game brief injection event");
        assert_eq!(game["game"], "demo");
        assert_eq!(game["target_hash"], hash);
        assert!(game["tokens"].as_u64().unwrap() <= GAME_BRIEF_TOKENS as u64);
        assert_eq!(game["facts"], 1);

        let records = h.memory.records_for_run("run-1").unwrap();
        let note = records
            .iter()
            .find(|r| r.body.note.contains("Player hp is at"))
            .expect("game note record");
        assert_eq!(note.body.scope, Scope::Game(game_id.clone()));
        assert_eq!(note.game_id.as_deref(), Some(game_id.as_str()));
        assert_eq!(note.target_hash.as_deref(), Some(hash.as_str()));
    }

    #[test]
    fn a_workbench_session_target_injects_the_game_brief_on_the_next_request() {
        let mut h = Harness::new();
        let wb_dir = h.dir.path().join("workbench");
        std::fs::create_dir_all(&wb_dir).unwrap();
        let hash = "cd".repeat(32);
        let mut session =
            makingrest_wbcore::WorkbenchSession::new(makingrest_wbcore::Mode::External);
        session.set_binary(makingrest_wbcore::BinaryInfo {
            path: "C:\\Games\\Auto\\auto.exe".into(),
            sha256: hash.clone(),
            size: 10,
            arch: Some("x86_64".into()),
            image_base: None,
            pe_timestamp: None,
        });
        session.save(&wb_dir.join("session.json")).unwrap();
        let mut s = settings();
        s.workbench = Some(makingrest_wbcore::WorkbenchSettings {
            workbench_dir: Some(wb_dir),
            ..Default::default()
        });
        let mut model = script(json!([
            call("write_file", json!({"path": "a.txt", "content": "x"})),
            call("finish", json!({"summary": "done"})),
        ]));
        h.start(&mut model, GoalContract::new("update the cheat", 5, 60), s);
        let first = user_texts(&model, 0).join("\n");
        assert!(!first.contains("Game memory:"), "{first}");
        let second = user_texts(&model, 1).join("\n");
        assert!(second.contains("Game memory: auto (auto.exe)"), "{second}");
        let game = h
            .events(EventKind::Memory)
            .into_iter()
            .find(|e| e["action"] == "injected" && e["phase"] == "game")
            .expect("game brief injection event");
        assert_eq!(game["target_hash"], hash);
        assert_eq!(game["game"], "auto");
        let profile = h.memory.find_game("auto").unwrap().unwrap();
        assert_eq!(profile.exe_name, "auto.exe");
    }

    #[test]
    fn a_session_engine_updates_the_profile_without_rewriting_the_system_prompt() {
        let mut h = Harness::new();
        h.tools = h
            .tools
            .with_workbench(&makingrest_wbcore::resolve(&Default::default()));
        let wb_dir = h.dir.path().join("workbench");
        std::fs::create_dir_all(&wb_dir).unwrap();
        let hash = "ce".repeat(32);
        let mut session =
            makingrest_wbcore::WorkbenchSession::new(makingrest_wbcore::Mode::External);
        session.set_binary(makingrest_wbcore::BinaryInfo {
            path: "C:\\Games\\Managed\\managed.exe".into(),
            sha256: hash.clone(),
            size: 10,
            arch: Some("x86_64".into()),
            image_base: None,
            pe_timestamp: None,
        });
        session.engine = makingrest_wbcore::Fact::inferred(makingrest_wbcore::EngineFamily::DotNet);
        session.anti_cheat =
            makingrest_wbcore::Fact::inferred(makingrest_wbcore::AntiCheatClass::Kernel);
        session.save(&wb_dir.join("session.json")).unwrap();
        let mut s = settings();
        s.workbench = Some(makingrest_wbcore::WorkbenchSettings {
            workbench_dir: Some(wb_dir),
            ..Default::default()
        });
        let mut model = script(json!([
            call("write_file", json!({"path": "a.txt", "content": "x"})),
            call("write_file", json!({"path": "b.txt", "content": "y"})),
            call("finish", json!({"summary": "done"})),
        ]));
        h.start(&mut model, GoalContract::new("update the cheat", 6, 60), s);
        let requests = model.requests();
        let sys0 = requests[0].messages[0].text();
        let sys1 = requests[1].messages[0].text();
        assert_eq!(sys0, sys1, "the system prompt stays byte identical");
        assert!(requests[0].tools.iter().any(|t| t.name == "workbench"));
        for later in &requests[1..] {
            assert_eq!(requests[0].tools, later.tools, "the tool list is stable");
        }
        assert!(
            !sys0.contains("Managed .NET target"),
            "the run started with the unknown fallback: {sys0}"
        );
        let first = user_texts(&model, 0).join("\n");
        assert!(!first.contains("Tool profile update"), "{first}");
        let second = user_texts(&model, 1).join("\n");
        assert!(second.contains("Tool profile update"), "{second}");
        assert!(second.contains("dotnet"), "{second}");
        assert!(second.contains("kernel"), "{second}");
        assert!(second.contains("C#/IL"), "{second}");
        assert!(!second.contains("re_trace is not"), "{second}");
        let third = user_texts(&model, 2).join("\n");
        assert_eq!(
            third.matches("Tool profile update").count(),
            1,
            "the note is injected once: {third}"
        );

        let profiles: Vec<Value> = h
            .events(EventKind::Memory)
            .into_iter()
            .filter(|e| e["action"] == "profile")
            .cloned()
            .collect();
        assert_eq!(profiles.len(), 1, "{profiles:?}");
        assert_eq!(profiles[0]["phase"], "profile");
        assert_eq!(profiles[0]["engine"], "dotnet");
        assert_eq!(profiles[0]["anti_cheat"], "kernel");
        assert_eq!(profiles[0]["target_kind"], "dotnet");
        let tools = profiles[0]["re_tools"].as_array().unwrap();
        assert_eq!(tools.len(), 9, "{profiles:?}");
        assert!(tools.iter().any(|t| t == "re_trace"));
        assert!(profiles[0]["note"].as_str().is_some());
        assert!(profiles[0]["tokens"].as_u64().unwrap() > 0);
    }

    #[test]
    fn a_profile_update_survives_compaction_in_the_carry_block() {
        let mut h = Harness::new();
        let wb_dir = h.dir.path().join("workbench");
        std::fs::create_dir_all(&wb_dir).unwrap();
        let hash = "cf".repeat(32);
        let mut session =
            makingrest_wbcore::WorkbenchSession::new(makingrest_wbcore::Mode::External);
        session.set_binary(makingrest_wbcore::BinaryInfo {
            path: "C:\\Games\\Managed\\managed.exe".into(),
            sha256: hash.clone(),
            size: 10,
            arch: Some("x86_64".into()),
            image_base: None,
            pe_timestamp: None,
        });
        session.engine =
            makingrest_wbcore::Fact::inferred(makingrest_wbcore::EngineFamily::UnityIl2Cpp);
        session.save(&wb_dir.join("session.json")).unwrap();
        let filler: String = (0..800).map(|i| format!("filler line {i}\n")).collect();
        fs_write(&h.path("big.txt"), &filler);
        let goal = "keep the tool profile";
        let mut steps = vec![call("write_file", json!({"path": "a.txt", "content": "x"}))];
        for _ in 0..6 {
            steps.push(call("read_file", json!({"path": "big.txt"})));
        }
        steps.push(call("finish", json!({"summary": "done"})));
        let mut model = script(Value::Array(steps));
        let mut tight = in_run_dir(&h);
        let base = estimate_request(
            &[
                Message::system(supervised_system_prompt(&h.ctx.workdir)),
                Message::user(goal),
            ],
            &[h.tools.specs(), runtime_specs(false)].concat(),
        );
        tight.compact_at_tokens = base + 3_000;
        tight.workbench = Some(makingrest_wbcore::WorkbenchSettings {
            workbench_dir: Some(wb_dir),
            ..Default::default()
        });
        h.start(&mut model, GoalContract::new(goal, 10, 600), tight);
        assert!(!h.events(EventKind::Compaction).is_empty());
        assert!(!model.requests().is_empty(), "model was called");
        let last = user_texts(&model, model.requests().len() - 1).join("\n");
        assert!(
            last.contains("Tool profile:") && last.contains("Tool profile update"),
            "carry lost the profile note: {last}"
        );
        assert!(last.contains("unity_il2cpp"), "{last}");
    }

    #[test]
    fn memory_search_returns_game_facts_before_records() {
        let mut h = Harness::new();
        let hash = "ef".repeat(32);
        let game_id = h
            .memory
            .re_upsert_target_linked(
                &ReTarget {
                    hash: hash.clone(),
                    path: "C:\\Games\\Demo\\demo.exe".into(),
                    kind: "pe".into(),
                    arch: None,
                    size: 10,
                },
                None,
            )
            .unwrap()
            .game_id
            .unwrap();
        h.memory
            .re_note_fact(&makingrest_memory::NewFact {
                target_hash: &hash,
                kind: makingrest_memory::ReFactKind::Offset,
                key: "Player.hp",
                value: "+0x10 f32",
                status: makingrest_memory::ReStatus::Confirmed,
                evidence_id: Some("ev_9"),
                run_id: None,
            })
            .unwrap();
        let mut s = settings();
        s.game_id = Some(game_id);
        let mut model = script(json!([
            call("memory_search", json!({"query": "Player hp"})),
            call("finish", json!({"summary": "searched"})),
        ]));
        h.start(
            &mut model,
            GoalContract::new("find the hp offset", 5, 60),
            s,
        );
        let result = h.events(EventKind::ToolResult)[0]["content"]
            .as_str()
            .unwrap_or("");
        assert!(result.contains("player.hp = +0x10 f32"), "{result}");
        let pull = h
            .events(EventKind::Memory)
            .into_iter()
            .find(|e| e["action"] == "injected" && e["phase"] == "pull")
            .expect("pull injection event");
        assert!(pull["target_facts"].as_u64().unwrap() >= 1, "{pull}");
    }

    #[test]
    fn a_corrupt_binary_db_is_reported_and_does_not_end_the_run() {
        let mut h = Harness::new();
        let target = ReTarget {
            hash: "e2".repeat(32),
            path: "C:\\Games\\Demo\\demo.exe".into(),
            kind: "pe".into(),
            arch: None,
            size: 10,
        };
        let link = h.memory.re_upsert_target_linked(&target, None).unwrap();
        let db = h.dir.path().join("broken.db");
        std::fs::write(&db, b"not a sqlite database").unwrap();
        let mut s = settings();
        s.game_id = link.game_id;
        s.binary_db = Some(db);
        let mut model = script(json!([
            call("memory_search", json!({"query": "player hp"})),
            call("finish", json!({"summary": "searched"})),
        ]));
        h.start(&mut model, GoalContract::new("draw a bar", 5, 60), s);
        assert_eq!(model.requests().len(), 2, "the run went on");
        let failed: Vec<Value> = h
            .events(EventKind::Memory)
            .into_iter()
            .filter(|e| e["action"] == "game_brief_failed")
            .cloned()
            .collect();
        assert_eq!(failed.len(), 1, "reported once: {failed:?}");
        let error = failed[0]["error"].as_str().unwrap();
        assert!(error.contains("could not open binary DB"), "{error}");
        let result = h.events(EventKind::ToolResult)[0]["content"]
            .as_str()
            .unwrap_or("");
        assert!(
            result.contains("target facts could not be read"),
            "{result}"
        );
    }

    #[test]
    fn an_active_launcher_does_not_hide_the_facts_of_another_module() {
        let mut h = Harness::new();
        let probe = |byte: &str, file: &str| {
            let target = ReTarget {
                hash: byte.repeat(32),
                path: format!("C:\\Games\\Demo\\{file}"),
                kind: "pe".into(),
                arch: None,
                size: 10,
            };
            let link = h.memory.re_upsert_target_linked(&target, None).unwrap();
            link.game_id.unwrap()
        };
        let game_id = probe("e1", "client.dll");
        assert_eq!(probe("e0", "demo.exe"), game_id);
        h.memory
            .re_note_fact(&makingrest_memory::NewFact {
                target_hash: &"e1".repeat(32),
                kind: makingrest_memory::ReFactKind::Offset,
                key: "Player.hp",
                value: "+0x10 f32",
                status: makingrest_memory::ReStatus::Confirmed,
                evidence_id: Some("ev_9"),
                run_id: None,
            })
            .unwrap();
        let mut s = settings();
        s.game_id = Some(game_id);
        let mut model = script(json!([
            call("memory_search", json!({"query": "player hp"})),
            call("finish", json!({"summary": "searched"})),
        ]));
        h.start(&mut model, GoalContract::new("draw a bar", 5, 60), s);
        let started = h.events(EventKind::RunStarted)[0].clone();
        assert_eq!(started["target_hash"], "e0".repeat(32), "the launcher");
        let first = user_texts(&model, 0).join("\n");
        let result = h.events(EventKind::ToolResult)[0]["content"]
            .as_str()
            .unwrap_or("");
        for text in [first.as_str(), result] {
            assert!(text.contains("player.hp = +0x10 f32"), "{text}");
            assert!(text.contains("[client.dll e1e1e1e1]"), "{text}");
        }
    }

    #[test]
    fn audit_reasons_and_saved_handles_survive_three_resets_and_a_resume() {
        const REASON: &str = "the server was never started";
        const HANDLE: &str = "rs_3f9a0c12d4e5";
        let mut h = Harness::new();
        let hash = "fb".repeat(32);
        h.memory
            .re_upsert_target_linked(
                &ReTarget {
                    hash: hash.clone(),
                    path: "C:\\Games\\Demo\\demo.exe".into(),
                    kind: "pe".into(),
                    arch: None,
                    size: 10,
                },
                Some("run-1"),
            )
            .unwrap();
        let saved = h.path("saved.json");
        fs_write(&saved, "{}");
        h.memory
            .re_record_spill(
                HANDLE,
                &saved.display().to_string(),
                "re_decompile pseudocode Player::Update",
                Some(&hash),
                50_000,
            )
            .unwrap();
        let speed = |h: &Harness, status, evidence| {
            h.memory
                .re_note_fact(&makingrest_memory::NewFact {
                    target_hash: &hash,
                    kind: makingrest_memory::ReFactKind::Offset,
                    key: "Player.speed",
                    value: "+0xbad",
                    status,
                    evidence_id: Some(evidence),
                    run_id: Some("run-1"),
                })
                .unwrap();
        };
        speed(&h, makingrest_memory::ReStatus::Confirmed, "ev_1");
        let unproven = || {
            let mut reply = audit([
                json!({"id": 1, "met": true, "evidence": ["C1"]}),
                json!({"id": 2, "met": false, "evidence": [], "why": REASON}),
            ]);
            let mut body: Value = serde_json::from_str(reply["text"].as_str().unwrap()).unwrap();
            body["missing"] = json!(["a changelog entry"]);
            reply["text"] = json!(body.to_string());
            reply
        };
        let reset = call(
            "write_file",
            json!({"path": "rd/compact.request", "content": "1"}),
        );
        let mut contract = server_goal();
        contract.max_steps = 6;
        let mut model = script(json!([
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            call("finish", json!({"summary": "done"})),
            unproven(),
            reset,
            reset,
            reset,
            call("read_file", json!({"path": "done.txt"})),
        ]));
        let in_dir = in_run_dir(&h);
        let report = h.start(&mut model, contract, in_dir.clone());
        assert_eq!(report.outcome, Outcome::StepBudgetExhausted);

        // Refuted while the run was stopped.
        speed(&h, makingrest_memory::ReStatus::Refuted, "ev_2");
        let mut next = script(json!([
            unproven(),
            reset,
            call("finish", json!({"summary": "done"})),
            audit_passes(),
        ]));
        let events = h.log.events().to_vec();
        let services = Services {
            model: &mut next,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        resume_run(services, "run-1", &events, in_dir, Some(20), None).unwrap();

        let resets: Vec<String> = h
            .events(EventKind::Compaction)
            .iter()
            .map(|e| e["messages"].to_string())
            .collect();
        assert_eq!(resets.len(), 4);
        for (i, text) in resets.iter().enumerate() {
            assert!(text.contains(REASON), "reset {i}: {text}");
            assert!(text.contains("a changelog entry"), "reset {i}: {text}");
            assert!(text.contains(HANDLE), "reset {i}: {text}");
            assert!(text.contains("Player::Update"), "reset {i}: {text}");
            // Confirmed before the resume, refuted after it.
            assert_eq!(text.contains("+0xbad"), i < 3, "reset {i}: {text}");
        }
        // The resumed conversation keeps what the last reset carried, without the value.
        let resumed = user_texts(&next, 1).join("\n");
        assert!(resumed.contains(REASON), "{resumed}");
        assert!(resumed.contains(HANDLE), "{resumed}");
        for request in next.requests() {
            for message in &request.messages {
                assert!(!message.text().contains("+0xbad"), "{}", message.text());
            }
        }
        let again = resumed.find(GAME_BRIEF_AGAIN).unwrap();
        assert!(
            resumed[again..].contains("offset player.speed (demo.exe)"),
            "{resumed}"
        );
    }

    #[test]
    fn a_resume_takes_old_game_briefs_out_and_leaves_the_rest_alone() {
        const PASTED: &str = "Game memory: my own notes say +0xbad";
        let mut h = Harness::new();
        let hash = "fc".repeat(32);
        let game_id = h
            .memory
            .re_upsert_target_linked(
                &ReTarget {
                    hash: hash.clone(),
                    path: "C:\\Games\\Demo\\demo.exe".into(),
                    kind: "pe".into(),
                    arch: None,
                    size: 10,
                },
                None,
            )
            .unwrap()
            .game_id;
        let offset = |h: &Harness, key: &str, value: &str, status, evidence: &str| {
            h.memory
                .re_note_fact(&makingrest_memory::NewFact {
                    target_hash: &hash,
                    kind: makingrest_memory::ReFactKind::Offset,
                    key,
                    value,
                    status,
                    evidence_id: Some(evidence),
                    run_id: None,
                })
                .unwrap();
        };
        use makingrest_memory::ReStatus::{Confirmed, Refuted};
        offset(&h, "Player.speed", "+0xbad", Confirmed, "ev_1");
        offset(&h, "Player.hp", "+0x10", Confirmed, "ev_1");
        let mut s = settings();
        s.game_id = game_id;
        let goal = format!("draw a bar\n\n{PASTED}");
        let mut first = script(writes(2));
        h.start(&mut first, GoalContract::new(&goal, 2, 600), s.clone());
        assert!(
            user_texts(&first, 1)
                .join("\n")
                .contains("player.speed = +0xbad")
        );

        let resume = |h: &mut Harness, steps: u32| {
            let mut events = h.log.events().to_vec();
            for (i, event) in events
                .iter_mut()
                .filter(|e| e.kind == EventKind::ModelMessage)
                .enumerate()
            {
                event.data["reasoning"] = json!(thought(&format!("thought {i}")));
            }
            let replayed = replay(&events, &Message::system("")).messages;
            // A new file each time: a write that changes nothing is noted as a failure, and
            // the brief would show that.
            let path = format!("resumed-{steps}.txt");
            let step = call("write_file", json!({"path": path, "content": "x"}));
            let mut model = script(json!([step]));
            let services = Services {
                model: &mut model,
                tools: &h.tools,
                ctx: &h.ctx,
                log: &mut h.log,
                tasks: &mut h.tasks,
                memory: &mut h.memory,
                desktop: None,
                judge: None,
                reflector: None,
                stop: None,
                executor: None,
                planner: None,
                launcher: None,
            };
            resume_run(services, "run-1", &events, s.clone(), Some(steps), None).unwrap();
            (replayed, model.requests()[0].messages.clone())
        };
        let briefs = |h: &Harness| {
            h.events(EventKind::Memory)
                .iter()
                .filter(|e| e["phase"] == "game")
                .count()
        };

        offset(&h, "Player.speed", "+0xbad", Refuted, "ev_2");
        let mut shown = 0;
        // Each resume reads the log again, which has the old brief to the end.
        for session in 0..3 {
            if session == 2 {
                offset(&h, "Player.hp", "+0x10", Refuted, "ev_3");
                offset(&h, "Player.mana", "+0x20", Confirmed, "ev_3");
            }
            let (replayed, sent) = resume(&mut h, 3 + session);
            assert!(replayed.iter().any(|m| m.text().contains("= +0xbad")));
            for (old, new) in replayed.iter().zip(&sent).skip(1) {
                let brief = old.text().contains("Game memory: demo");
                assert!(old == new || brief, "{old:?}\n{new:?}");
                assert_eq!(old.role, new.role);
            }
            assert!(sent.iter().any(|m| m.reasoning.is_some()));
            assert!(sent[1].text().contains(PASTED), "the person's words stay");
            let rest: Vec<String> = sent[2..].iter().map(Message::text).collect();
            let rest = rest.join("\n");
            assert!(!rest.contains("+0xbad"), "{rest}");
            assert_eq!(rest.matches("Game memory: demo").count(), 1, "{rest}");
            assert_eq!(rest.contains("player.hp = +0x10"), session < 2, "{rest}");
            assert_eq!(rest.contains("player.mana = +0x20"), session == 2);
            // A brief that still holds is not shown a second time.
            let now = briefs(&h);
            assert_eq!(now > shown, session != 1, "session {session}");
            shown = now;
        }
    }

    /// A model that thinks before every reply, so a test can see the reasoning come back.
    struct Thinker(FakeModel);

    impl ModelProvider for Thinker {
        fn name(&self) -> &str {
            "thinker"
        }

        fn capabilities(&self) -> makingrest_models::Capabilities {
            self.0.capabilities()
        }

        fn complete(
            &mut self,
            request: &ModelRequest,
        ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
            let mut response = self.0.complete(request)?;
            let count = self.0.requests().len();
            response.message = response
                .message
                .with_reasoning(thought(&format!("thought {count}")));
            Ok(response)
        }
    }

    /// Two games and a second module of the first, each with one offset of its own.
    struct Targets {
        demo: String,
        settings: SupervisorSettings,
    }

    const DEMO: (&str, &str, &str) = ("d1", "C:\\Games\\Demo\\demo.exe", "+0xd1aa");
    const ENGINE: (&str, &str, &str) = ("d2", "C:\\Games\\Demo\\engine.dll", "+0xd2aa");
    const OTHER: (&str, &str, &str) = ("c1", "C:\\Games\\Other\\other.exe", "+0xc1aa");

    fn seed_targets(h: &Harness) -> Targets {
        let mut games = Vec::new();
        for (byte, path, value) in [OTHER, DEMO, ENGINE] {
            let target = ReTarget {
                hash: byte.repeat(32),
                path: path.into(),
                kind: "pe".into(),
                arch: None,
                size: 10,
            };
            let link = h.memory.re_upsert_target_linked(&target, None).unwrap();
            games.push(link.game_id.unwrap());
            h.memory
                .re_note_fact(&makingrest_memory::NewFact {
                    target_hash: &target.hash,
                    kind: makingrest_memory::ReFactKind::Offset,
                    key: &format!("Mod{byte}.hp"),
                    value,
                    status: makingrest_memory::ReStatus::Confirmed,
                    evidence_id: Some("ev_1"),
                    run_id: None,
                })
                .unwrap();
        }
        assert_eq!(games[1], games[2], "two modules of one game");
        assert_ne!(games[0], games[1]);
        let mut settings = in_run_dir(h);
        settings.game_id = Some(games[2].clone());
        settings.workbench = Some(makingrest_wbcore::WorkbenchSettings {
            workbench_dir: Some(h.path("wb")),
            ..Default::default()
        });
        Targets {
            demo: games[2].clone(),
            settings,
        }
    }

    /// A tool call that opens a target in the workbench session, as the workbench would.
    fn opens((byte, path, _): (&str, &str, &str)) -> Value {
        let mut session =
            makingrest_wbcore::WorkbenchSession::new(makingrest_wbcore::Mode::External);
        session.set_binary(makingrest_wbcore::BinaryInfo {
            path: path.into(),
            sha256: byte.repeat(32),
            size: 10,
            arch: None,
            image_base: None,
            pe_timestamp: None,
        });
        let content = serde_json::to_string(&session).unwrap();
        call(
            "write_file",
            json!({"path": "wb/session.json", "content": content}),
        )
    }

    fn write(path: &str) -> Value {
        call("write_file", json!({"path": path, "content": "x"}))
    }

    /// Whether a message has game memory the runtime put there.
    fn has_brief(message: &Message) -> bool {
        let text = message.text();
        message.role == Role::User
            && !text.contains(PASTED_MEMORY)
            && (text.contains("Game memory: ") || text.starts_with(CARRY_HEADER))
    }

    const PASTED_MEMORY: &str = "Game memory: my own notes say +0xd1aa";

    /// The text of every message with game memory in a request, and a check that nothing
    /// else changed since the request before it, reasoning included.
    fn game_memory_in(model: &Thinker, request: usize) -> String {
        let requests = model.0.requests();
        let (before, now) = (&requests[request - 1].messages, &requests[request].messages);
        assert!(now.len() > before.len(), "no reset between the two");
        for (old, new) in before.iter().zip(now) {
            assert!(old == new || has_brief(old), "{old:?}\n{new:?}");
            assert_eq!(old.role, new.role);
        }
        let replies = now.iter().filter(|m| m.role == Role::Assistant);
        assert!(replies.clone().count() > 0);
        assert!(replies.clone().all(|m| m.reasoning.is_some()));
        let texts: Vec<String> = now
            .iter()
            .filter(|m| has_brief(m))
            .map(Message::text)
            .collect();
        texts.join("\n\n")
    }

    #[test]
    fn switching_games_mid_run_swaps_the_game_brief() {
        for compacted in [false, true] {
            let mut h = Harness::new();
            let targets = seed_targets(&h);
            let reset = call(
                "write_file",
                json!({"path": "rd/compact.request", "content": "1"}),
            );
            let mut model = Thinker(script(json!([
                if compacted { reset } else { write("a.txt") },
                person_says("m1", PASTED_MEMORY),
                write("b.txt"),
                opens(OTHER),
                write("c.txt"),
                call("finish", json!({"summary": "done"})),
            ])));
            let goal = GoalContract::new("draw a bar", 8, 600);
            h.start(&mut model, goal, targets.settings);
            assert_eq!(
                h.events(EventKind::Compaction).len(),
                usize::from(compacted)
            );

            let before = game_memory_in(&model, 3);
            assert!(before.contains("Game memory: demo"), "{before}");
            assert!(before.contains(DEMO.2) && before.contains(ENGINE.2));
            // The request right after the switch, and the one after that.
            for request in [4, 5] {
                let now = game_memory_in(&model, request);
                assert!(!now.contains("Game memory: demo"), "{now}");
                assert!(!now.contains(DEMO.2) && !now.contains(ENGINE.2), "{now}");
                assert!(now.contains("Game memory: other (other.exe)"), "{now}");
                assert!(now.contains(OTHER.2), "{now}");
                let said = user_texts(&model.0, request).join("\n");
                assert!(said.contains(PASTED_MEMORY), "the person's words stay");
            }
            let shown: Vec<&Value> = h
                .events(EventKind::Memory)
                .into_iter()
                .filter(|e| e["phase"] == "game")
                .collect();
            assert_eq!(shown.last().unwrap()["game"], "other");
            assert_ne!(shown.last().unwrap()["game_id"], json!(targets.demo));
        }
    }

    #[test]
    fn switching_modules_mid_run_puts_the_active_one_first_and_keeps_the_others() {
        for compacted in [false, true] {
            let mut h = Harness::new();
            let targets = seed_targets(&h);
            let reset = call(
                "write_file",
                json!({"path": "rd/compact.request", "content": "1"}),
            );
            let mut both = opens(ENGINE);
            let back = opens(DEMO)["tool_calls"][0].clone();
            both["tool_calls"].as_array_mut().unwrap().push(back);
            let mut model = Thinker(script(json!([
                opens(DEMO),
                if compacted { reset } else { write("a.txt") },
                write("b.txt"),
                opens(ENGINE),
                opens(DEMO),
                // There and back within one step.
                both,
                call("finish", json!({"summary": "done"})),
            ])));
            let goal = GoalContract::new("draw a bar", 9, 600);
            h.start(&mut model, goal, targets.settings);
            for (request, active, second) in [
                (3, DEMO, ENGINE),
                (4, ENGINE, DEMO),
                (5, DEMO, ENGINE),
                (6, DEMO, ENGINE),
            ] {
                let now = game_memory_in(&model, request);
                let brief = |hash: &str| format!("target sha256:{}", hash.repeat(6));
                assert!(now.contains(&brief(active.0)), "{request}: {now}");
                assert!(!now.contains(&brief(second.0)), "{request}: {now}");
                // Every copy has both modules, the active one first.
                let copies = now.matches("Game memory: demo").count();
                assert!(copies >= 1, "{now}");
                assert!(copies <= 1 + usize::from(compacted), "{request}: {now}");
                for copy in now.split("Game memory: demo").skip(1) {
                    let first = copy.find(active.2).expect("the active module");
                    let other = copy.find(second.2).expect("the other module");
                    assert!(first < other, "{request}: {copy}");
                }
            }
        }
    }

    #[test]
    fn a_target_an_executor_opens_swaps_the_planner_s_brief_at_once() {
        let mut h = Harness::new();
        let mut s = seed_targets(&h).settings;
        s.model_spec = Some("fake:planner.json".into());
        s.executor_spec = Some("fake:executor.json".into());
        let mut planner = plan_and_delegate();
        let mut executor = script(json!([
            opens(OTHER),
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            call("finish", json!({"summary": "wrote done.txt"})),
        ]));
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut executor),
            planner: None,
            launcher: None,
        };
        let mut contract = GoalContract::new("create done.txt", 20, 600);
        contract.add_command(file_exists_check(), 0);
        start_run(services, "run-1", contract, &[], s).unwrap();
        let memory = |request: usize| {
            let messages = &planner.requests()[request].messages;
            let texts = messages.iter().filter(|m| has_brief(m)).map(Message::text);
            texts.collect::<Vec<_>>().join("\n")
        };
        assert!(memory(1).contains(DEMO.2), "{}", memory(1));
        // The first request after the handoff.
        assert!(memory(2).contains(OTHER.2), "{}", memory(2));
        assert!(!memory(2).contains(DEMO.2), "{}", memory(2));
    }

    #[test]
    fn a_new_target_whose_brief_fails_does_not_leave_the_old_one() {
        let mut h = Harness::new();
        let mut targets = seed_targets(&h);
        targets.settings.binary_db = Some(h.path("broken.db"));
        let mut model = Thinker(script(json!([
            call(
                "write_file",
                json!({"path": "broken.db", "content": "not a database"})
            ),
            opens(OTHER),
            write("a.txt"),
            write("b.txt"),
            call("finish", json!({"summary": "done"})),
        ])));
        let goal = GoalContract::new("draw a bar", 8, 600);
        h.start(&mut model, goal, targets.settings);
        assert!(game_memory_in(&model, 1).contains(DEMO.2));
        for request in [2, 3, 4] {
            assert_eq!(game_memory_in(&model, request), "");
        }
        let failed = h
            .events(EventKind::Memory)
            .iter()
            .filter(|e| e["action"] == "game_brief_failed")
            .count();
        assert_eq!(failed, 1, "reported once");
    }

    #[test]
    fn the_time_a_run_was_stopped_is_not_counted_when_its_brief_changed() {
        let mut h = Harness::new();
        let hash = "fd".repeat(32);
        let target = ReTarget {
            hash: hash.clone(),
            path: "C:\\Games\\Demo\\demo.exe".into(),
            kind: "pe".into(),
            arch: None,
            size: 10,
        };
        let link = h.memory.re_upsert_target_linked(&target, None).unwrap();
        let mut s = settings();
        s.game_id = link.game_id;
        let mut model = script(writes(1));
        h.start(&mut model, GoalContract::new("go", 1, 600), s.clone());
        h.memory
            .re_note_fact(&makingrest_memory::NewFact {
                target_hash: &hash,
                kind: makingrest_memory::ReFactKind::Offset,
                key: "Player.hp",
                value: "+0x10",
                status: makingrest_memory::ReStatus::Confirmed,
                evidence_id: Some("ev_1"),
                run_id: None,
            })
            .unwrap();
        let mut model = script(writes(1));
        h.try_resume(&mut model, s).unwrap();
        let events = h.log.events();
        let resumed = events
            .iter()
            .position(|e| e.kind == EventKind::RunResumed)
            .unwrap();
        let shown = events
            .iter()
            .rposition(|e| e.data["phase"] == "game")
            .unwrap();
        assert!(resumed < shown, "{resumed} {shown}");
    }

    #[test]
    fn the_game_brief_survives_compaction_in_the_carry_block() {
        let mut h = Harness::new();
        let hash = "fa".repeat(32);
        let game_id = h
            .memory
            .re_upsert_target_linked(
                &ReTarget {
                    hash: hash.clone(),
                    path: "C:\\Games\\Demo\\demo.exe".into(),
                    kind: "pe".into(),
                    arch: None,
                    size: 10,
                },
                None,
            )
            .unwrap()
            .game_id
            .unwrap();
        let filler: String = (0..800).map(|i| format!("filler line {i}\n")).collect();
        fs_write(&h.path("big.txt"), &filler);
        let goal = "keep the game memory";
        let mut steps = Vec::new();
        for _ in 0..6 {
            steps.push(call("read_file", json!({"path": "big.txt"})));
        }
        steps.push(call("finish", json!({"summary": "done"})));
        let mut model = script(Value::Array(steps));
        let mut tight = in_run_dir(&h);
        let base = estimate_request(
            &[
                Message::system(supervised_system_prompt(&h.ctx.workdir)),
                Message::user(goal),
            ],
            &[h.tools.specs(), runtime_specs(false)].concat(),
        );
        tight.compact_at_tokens = base + 1_000;
        tight.game_id = Some(game_id);
        h.start(&mut model, GoalContract::new(goal, 8, 600), tight);
        assert!(!h.events(EventKind::Compaction).is_empty());
        let last = user_texts(&model, model.requests().len() - 1).join("\n");
        assert!(
            last.contains("Game memory: demo (demo.exe)"),
            "carry or compaction lost the brief: {last}"
        );
    }
}
