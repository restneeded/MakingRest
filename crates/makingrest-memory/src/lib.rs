//! Living memory for MakingRest, as described in docs/memory-v2.md.
//!
//! The crate holds the record types, the confidence rule, and the `MemoryStore` and
//! `CrossCheck` traits, plus the pieces the runtime uses to keep memory honest:
//!
//! * `SqliteStore`, the default backend: a local SQLite file with full text search,
//!   evidence, links, and an append only history.
//! * `fingerprint` and `error_signature`, which give the same failure the same id on a
//!   later day, in a different folder, or at a different time.
//! * `redact`, which strips keys, tokens, and passwords before anything is stored.
//! * `capture_failure` and `write_lesson`, which record failures as they happen and tie
//!   fixes back to them.
//! * `Ledger`, the per run record of what was tried and how it went, which is what turns
//!   a loop into a refusal instead of a third attempt.
//! * `patterns`, which reads the ledger and names the shape of a loop and the way out.
//! * `feedback`, which measures whether a record's advice actually helped.
//! * `improve`, which writes what a run learned back into memory and proposes changes to
//!   the project for a person to review.
//! * `RemoteRestMemory`, which keeps the cached artifacts of a central RestMemory server up
//!   to date and submits new ones to it.
//! * `render_briefing`, which turns a briefing into text within a token budget.
//!
//! `Embedder` is an optional retrieval term. Nothing implements it, so it is off.

mod attempts;
mod brief_cache;
mod briefing;
mod candidates;
mod canonical;
mod capture;
mod card;
mod ckey;
mod clock;
mod curate;
mod current;
mod export;
mod feedback;
mod fingerprint;
mod game;
mod identity;
mod improve;
mod manage;
mod matching;
mod patterns;
mod project;
mod redact;
mod reflect;
mod remote;
mod retrieve;
mod scan;
mod signals;
mod sqlite;
mod stats;
mod tidy;

pub use attempts::{
    AttemptEntry, LEDGER_MAX, Ledger, NO_EFFECT_LIMIT, REPEAT_LIMIT, Refusal, RefusalKind, Verdict,
};
pub use briefing::{
    BRIEFING_HEADER, MEMORY_FRAMING, RUN_CAP_SHARE, RUN_CAP_TOKENS, Rendered, RunBudget,
    estimate_tokens, render_briefing, render_briefing_counted, render_briefing_line,
    render_compact_line, render_limited, render_record_line, run_cap,
};
pub use candidates::{
    CANDIDATE_REPEAT_BONUS, CANDIDATES_PER_RUN, Candidate, CandidateState, NewCandidate,
};
pub use capture::{
    Attempt, Captured, FailureCapture, capture_failure, format_attempts, parse_attempts,
    write_lesson,
};
pub use card::{CARD_HEADER, CARD_SECTIONS, CARD_TOKENS, Card, CardLayout, CardSection};
pub use ckey::{
    NEAR_DUPLICATE_JACCARD, canonical_key, ckey_tokens, token_jaccard, trigram_jaccard,
};
pub use clock::{Clock, ManualClock, SystemClock};
pub use curate::{
    EARLY_CURATION_WEIGHT, NEIGHBORS, OPPOSITE_LEAD, PROMOTE_STEPS, PROMOTE_WEIGHT, Pass, Placed,
    PromotionReport, Proposed, RELATED_JACCARD, SCAN_CONFIDENCE, WIN_FAILURE_OVERLAP, is_negated,
    similarity,
};
pub use current::CurrentFacts;
pub use export::{EXPORT_TITLE, ImportReport, export_markdown};
pub use feedback::{Feedback, FeedbackMap, advice_matches, apply as apply_feedback};
pub use fingerprint::{
    error_signature, fingerprint, no_effect_fingerprint, normalize_error, program_of,
};
pub use game::{
    EXECUTABLE_KINDS, GAME_BRIEF_TOKENS, GameBrief, GameDetail, GamePatch, GameProfile, GameRecipe,
    GameSummary, GameTarget, PreferredRoute, ROUTE_SLOT, RecipeSlot, TargetCrash, TargetFact,
    TargetLink, TargetMemory, UnlinkedTarget, target_fact_from_db, target_fact_from_re,
};
pub use improve::{
    Debrief, DebriefInput, Insight, Proposal, analyse, save as save_debrief, write_back,
    written_ids,
};
pub use makingrest_restmemory::DiagnosticsRequest;
pub use manage::{PurgeReport, Tombstone};
pub use patterns::{
    NO_PROGRESS_MIN, NOTHING_MOVES_MIN, Pattern, SAME_FAILURE_MIN, advice as pattern_advice,
    detect as detect_patterns,
};
pub use project::{ProjectIdentity, ProjectRow, legacy_project_id, normalize_remote};
pub use redact::redact;
pub use reflect::{
    CurateLevel, REFLECT_CANDIDATES, REFLECT_INPUT_TOKENS, REFLECT_OUTPUT_TOKENS, REFLECT_RECORDS,
    REFLECT_WEAK_CANDIDATES, Reflection, ReflectionPlan, ReflectionReport, Reflector,
    looks_like_directive,
};
pub use remote::{RemoteError, RemoteRestMemory, Submitted, SyncOutcome, Timeouts};
pub use retrieve::{
    BM25_WEIGHT, DIVERSITY_SIMILARITY, EMBEDDING_WEIGHT, Embedder, GAME_SCOPE_WEIGHT,
    GLOBAL_SCOPE_WEIGHT, MAX_USEFULNESS, PATH_WEIGHT, RetrievalTuning, SCORE_FLOOR, Scored,
    TARGET_SCOPE_WEIGHT, TOPIC_WEIGHT, cosine, glob_matches, line_cost, query_terms,
};
pub use scan::{SCAN_MAX_FILES, SCAN_MAX_MILLIS, ScanFact, ScanReport, scan as scan_project};
pub use signals::{
    ADMISSION_BASE, ADMISSION_CORRECTED, ADMISSION_CORROBORATED, ADMISSION_KEEP_AT, Admission,
    CORROBORATION_STEPS, CheatCommandSlot, Correction, cheat_command_slot, command_slot,
    detect_correction, find_admissions, is_approval, is_git_revert, is_undoing_edit,
};
pub use sqlite::{CORE_EXEMPT_DAYS, CORE_RUNS, SqliteStore, stance_for};
pub use stats::{RepeatStats, RunFailure, repeat_stats};
pub use tidy::{
    ACTION_CHARS, GLOBAL_CAP, PROJECT_CAP, SweepReport, TIDY_EVERY_DAYS, TRIGGER_CHARS, WHY_CHARS,
    sanitize_for_global,
};

