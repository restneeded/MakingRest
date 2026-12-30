//! The public types of the supervisor: settings, outcomes, errors, and services.

use super::*;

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
    /// What its file tools may change, for an executor in a process of its own. None on an
    /// executor inside its planner's process, which is never resumed by itself, and on
    /// runs saved before this was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub areas: Option<ExecutorAreas>,
}

/// The files and folders an executor working beside others keeps to, relative to its
/// working folder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutorAreas {
    /// Given any, its file tools change nothing else.
    pub owns: Vec<String>,
    /// What the others own, which its file tools leave alone.
    pub keep_out: Vec<String>,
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
    /// A safeguard-shaped reply persisted after one targeted recovery.
    ProviderDeclined {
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
            Outcome::ProviderDeclined { .. } => "provider_declined",
            Outcome::ModelFailed { .. } => "model_failed",
            Outcome::Stuck { .. } => "stuck",
            Outcome::ContextExhausted { .. } => "context_exhausted",
            Outcome::Stopped { .. } => "stopped",
        }
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            Outcome::Verified { summary } | Outcome::Finished { summary } => Some(summary),
            Outcome::ModelStopped { last_text } | Outcome::ProviderDeclined { last_text } => {
                Some(last_text)
            }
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
            | Outcome::ProviderDeclined { .. }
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
