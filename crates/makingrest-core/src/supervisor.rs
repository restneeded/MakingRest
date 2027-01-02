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

mod actions;
mod budgets;
mod check_updates;
mod checkpoints;
mod child_facts;
mod compaction;
mod construction;
mod context_recovery;
mod delegation;
mod diagnostics;
mod escalation;
mod events;
mod finalization;
mod game_memory;
mod handoff_policy;
mod jobs;
mod lifecycle;
mod memory_briefing;
mod memory_tools;
mod planning;
mod prompting;
mod read_only;
mod recorder;
mod repeats;
mod restmemory;
mod session;
mod tool_dispatch;
mod types;
mod unreported;
mod verification;

use crate::agent::{
    Budget, GoalImage, LENGTH_RECOVERY_EXHAUSTED, complete_with_output, complete_with_retry,
};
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
    AutomaticOutput, ContentPart, Message, ModelProvider, ModelRequest, Role, ToolCall, ToolSpec,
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

#[cfg(test)]
use actions::is_test_command;
use actions::{
    HAND_OUT_AGAIN, PREFETCH_TOOLS, REREAD_NUDGE_AT, TREE_KEPT, VAGUE_REFUSALS, approach_key,
    bears_on, check_key, classify, clip_line, exit_code_of, exits_well, flatten, job_moved,
    own_slip, str_arg, tail, what_failed,
};
pub(crate) use actions::{describe_call, starts_job};
use context_recovery::{
    fit_images, last_reasoning, prune_screenshots, strip_images, take_manual_compaction,
    trim_output,
};
pub use lifecycle::{resume_run, start_run};
#[cfg(test)]
use prompting::initial_profile;
use prompting::{
    executor_game_id, guarded_section, planner_tool_kept, planner_workbench_read_only,
    profile_event, profile_key, reads_only, runtime_specs, stable_prompt, stages_section,
};
pub use prompting::{profile_inputs, supervised_system_prompt};
use read_only::check_declared_read_only;
pub(crate) use read_only::is_read_only_command;
#[cfg(test)]
use repeats::same_task;
use repeats::{handoff_failed, repeated_failure, same_handoff};
pub use types::{
    DiskBudget, ExecutorAreas, ExecutorOf, Outcome, Services, SupervisedReport, SupervisorError,
    SupervisorSettings,
};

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

pub const GIB: u64 = 1024 * 1024 * 1024;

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

/// Added to the report of an executor run the person stopped on its own.
const PERSON_STOPPED: &str = "\n\nThe person stopped this executor run while it worked; the rest of the run goes on. What it changed before it stopped is kept. Do not hand the same task out again as it was: look at what it did, then go on another way, give the work a different shape, or leave it out.";

/// Told to an executor whose handoff only reports.
const REPORT_ONLY: &str = "This handoff only reports: find out what it asks and change no files, neither the project's nor a report file of your own. Reading, building, running, and testing to find it out are fine. Your summary when you call finish is the report: what you found with the evidence for it (file and line, command output, values), what you ruled out, and what is still open. If you see the fix, describe it and leave it to the planner.";

/// The shell tool as the planner is offered it.
const PLANNER_SHELL: &str = "Run a command that only reads, to look at the project and check executors' work: Get-Content, Select-String, git status, git diff, git log, and the like. A command that writes, builds, installs, or runs the project is refused: hand that work to an executor. The one exception is a compiled program in the project that only reads, such as a scanner: set `read_only` to true and make the command just its path inside the project and literal arguments.";

/// The workbench tool as the planner is offered it.
const PLANNER_WORKBENCH: &str = "Read workbench targets, local binaries, memory, and saved knowledge without changing the target or the project. Read-only commands are target probe, session show, db brief/find/explain/stats/stale/artifacts, static inspect/sig find, dump show/refs, artifact status/inspect, mem read/regions/modules/ptr/struct/compare/batch/unity-gameobjects/unity-gameobject/unity-cameras/unity-texture/unity-mesh/unity-managed/unity-diff/unity-watch/unity-refs/unity-paths/unity-objects/unity-object/unity-transform/scan/diff, mode show, payload path/verify/verify-all/list/pins, in external mode backend status/probe, and `goal visual-status --binary <id> --feature overlay|chams|aim`, which says whether the binary's visual recipe is READY or which roles are missing or invalid. Delegate session init, backend select/start, signature creation, builds, launches, memory writes, and every other change to an executor.";