use std::fmt;
use std::time::SystemTime;

/// Gives a fieldless enum a fixed lowercase name for storage and display, and a parser
/// for that name.
macro_rules! text_enum {
    ($ty:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        impl $ty {
            pub fn as_str(self) -> &'static str {
                match self {
                    $($ty::$variant => $text,)+
                }
            }

            pub fn parse(text: &str) -> Option<Self> {
                match text {
                    $($text => Some($ty::$variant),)+
                    _ => None,
                }
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

// Declared after `text_enum` so it can use it.
mod re_case;
mod re_evidence;
mod re_job;
pub use re_case::{
    RE_CASE_CHANGES, RE_CASE_ITEMS, RE_CASE_LINKS, ReCase, ReCaseChange, ReCaseDocument,
    ReCaseError, ReCaseItem, ReCaseStance, ReCaseStatus,
};
pub use re_evidence::{
    CrashRecord, CrashSignature, FactOutcome, FixStatus, NewCrash, NewFact, RE_VALUE_CHARS,
    ReDigestLine, ReEvidence, ReFact, ReFactKind, ReFactRevision, ReSpill, ReStatus, ReTarget,
    ReTargetSeen, ReTargetSummary, normalize_key,
};
pub use re_job::{
    NewReJob, RE_JOB_STALE_MS, ReJob, ReJobError, ReJobProgress, ReJobStatus, ReJobUnit,
};

/// Identifier a store assigns to a record when it is first written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RecordId(pub u64);

impl fmt::Display for RecordId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecordKind {
    /// Something that failed or had no effect, with the fix attempt linked to it.
    Failure,
    /// A rule of the form "in this situation, do this", usually written after a fix worked.
    Lesson,
    Fact,
    Preference,
    /// The model said it was wrong, with the correction.
    Mistake,
    /// A verified approach that stuck.
    Win,
    /// A choice with its reason, from the person or the model.
    Decision,
}

text_enum!(RecordKind {
    Failure => "failure",
    Lesson => "lesson",
    Fact => "fact",
    Preference => "preference",
    Mistake => "mistake",
    Win => "win",
    Decision => "decision",
});

/// What a record is about, used to group the project card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Topic {
    Command,
    Layout,
    Convention,
    Gotcha,
    Decision,
    Preference,
    Process,
    /// Which binary or game a note is about.
    Target,
    Engine,
    AntiCheat,
    /// How to build, launch, verify, or menu a cheat for a game.
    Recipe,
    Menu,
    Tooling,
}

text_enum!(Topic {
    Command => "command",
    Layout => "layout",
    Convention => "convention",
    Gotcha => "gotcha",
    Decision => "decision",
    Preference => "preference",
    Process => "process",
    Target => "target",
    Engine => "engine",
    AntiCheat => "anti_cheat",
    Recipe => "recipe",
    Menu => "menu",
    Tooling => "tooling",
});

impl Topic {
    /// Every topic, in the order exports and pickers list them.
    pub const ALL: [Topic; 13] = [
        Topic::Command,
        Topic::Layout,
        Topic::Convention,
        Topic::Gotcha,
        Topic::Decision,
        Topic::Preference,
        Topic::Process,
        Topic::Target,
        Topic::Engine,
        Topic::AntiCheat,
        Topic::Recipe,
        Topic::Menu,
        Topic::Tooling,
    ];

    /// True for topics that belong to a game profile rather than a workspace card.
    pub fn is_game_topic(self) -> bool {
        matches!(
            self,
            Topic::Target
                | Topic::Engine
                | Topic::AntiCheat
                | Topic::Recipe
                | Topic::Menu
                | Topic::Tooling
        )
    }
}

/// The signal that produced a record. Records written before memory v2 are `Legacy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Origin {
    RuntimeFailure,
    NoEffect,
    SelfAdmission,
    UserCorrection,
    Revert,
    WinFix,
    WinCheck,
    CommandFound,
    Scan,
    Note,
    Decision,
    Import,
    Legacy,
}

text_enum!(Origin {
    RuntimeFailure => "runtime_failure",
    NoEffect => "no_effect",
    SelfAdmission => "self_admission",
    UserCorrection => "user_correction",
    Revert => "revert",
    WinFix => "win_fix",
    WinCheck => "win_check",
    CommandFound => "command_found",
    Scan => "scan",
    Note => "note",
    Decision => "decision",
    Import => "import",
    Legacy => "legacy",
});

/// A cheap way to check that a record still holds, such as a path that must exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckKind {
    PathExists,
    FileHash,
    CmdInManifest,
}

text_enum!(CheckKind {
    PathExists => "path_exists",
    FileHash => "file_hash",
    CmdInManifest => "cmd_in_manifest",
});

/// The memory v2 fields of a record that the writer supplies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordMeta {
    pub origin: Origin,
    pub topic: Option<Topic>,
    /// A single valued key such as `cmd.test`. A newer value for a slot replaces the old.
    pub slot: Option<String>,
    /// The reason behind the action.
    pub why: Option<String>,
    /// Path globs the record applies to. Empty means everywhere in its scope.
    pub paths: Vec<String>,
    pub check: Option<(CheckKind, String)>,
    /// The game a cheat note belongs to, when one was active.
    pub game_id: Option<String>,
    /// The binary hash the note was learned against.
    pub target_hash: Option<String>,
}

impl RecordMeta {
    /// Meta with only an origin set.
    pub fn new(origin: Origin) -> Self {
        Self {
            origin,
            topic: None,
            slot: None,
            why: None,
            paths: Vec::new(),
            check: None,
            game_id: None,
            target_hash: None,
        }
    }
}

/// Who a record applies to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Scope {
    /// A project, by its id (see `ProjectIdentity`). Records written before memory v2
    /// and not yet claimed carry the project's old display name here instead.
    Project(String),
    /// A game profile built from probed target binaries.
    Game(String),
    Global,
}

impl Scope {
    /// The stored form: `global`, `project:<name>`, or `game:<id>`.
    pub fn to_db(&self) -> String {
        match self {
            Scope::Global => "global".into(),
            Scope::Project(name) => format!("project:{name}"),
            Scope::Game(id) => format!("game:{id}"),
        }
    }