/// Limits on each reply of an executor working through its steps, where the config sets
/// none: an ordinary step needs little thinking and far less room than this. A longer reply
/// is continued in pieces, never with a larger limit.
const EXECUTOR_OUTPUT: AutomaticOutput = AutomaticOutput {
    max_output_tokens: Some(16_000),
    low_reasoning: true,
};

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
    log: recorder::RecordedLog<'a>,
    tried_diagnostics: diagnostics::Tried,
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
    /// The targets this session has tried to carry signatures to.
    carried_to: std::collections::HashSet<String>,
    /// The targets this session has looked up in RestMemory.
    looked_up: std::collections::HashSet<String>,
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

impl<'a> Supervisor<'a> {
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
        self.log.recorder.end(&outcome, self.steps);
        // First, since an installation that sharing makes now cannot have been asked.
        self.answer_diagnostics(&outcome)?;
        self.share_artifacts()?;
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

    fn stopped() -> Outcome {
        Outcome::Stopped {
            reason: "the person asked the run to stop. Continue it with makingrest resume".into(),
        }
    }

    fn drive(&mut self) -> Result<Outcome, SupervisorError> {
        let _live_diagnostics = diagnostics::LiveDiagnostics::start(self);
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
            // Off again when the call returns, since an executor may share its provider with
            // the planner it asks and with the audit of its work.
            let output = if self.settings.executor_of.is_some() {
                EXECUTOR_OUTPUT
            } else {
                AutomaticOutput::default()
            };
            let response = complete_with_output(
                &mut *self.model,
                &request,
                &mut self.log,
                step,
                self.session_start,
                budget,
                &stop,
                Some(&mut draft),
                output,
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
                    if delegate::safeguard_error(&message) {
                        self.state.idle_replies += 1;
                        self.event(
                            EventKind::ModelError,
                            delegate::safeguard_diagnostic(
                                step,
                                "provider safeguard error",
                                &message,
                                self.state.idle_replies < MAX_IDLE_REPLIES,
                            ),
                        )?;
                        if self.state.idle_replies >= MAX_IDLE_REPLIES {
                            return Ok(Outcome::ProviderDeclined { last_text: message });
                        }
                        self.say("runtime", delegate::SAFEGUARD_RECOVERY.into())?;
                        self.save()?;
                        continue;
                    }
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
                // Text that was still cut off after its recoveries answers nobody yet.
                let cut_off = response.finish_reason.as_deref() == Some(LENGTH_RECOVERY_EXHAUSTED);
                if !cut_off && std::mem::take(&mut self.answering_person) && !text.trim().is_empty()
                {
                    // A plain answer to the person. It is not a missed tool call.
                    self.say("runtime", CHAT_NUDGE.into())?;
                    self.save()?;
                    continue;
                }
                let safeguard = delegate::declined("model_stopped", Some(&text));
                let repeated =
                    !cut_off && text.len() <= 512 && !text.is_empty() && self.reply_text == text;
                self.reply_text.clone_from(&text);
                self.state.idle_replies += 1;
                if safeguard {
                    self.event(
                        EventKind::ModelError,
                        delegate::safeguard_diagnostic(
                            step,
                            "provider safeguard reply",
                            &text,
                            self.state.idle_replies < MAX_IDLE_REPLIES,
                        ),
                    )?;
                }
                if self.state.idle_replies >= MAX_IDLE_REPLIES {
                    if safeguard || repeated {
                        return Ok(Outcome::ProviderDeclined { last_text: text });
                    }
                    return Ok(Outcome::ModelStopped { last_text: text });
                }
                let nudge = if cut_off {
                    TRUNCATED.into()
                } else if safeguard {
                    delegate::SAFEGUARD_RECOVERY.into()
                } else {
                    nudge(&text)
                };
                self.say("runtime", nudge)?;
                self.save()?;
                continue;
            }
            let safeguard_finish = !calls.is_empty()
                && calls.iter().all(|call| call.name == "finish")
                && delegate::declined("model_stopped", Some(&text));
            if safeguard_finish {
                self.reply_text.clone_from(&text);
                self.state.idle_replies += 1;
                self.event(
                    EventKind::ModelError,
                    delegate::safeguard_diagnostic(
                        step,
                        "provider safeguard finish",
                        &text,
                        self.state.idle_replies < MAX_IDLE_REPLIES,
                    ),
                )?;
                if self.state.idle_replies >= MAX_IDLE_REPLIES {
                    return Ok(Outcome::ProviderDeclined { last_text: text });
                }
                self.say("runtime", delegate::SAFEGUARD_RECOVERY.into())?;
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
}

fn to_attempt(tried: &TriedAction) -> Attempt {
    Attempt {
        key: Some(tried.key.clone()),
        description: tried.description.clone(),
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
mod tests;