    pub fn from_db(text: &str) -> Option<Self> {
        if text == "global" {
            return Some(Scope::Global);
        }
        if let Some(name) = text.strip_prefix("project:") {
            return Some(Scope::Project(name.to_string()));
        }
        text.strip_prefix("game:")
            .map(|id| Scope::Game(id.to_string()))
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_db())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlatformTag {
    Windows,
    Linux,
    MacOs,
}

text_enum!(PlatformTag {
    Windows => "windows",
    Linux => "linux",
    MacOs => "macos",
});

impl PlatformTag {
    /// The platform this program was built for.
    pub fn current() -> Self {
        if cfg!(windows) {
            PlatformTag::Windows
        } else if cfg!(target_os = "macos") {
            PlatformTag::MacOs
        } else {
            PlatformTag::Linux
        }
    }
}

/// Who wrote a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The runtime wrote it after observing a failure or an outcome.
    Runtime,
    /// The model added it with the note tool during a task.
    Model,
    /// A person wrote it or answered a question the runtime asked.
    Human,
}

text_enum!(Source {
    Runtime => "runtime",
    Model => "model",
    Human => "human",
});

/// A stable identifier for "the same failure", built by `fingerprint` from the action
/// kind, the program, the exit code, and the error text with volatile parts removed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Fingerprint(String);

impl Fingerprint {
    pub fn from_normalized(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Text that has been through secret redaction. `redact` is the normal way to make one,
/// so a store never takes raw error text by accident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactedText(String);

impl RedactedText {
    /// The caller promises the text has been redacted.
    pub fn from_redacted(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What happened when a fix was tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixOutcome {
    Untried,
    Worked,
    Failed,
    NoEffect,
}

text_enum!(FixOutcome {
    Untried => "untried",
    Worked => "worked",
    Failed => "failed",
    NoEffect => "no_effect",
});

/// Pointers back to what a record was based on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Evidence {
    /// Sequence number of an entry in the event log of the run named alongside it.
    Event(u64),
    /// The run the record came from or was checked in.
    Run(String),
    ScreenshotHash(String),
    DiffHash(String),
}

impl Evidence {
    /// The stored form, as a kind and a value.
    pub fn encode(&self) -> (&'static str, String) {
        match self {
            Evidence::Event(seq) => ("event", seq.to_string()),
            Evidence::Run(id) => ("run", id.clone()),
            Evidence::ScreenshotHash(h) => ("screenshot", h.clone()),
            Evidence::DiffHash(h) => ("diff", h.clone()),
        }
    }

    pub fn decode(kind: &str, value: &str) -> Option<Self> {
        match kind {
            "event" => value.parse().ok().map(Evidence::Event),
            "run" => Some(Evidence::Run(value.to_string())),
            "screenshot" => Some(Evidence::ScreenshotHash(value.to_string())),
            "diff" => Some(Evidence::DiffHash(value.to_string())),
            _ => None,
        }
    }
}

impl fmt::Display for Evidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, value) = self.encode();
        write!(f, "{kind}:{value}")
    }
}

/// Everything the caller supplies when writing a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordBody {
    pub kind: RecordKind,
    pub source: Source,
    pub scope: Scope,
    /// Empty means the record applies on every platform.
    pub platforms: Vec<PlatformTag>,
    pub fingerprint: Option<Fingerprint>,
    /// What the agent was trying to do when this happened.
    pub context: String,
    pub error: Option<RedactedText>,
    /// The note itself: what is wrong, or what to do instead.
    pub note: String,
    pub attempted_fix: Option<String>,
    pub outcome: FixOutcome,
    pub evidence: Vec<Evidence>,
    /// Related records, such as the failure a lesson came from.
    pub linked: Vec<RecordId>,
    pub meta: RecordMeta,
}

impl RecordBody {
    pub fn applies_on(&self, platform: PlatformTag) -> bool {
        self.platforms.is_empty() || self.platforms.contains(&platform)
    }
}

/// How much a record has earned the right to be believed, from 0.0 to 1.0.
/// Starting values and step sizes are first guesses to tune against real runs.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct Confidence(f32);

impl Confidence {
    /// A new record written by the runtime or the model.
    pub const START: f32 = 0.5;
    /// A record written by a person.
    pub const START_HUMAN: f32 = 0.8;
    /// Each confirmation closes this fraction of the distance to 1.0.
    pub const CONFIRM_STEP: f32 = 0.2;
    /// Each contradiction multiplies confidence by this factor.
    pub const CONTRADICT_FACTOR: f32 = 0.5;
    /// Below this a record is flagged as doubtful.
    pub const FLAG_BELOW: f32 = 0.4;
    /// Below this a record is retired.
    pub const RETIRE_BELOW: f32 = 0.15;
    /// A failed approach needs at least this much confidence before the runtime refuses
    /// to repeat it.
    pub const FORBID_AT_LEAST: f32 = 0.6;

    /// Clamps to the range 0.0 to 1.0. NaN becomes the starting value.
    pub fn new(value: f32) -> Self {
        if value.is_nan() {
            return Self(Self::START);
        }
        Self(value.clamp(0.0, 1.0))
    }

    pub fn for_source(source: Source) -> Self {
        match source {
            Source::Human => Self(Self::START_HUMAN),
            Source::Runtime | Source::Model => Self(Self::START),
        }
    }

    pub fn value(self) -> f32 {
        self.0
    }

    pub fn confirmed(self) -> Self {
        Self::new(self.0 + (1.0 - self.0) * Self::CONFIRM_STEP)
    }

    pub fn contradicted(self) -> Self {
        Self::new(self.0 * Self::CONTRADICT_FACTOR)
    }

    /// True when the value reaches `threshold`, allowing for float rounding, so that
    /// 0.5 confirmed once counts as 0.6.
    pub fn at_least(self, threshold: f32) -> bool {
        self.0 + 1e-4 >= threshold
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordStatus {
    Active,
    /// Doubtful. Still returned, but marked so the model weighs it less.
    Flagged,
    /// No longer returned by default. Kept with its history.
    Retired,
    /// Replaced by a newer record. See `superseded_by`.
    Superseded,
}

text_enum!(RecordStatus {
    Active => "active",
    Flagged => "flagged",
    Retired => "retired",
    Superseded => "superseded",
});

/// The status a confidence value implies. A record becomes `Superseded` only through
/// `MemoryStore::supersede`, never through this function.
pub fn status_for(confidence: Confidence) -> RecordStatus {
    if confidence.value() < Confidence::RETIRE_BELOW {
        RecordStatus::Retired
    } else if confidence.value() < Confidence::FLAG_BELOW {
        RecordStatus::Flagged
    } else {
        RecordStatus::Active
    }
}

/// A stored record as a store returns it.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryRecord {
    pub id: RecordId,
    pub body: RecordBody,
    pub confidence: Confidence,
    pub confirmations: u32,
    pub contradictions: u32,
    /// Whether showing this record has helped, measured from outcomes. Separate from
    /// confidence: a note can be true and still not useful, and only the second one is
    /// what makes it worth a place in a briefing.
    pub feedback: Feedback,
    pub status: RecordStatus,
    pub superseded_by: Option<RecordId>,
    pub created_at: SystemTime,
    pub updated_at: SystemTime,
    /// The project id behind a project scope, None for game, global and unclaimed records.
    pub project_id: Option<String>,
    /// The game behind a game scope or a linked record.
    pub game_id: Option<String>,
    /// The target binary hash a record was learned against.
    pub target_hash: Option<String>,
    /// Canonical key for dedupe. None for records written before memory v2 until a tidy.
    pub ckey: Option<String>,
    pub pinned: bool,
    pub distinct_runs: u32,
    pub last_used_at: Option<SystemTime>,
    /// Cached render cost in tokens, 0 when not yet computed.
    pub tokens: u32,
}

/// How a prediction from memory compared with what happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PredictionOutcome {
    Confirmed,
    Contradicted,
    /// The result did not say either way. Confidence does not change.
    Inconclusive,
}

text_enum!(PredictionOutcome {
    Confirmed => "confirmed",
    Contradicted => "contradicted",
    Inconclusive => "inconclusive",
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Created,
    OutcomeLinked,
    Confirmed,
    Contradicted,
    Flagged,
    Retired,
    /// Confidence climbed back above the flag threshold.
    Restored,
    Superseded,
    Merged,
    /// More evidence was attached without a change in confidence.
    EvidenceAdded,
    /// A legacy `project:<name>` record was given to a project id.
    Claimed,
    /// The text was rewritten, by a person, by normalization, or by a validated reflection.
    Edited,
    /// Pinned or unpinned by a person.
    Pinned,
}

text_enum!(ChangeKind {
    Created => "created",
    OutcomeLinked => "outcome_linked",
    Confirmed => "confirmed",
    Contradicted => "contradicted",
    Flagged => "flagged",
    Retired => "retired",
    Restored => "restored",
    Superseded => "superseded",
    Merged => "merged",
    EvidenceAdded => "evidence_added",
    Claimed => "claimed",
    Edited => "edited",
    Pinned => "pinned",
});

/// One line of a record's append only history.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryEntry {
    pub record: RecordId,
    pub at: SystemTime,
    pub change: ChangeKind,
    pub reason: String,
    pub evidence: Vec<Evidence>,
}

/// A request for records, with a budget so the result fits in the model's context.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub text: String,
    pub fingerprint: Option<Fingerprint>,
    pub scope: Option<Scope>,
    pub platform: Option<PlatformTag>,
    /// Empty means every kind.
    pub kinds: Vec<RecordKind>,
    /// Retired and superseded records are left out unless this is true.
    pub include_inactive: bool,
    pub max_records: usize,
    pub max_tokens: usize,
    /// Paths the run touched lately. Records whose path globs cover one score higher.
    pub paths: Vec<String>,
    /// Topics the injection point cares about. Records on one of them score higher.
    pub topics: Vec<Topic>,
    /// The active game, when the run has one.
    pub game_id: Option<String>,
    /// The active target binary hash, when the run has one.
    pub target_hash: Option<String>,
    /// The workbench mode, such as external, internal, or dma.
    pub mode: Option<String>,
    /// Lets a record in on its path alone. Off by default: a record that only shares a
    /// file with the query, and none of its words, is usually about something else that
    /// happened in that file, so its path weight counts half. The briefing for the first
    /// touch of a file turns this on, since showing what is known about the file is its
    /// purpose.
    pub paths_alone: bool,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            text: String::new(),
            fingerprint: None,
            scope: None,
            platform: None,
            kinds: Vec::new(),
            include_inactive: false,
            max_records: 8,
            max_tokens: 1500,
            paths: Vec::new(),
            topics: Vec::new(),
            paths_alone: false,
            game_id: None,
            target_hash: None,
            mode: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConsolidationReport {
    pub merged: u32,
    pub superseded: u32,
    /// Conflicting records left in place, both flagged, to be settled by the next outcome.
    pub conflicts_left_open: u32,
    pub flagged: u32,
    pub retired: u32,
}

impl ConsolidationReport {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Where in a run memory text was put in front of the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum InjectionPhase {
    /// The run start briefing.
    Start,
    /// A briefing before or after an action.
    Step,
    /// The briefing given when the run looks stuck.
    Stuck,
    /// The briefing that follows a compaction.
    Compaction,
    /// Records the model asked for with a tool.
    Pull,
    /// The game memory brief, at run start or when a target is detected.
    Game,
    /// The tool profile note injected when auto-detection changes the run's tools.
    Profile,
}

text_enum!(InjectionPhase {
    Start => "start",
    Step => "step",
    Stuck => "stuck",
    Compaction => "compaction",
    Pull => "pull",
    Game => "game",
    Profile => "profile",
});

impl InjectionPhase {
    pub const ALL: [InjectionPhase; 7] = [
        InjectionPhase::Start,
        InjectionPhase::Step,
        InjectionPhase::Stuck,
        InjectionPhase::Compaction,
        InjectionPhase::Pull,
        InjectionPhase::Game,
        InjectionPhase::Profile,
    ];
}

/// One record shown to the model, as the `injections` table keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Injection {
    pub run_id: String,
    pub step: u32,
    pub phase: InjectionPhase,
    pub record: RecordId,
    /// The estimated cost of the record's line.
    pub tokens: usize,
    /// Whether the model acted on it, once that is known.
    pub followed: Option<bool>,
    pub outcome: Option<String>,
}

/// Counts that say whether a store is growing into a log or staying useful.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreHealth {
    pub total: u64,
    pub active: u64,
    pub flagged: u64,
    pub retired: u64,
    pub superseded: u64,
    /// Active or flagged records confirmed at least twice.
    pub confirmed_twice: u64,
    /// Every record, by stored scope.
    pub by_scope: std::collections::BTreeMap<String, u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MemoryError {
    NotImplemented(&'static str),
    NotFound(RecordId),
    Backend(String),
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MemoryError::NotImplemented(what) => write!(f, "not implemented yet: {what}"),
            MemoryError::NotFound(id) => write!(f, "no memory record with id {}", id.0),
            MemoryError::Backend(msg) => write!(f, "memory backend error: {msg}"),
        }
    }
}

impl std::error::Error for MemoryError {}

/// The authoritative store. Records are never deleted. They change state and keep history.
pub trait MemoryStore {
    /// Writes a new record and returns its id.
    fn record(&mut self, body: RecordBody) -> Result<RecordId, MemoryError>;

    /// Links a later attempt to an existing failure and sets how that attempt went.
    fn link_outcome(
        &mut self,
        id: RecordId,
        attempted_fix: String,
        outcome: FixOutcome,
        evidence: Vec<Evidence>,
    ) -> Result<(), MemoryError>;

    /// Attaches more evidence to a record without changing its confidence.
    fn add_evidence(&mut self, id: RecordId, evidence: Vec<Evidence>) -> Result<(), MemoryError>;

    fn query(&self, query: &Query) -> Result<Vec<MemoryRecord>, MemoryError>;

    /// Applies a cross check result. Returns the record as it is afterwards, with its
    /// confidence and status updated.
    fn report_prediction(
        &mut self,
        id: RecordId,
        outcome: PredictionOutcome,
        evidence: Vec<Evidence>,
    ) -> Result<MemoryRecord, MemoryError>;

    /// Marks `old` as replaced by `new`. Both stay in the store.
    fn supersede(&mut self, old: RecordId, new: RecordId, reason: &str) -> Result<(), MemoryError>;

    /// Retires a record by hand, for example when a person says it is wrong.
    fn retire(&mut self, id: RecordId, reason: &str) -> Result<(), MemoryError>;

    fn history(&self, id: RecordId) -> Result<Vec<HistoryEntry>, MemoryError>;

    /// Merges duplicates and settles conflicts by fixed rules.
    fn consolidate(&mut self) -> Result<ConsolidationReport, MemoryError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    Command,
    Test,
    Verifier,
    Desktop,
    Edit,
}

text_enum!(ActionKind {
    Command => "command",
    Test => "test",
    Verifier => "verifier",
    Desktop => "desktop",
    Edit => "edit",
});

/// What the runtime is about to do, as far as memory needs to know.
#[derive(Debug, Clone, PartialEq)]
pub struct ActionDescriptor {
    pub kind: ActionKind,
    pub summary: String,
    /// The failure this action produced last time, if any. Records with this
    /// fingerprint are exact matches and are the only ones the outcome can confirm or
    /// contradict.
    pub fingerprint: Option<Fingerprint>,
    pub scope: Scope,
    pub platform: PlatformTag,
    /// True when the same action ran recently.
    pub repeated: bool,
}

/// What memory says about an action it was asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stance {
    WarnsOfFailure,
    SuggestsFix,
    ForbidsApproach,
    /// A fact or preference. It informs the model but predicts nothing, so outcomes never
    /// move its confidence.
    Informs,
}

text_enum!(Stance {
    WarnsOfFailure => "warns_of_failure",
    SuggestsFix => "suggests_fix",
    ForbidsApproach => "forbids_approach",
    Informs => "informs",
});

#[derive(Debug, Clone, PartialEq)]
pub struct BriefingItem {
    pub record: MemoryRecord,
    pub stance: Stance,
    /// True when the record matched the action's fingerprint, not only its words.
    pub exact: bool,
}

/// The records injected before an action. Kept so the result can be compared afterwards.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Briefing {
    pub items: Vec<BriefingItem>,
}

impl Briefing {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn record_ids(&self) -> Vec<RecordId> {
        self.items.iter().map(|item| item.record.id).collect()
    }
}

/// What actually happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedOutcome {
    pub succeeded: bool,
    /// False when the action ran but changed nothing it should have changed.
    pub had_effect: bool,
    pub fingerprint: Option<Fingerprint>,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckResult {
    pub record: RecordId,
    pub outcome: PredictionOutcome,
    pub status_after: RecordStatus,
}

/// The hook the runtime calls around actions.
pub trait CrossCheck {
    /// Before a risky or repeated action: find matching records and build the briefing.
    fn before_action(&self, action: &ActionDescriptor) -> Result<Briefing, MemoryError>;

    /// After the action: compare the outcome with each prediction in the briefing and
    /// update the records.
    fn after_action(
        &mut self,
        briefing: &Briefing,
        observed: &ObservedOutcome,
    ) -> Result<Vec<CheckResult>, MemoryError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-6
    }

    pub(crate) fn sample_body() -> RecordBody {
        RecordBody {
            kind: RecordKind::Failure,
            source: Source::Runtime,
            scope: Scope::Project("demo".into()),
            platforms: vec![PlatformTag::Windows],
            fingerprint: Some(Fingerprint::from_normalized("cargo:build:link_exe_missing")),
            context: "building the demo app".into(),
            error: Some(RedactedText::from_redacted("link.exe not found")),
            note: "cargo build fails until the MSVC build tools are installed".into(),
            attempted_fix: None,
            outcome: FixOutcome::Untried,
            evidence: vec![Evidence::Event(12)],
            linked: vec![],
            meta: RecordMeta::new(Origin::RuntimeFailure),
        }
    }

    #[test]
    fn confidence_is_clamped_and_nan_safe() {
        assert!(close(Confidence::new(2.0).value(), 1.0));
        assert!(close(Confidence::new(-1.0).value(), 0.0));
        assert!(close(Confidence::new(f32::NAN).value(), Confidence::START));
    }

    #[test]
    fn humans_start_higher_than_the_runtime_and_the_model() {
        assert!(Confidence::for_source(Source::Human) > Confidence::for_source(Source::Model));
        assert_eq!(
            Confidence::for_source(Source::Runtime),
            Confidence::for_source(Source::Model)
        );
    }

    #[test]
    fn confirmation_moves_toward_one_and_contradiction_halves() {
        let start = Confidence::new(Confidence::START);
        assert!(close(start.confirmed().value(), 0.6));
        assert!(close(start.contradicted().value(), 0.25));
        assert!(start.confirmed().confirmed() > start.confirmed());
        assert!(start.confirmed().at_least(Confidence::FORBID_AT_LEAST));
        assert!(!start.at_least(Confidence::FORBID_AT_LEAST));
    }

    #[test]
    fn two_contradictions_in_a_row_retire_a_new_record() {
        let c = Confidence::new(Confidence::START);
        assert_eq!(status_for(c), RecordStatus::Active);
        let once = c.contradicted();
        assert_eq!(status_for(once), RecordStatus::Flagged);
        let twice = once.contradicted();
        assert_eq!(status_for(twice), RecordStatus::Retired);
    }

    #[test]
    fn a_confirmed_record_survives_one_contradiction_as_flagged() {
        let c = Confidence::new(Confidence::START).confirmed().confirmed();
        assert_eq!(status_for(c.contradicted()), RecordStatus::Flagged);
    }

    #[test]
    fn status_for_never_returns_superseded() {
        for step in 0..=100 {
            let c = Confidence::new(step as f32 / 100.0);
            assert_ne!(status_for(c), RecordStatus::Superseded);
        }
    }

    #[test]
    fn empty_platform_list_applies_everywhere() {
        let mut body = sample_body();
        assert!(body.applies_on(PlatformTag::Windows));
        assert!(!body.applies_on(PlatformTag::Linux));
        body.platforms.clear();
        assert!(body.applies_on(PlatformTag::Linux));
    }

    #[test]
    fn default_query_has_a_retrieval_budget() {
        let q = Query::default();
        assert_eq!(q.max_records, 8);
        assert_eq!(q.max_tokens, 1500);
        assert!(!q.include_inactive);
    }

    #[test]
    fn stored_names_round_trip() {
        for kind in [
            RecordKind::Failure,
            RecordKind::Lesson,
            RecordKind::Fact,
            RecordKind::Preference,
        ] {
            assert_eq!(RecordKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(FixOutcome::parse("no_effect"), Some(FixOutcome::NoEffect));
        assert_eq!(RecordStatus::parse("nonsense"), None);
        assert_eq!(
            Scope::from_db(&Scope::Project("a:b".into()).to_db()),
            Some(Scope::Project("a:b".into()))
        );
        assert_eq!(Scope::from_db("global"), Some(Scope::Global));
        assert_eq!(Scope::from_db("elsewhere"), None);
        for evidence in [
            Evidence::Event(7),
            Evidence::Run("r1".into()),
            Evidence::DiffHash("ab".into()),
        ] {
            let (kind, value) = evidence.encode();
            assert_eq!(Evidence::decode(kind, &value), Some(evidence.clone()));
        }
    }
}
